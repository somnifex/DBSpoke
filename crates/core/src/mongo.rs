use std::{collections::BTreeSet, time::Duration};

use futures_util::TryStreamExt;
use mongodb::{
    Client, Collection, Database,
    bson::{Binary, Bson, Document, doc, oid::ObjectId, spec::BinarySubtype},
    error::{Error as DriverError, ErrorKind},
    options::{ClientOptions, ConnectionString, Credential, Tls, TlsOptions},
    results::{CollectionSpecification, CollectionType},
};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::agent::{
    FilterValue, ObjectGrant, PAGE_BYTES, RecordsPage, RecordsRequest, SearchIdentity, denied,
};
use crate::meilisearch::{
    ImportedSearch, Index, Page, Search, SearchClient, SearchEngine, SearchPage, Target,
    validate_limit,
};
use crate::{Cell, Error, ObjectColumn, Result, network_uri};

const QUERY_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESULTS_BYTES: usize = 8 * 1024 * 1024;

pub(crate) fn import_uri(input: &str) -> Result<ImportedSearch> {
    let (seeds, options) = parse_uri(input)?;
    let url = &seeds.url;
    let user = network_uri::decode(url.username())?;
    let password = url.password().map(network_uri::decode).transpose()?;
    if user.is_empty() && password.is_some() {
        return Err(invalid("MongoDB 密码需要对应的用户名"));
    }
    let database = network_uri::decode(url.path().strip_prefix('/').unwrap_or_default())?;
    check_database(&database)?;
    let mut pairs = url::form_urlencoded::Serializer::new(String::new());
    if options.tls {
        pairs.append_pair("tls", "true");
    }
    if let Some(source) = options.source {
        pairs.append_pair("authSource", &source);
    }
    if let Some(name) = options.connection.replica_set {
        pairs.append_pair("replicaSet", &name);
    }
    let mut endpoint = seeds.base();
    let query = pairs.finish();
    if !query.is_empty() {
        endpoint.push('?');
        endpoint.push_str(&query);
    }
    Ok(ImportedSearch {
        target: Target {
            endpoint,
            engine: SearchEngine::Mongodb,
            user,
            database,
            ca_file: None,
            namespace: String::new(),
        },
        api_key: password,
    })
}

struct MongoOptions {
    connection: ConnectionString,
    tls: bool,
    source: Option<String>,
}

fn parse_uri(input: &str) -> Result<(network_uri::SeedUri, MongoOptions)> {
    let uri_error = || invalid("请输入有效的 MongoDB URI，支持 tls、authSource 和 replicaSet 参数");
    let seeds =
        network_uri::SeedUri::parse(input, &["mongodb", "mongodb+srv"]).map_err(|_| uri_error())?;
    let url = &seeds.url;
    let srv = url.scheme() == "mongodb+srv";
    if srv
        && (!seeds.single_host()
            || url.port().is_some()
            || url
                .host_str()
                .is_none_or(|host| !host.contains('.') || host.parse::<std::net::IpAddr>().is_ok()))
    {
        return Err(invalid("MongoDB SRV 需要一个不带端口的 DNS 域名"));
    }
    let mut connection = ConnectionString::parse(seeds.base()).map_err(|_| uri_error())?;
    let mut tls = None;
    let mut source = None;
    for (name, value) in url.query_pairs() {
        match (name.as_ref(), value.as_ref()) {
            ("tls", "true" | "false") if tls.is_none() => tls = Some(value == "true"),
            ("authSource", database) if source.is_none() => {
                check_database(database)?;
                source = Some(database.to_owned());
            }
            ("replicaSet", name)
                if connection.replica_set.is_none()
                    && !name.is_empty()
                    && !name.chars().any(|c| c.is_control() || c.is_whitespace()) =>
            {
                connection.replica_set = Some(name.to_owned());
            }
            _ => return Err(uri_error()),
        }
    }
    if srv && tls == Some(false) {
        return Err(invalid("MongoDB SRV 连接需要 TLS 证书验证"));
    }
    // 旧配置均为单节点直连，只有明确声明副本集、多地址或 SRV 才启用发现。
    if !srv && seeds.single_host() && connection.replica_set.is_none() {
        connection.direct_connection = Some(true);
    }
    Ok((
        seeds,
        MongoOptions {
            connection,
            tls: tls.unwrap_or(srv),
            source,
        },
    ))
}

