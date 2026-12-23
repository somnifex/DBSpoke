use std::{io::Read, path::PathBuf, time::Duration};

use redis::{
    AsyncConnectionConfig, FromRedisValue, IntoConnectionInfo, RedisConnectionInfo,
    TlsCertificates, aio::MultiplexedConnection, cmd,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{Error, Profile, Result, TlsMode};

const MAX_BYTES: usize = 1024 * 1024;
const PAGE_SIZE: usize = 100;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub database: u32,
    pub user: String,
    pub tls: TlsMode,
    pub ca_file: Option<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    rename_all = "camelCase",
    tag = "encoding",
    content = "value",
    deny_unknown_fields
)]
pub enum Bytes {
    Utf8(String),
    Hex(String),
}

impl Bytes {
    pub(crate) fn encode(bytes: Vec<u8>) -> Self {
        if let Ok(text) = std::str::from_utf8(&bytes)
            && !text
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
        {
            return Self::Utf8(text.to_owned());
        }
        use std::fmt::Write;
        let mut text = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(text, "{byte:02x}");
        }
        Self::Hex(text)
    }

    pub(crate) fn decode(&self) -> Result<Vec<u8>> {
        match self {
            Self::Utf8(text) if text.len() <= MAX_BYTES => Ok(text.as_bytes().to_vec()),
            Self::Hex(text) if text.len() % 2 == 0 && text.len() <= MAX_BYTES * 2 => text
                .as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    let hex = std::str::from_utf8(pair)
                        .map_err(|_| invalid("请输入有效的十六进制字节"))?;
                    u8::from_str_radix(hex, 16)
                        .ok()
                        .filter(|_| pair.iter().all(u8::is_ascii_hexdigit))
                        .ok_or_else(|| invalid("请输入有效的十六进制字节"))
                })
                .collect(),
            _ => Err(invalid("字节值无效或超过 1 MiB")),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyPage {
    pub keys: Vec<Bytes>,
    pub next_cursor: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyValue {
    pub kind: String,
    pub ttl_ms: Option<String>,
    pub expiry: Option<String>,
    pub rows: Vec<Vec<Bytes>>,
    pub next_cursor: Option<String>,
    pub string_editable: bool,
}

pub struct Client {
    connection: MultiplexedConnection,
    read_only: bool,
}

pub struct PendingKeyDelete {
    client: Client,
    key: Vec<u8>,
}

impl PendingKeyDelete {
    pub async fn commit(mut self) -> Result<()> {
        let mut transaction = redis::pipe();
        transaction.atomic().cmd("UNLINK").arg(&self.key);
        self.client.commit_count(&transaction, 1).await
    }
}

impl Client {
    pub async fn open(
        target: &Target,
        password: Zeroizing<String>,
        read_only: bool,
    ) -> Result<Self> {
        let mut url = redis::parse_redis_url("redis://localhost").expect("constant Redis URL");
        let host = target.host.trim();
        if host.is_empty() || host.contains(['@', '/', '\\', '?', '#']) || target.port == 0 {
            return Err(invalid("请输入有效的 Redis 主机和端口"));
        }
        if let Ok(address) = host.trim_matches(['[', ']']).parse::<std::net::Ipv6Addr>() {
            url.set_ip_host(address.into())
        } else {
            url.set_host(Some(host)).map_err(|_| ())
        }
        .map_err(|_| invalid("请输入有效的 Redis 主机"))?;
        url.set_port(Some(target.port))
            .map_err(|_| invalid("请输入有效的 Redis 端口"))?;
        if target.tls == TlsMode::Verified {
            url.set_scheme("rediss")
                .map_err(|_| invalid("无法生成 Redis TLS 地址"))?;
        }
        if !target.user.is_empty() && password.is_empty() {
            return Err(invalid("Redis ACL 登录需要密码"));
        }
        let mut settings = RedisConnectionInfo::default()
            .set_db(i64::from(target.database))
            .set_skip_set_lib_name();
        if !target.user.is_empty() {
            settings = settings.set_username(&target.user);
        }
        if !password.is_empty() {
            settings = settings.set_password(&*password);
        }
        let address = url
            .into_connection_info()
            .map_err(redis_error)?
            .set_redis_settings(settings);
        let client = if let Some(path) = &target.ca_file {
            if target.tls != TlsMode::Verified {
                return Err(invalid("CA 证书文件仅用于 Redis TLS 连接"));
            }
            let mut pem = Vec::new();
            std::fs::File::open(path)
                .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut pem))
                .map_err(|_| invalid("无法读取 Redis CA 证书文件"))?;
            if pem.len() > MAX_BYTES || pem.is_empty() {
                return Err(invalid("Redis CA 证书文件大小须在 1 MiB 以内"));
            }
            redis::Client::build_with_tls(
                address,
                TlsCertificates {
                    client_tls: None,
                    root_cert: Some(pem),
                },
            )
        } else {
            redis::Client::open(address)
        }
        .map_err(redis_error)?;
        let config = AsyncConnectionConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(5)))
            .set_response_timeout(Some(Duration::from_secs(5)));
        let connection = client
            .get_multiplexed_async_connection_with_config(&config)
            .await
            .map_err(redis_error)?;
        Ok(Self {
            connection,
            read_only,
        })
    }

    pub async fn from_profile(profile: &Profile) -> Result<Self> {
        let target = profile
            .redis
            .as_ref()
            .ok_or_else(|| invalid("请选择 Redis 连接"))?;
        Self::open(target, profile.password()?, profile.read_only).await
    }

    pub async fn test(&mut self) -> Result<()> {
        self.query::<String>(&cmd("PING")).await.map(|_| ())
    }

    pub async fn keys(&mut self, cursor: &str, pattern: Option<Bytes>) -> Result<KeyPage> {
        let mut scan = cmd("SCAN");
        scan.arg(parse_cursor(cursor)?).arg("COUNT").arg(PAGE_SIZE);
        if let Some(pattern) = pattern {
            scan.arg("MATCH").arg(pattern.decode()?);
        }
        let (next, keys): (u64, Vec<Vec<u8>>) = self.query(&scan).await?;
        check_size(keys.iter().map(Vec::len))?;
        let mut visible = Vec::new();
        for batch in keys.chunks(PAGE_SIZE) {
            let mut checks = redis::pipe();
            checks.ignore_errors();
            for key in batch {
                checks.cmd("TYPE").arg(key);
            }
            let kinds: Vec<redis::RedisResult<String>> = checks
                .query_async(&mut self.connection)
                .await
                .map_err(redis_error)?;
            if kinds.len() != batch.len() {
                return Err(invalid("Redis 返回的键检查结果不完整"));
            }
            for (key, kind) in batch.iter().zip(kinds) {
                match kind {
                    Ok(kind) if kind != "none" => visible.push(Bytes::encode(key.clone())),
                    Ok(_) => {}
                    Err(error) if error.code() == Some("NOPERM") => {}
                    Err(error) => return Err(redis_error(error)),
                }
            }
        }
        Ok(KeyPage {
            keys: visible,
            next_cursor: scan_cursor(next),
        })
    }

    pub async fn read(&mut self, key: Bytes, cursor: &str) -> Result<KeyValue> {
        let key = key.decode()?;
        let kind: String = self.query(cmd("TYPE").arg(&key)).await?;
        let ttl: i64 = self.query(cmd("PTTL").arg(&key)).await?;
        if ttl == -2 || kind == "none" {
            return Err(invalid("Redis 键已不存在"));
        }
        let expiry = match cmd("PEXPIRETIME")
            .arg(&key)
            .query_async::<i64>(&mut self.connection)
            .await
        {
            Ok(-2) => return Err(invalid("Redis 键已不存在")),
            Ok(value) => Some(value.to_string()),
            Err(error) if matches!(error.code(), Some("NOPERM" | "ERR")) => None,
            Err(error) => return Err(redis_error(error)),
        };
        let mut next_cursor = None;
        let mut string_editable = false;
        let rows = match kind.as_str() {
            "string" => {
                let len: usize = self.query(cmd("STRLEN").arg(&key)).await?;
                let start = usize::try_from(parse_cursor(cursor)?)
                    .map_err(|_| invalid("Redis 值偏移无效"))?;
                let stop = start
                    .checked_add(MAX_BYTES - 1)
                    .ok_or_else(|| invalid("Redis 值偏移无效"))?;
                let chunk: Vec<u8> = self
                    .query(cmd("GETRANGE").arg(&key).arg(start).arg(stop))
                    .await?;
                if stop < len.saturating_sub(1) {
                    next_cursor = Some((stop + 1).to_string());
                }
                string_editable = start == 0 && len <= MAX_BYTES && chunk.len() == len;
                vec![vec![Bytes::encode(chunk)]]
            }
            "list" | "zset" => {
                let cursor = parse_cursor(cursor)?;
                let stop = cursor
                    .checked_add(PAGE_SIZE as u64)
                    .filter(|stop| *stop <= i64::MAX as u64)
                    .ok_or_else(|| invalid("Redis 值偏移无效"))?;
                let mut range = if kind == "list" {
                    cmd("LRANGE")
                } else {
                    cmd("ZRANGE")
                };
                range.arg(&key).arg(cursor).arg(stop);
                if kind == "zset" {
                    range.arg("WITHSCORES");
                }
                let entries: Vec<Vec<u8>> = self.query(&range).await?;
                let width = if kind == "list" { 1 } else { 2 };
                if entries.len() > PAGE_SIZE * width {
                    next_cursor = Some(stop.to_string());
                }
                encode_rows(entries.into_iter().take(PAGE_SIZE * width).collect(), width)?
            }
            "hash" | "set" => {
                let mut scan = if kind == "hash" {
                    cmd("HSCAN")
                } else {
                    cmd("SSCAN")
                };
                scan.arg(&key)
                    .arg(parse_cursor(cursor)?)
                    .arg("COUNT")
                    .arg(PAGE_SIZE);
                let (next, entries): (u64, Vec<Vec<u8>>) = self.query(&scan).await?;
                next_cursor = scan_cursor(next);
                encode_rows(entries, if kind == "hash" { 2 } else { 1 })?
            }
            "stream" => {
                let (rows, next) = self.stream_entries(&key, cursor).await?;
                next_cursor = next;
                rows
            }
            _ => Vec::new(),
        };
        Ok(KeyValue {
            kind,
            ttl_ms: (ttl >= 0).then(|| ttl.to_string()),
            expiry,
            rows,
            next_cursor,
            string_editable,
        })
    }

    async fn stream_entries(
        &mut self,
        key: &[u8],
        cursor: &str,
    ) -> Result<(Vec<Vec<Bytes>>, Option<String>)> {
        let start = if cursor == "0" {
            "-".to_owned()
        } else {
            let (time, sequence) = cursor
                .split_once('-')
                .ok_or_else(|| invalid("Redis Stream 游标无效"))?;
            let time = parse_cursor(time)?;
            let sequence = parse_cursor(sequence)?;
            format!("({time}-{sequence}")
        };
        let entries: Vec<(String, Vec<Vec<u8>>)> = self
            .query(
                cmd("XRANGE")
                    .arg(key)
                    .arg(start)
                    .arg("+")
                    .arg("COUNT")
                    .arg(PAGE_SIZE + 1),
            )
            .await?;
        let next = (entries.len() > PAGE_SIZE).then(|| entries[PAGE_SIZE - 1].0.clone());
        let rows = entries
            .into_iter()
            .take(PAGE_SIZE)
            .map(|(id, mut values)| {
                values.insert(0, id.into_bytes());
                values
            })
            .collect::<Vec<_>>();
        check_size(rows.iter().flatten().map(Vec::len))?;
        Ok((
            rows.into_iter()
                .map(|row| row.into_iter().map(Bytes::encode).collect())
                .collect(),
            next,
        ))
    }

    pub async fn create_string(
        &mut self,
        key: Bytes,
        value: Bytes,
        ttl_ms: Option<u64>,
    ) -> Result<()> {
        self.ensure_writable()?;
        let mut set = cmd("SET");
        set.arg(key.decode()?).arg(value.decode()?).arg("NX");
        if let Some(ttl) = ttl_ms {
            if ttl == 0 || ttl > i64::MAX as u64 {
                return Err(invalid("Redis TTL 须为正整数毫秒"));
            }
            set.arg("PX").arg(ttl);
        }
        let result: Option<String> = self.write_query(&set).await?;
        result
            .map(|_| ())
            .ok_or_else(|| invalid("Redis 键已经存在"))
    }

    pub async fn prepare_delete(
        mut self,
        key: Bytes,
        expected_kind: Option<&str>,
        expected_string: Option<Bytes>,
    ) -> Result<(PendingKeyDelete, String)> {
        self.ensure_writable()?;
        let key = key.decode()?;
        self.query::<()>(cmd("WATCH").arg(&key)).await?;
        let kind: String = self.query(cmd("TYPE").arg(&key)).await?;
        if kind == "none" || expected_kind.is_some_and(|expected| expected != kind) {
            return Err(invalid("Redis 键已变化，请重新读取"));
        }
        if !matches!(
            kind.as_str(),
            "string" | "hash" | "list" | "set" | "zset" | "stream"
        ) {
            return Err(invalid("该 Redis 键类型暂不支持整键删除"));
        }
        if let Some(original) = expected_string {
            self.check_string(&key, &kind, &original.decode()?).await?;
        }
        Ok((PendingKeyDelete { client: self, key }, kind))
    }

    pub async fn change_string(
        mut self,
        key: Bytes,
        original: Bytes,
        replacement: Bytes,
    ) -> Result<()> {
        self.ensure_writable()?;
        let key = key.decode()?;
        let original = original.decode()?;
        let replacement = replacement.decode()?;
        // 消耗独占连接，提前退出时也会释放 WATCH。
        self.query::<()>(cmd("WATCH").arg(&key)).await?;
        let kind: String = self.query(cmd("TYPE").arg(&key)).await?;
        self.check_string(&key, &kind, &original).await?;
        let mut transaction = redis::pipe();
        transaction
            .atomic()
            .cmd("SET")
            .arg(&key)
            .arg(replacement)
            .arg("XX")
            .arg("KEEPTTL");
        let applied = self.commit_change(&transaction).await?;
        match applied {
            redis::Value::Okay => Ok(()),
            redis::Value::Nil => Err(invalid("Redis 键已变化，请重新读取")),
            _ => Err(Error::RedisWriteUnknown),
        }
    }

    async fn check_string(&mut self, key: &[u8], kind: &str, original: &[u8]) -> Result<()> {
        if kind != "string" {
            return Err(invalid("Redis 键已变化，请重新读取"));
        }
        let len: usize = self.query(cmd("STRLEN").arg(key)).await?;
        if len != original.len() {
            return Err(invalid("Redis 键已变化，请重新读取"));
        }
        let current: Vec<u8> = self
            .query(cmd("GETRANGE").arg(key).arg(0).arg(MAX_BYTES))
            .await?;
        if current != original {
            return Err(invalid("Redis 键已变化，请重新读取"));
        }
        Ok(())
    }

    pub async fn change_hash_field(
        mut self,
        key: Bytes,
        field: Bytes,
        original: Option<Bytes>,
        replacement: Option<Bytes>,
        new_key: bool,
    ) -> Result<()> {
        self.ensure_writable()?;
        let key = key.decode()?;
        let field = field.decode()?;
        let original = original.map(|value| value.decode()).transpose()?;
        let replacement = replacement.map(|value| value.decode()).transpose()?;
        if original.is_none() && replacement.is_none() {
            return Err(invalid("请选择要新增、修改或删除的 Hash 字段"));
        }
        self.query::<()>(cmd("WATCH").arg(&key)).await?;
        let kind: String = self.query(cmd("TYPE").arg(&key)).await?;
        if (new_key && (kind != "none" || original.is_some() || replacement.is_none()))
            || (!new_key && kind != "hash")
        {
            return Err(invalid("Redis 键已变化，请重新读取"));
        }
        let len: usize = self.query(cmd("HSTRLEN").arg(&key).arg(&field)).await?;
        if len > MAX_BYTES {
            return Err(invalid("Redis Hash 字段超过 1 MiB"));
        }
        let current: Option<Vec<u8>> = self.query(cmd("HGET").arg(&key).arg(&field)).await?;
        if current != original {
            return Err(invalid("Redis Hash 字段已变化，请重新读取"));
        }
        let mut transaction = redis::pipe();
        transaction.atomic();
        let expected = if let Some(value) = replacement {
            transaction.cmd("HSET").arg(&key).arg(&field).arg(value);
            i64::from(original.is_none())
        } else {
            transaction.cmd("HDEL").arg(&key).arg(&field);
            1
        };
        match self.commit_change(&transaction).await? {
            redis::Value::Int(count) if count == expected => Ok(()),
            _ => Err(Error::RedisWriteUnknown),
        }
    }

    pub async fn change_set_member(
        mut self,
        key: Bytes,
        member: Bytes,
        remove: bool,
        new_key: bool,
    ) -> Result<()> {
        self.ensure_writable()?;
        let key = key.decode()?;
        let member = member.decode()?;
        if remove && new_key {
            return Err(invalid("请选择要删除的集合成员"));
        }
        self.watch_collection(&key, "set", new_key).await?;
        let exists: bool = self.query(cmd("SISMEMBER").arg(&key).arg(&member)).await?;
        if exists != remove {
            return Err(invalid("Redis 集合成员已变化，请重新读取"));
        }
        let mut transaction = redis::pipe();
        transaction
            .atomic()
            .cmd(if remove { "SREM" } else { "SADD" })
            .arg(&key)
            .arg(member);
        self.commit_count(&transaction, 1).await
    }

    pub async fn change_expiry(
        mut self,
        key: Bytes,
        kind: &str,
        original: &str,
        ttl_ms: Option<u64>,
    ) -> Result<()> {
        self.ensure_writable()?;
        let key = key.decode()?;
        let original = original
            .parse::<i64>()
            .ok()
            .filter(|expiry| *expiry >= -1)
            .ok_or_else(|| invalid("Redis 到期时间无效，请重新读取"))?;
        if ttl_ms.is_some_and(|ttl| ttl == 0 || ttl > i64::MAX as u64) {
            return Err(invalid("Redis TTL 须为正整数毫秒"));
        }
        if kind == "none" {
            return Err(invalid("Redis 键已不存在"));
        }
        self.watch_collection(&key, kind, false).await?;
        let current: i64 = self.query(cmd("PEXPIRETIME").arg(&key)).await?;
        if current != original {
            return Err(invalid("Redis 到期时间已变化，请重新读取"));
        }
        let mut transaction = redis::pipe();
        transaction.atomic();
        if let Some(ttl) = ttl_ms {
            transaction.cmd("PEXPIRE").arg(&key).arg(ttl);
        } else {
            transaction.cmd("PERSIST").arg(&key);
        }
        self.commit_count(&transaction, i64::from(ttl_ms.is_some() || original >= 0))
            .await
    }

    pub async fn append_list(mut self, key: Bytes, value: Bytes, new_key: bool) -> Result<()> {
        self.ensure_writable()?;
        let key = key.decode()?;
        let value = value.decode()?;
        self.watch_collection(&key, "list", new_key).await?;
        let mut transaction = redis::pipe();
        transaction
            .atomic()
            .cmd(if new_key { "RPUSH" } else { "RPUSHX" })
            .arg(&key)
            .arg(value);
        match self.commit_change(&transaction).await? {
            redis::Value::Int(count) if count > 0 => Ok(()),
            _ => Err(Error::RedisWriteUnknown),
        }
    }

    pub async fn update_list_item(
        mut self,
        key: Bytes,
        index: &str,
        original: Bytes,
        value: Bytes,
    ) -> Result<()> {
        self.ensure_writable()?;
        let key = key.decode()?;
        let index = parse_cursor(index)?;
        if index > i64::MAX as u64 {
            return Err(invalid("Redis List 位置无效"));
        }
        let original = original.decode()?;
        let value = value.decode()?;
        self.watch_collection(&key, "list", false).await?;
        let current: Option<Vec<u8>> = self.query(cmd("LINDEX").arg(&key).arg(index)).await?;
        if current.as_deref() != Some(&original) {
            return Err(invalid("Redis List 条目已变化，请重新读取"));
        }
        let mut transaction = redis::pipe();
        transaction
            .atomic()
            .cmd("LSET")
            .arg(&key)
            .arg(index)
            .arg(value);
        match self.commit_change(&transaction).await? {
            redis::Value::Okay => Ok(()),
            _ => Err(Error::RedisWriteUnknown),
        }
    }

    pub async fn delete_list_item(
        mut self,
        key: Bytes,
        index: &str,
        original: Bytes,
    ) -> Result<()> {
        self.ensure_writable()?;
        let index = parse_cursor(index)?;
        if index > i64::MAX as u64 {
            return Err(invalid("Redis List 位置无效"));
        }
        let key = key.decode()?;
        let original = original.decode()?;
        let marker = uuid::Uuid::new_v4().to_string();
        // Redis 没有按位置删除中间元素的命令。脚本内先核对权限和值，再替换并移除唯一标记。
        let script = r#"
            local key, index, original, marker = KEYS[1], ARGV[1], ARGV[2], ARGV[3]
            if not redis.acl_check_cmd('LINDEX', key, index)
                or not redis.acl_check_cmd('LPOS', key, marker)
                or not redis.acl_check_cmd('LSET', key, index, marker)
                or not redis.acl_check_cmd('LREM', key, '1', marker) then
                return redis.error_reply('NOPERM Redis list permissions missing')
            end
            if redis.call('LINDEX', key, index) ~= original or redis.call('LPOS', key, marker) then
                return 0
            end
            redis.call('LSET', key, index, marker)
            return redis.call('LREM', key, '1', marker)
        "#;
        let result: i64 = self
            .write_query(
                cmd("EVAL")
                    .arg(script)
                    .arg(1)
                    .arg(key)
                    .arg(index)
                    .arg(original)
                    .arg(marker),
            )
            .await?;
        if result == 1 {
            Ok(())
        } else {
            Err(invalid("Redis List 条目已变化，请重新读取"))
        }
    }

    pub async fn change_sorted_member(
        mut self,
        key: Bytes,
        member: Bytes,
        original: Option<String>,
        score: Option<String>,
        new_key: bool,
    ) -> Result<()> {
        self.ensure_writable()?;
        let key = key.decode()?;
        let member = member.decode()?;
        let original = original.as_deref().map(parse_score).transpose()?;
        let score = score.as_deref().map(parse_score).transpose()?;
        if (original.is_none() && score.is_none()) || (new_key && original.is_some()) {
            return Err(invalid("请选择要新增、修改或删除的有序集合成员"));
        }
        self.watch_collection(&key, "zset", new_key).await?;
        let current: Option<f64> = self.query(cmd("ZSCORE").arg(&key).arg(&member)).await?;
        if current != original {
            return Err(invalid("Redis 有序集合成员已变化，请重新读取"));
        }
        let mut transaction = redis::pipe();
        transaction.atomic();
        let expected = if let Some(score) = score {
            transaction
                .cmd("ZADD")
                .arg(&key)
                .arg(if original.is_some() { "XX" } else { "NX" })
                .arg(score)
                .arg(&member);
            i64::from(original.is_none())
        } else {
            transaction.cmd("ZREM").arg(&key).arg(&member);
            1
        };
        self.commit_count(&transaction, expected).await
    }

    pub async fn append_stream(
        mut self,
        key: Bytes,
        fields: Vec<(Bytes, Bytes)>,
        new_key: bool,
    ) -> Result<()> {
        self.ensure_writable()?;
        let key = key.decode()?;
        if fields.is_empty() || fields.len() > PAGE_SIZE {
            return Err(invalid("Redis Stream 条目须提供 1 至 100 个字段"));
        }
        let fields = fields
            .into_iter()
            .map(|(field, value)| Ok((field.decode()?, value.decode()?)))
            .collect::<Result<Vec<_>>>()?;
        check_size(
            fields
                .iter()
                .flat_map(|(field, value)| [field.len(), value.len()]),
        )?;
        self.watch_collection(&key, "stream", new_key).await?;
        let mut transaction = redis::pipe();
        transaction.atomic().cmd("XADD").arg(&key);
        if !new_key {
            transaction.arg("NOMKSTREAM");
        }
        transaction.arg("*");
        for (field, value) in fields {
            transaction.arg(field).arg(value);
        }
        match self.commit_change(&transaction).await? {
            redis::Value::BulkString(_) => Ok(()),
            _ => Err(Error::RedisWriteUnknown),
        }
    }

    pub async fn delete_stream_entry(mut self, key: Bytes, original: Vec<Bytes>) -> Result<()> {
        self.ensure_writable()?;
        let key = key.decode()?;
        let original = original
            .iter()
            .map(Bytes::decode)
            .collect::<Result<Vec<_>>>()?;
        check_size(original.iter().map(Vec::len))?;
        let [id, fields @ ..] = original.as_slice() else {
            return Err(invalid("请选择要删除的 Redis Stream 条目"));
        };
        let id = std::str::from_utf8(id).map_err(|_| invalid("Redis Stream 条目 ID 无效"))?;
        let (time, sequence) = id
            .split_once('-')
            .ok_or_else(|| invalid("Redis Stream 条目 ID 无效"))?;
        let id = format!("{}-{}", parse_cursor(time)?, parse_cursor(sequence)?);
        self.watch_collection(&key, "stream", false).await?;
        let current: Vec<(String, Vec<Vec<u8>>)> = self
            .query(
                cmd("XRANGE")
                    .arg(&key)
                    .arg(&id)
                    .arg(&id)
                    .arg("COUNT")
                    .arg(1),
            )
            .await?;
        if !matches!(current.as_slice(), [(current_id, current_fields)] if current_id == &id && current_fields == fields)
        {
            return Err(invalid("Redis Stream 条目已变化，请重新读取"));
        }
        let mut transaction = redis::pipe();
        transaction.atomic().cmd("XDEL").arg(&key).arg(id);
        self.commit_count(&transaction, 1).await
    }

    async fn watch_collection(&mut self, key: &[u8], kind: &str, new_key: bool) -> Result<()> {
        self.query::<()>(cmd("WATCH").arg(key)).await?;
        let current: String = self.query(cmd("TYPE").arg(key)).await?;
        if current != if new_key { "none" } else { kind } {
            return Err(invalid("Redis 键已变化，请重新读取"));
        }
        Ok(())
    }

    async fn commit_count(&mut self, transaction: &redis::Pipeline, expected: i64) -> Result<()> {
        match self.commit_change(transaction).await? {
            redis::Value::Int(count) if count == expected => Ok(()),
            _ => Err(Error::RedisWriteUnknown),
        }
    }

    async fn commit_change(&mut self, transaction: &redis::Pipeline) -> Result<redis::Value> {
        let applied: Option<(redis::Value,)> = transaction
            .query_async(&mut self.connection)
            .await
            .map_err(write_error)?;
        applied
            .map(|(value,)| value)
            .ok_or_else(|| invalid("Redis 键已变化，请重新读取"))
    }

    fn ensure_writable(&self) -> Result<()> {
        if self.read_only {
            return Err(invalid("该 Redis 连接为只读"));
        }
        Ok(())
    }

    pub(crate) async fn query<T: FromRedisValue>(&mut self, command: &redis::Cmd) -> Result<T> {
        command
            .query_async(&mut self.connection)
            .await
            .map_err(redis_error)
    }

    async fn write_query<T: FromRedisValue>(&mut self, command: &redis::Cmd) -> Result<T> {
        command
            .query_async(&mut self.connection)
            .await
            .map_err(write_error)
    }
}

