use std::{io::Read, time::Duration};

use futures_util::{StreamExt, stream::FuturesUnordered};
use reqwest::Url;
use serde_json::{Value, json};
use zookeeper_client::{
    Acls, Client, Connector, CreateMode, Error as DriverError, Stat, TlsOptions,
};

use crate::agent::{
    ObjectGrant, RecordsPage, RecordsRequest, SearchIdentity, byte_cell, denied, exact_read,
    single_record,
};
use crate::meilisearch::{
    ImportedSearch, Index, Page, Search, SearchClient, SearchEngine, SearchPage, Target,
    validate_limit,
};
use crate::{Cell, Error, ObjectColumn, Result, network_uri, redis_store::Bytes};

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;

pub(crate) fn import_uri(input: &str) -> Result<ImportedSearch> {
    let seeds = parse_uri(input)?;
    let url = &seeds.url;
    let user = network_uri::decode(url.username())?;
    let api_key = url.password().map(network_uri::decode).transpose()?;
    let namespace = network_uri::decode(url.path())?;
    check_path(if namespace.is_empty() {
        "/"
    } else {
        &namespace
    })?;
    Ok(ImportedSearch {
        target: Target {
            endpoint: seeds.base(),
            engine: SearchEngine::Zookeeper,
            user,
            database: String::new(),
            ca_file: None,
            namespace,
        },
        api_key,
    })
}

pub(crate) fn parse_uri(input: &str) -> Result<network_uri::SeedUri> {
    let invalid_uri = || invalid("请输入 zookeeper:// 或 zookeepers:// 开头的节点地址");
    let seeds = network_uri::SeedUri::parse(input, &["zookeeper", "zookeepers"])
        .map_err(|_| invalid_uri())?;
    if seeds.url.query().is_some() {
        return Err(invalid_uri());
    }
    Ok(seeds)
}

pub(crate) fn validate_target(target: &Target, url: &Url, password: &str) -> Result<()> {
    if !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.path(), "" | "/")
        || !target.database.is_empty()
    {
        return Err(invalid("请单独填写 ZooKeeper 根节点和凭据"));
    }
    if target.ca_file.is_some() && url.scheme() != "zookeepers" {
        return Err(invalid("ZooKeeper 的 CA 文件需要 TLS 连接"));
    }
    if target.user.contains(':') || (target.user.is_empty() && !password.is_empty()) {
        return Err(invalid("请核对 ZooKeeper digest 用户名和密码"));
    }
    check_path(if target.namespace.is_empty() {
        "/"
    } else {
        &target.namespace
    })
}