pub(crate) struct MongoClient {
    connection: ConnectionString,
    client: OnceCell<Client>,
}

pub(crate) fn client(target: &Target, password: &str) -> Result<(url::Url, MongoClient)> {
    check_database(&target.database)?;
    let (seeds, options) = parse_uri(&target.endpoint)?;
    let endpoint = seeds.url;
    if !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || !matches!(endpoint.path(), "" | "/")
        || !target.namespace.is_empty()
    {
        return Err(invalid("请单独填写 MongoDB 数据库和凭据"));
    }
    if (target.user.is_empty() && (!password.is_empty() || options.source.is_some()))
        || (target.ca_file.is_some() && !options.tls)
    {
        return Err(invalid("请核对 MongoDB 用户名、认证库和 TLS 配置"));
    }
    let mut connection = options.connection;
    connection.default_database = Some(target.database.clone());
    connection.connect_timeout = Some(Duration::from_secs(5));
    connection.server_selection_timeout = Some(Duration::from_secs(8));
    connection.retry_reads = Some(false);
    connection.retry_writes = Some(false);
    connection.tls = Some(if options.tls {
        Tls::Enabled(
            TlsOptions::builder()
                .ca_file_path(target.ca_file.clone())
                .build(),
        )
    } else {
        Tls::Disabled
    });
    if !target.user.is_empty() {
        connection.credential = Some(
            Credential::builder()
                .username(target.user.clone())
                .source(options.source)
                .build(),
        );
    }
    Ok((
        endpoint,
        MongoClient {
            connection,
            client: OnceCell::new(),
        },
    ))
}

fn check_database(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 63
        || name
            .chars()
            .any(|c| c.is_control() || "/\\. \"$*<>:|?".contains(c))
    {
        return Err(invalid("请输入有效的 MongoDB 数据库名称"));
    }
    Ok(())
}

impl SearchClient {
    async fn mongo_database(&self) -> Result<Database> {
        let mongo = self.mongo.as_ref().ok_or(Error::ConnectionLost)?;
        let client = mongo
            .client
            .get_or_try_init(|| async {
                let mut connection = mongo.connection.clone();
                if let Some(credential) = &mut connection.credential {
                    credential.password = Some(self.service_credentials().1.to_owned());
                }
                let options = tokio::time::timeout(QUERY_TIMEOUT, ClientOptions::parse(connection))
                    .await
                    .map_err(|_| invalid("MongoDB DNS 解析超时"))?
                    .map_err(|_| invalid("请核对 MongoDB 连接参数或 DNS 服务记录"))?;
                Client::with_options(options).map_err(read_error)
            })
            .await?;
        Ok(client.database(&self.database))
    }

    async fn mongo_collection(
        &self,
        name: &str,
    ) -> Result<(Collection<Document>, CollectionSpecification)> {
        let database = self.mongo_database().await?;
        let mut cursor = database
            .list_collections()
            .filter(doc! { "name": name })
            .await
            .map_err(read_error)?;
        let info = cursor
            .try_next()
            .await
            .map_err(read_error)?
            .ok_or_else(|| invalid("找不到 MongoDB 集合"))?;
        Ok((database.collection(name), info))
    }