fn parse_cursor(value: &str) -> Result<u64> {
    value.parse().map_err(|_| invalid("Redis 游标无效"))
}

fn parse_score(value: &str) -> Result<f64> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|score| !score.is_nan())
        .ok_or_else(|| invalid("请输入有效的 Redis 有序集合分数"))
}

fn scan_cursor(value: u64) -> Option<String> {
    (value != 0).then(|| value.to_string())
}

fn encode_rows(entries: Vec<Vec<u8>>, width: usize) -> Result<Vec<Vec<Bytes>>> {
    check_size(entries.iter().map(Vec::len))?;
    Ok(entries
        .chunks_exact(width)
        .map(|row| row.iter().cloned().map(Bytes::encode).collect())
        .collect())
}

fn check_size(sizes: impl Iterator<Item = usize>) -> Result<()> {
    if sizes.map(|size| size.saturating_add(16)).sum::<usize>() > MAX_BYTES {
        return Err(invalid("Redis 返回数据超过 1 MiB"));
    }
    Ok(())
}

fn redis_error(error: redis::RedisError) -> Error {
    if error.kind() == redis::ErrorKind::AuthenticationFailed {
        return invalid("Redis 认证失败");
    }
    match error.code() {
        Some("WRONGPASS" | "NOAUTH" | "AUTH") => invalid("Redis 认证失败"),
        Some("NOPERM") => invalid("Redis 账号权限不足"),
        Some("WRONGTYPE") => invalid("Redis 键类型已变化"),
        _ if error.is_timeout() => invalid("Redis 请求超时，请核对网络和服务状态"),
        _ if error.is_io_error() => invalid("Redis 连接失败，请核对地址与 TLS 证书"),
        _ => invalid("Redis 拒绝请求或返回了无法识别的结果"),
    }
}

fn write_error(error: redis::RedisError) -> Error {
    match error.code() {
        Some("NOPERM" | "NOAUTH" | "WRONGPASS" | "EXECABORT" | "ERR" | "OOM" | "READONLY") => {
            redis_error(error)
        }
        _ => Error::RedisWriteUnknown,
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