async fn connect_seed(
    connector: Connector,
    address: &str,
    secure: bool,
    delayed: bool,
) -> std::result::Result<Client, DriverError> {
    if delayed {
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    if secure {
        connector.secure_connect(address).await
    } else {
        connector.connect(address).await
    }
}

impl SearchClient {
    fn zk_root(&self) -> &str {
        if self.namespace.is_empty() {
            "/"
        } else {
            &self.namespace
        }
    }

    async fn zk_connect(&self) -> Result<Client> {
        let secure = self.service_endpoint().scheme() == "zookeepers";
        let mut connector = Client::connector()
            .with_connection_timeout(TIMEOUT)
            .with_fail_eagerly();
        let (user, password) = self.service_credentials();
        if !user.is_empty() {
            let auth = zeroize::Zeroizing::new(format!("{user}:{password}"));
            connector = connector.with_auth("digest", auth.as_bytes());
        }
        if secure {
            let path = self
                .native_ca_file
                .as_deref()
                .ok_or_else(|| invalid("请输入 ZooKeeper TLS 使用的 PEM CA 文件"))?;
            let mut pem = String::new();
            std::fs::File::open(path)
                .and_then(|file| file.take(1024 * 1024 + 1).read_to_string(&mut pem))
                .map_err(|_| invalid("无法读取 ZooKeeper PEM CA 文件"))?;
            if pem.len() > 1024 * 1024 {
                return Err(invalid("CA 证书文件超过 1 MiB"));
            }
            connector = connector.with_tls(
                TlsOptions::new()
                    .with_pem_ca(&pem)
                    .map_err(|_| invalid("ZooKeeper PEM CA 无效"))?,
            );
        }
        // 只并发建立会话。首个节点正常时避免额外握手，选定会话后才发出业务请求。
        read(async {
            let mut addresses = self.seed_addresses.split(',');
            let mut attempts = FuturesUnordered::new();
            for (index, address) in addresses.by_ref().take(3).enumerate() {
                attempts.push(connect_seed(connector.clone(), address, secure, index != 0));
            }
            while let Some(result) = attempts.next().await {
                match result {
                    Err(
                        DriverError::NoHosts | DriverError::ConnectionLoss | DriverError::Timeout,
                    ) => {
                        if let Some(address) = addresses.next() {
                            attempts.push(connect_seed(connector.clone(), address, secure, false));
                        }
                    }
                    other => return other,
                }
            }
            Err(DriverError::NoHosts)
        })
        .await
    }

    pub(crate) async fn zk_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let root = self.zk_root();
        let results = if offset == 0 {
            read(self.zk_connect().await?.list_children(root)).await?;
            vec![index(root)]
        } else {
            Vec::new()
        };
        Ok(Page {
            results,
            offset,
            limit,
            total: 1,
        })
    }

    pub(crate) fn zk_structure(&self, name: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        self.zk_check_root(name)?;
        let columns = [
            ("path", "路径"),
            ("value", "字节"),
            ("czxid", "创建事务"),
            ("version", "数据版本"),
            ("children", "子节点数"),
            ("acl", "访问控制表"),
        ];
        Ok((
            index(name),
            columns
                .into_iter()
                .map(|(name, kind)| ObjectColumn {
                    name: name.into(),
                    declared_type: kind.into(),
                })
                .collect(),
        ))
    }

    fn zk_check_root(&self, name: &str) -> Result<()> {
        if name != self.zk_root() {
            return Err(invalid("请先选择连接配置中的 ZooKeeper 根节点"));
        }
        Ok(())
    }

    fn zk_scoped_path(&self, path: &str) -> Result<()> {
        check_path(path)?;
        let root = self.zk_root();
        if root != "/"
            && path != root
            && !path
                .strip_prefix(root)
                .is_some_and(|suffix| suffix.starts_with('/'))
        {
            return Err(invalid("该节点在连接根节点范围之外"));
        }
        Ok(())
    }

    pub(crate) async fn zk_agent_structure(
        &self,
        path: &str,
    ) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
        self.zk_scoped_path(path)?;
        if path == "/" {
            return Err(invalid(
                "ZooKeeper 的系统根节点缺少可绑定的创建标识，请选择具体节点",
            ));
        }
        let client = self.zk_connect().await?;
        // exists 并不要求节点的 READ ACL。getChildren2 以相同权限返回 Stat，无需获取节点值。
        let stat = match tokio::time::timeout(TIMEOUT, client.get_children(path)).await {
            Ok(Ok((_, stat))) => stat,
            Ok(Err(DriverError::NoNode | DriverError::NoAuth)) => return Ok(None),
            Ok(Err(error)) => return Err(read_error(error)),
            Err(_) => return Err(invalid("ZooKeeper 节点结构读取超时")),
        };
        let (_, mut fields) = self.zk_structure(self.zk_root())?;
        fields.retain(|field| field.name != "acl");
        Ok(Some((node_identity(path, stat), fields)))
    }

    pub(crate) async fn zk_agent_read(
        &self,
        scope: &ObjectGrant,
        identity: &SearchIdentity,
        request: &RecordsRequest,
    ) -> Result<RecordsPage> {
        exact_read(scope, request)?;
        self.zk_scoped_path(&scope.name)?;
        let client = self.zk_connect().await?;
        let (bytes, stat) = if request.fields.iter().any(|field| field == "value") {
            read(client.get_data(&scope.name)).await?
        } else {
            let (_, stat) = read(client.get_children(&scope.name)).await?;
            (Vec::new(), stat)
        };
        if !identity.matches(&node_identity(&scope.name, stat)) {
            return Err(denied());
        }
        let value = byte_cell(bytes);
        single_record(request, |field| match field {
            "path" => Ok(Cell::Text(scope.name.clone())),
            "value" => Ok(value.clone()),
            "czxid" => Ok(Cell::Integer(stat.czxid.to_string())),
            "version" => Ok(Cell::Integer(stat.version.to_string())),
            "children" => Ok(Cell::Integer(stat.num_children.to_string())),
            _ => Err(denied()),
        })
    }

    pub(crate) async fn zk_document(&self, name: &str, path: &str) -> Result<Value> {
        self.zk_check_root(name)?;
        self.zk_scoped_path(path)?;
        let client = self.zk_connect().await?;
        let (mut entry, stat) = data(&client, path).await?;
        match tokio::time::timeout(TIMEOUT, client.get_acl(path)).await {
            Ok(Ok((acls, acl_stat))) if acl_stat.czxid == stat.czxid => {
                entry["acl"] = Value::Array(acls.into_iter().map(|acl| json!({
                    "scheme": acl.scheme(), "id": if acl.scheme() == "digest" { acl.id().split(':').next().unwrap_or_default() } else { acl.id() },
                    "permissions": acl.permission().to_string(),
                })).collect());
            }
            Ok(Err(DriverError::NoAuth)) => {
                entry["aclReadable"] = Value::Bool(false);
            }
            Ok(Ok(_)) => return Err(invalid("节点在读取期间被替换，请刷新")),
            Ok(Err(error)) => return Err(read_error(error)),
            Err(_) => return Err(invalid("ZooKeeper ACL 读取超时")),
        }
        Ok(entry)
    }

    pub(crate) async fn zk_search(&self, name: &str, search: Search) -> Result<SearchPage> {
        self.zk_check_root(name)?;
        validate_limit(search.limit)?;
        if search.filter.is_some() || search.fields.is_some() {
            return Err(invalid("ZooKeeper 通过节点路径浏览下一级子节点"));
        }
        let path = if search.text.is_empty() {
            name
        } else {
            &search.text
        };
        self.zk_scoped_path(path)?;
        let client = self.zk_connect().await?;
        let mut children = read(client.list_children(path)).await?;
        children.sort_unstable();
        let total = children.len() as u64;
        let mut hits = Vec::new();
        let mut bytes = 0;
        for child in children
            .into_iter()
            .skip(search.offset as usize)
            .take(search.limit as usize)
        {
            let child_path = format!("{}/{child}", path.trim_end_matches('/'));
            let entry = match tokio::time::timeout(TIMEOUT, client.get_data(&child_path)).await {
                Ok(Ok((bytes, stat))) => record(&child_path, bytes, stat),
                Ok(Err(DriverError::NoAuth)) => json!({"path": child_path, "dataReadable": false}),
                Ok(Err(DriverError::NoNode)) => return Err(invalid("子节点已变更，请刷新")),
                Ok(Err(error)) => return Err(read_error(error)),
                Err(_) => return Err(invalid("ZooKeeper 节点读取超时")),
            };
            bytes += entry.to_string().len();
            if bytes > MAX_PAGE_BYTES {
                return Err(invalid("ZooKeeper 节点页超过显示大小上限，请按路径读取"));
            }
            hits.push(entry);
        }
        Ok(SearchPage {
            hits,
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits: total,
        })
    }

    pub(crate) async fn zk_edit(
        &self,
        name: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        self.zk_check_root(name)?;
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        let input = replacement.as_ref().map(node_value).transpose()?;
        let client = self.zk_connect().await?;
        let Some(original) = original else {
            let (path, value) = input.ok_or_else(|| invalid("请输入新节点和节点值"))?;
            self.zk_scoped_path(path)?;
            if path == name {
                return Err(invalid("请在连接根节点下创建节点"));
            }
            let acls = if self.service_credentials().0.is_empty() {
                match read(
                    client.get_acl(path.rsplit_once('/').map_or("/", |(parent, _)| {
                        if parent.is_empty() { "/" } else { parent }
                    })),
                )
                .await?
                {
                    (acls, _) if !acls.is_empty() => acls,
                    _ => return Err(invalid("父节点 ACL 为空，无法创建节点")),
                }
            } else {
                Vec::new()
            };
            let acls = if acls.is_empty() {
                Acls::creator_all()
            } else {
                Acls::new(&acls)
            };
            return write(client.create(path, &value, &CreateMode::Persistent.with_acls(acls)))
                .await;
        };
        let path = node_path(original)?;
        self.zk_scoped_path(path)?;
        let (_, stat) = data(&client, path).await?;
        if stat.version < 0
            || original.get("czxid").and_then(Value::as_str)
                != Some(stat.czxid.to_string().as_str())
            || original.get("version").and_then(Value::as_i64) != Some(i64::from(stat.version))
        {
            return Err(invalid("节点已变更，请重新读取"));
        }
        if let Some((next_path, value)) = input {
            if next_path != path {
                return Err(invalid("修改须保留原 ZooKeeper 节点路径"));
            }
            write(client.set_data(path, &value, Some(stat.version))).await
        } else if path == name {
            Err(invalid("连接根节点不能从工作台删除"))
        } else {
            write(client.delete(path, Some(stat.version))).await
        }
    }
}