    pub(crate) async fn mongo_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let mut cursor = self
            .mongo_database()
            .await?
            .list_collections()
            .await
            .map_err(read_error)?;
        let mut results = Vec::new();
        while let Some(info) = cursor.try_next().await.map_err(read_error)? {
            if results.len() >= 10_000 {
                return Err(invalid("此数据库的 MongoDB 集合超过目录上限"));
            }
            results.push(index(&info));
        }
        results.sort_by(|a, b| a.uid.cmp(&b.uid));
        Ok(Page {
            total: results.len() as u64,
            results: results
                .into_iter()
                .skip(offset as usize)
                .take(limit as usize)
                .collect(),
            offset,
            limit,
        })
    }

    pub(crate) async fn mongo_structure(&self, name: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        let (collection, info) = self.mongo_collection(name).await?;
        let mut samples = collection
            .find(doc! {})
            .limit(10)
            .max_time(QUERY_TIMEOUT)
            .await
            .map_err(read_error)?;
        let mut fields = BTreeSet::new();
        while let Some(document) = samples.try_next().await.map_err(read_error)? {
            fields.extend(document.keys().cloned());
        }
        Ok((
            index(&info),
            fields
                .into_iter()
                .map(|name| ObjectColumn {
                    name,
                    declared_type: "BSON".into(),
                })
                .collect(),
        ))
    }

    async fn mongo_agent_identity(&self, name: &str) -> Result<Option<(Index, Binary)>> {
        let info = self
            .mongo_database()
            .await?
            .list_collections()
            .filter(doc! { "name": name })
            .await
            .map_err(read_error)?
            .try_next()
            .await
            .map_err(read_error)?;
        let Some(info) = info
            .filter(|info| info.name == name && info.collection_type == CollectionType::Collection)
        else {
            return Ok(None);
        };
        let Some(id) = info
            .info
            .uuid
            .as_ref()
            .filter(|id| id.subtype == BinarySubtype::Uuid)
        else {
            return Ok(None);
        };
        let index = index(&info);
        if index.created_at.is_empty() {
            return Ok(None);
        }
        Ok(Some((index, id.clone())))
    }

    pub(crate) async fn mongo_agent_structure(
        &self,
        name: &str,
    ) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
        let Some((index, id)) = self.mongo_agent_identity(name).await? else {
            return Ok(None);
        };
        let mut cursor = self
            .mongo_database()
            .await?
            .run_cursor_command(doc! {
                "find": name, "collectionUUID": id, "limit": 10_i64,
                "batchSize": 10, "singleBatch": true, "maxTimeMS": 2000_i64,
            })
            .await
            .map_err(read_error)?;
        let mut fields = BTreeSet::from(["_id".to_owned()]);
        while let Some(document) = cursor.try_next().await.map_err(read_error)? {
            fields.extend(document.keys().filter(|field| agent_field(field)).cloned());
        }
        Ok(Some((
            index,
            fields
                .into_iter()
                .map(|name| ObjectColumn {
                    name,
                    declared_type: "BSON".into(),
                })
                .collect(),
        )))
    }

    pub(crate) async fn mongo_agent_read(
        &self,
        scope: &ObjectGrant,
        identity: &SearchIdentity,
        request: &RecordsRequest,
        offset: u32,
        limit: u32,
        source_revision: Option<&str>,
    ) -> Result<RecordsPage> {
        let allowed =
            |name: &str| agent_field(name) && scope.fields.iter().any(|field| field == name);
        if request
            .fields
            .iter()
            .map(String::as_str)
            .chain(request.equals.iter().map(|item| item.field.as_str()))
            .chain(request.sort.iter().map(|item| item.field.as_str()))
            .any(|field| !allowed(field))
        {
            return Err(denied());
        }
        let mut projection = doc! { "_id": 0 };
        for field in &request.fields {
            projection.insert(field, 1);
        }
        let mut predicates = Vec::new();
        for item in &request.equals {
            let value = match &item.value {
                FilterValue::Null => Bson::Null,
                FilterValue::Integer(text) => {
                    Bson::Int64(text.parse().map_err(|_| invalid("整数筛选值无效"))?)
                }
                FilterValue::Real(value) if value.is_finite() => Bson::Double(*value),
                FilterValue::Text(value) if value.len() <= 4096 => Bson::String(value.clone()),
                _ => return Err(invalid("筛选值无效或超出大小限制")),
            };
            predicates.push(doc! { &item.field: { "$eq": value } });
        }
        let filter = if predicates.is_empty() {
            doc! {}
        } else {
            doc! { "$and": predicates }
        };
        let mut sort = Document::new();
        for item in &request.sort {
            sort.insert(&item.field, if item.descending { -1 } else { 1 });
        }
        if !sort.contains_key("_id") {
            sort.insert("_id", 1);
        }
        let (index, id) = self
            .mongo_agent_identity(&scope.name)
            .await?
            .filter(|(index, _)| {
                identity.matches(index)
                    && source_revision.is_none_or(|revision| revision == index.created_at)
            })
            .ok_or_else(denied)?;
        let mut cursor = self.mongo_database().await?.run_cursor_command(doc! {
            "find": &scope.name, "collectionUUID": id, "filter": filter, "projection": projection,
            "sort": sort, "skip": i64::from(offset), "limit": i64::from(limit) + 1,
            "batchSize": 16, "maxTimeMS": 2000_i64, "collation": { "locale": "simple" },
        }).await.map_err(read_error)?;
        let mut remaining = PAGE_BYTES;
        let mut rows = Vec::new();
        let mut has_more = false;
        while let Some(document) = cursor.try_next().await.map_err(read_error)? {
            if rows.len() == limit as usize {
                has_more = true;
                break;
            }
            let row = request
                .fields
                .iter()
                .map(|field| mongo_cell(document.get(field)))
                .collect::<Vec<_>>();
            let size = serde_json::to_vec(&row)?.len() + 1;
            if size > remaining {
                if rows.is_empty() {
                    return Err(invalid("单条文档超过 Agent 响应大小限制，请缩小字段范围"));
                }
                has_more = true;
                break;
            }
            remaining -= size;
            rows.push(row);
        }
        Ok(RecordsPage {
            fields: request.fields.clone(),
            rows,
            has_more,
            source_revision: Some(index.created_at),
        })
    }

    pub(crate) async fn mongo_document(&self, name: &str, id: &str) -> Result<Value> {
        let (collection, info) = self.mongo_collection(name).await?;
        let id =
            parse_bson(serde_json::from_str(id).unwrap_or_else(|_| Value::String(id.to_owned())))?;
        let filter = doc! { "_id": { "$eq": id } };
        let document = if let Some(uuid) = &info.info.uuid {
            self.mongo_database().await?.run_cursor_command(doc! {
                "find": name, "collectionUUID": uuid.clone(), "filter": filter,
                "singleBatch": true, "limit": 1_i64, "maxTimeMS": QUERY_TIMEOUT.as_millis() as i64,
            }).await.map_err(read_error)?.try_next().await.map_err(read_error)?
        } else {
            collection
                .find_one(filter)
                .max_time(QUERY_TIMEOUT)
                .await
                .map_err(read_error)?
        }
        .ok_or_else(|| invalid("找不到指定的 MongoDB 文档"))?;
        let value = record(document, &info);
        if value.to_string().len() > MAX_RESULTS_BYTES {
            return Err(invalid("MongoDB 文档超过工作台显示大小上限"));
        }
        Ok(value)
    }

    pub(crate) async fn mongo_search(&self, name: &str, search: Search) -> Result<SearchPage> {
        validate_limit(search.limit)?;
        if !search.text.trim().is_empty() || search.fields.is_some() {
            return Err(invalid("MongoDB 查询使用 Extended JSON 过滤条件"));
        }
        let (collection, info) = self.mongo_collection(name).await?;
        let filter = search
            .filter
            .map(|value| {
                let value = match value {
                    Value::String(text) => serde_json::from_str(&text)
                        .map_err(|_| invalid("请输入有效的 MongoDB Extended JSON 过滤条件"))?,
                    value => value,
                };
                parse_document(value)
            })
            .transpose()?
            .unwrap_or_default();
        let sort = doc! { "_id": 1 };
        let limit = i64::from(search.limit) + 1;
        let mut cursor = if let Some(uuid) = &info.info.uuid {
            self.mongo_database().await?.run_cursor_command(doc! {
                "find": name, "collectionUUID": uuid.clone(), "filter": filter, "sort": sort,
                "skip": i64::from(search.offset), "limit": limit, "maxTimeMS": QUERY_TIMEOUT.as_millis() as i64,
            }).await.map_err(read_error)?
        } else {
            collection
                .find(filter)
                .sort(sort)
                .skip(u64::from(search.offset))
                .limit(limit)
                .max_time(QUERY_TIMEOUT)
                .await
                .map_err(read_error)?
        };
        let mut hits = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        while let Some(document) = cursor.try_next().await.map_err(read_error)? {
            if hits.len() == search.limit as usize {
                more = true;
                break;
            }
            let entry = record(document, &info);
            bytes += entry.to_string().len();
            if bytes > MAX_RESULTS_BYTES {
                return Err(invalid("MongoDB 查询结果超过显示大小上限，请缩小查询范围"));
            }
            hits.push(entry);
        }
        let estimated_total_hits = u64::from(search.offset) + hits.len() as u64 + u64::from(more);
        Ok(SearchPage {
            hits,
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits,
        })
    }

    pub(crate) async fn mongo_edit(
        &self,
        name: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        let (_, info) = self.mongo_collection(name).await?;
        let collection_uuid = info
            .info
            .uuid
            .as_ref()
            .filter(|_| !info.info.read_only && info.collection_type == CollectionType::Collection)
            .ok_or_else(|| invalid("此对象没有可编辑的 MongoDB 集合标识"))?;
        let database = self.mongo_database().await?;
        if let Some(revision) = replacement
            .as_ref()
            .and_then(|value| value.get("collectionRevision"))
            && revision.as_str() != collection_revision(&info).as_deref()
        {
            return Err(invalid("MongoDB 集合已更换，请刷新集合后重开草稿"));
        }
        let replacement = replacement.as_ref().map(record_document).transpose()?;
        let Some(original) = original else {
            let mut document = replacement.ok_or_else(|| invalid("请填写要新增的文档"))?;
            if !document.contains_key("_id") {
                document.insert("_id", ObjectId::new());
            }
            return mongo_write(&database, doc! {
                "insert": name, "collectionUUID": collection_uuid.clone(), "documents": [document],
            }).await;
        };
        if original.get("collectionUuid") != Some(&identity(&info)) {
            return Err(invalid("MongoDB 集合已更换，请重新读取文档"));
        }
        let original_document = record_document(original)?;
        let id = original_document
            .get("_id")
            .ok_or_else(|| invalid("文档缺少 _id"))?;
        let mut cursor = database.run_cursor_command(doc! {
            "find": name, "collectionUUID": collection_uuid.clone(), "filter": { "_id": { "$eq": id.clone() } },
            "singleBatch": true, "limit": 1_i64, "collation": { "locale": "simple" },
            "maxTimeMS": QUERY_TIMEOUT.as_millis() as i64,
        }).await.map_err(read_error)?;
        let current = cursor.try_next().await.map_err(read_error)?;
        let current = current
            .filter(|document| Some(&canonical(document.clone())) == original.get("document"))
            .ok_or_else(|| invalid("原文档已变更，请重新读取"))?;
        let filter = doc! { "_id": { "$eq": id.clone() }, "$expr": { "$eq": ["$$ROOT", { "$literal": current }] } };
        let command = if let Some(replacement) = replacement {
            validate_replacement(&replacement)?;
            if replacement.get("_id") != Some(id) {
                return Err(invalid("修改须保留原 _id"));
            }
            doc! { "update": name, "collectionUUID": collection_uuid.clone(),
            "updates": [{ "q": filter, "u": replacement, "multi": false, "upsert": false, "collation": { "locale": "simple" } }] }
        } else {
            doc! { "delete": name, "collectionUUID": collection_uuid.clone(),
            "deletes": [{ "q": filter, "limit": 1, "collation": { "locale": "simple" } }] }
        };
        mongo_write(&database, command).await
    }
}

fn index(info: &CollectionSpecification) -> Index {
    Index {
        uid: info.name.clone(),
        primary_key: Some("_id".into()),
        created_at: collection_revision(info).unwrap_or_default(),
        updated_at: String::new(),
    }
}

fn collection_revision(info: &CollectionSpecification) -> Option<String> {
    let id = info
        .info
        .uuid
        .as_ref()
        .filter(|id| id.subtype == BinarySubtype::Uuid)?;
    uuid::Uuid::from_slice(&id.bytes)
        .ok()
        .map(|uuid| uuid.to_string())
}

fn agent_field(name: &str) -> bool {
    !name.is_empty() && !name.contains(['.', '$']) && !name.chars().any(char::is_control)
}

fn mongo_cell(value: Option<&Bson>) -> Cell {
    match value {
        None | Some(Bson::Null) => Cell::Null,
        Some(Bson::Int32(value)) => Cell::Integer(value.to_string()),
        Some(Bson::Int64(value)) => Cell::Integer(value.to_string()),
        Some(Bson::Double(value)) if value.is_finite() => Cell::Real(value.to_string()),
        Some(Bson::Decimal128(value)) => Cell::Decimal(value.to_string()),
        Some(Bson::String(value)) => Cell::Text(value.clone()),
        Some(value) => Cell::Text(value.clone().into_canonical_extjson().to_string()),
    }
}