fn index(path: &str) -> Index {
    Index {
        uid: path.into(),
        primary_key: Some("path".into()),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn node_identity(path: &str, stat: Stat) -> Index {
    Index {
        created_at: format!("{}:{}", stat.czxid, stat.ctime),
        ..index(path)
    }
}

fn check_path(path: &str) -> Result<()> {
    if path != "/"
        && (!path.starts_with('/')
            || path[1..]
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
            || path.chars().any(char::is_control))
    {
        return Err(invalid("请输入 ZooKeeper 绝对节点路径"));
    }
    Ok(())
}

fn node_path(value: &Value) -> Result<&str> {
    value
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("请填写节点路径 path"))
}

fn node_value(value: &Value) -> Result<(&str, Vec<u8>)> {
    let path = node_path(value)?;
    let data: Bytes = serde_json::from_value(value.get("value").cloned().unwrap_or_default())
        .map_err(|_| invalid("请使用 utf8 或 hex 格式填写节点值"))?;
    let bytes = data.decode()?;
    if bytes.len() > 1024 * 1024 {
        return Err(invalid("ZooKeeper 节点值超过 1 MiB"));
    }
    Ok((path, bytes))
}

async fn data(client: &Client, path: &str) -> Result<(Value, Stat)> {
    let (bytes, stat) = read(client.get_data(path)).await?;
    Ok((record(path, bytes, stat), stat))
}

fn record(path: &str, bytes: Vec<u8>, stat: Stat) -> Value {
    json!({ "path": path, "value": Bytes::encode(bytes), "czxid": stat.czxid.to_string(), "version": stat.version,
        "mtime": stat.mtime, "children": stat.num_children, "ephemeralOwner": stat.ephemeral_owner.to_string() })
}

async fn read<T>(future: impl Future<Output = std::result::Result<T, DriverError>>) -> Result<T> {
    tokio::time::timeout(TIMEOUT, future)
        .await
        .map_err(|_| invalid("ZooKeeper 读取超时"))?
        .map_err(read_error)
}

async fn write<T>(future: impl Future<Output = std::result::Result<T, DriverError>>) -> Result<()> {
    let result = tokio::time::timeout(TIMEOUT, future)
        .await
        .map_err(|_| Error::SearchWriteUnknown)?;
    match result {
        Ok(_) => Ok(()),
        Err(
            error @ (DriverError::BadVersion
            | DriverError::NoNode
            | DriverError::NodeExists
            | DriverError::NoAuth
            | DriverError::InvalidAcl
            | DriverError::NotEmpty
            | DriverError::BadArguments(_)),
        ) => Err(read_error(error)),
        Err(_) => Err(Error::SearchWriteUnknown),
    }
}

fn read_error(error: DriverError) -> Error {
    match error {
        DriverError::AuthFailed | DriverError::NoAuth => {
            invalid("ZooKeeper 认证失败或当前账号缺少操作权限")
        }
        DriverError::NoNode => invalid("找不到 ZooKeeper 节点"),
        DriverError::NodeExists => invalid("ZooKeeper 节点已存在"),
        DriverError::BadVersion => invalid("节点版本已变更，请重新读取"),
        DriverError::NotEmpty => invalid("请先处理该节点的子节点"),
        DriverError::InvalidAcl => invalid("ZooKeeper 拒绝节点访问控制表"),
        DriverError::BadArguments(_) => invalid("ZooKeeper 节点路径或参数无效"),
        _ => invalid("ZooKeeper 请求失败，请核对服务地址、TLS 和会话状态"),
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