fn identity(info: &CollectionSpecification) -> Value {
    info.info
        .uuid
        .clone()
        .map_or(Value::Null, |id| Bson::Binary(id).into_canonical_extjson())
}

fn record(document: Document, info: &CollectionSpecification) -> Value {
    json!({ "document": canonical(document), "collectionUuid": identity(info) })
}

fn canonical(document: Document) -> Value {
    Bson::Document(document).into_canonical_extjson()
}

fn record_document(value: &Value) -> Result<Document> {
    parse_document(
        value
            .get("document")
            .cloned()
            .ok_or_else(|| invalid("请在 document 中填写 Extended JSON 文档"))?,
    )
}

fn validate_replacement(document: &Document) -> Result<()> {
    if document.keys().any(|name| name.starts_with('$')) {
        return Err(invalid("完整替换文档不能包含以 $ 开头的顶层字段"));
    }
    Ok(())
}

fn parse_document(value: Value) -> Result<Document> {
    match parse_bson(value)? {
        Bson::Document(document) => Ok(document),
        _ => Err(invalid("请输入 MongoDB Extended JSON 对象")),
    }
}

fn parse_bson(value: Value) -> Result<Bson> {
    // BSON 的 Extended JSON 解码负责整数宽度、ObjectId、日期和二进制数据。
    Bson::try_from(value).map_err(|_| invalid("MongoDB Extended JSON 值无效"))
}

fn read_error(error: DriverError) -> Error {
    match error.kind.as_ref() {
        ErrorKind::Authentication { .. } => invalid("MongoDB 认证失败，请核对用户、密码和认证库"),
        ErrorKind::Command(error) => invalid(format!("MongoDB 拒绝请求（错误码 {}）", error.code)),
        ErrorKind::ServerSelection { .. }
        | ErrorKind::Io(_)
        | ErrorKind::InvalidTlsConfig { .. } => {
            invalid("无法连接 MongoDB，请核对目标、TLS 与服务状态")
        }
        _ => invalid("MongoDB 无法读取该对象"),
    }
}

fn write_error(error: DriverError) -> Error {
    match error.kind.as_ref() {
        ErrorKind::Command(error) if matches!(error.code, 9 | 13 | 59 | 72 | 361) => {
            mongo_write_rejected(error.code)
        }
        ErrorKind::Authentication { .. } | ErrorKind::InvalidArgument { .. } => read_error(error),
        _ => Error::SearchWriteUnknown,
    }
}

async fn mongo_write(database: &Database, command: Document) -> Result<()> {
    let result = database.run_command(command).await.map_err(write_error)?;
    if result.contains_key("writeConcernError") {
        return Err(Error::SearchWriteUnknown);
    }
    if let Some(errors) = result.get("writeErrors") {
        let Bson::Array(errors) = errors else {
            return Err(Error::SearchWriteUnknown);
        };
        if let Some(error) = errors.first() {
            return Err(error
                .as_document()
                .and_then(|error| error.get_i32("code").ok())
                .map_or(Error::SearchWriteUnknown, mongo_write_rejected));
        }
    }
    match result.get("n") {
        Some(Bson::Int32(1) | Bson::Int64(1)) => Ok(()),
        Some(Bson::Int32(0) | Bson::Int64(0)) => Err(invalid("原文档已变更，请重新读取")),
        _ => Err(Error::SearchWriteUnknown),
    }
}

fn mongo_write_rejected(code: i32) -> Error {
    if code == 361 {
        invalid("MongoDB 集合已更换，请重新读取文档")
    } else {
        invalid(format!("MongoDB 拒绝写入（错误码 {code}）"))
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

#[cfg(test)]
mod tests {
    use mongodb::bson::{Document, doc};

    use super::validate_replacement;

    #[test]
    fn only_legacy_single_host_connections_default_to_direct() {
        for (address, direct) in [
            ("mongodb://host:27017?authSource=admin", Some(true)),
            ("mongodb://host/?replicaSet=rs0", None),
            ("mongodb://host:27017,second:27018", None),
            ("mongodb+srv://cluster.example.test", None),
        ] {
            let (_, options) = super::parse_uri(address).unwrap();
            assert_eq!(options.connection.direct_connection, direct);
        }
    }

    #[test]
    fn rejects_dollar_prefixed_fields_anywhere_in_replacement() {
        assert!(validate_replacement(&doc! { "_id": 1, "visible": true }).is_ok());
        assert!(validate_replacement(&doc! { "_id": 1, "$set": { "visible": true } }).is_err());
        let mut document = Document::new();
        document.insert("_id", 1);
        document.insert("visible", true);
        document.insert("$unset", 1);
        assert!(validate_replacement(&document).is_err());
    }
}
