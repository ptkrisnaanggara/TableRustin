//! Redis (and Valkey): browsing keys, reading and changing values by type,
//! and a command console.

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use redis::aio::MultiplexedConnection;
use redis::{ConnectionAddr, ConnectionInfo, IntoConnectionInfo, Value};

use crate::config::ConnectionConfig;

/// How many items of a list, set, hash, sorted set or stream are loaded.
pub const ITEM_LIMIT: usize = 1000;

pub struct Redis {
    conn: MultiplexedConnection,
    _tunnel: Option<crate::ssh::Tunnel>,
    pub db: u32,
}

/// The type of a key's value, as `TYPE` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyType {
    String,
    Hash,
    List,
    Set,
    ZSet,
    Stream,
    Other,
}

impl KeyType {
    pub const CREATABLE: [KeyType; 5] = [
        KeyType::String,
        KeyType::Hash,
        KeyType::List,
        KeyType::Set,
        KeyType::ZSet,
    ];

    fn parse(s: &str) -> KeyType {
        match s {
            "string" => KeyType::String,
            "hash" => KeyType::Hash,
            "list" => KeyType::List,
            "set" => KeyType::Set,
            "zset" => KeyType::ZSet,
            "stream" => KeyType::Stream,
            _ => KeyType::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            KeyType::String => "string",
            KeyType::Hash => "hash",
            KeyType::List => "list",
            KeyType::Set => "set",
            KeyType::ZSet => "zset",
            KeyType::Stream => "stream",
            KeyType::Other => "other",
        }
    }

    /// The value for `SCAN ... TYPE`.
    pub fn scan_name(self) -> Option<&'static str> {
        (self != KeyType::Other).then(|| self.label())
    }
}

#[derive(Clone, Debug)]
pub struct KeyInfo {
    pub key: Vec<u8>,
    pub kind: KeyType,
    /// Milliseconds to live; `None` when the key does not expire.
    pub ttl_ms: Option<i64>,
}

/// A stream entry: its id and its field/value pairs.
pub type StreamEntry = (String, Vec<(Vec<u8>, Vec<u8>)>);

/// A key's value, at most [`ITEM_LIMIT`] items of it.
#[derive(Clone, Debug, PartialEq)]
pub enum KeyValue {
    String(Vec<u8>),
    Hash(Vec<(Vec<u8>, Vec<u8>)>),
    List(Vec<Vec<u8>>),
    Set(Vec<Vec<u8>>),
    ZSet(Vec<(Vec<u8>, f64)>),
    Stream(Vec<StreamEntry>),
    /// A module type (JSON, time series...) shown as text only.
    Other(String),
}

#[derive(Clone, Debug)]
pub struct KeyDetail {
    pub info: KeyInfo,
    pub value: KeyValue,
    /// Total number of items (length for strings).
    pub len: u64,
    /// Bytes used, from `MEMORY USAGE`, when the server allows it.
    pub memory: Option<u64>,
}

/// Shows bytes as text: UTF-8 as is, other bytes as `\xHH`, the way
/// redis-cli does. [`unescape`] turns it back.
pub fn display(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) if !s.contains('\\') => s.to_string(),
        _ => {
            let mut out = String::new();
            for chunk in bytes.utf8_chunks() {
                for c in chunk.valid().chars() {
                    if c == '\\' {
                        out.push_str("\\\\");
                    } else {
                        out.push(c);
                    }
                }
                for b in chunk.invalid() {
                    out.push_str(&format!("\\x{b:02x}"));
                }
            }
            out
        }
    }
}

/// Whether [`display`] had to escape anything.
pub fn is_binary(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_err()
}

/// Reverses [`display`]: `\xHH` becomes the byte and `\\` a backslash.
/// Text without escapes comes back unchanged.
pub fn unescape(text: &str) -> Vec<u8> {
    let b = text.as_bytes();
    if !text.contains('\\') {
        return b.to_vec();
    }
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            if b[i + 1] == b'\\' {
                out.push(b'\\');
                i += 2;
                continue;
            }
            if b[i + 1] == b'x' && i + 4 <= b.len() {
                let hex = std::str::from_utf8(&b[i + 2..i + 4]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// Splits a console line into arguments the way redis-cli does:
/// whitespace separates, "double quotes" allow escapes, 'single quotes' don't.
pub fn split_args(line: &str) -> Result<Vec<Vec<u8>>> {
    let mut args = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let Some(&first) = chars.peek() else { break };
        let mut arg = Vec::new();
        if first == '"' || first == '\'' {
            chars.next();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == first {
                    closed = true;
                    break;
                }
                if c == '\\' && first == '"' {
                    match chars.next() {
                        Some('n') => arg.push(b'\n'),
                        Some('r') => arg.push(b'\r'),
                        Some('t') => arg.push(b'\t'),
                        Some('x') => {
                            let h: String = chars.by_ref().take(2).collect();
                            let v = u8::from_str_radix(&h, 16)
                                .map_err(|_| anyhow!("Invalid \\x escape: \\x{h}"))?;
                            arg.push(v);
                        }
                        Some(o) => {
                            let mut buf = [0; 4];
                            arg.extend_from_slice(o.encode_utf8(&mut buf).as_bytes());
                        }
                        None => break,
                    }
                } else if c == '\\' && first == '\'' && chars.peek() == Some(&'\'') {
                    chars.next();
                    arg.push(b'\'');
                } else {
                    let mut buf = [0; 4];
                    arg.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
            }
            if !closed {
                bail!("Unbalanced quotes.");
            }
            if chars.peek().is_some_and(|c| !c.is_whitespace()) {
                bail!("A closing quote must be followed by a space.");
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                chars.next();
                let mut buf = [0; 4];
                arg.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
        args.push(arg);
    }
    Ok(args)
}

/// Commands that only read; everything else counts as a write for the
/// connection's safe mode.
pub fn is_read_only_command(name: &str) -> bool {
    const READ: &[&str] = &[
        "GET",
        "MGET",
        "GETRANGE",
        "STRLEN",
        "EXISTS",
        "TYPE",
        "TTL",
        "PTTL",
        "EXPIRETIME",
        "PEXPIRETIME",
        "KEYS",
        "SCAN",
        "RANDOMKEY",
        "DBSIZE",
        "HGET",
        "HMGET",
        "HGETALL",
        "HKEYS",
        "HVALS",
        "HLEN",
        "HEXISTS",
        "HSCAN",
        "HSTRLEN",
        "HRANDFIELD",
        "LRANGE",
        "LLEN",
        "LINDEX",
        "LPOS",
        "SMEMBERS",
        "SISMEMBER",
        "SMISMEMBER",
        "SCARD",
        "SSCAN",
        "SRANDMEMBER",
        "SINTER",
        "SUNION",
        "SDIFF",
        "SINTERCARD",
        "ZRANGE",
        "ZRANGEBYSCORE",
        "ZRANGEBYLEX",
        "ZREVRANGE",
        "ZREVRANGEBYSCORE",
        "ZREVRANGEBYLEX",
        "ZSCORE",
        "ZMSCORE",
        "ZCARD",
        "ZCOUNT",
        "ZLEXCOUNT",
        "ZRANK",
        "ZREVRANK",
        "ZSCAN",
        "ZRANDMEMBER",
        "XRANGE",
        "XREVRANGE",
        "XLEN",
        "XINFO",
        "XREAD",
        "XPENDING",
        "PING",
        "ECHO",
        "INFO",
        "TIME",
        "LASTSAVE",
        "MEMORY",
        "OBJECT",
        "DUMP",
        "BITCOUNT",
        "BITPOS",
        "GETBIT",
        "PFCOUNT",
        "GEOPOS",
        "GEODIST",
        "GEOHASH",
        "GEOSEARCH",
        "GEORADIUS_RO",
        "GEORADIUSBYMEMBER_RO",
        "COMMAND",
        "CLIENT",
        "SLOWLOG",
        "LOLWUT",
        "ROLE",
        "SUBSTR",
        "LCS",
        "SORT_RO",
        "JSON.GET",
        "JSON.TYPE",
        "JSON.MGET",
        "TS.GET",
        "TS.RANGE",
        "TS.INFO",
        "FT.SEARCH",
        "FT.INFO",
        "FT._LIST",
    ];
    let upper = name.to_ascii_uppercase();
    READ.contains(&upper.as_str())
}

/// Formats a reply the way redis-cli does.
pub fn format_reply(v: &Value) -> String {
    fn go(v: &Value, indent: usize, out: &mut String) {
        match v {
            Value::Nil => out.push_str("(nil)"),
            Value::Int(i) => out.push_str(&format!("(integer) {i}")),
            Value::BulkString(b) => out.push_str(&format!("\"{}\"", quoted(b))),
            Value::SimpleString(s) => out.push_str(s),
            Value::Okay => out.push_str("OK"),
            Value::Double(d) => out.push_str(&format!("(double) {d}")),
            Value::Boolean(b) => out.push_str(&format!("({b})")),
            Value::VerbatimString { text, .. } => out.push_str(text),
            Value::ServerError(e) => out.push_str(&format!("(error) {e:?}")),
            Value::Array(items) | Value::Set(items) | Value::Push { data: items, .. } => {
                if items.is_empty() {
                    out.push_str("(empty array)");
                }
                let w = items.len().to_string().len();
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push('\n');
                        out.push_str(&" ".repeat(indent));
                    }
                    let prefix = format!("{:>w$}) ", i + 1);
                    out.push_str(&prefix);
                    go(item, indent + prefix.len(), out);
                }
            }
            Value::Map(pairs) => {
                if pairs.is_empty() {
                    out.push_str("(empty hash)");
                }
                let w = pairs.len().to_string().len();
                for (i, (k, val)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push('\n');
                        out.push_str(&" ".repeat(indent));
                    }
                    let prefix = format!("{:>w$}# ", i + 1);
                    out.push_str(&prefix);
                    go(k, indent + prefix.len(), out);
                    out.push_str(" => ");
                    go(val, indent + prefix.len() + 4, out);
                }
            }
            Value::Attribute { data, .. } => go(data, indent, out),
            other => out.push_str(&format!("{other:?}")),
        }
    }
    let mut out = String::new();
    go(v, 0, &mut out);
    out
}

/// Escapes bytes for a "quoted" reply: quotes, control and non-UTF-8 bytes.
fn quoted(b: &[u8]) -> String {
    let mut out = String::new();
    for chunk in b.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\x{:02x}", c as u32)),
                c => out.push(c),
            }
        }
        for byte in chunk.invalid() {
            out.push_str(&format!("\\x{byte:02x}"));
        }
    }
    out
}

fn bytes(v: Value) -> Vec<u8> {
    match v {
        Value::BulkString(b) => b,
        Value::SimpleString(s) => s.into_bytes(),
        Value::Int(i) => i.to_string().into_bytes(),
        Value::Double(d) => d.to_string().into_bytes(),
        Value::VerbatimString { text, .. } => text.into_bytes(),
        Value::Okay => b"OK".to_vec(),
        _ => Vec::new(),
    }
}

fn items(v: Value) -> Vec<Value> {
    match v {
        Value::Array(a) | Value::Set(a) => a,
        Value::Map(m) => m.into_iter().flat_map(|(k, v)| [k, v]).collect(),
        _ => Vec::new(),
    }
}

fn pairs(v: Value) -> Vec<(Vec<u8>, Vec<u8>)> {
    match v {
        Value::Map(m) => m.into_iter().map(|(k, v)| (bytes(k), bytes(v))).collect(),
        other => {
            let flat = items(other);
            let mut it = flat.into_iter();
            let mut out = Vec::new();
            while let (Some(k), Some(v)) = (it.next(), it.next()) {
                out.push((bytes(k), bytes(v)));
            }
            out
        }
    }
}

fn int(v: &Value) -> i64 {
    match v {
        Value::Int(i) => *i,
        Value::BulkString(b) => std::str::from_utf8(b)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
        _ => 0,
    }
}

impl Redis {
    pub async fn connect(cfg: &ConnectionConfig) -> Result<Self> {
        crate::init_tls();
        cfg.validate().map_err(|e| anyhow!(e))?;
        let db: u32 = cfg.database.trim().parse().unwrap_or(0);
        let tunnel = if cfg.ssh.enabled {
            let known_hosts = crate::config::ConnectionStore::known_hosts_path();
            Some(crate::ssh::open(&cfg.ssh, cfg.host.trim(), cfg.port, &known_hosts).await?)
        } else {
            None
        };
        let (host, port) = match &tunnel {
            Some(t) => ("127.0.0.1".to_string(), t.local_port),
            None => (cfg.host.trim().to_string(), cfg.port),
        };
        let addr = if cfg.https {
            // Through a tunnel the certificate names the real host, not
            // 127.0.0.1, so the host name cannot be checked.
            ConnectionAddr::TcpTls {
                host,
                port,
                insecure: tunnel.is_some() || cfg.trust_server_cert,
                tls_params: None,
            }
        } else {
            ConnectionAddr::Tcp(host, port)
        };
        let mut settings = redis::RedisConnectionInfo::default().set_db(i64::from(db));
        if !cfg.user.trim().is_empty() {
            settings = settings.set_username(cfg.user.trim());
        }
        if !cfg.password.is_empty() {
            settings = settings.set_password(&cfg.password);
        }
        let info: ConnectionInfo = addr.into_connection_info()?.set_redis_settings(settings);
        let client = redis::Client::open(info)?;
        let config = redis::AsyncConnectionConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(10)))
            .set_response_timeout(Some(Duration::from_secs(30)));
        let conn = client
            .get_multiplexed_async_connection_with_config(&config)
            .await
            .map_err(|e| anyhow!(friendly_error(&e)))?;
        Ok(Self {
            conn,
            _tunnel: tunnel,
            db,
        })
    }

    /// Runs one command, given as its arguments.
    pub async fn exec<A: AsRef<[u8]>>(&self, args: &[A]) -> Result<Value> {
        let Some(name) = args.first() else {
            bail!("Type a command.");
        };
        let mut cmd = redis::cmd(&String::from_utf8_lossy(name.as_ref()));
        for a in &args[1..] {
            cmd.arg(a.as_ref());
        }
        let mut conn = self.conn.clone();
        let v: Value = cmd
            .query_async(&mut conn)
            .await
            .map_err(|e| anyhow!(friendly_error(&e)))?;
        if let Value::ServerError(e) = &v {
            bail!("{}", e.details().unwrap_or(e.code()));
        }
        Ok(v)
    }

    /// Runs commands in a MULTI/EXEC transaction.
    pub async fn exec_atomic(&self, commands: &[Vec<Vec<u8>>]) -> Result<()> {
        let mut pipe = redis::pipe();
        pipe.atomic();
        for c in commands {
            let mut cmd = redis::cmd(&String::from_utf8_lossy(&c[0]));
            for a in &c[1..] {
                cmd.arg(a.as_slice());
            }
            pipe.add_command(cmd).ignore();
        }
        let mut conn = self.conn.clone();
        pipe.query_async::<()>(&mut conn)
            .await
            .map_err(|e| anyhow!(friendly_error(&e)))
    }

    /// "Redis 7.2.4" or "Valkey 8.0.1".
    pub async fn server_version(&self) -> Result<String> {
        let info = bytes(self.exec(&["INFO", "server"]).await?);
        let info = String::from_utf8_lossy(&info);
        let field = |name: &str| {
            info.lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
                .map(|v| v.trim().to_string())
        };
        Ok(match field("valkey_version") {
            Some(v) => format!("Valkey {v}"),
            None => format!("Redis {}", field("redis_version").unwrap_or_default()),
        })
    }

    /// The numbered databases, with how many keys each holds.
    pub async fn databases(&self) -> Result<Vec<(u32, u64)>> {
        let count = match self.exec(&["CONFIG", "GET", "databases"]).await {
            Ok(v) => {
                let p = pairs(v);
                p.first()
                    .and_then(|(_, v)| std::str::from_utf8(v).ok()?.parse().ok())
                    .unwrap_or(16)
            }
            // Managed services often forbid CONFIG.
            Err(_) => 16u32,
        };
        let info = bytes(self.exec(&["INFO", "keyspace"]).await?);
        let info = String::from_utf8_lossy(&info);
        let mut keys = std::collections::HashMap::new();
        for line in info.lines() {
            if let Some((db, rest)) = line.split_once(':') {
                if let Some(n) = db.strip_prefix("db").and_then(|n| n.parse::<u32>().ok()) {
                    let k = rest
                        .split(',')
                        .find_map(|p| p.strip_prefix("keys="))
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(0);
                    keys.insert(n, k);
                }
            }
        }
        Ok((0..count.clamp(1, 256))
            .map(|i| (i, keys.get(&i).copied().unwrap_or(0)))
            .collect())
    }

    pub async fn dbsize(&self) -> Result<u64> {
        Ok(int(&self.exec(&["DBSIZE"]).await?) as u64)
    }

    /// One `SCAN` step: the next cursor (0 when done) and the keys found,
    /// with their types and TTLs.
    pub async fn scan(
        &self,
        cursor: u64,
        pattern: &str,
        kind: Option<KeyType>,
        count: usize,
    ) -> Result<(u64, Vec<KeyInfo>)> {
        let pattern = if pattern.trim().is_empty() {
            "*".to_string()
        } else if pattern.contains(['*', '?', '[']) {
            pattern.trim().to_string()
        } else {
            // A plain word finds keys containing it.
            format!("*{}*", pattern.trim())
        };
        let mut args: Vec<Vec<u8>> = vec![
            b"SCAN".to_vec(),
            cursor.to_string().into_bytes(),
            b"MATCH".to_vec(),
            pattern.into_bytes(),
            b"COUNT".to_vec(),
            count.to_string().into_bytes(),
        ];
        if let Some(t) = kind.and_then(KeyType::scan_name) {
            args.push(b"TYPE".to_vec());
            args.push(t.as_bytes().to_vec());
        }
        let reply = items(self.exec(&args).await?);
        let mut it = reply.into_iter();
        let next = it
            .next()
            .map(bytes)
            .and_then(|b| String::from_utf8(b).ok()?.parse().ok())
            .unwrap_or(0);
        let keys: Vec<Vec<u8>> = it
            .next()
            .map(items)
            .unwrap_or_default()
            .into_iter()
            .map(bytes)
            .collect();
        let infos = self.key_infos(keys).await?;
        Ok((next, infos))
    }

    /// Looks up type and TTL of each key in one round trip.
    pub async fn key_infos(&self, keys: Vec<Vec<u8>>) -> Result<Vec<KeyInfo>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut pipe = redis::pipe();
        for k in &keys {
            pipe.cmd("TYPE").arg(k.as_slice());
            pipe.cmd("PTTL").arg(k.as_slice());
        }
        let mut conn = self.conn.clone();
        let replies: Vec<Value> = pipe
            .query_async(&mut conn)
            .await
            .map_err(|e| anyhow!(friendly_error(&e)))?;
        let mut out = Vec::new();
        for (k, pair) in keys.into_iter().zip(replies.chunks(2)) {
            let kind = match &pair[0] {
                Value::SimpleString(s) => s.clone(),
                Value::Okay => "string".into(),
                other => String::from_utf8_lossy(&bytes(other.clone())).into_owned(),
            };
            if kind == "none" {
                continue; // deleted between SCAN and TYPE
            }
            let ttl = int(&pair[1]);
            out.push(KeyInfo {
                key: k,
                kind: KeyType::parse(&kind),
                ttl_ms: (ttl >= 0).then_some(ttl),
            });
        }
        Ok(out)
    }

    /// Reads a key's value (at most [`ITEM_LIMIT`] items) with its size.
    pub async fn load(&self, key: &[u8]) -> Result<KeyDetail> {
        let mut infos = self.key_infos(vec![key.to_vec()]).await?;
        let Some(info) = infos.pop() else {
            bail!("The key {} no longer exists.", display(key));
        };
        let limit = ITEM_LIMIT.to_string();
        let lim = (ITEM_LIMIT - 1).to_string();
        let (value, len) = match info.kind {
            KeyType::String => {
                let v = bytes(self.exec(&[b"GET".as_slice(), key]).await?);
                let n = v.len() as u64;
                (KeyValue::String(v), n)
            }
            KeyType::Hash => {
                let n = int(&self.exec(&[b"HLEN".as_slice(), key]).await?) as u64;
                let v = if n as usize <= ITEM_LIMIT {
                    pairs(self.exec(&[b"HGETALL".as_slice(), key]).await?)
                } else {
                    let r = items(
                        self.exec(&[b"HSCAN".as_slice(), key, b"0", b"COUNT", limit.as_bytes()])
                            .await?,
                    );
                    r.into_iter().nth(1).map(pairs).unwrap_or_default()
                };
                (KeyValue::Hash(v), n)
            }
            KeyType::List => {
                let n = int(&self.exec(&[b"LLEN".as_slice(), key]).await?) as u64;
                let v = items(
                    self.exec(&[b"LRANGE".as_slice(), key, b"0", lim.as_bytes()])
                        .await?,
                );
                (KeyValue::List(v.into_iter().map(bytes).collect()), n)
            }
            KeyType::Set => {
                let n = int(&self.exec(&[b"SCARD".as_slice(), key]).await?) as u64;
                let v = if n as usize <= ITEM_LIMIT {
                    items(self.exec(&[b"SMEMBERS".as_slice(), key]).await?)
                } else {
                    let r = items(
                        self.exec(&[b"SSCAN".as_slice(), key, b"0", b"COUNT", limit.as_bytes()])
                            .await?,
                    );
                    r.into_iter().nth(1).map(items).unwrap_or_default()
                };
                let mut v: Vec<Vec<u8>> = v.into_iter().map(bytes).collect();
                v.sort();
                (KeyValue::Set(v), n)
            }
            KeyType::ZSet => {
                let n = int(&self.exec(&[b"ZCARD".as_slice(), key]).await?) as u64;
                let r = self
                    .exec(&[
                        b"ZRANGE".as_slice(),
                        key,
                        b"0",
                        lim.as_bytes(),
                        b"WITHSCORES",
                    ])
                    .await?;
                let v = pairs(r)
                    .into_iter()
                    .map(|(m, s)| {
                        let score = String::from_utf8_lossy(&s).parse().unwrap_or(0.0);
                        (m, score)
                    })
                    .collect();
                (KeyValue::ZSet(v), n)
            }
            KeyType::Stream => {
                let n = int(&self.exec(&[b"XLEN".as_slice(), key]).await?) as u64;
                let r = items(
                    self.exec(&[
                        b"XRANGE".as_slice(),
                        key,
                        b"-",
                        b"+",
                        b"COUNT",
                        limit.as_bytes(),
                    ])
                    .await?,
                );
                let v = r
                    .into_iter()
                    .map(|entry| {
                        let mut e = items(entry).into_iter();
                        let id = String::from_utf8_lossy(&e.next().map(bytes).unwrap_or_default())
                            .into_owned();
                        let fields = e.next().map(pairs).unwrap_or_default();
                        (id, fields)
                    })
                    .collect();
                (KeyValue::Stream(v), n)
            }
            KeyType::Other => {
                let t = self.exec(&[b"TYPE".as_slice(), key]).await?;
                let name = String::from_utf8_lossy(&bytes(t)).into_owned();
                let text = if name.starts_with("ReJSON") {
                    match self.exec(&[b"JSON.GET".as_slice(), key]).await {
                        Ok(v) => String::from_utf8_lossy(&bytes(v)).into_owned(),
                        Err(e) => e.to_string(),
                    }
                } else {
                    format!("A {name} value: use the console to read it.")
                };
                (KeyValue::Other(text), 0)
            }
        };
        let memory = match self.exec(&[b"MEMORY".as_slice(), b"USAGE", key]).await {
            Ok(Value::Int(n)) => Some(n as u64),
            _ => None,
        };
        Ok(KeyDetail {
            info,
            value,
            len,
            memory,
        })
    }

    /// Whether a key exists.
    pub async fn exists(&self, key: &[u8]) -> Result<bool> {
        Ok(int(&self.exec(&[b"EXISTS".as_slice(), key]).await?) > 0)
    }
}

/// One command, as its arguments.
pub type Cmd = Vec<Vec<u8>>;

/// An item inside a hash, list, set, sorted set or stream, as loaded.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// A hash field.
    Hash(Vec<u8>),
    /// A list element: its index and value.
    List(usize, Vec<u8>),
    Set(Vec<u8>),
    ZSet(Vec<u8>),
    /// A stream entry id.
    Stream(String),
}

fn cmd(parts: &[&[u8]]) -> Cmd {
    parts.iter().map(|p| p.to_vec()).collect()
}

/// The commands that save an item: a new one when `old` is `None`, else
/// a change to `old`. `a` is the field, member or value; `b` the hash
/// value, the score, or the stream entry's value.
pub fn save_item_commands(
    kind: KeyType,
    key: &[u8],
    old: Option<&Item>,
    a: &[u8],
    b: &[u8],
    at_head: bool,
) -> Result<Vec<Cmd>> {
    let score = || -> Result<Vec<u8>> {
        let s = std::str::from_utf8(b).unwrap_or("").trim();
        let v: f64 = s
            .parse()
            .map_err(|_| anyhow!("The score must be a number."))?;
        Ok(v.to_string().into_bytes())
    };
    Ok(match (kind, old) {
        (KeyType::Hash, None) => {
            if a.is_empty() {
                bail!("Give the field a name.");
            }
            vec![cmd(&[b"HSET", key, a, b])]
        }
        (KeyType::Hash, Some(Item::Hash(f))) if f.as_slice() == a => {
            vec![cmd(&[b"HSET", key, a, b])]
        }
        (KeyType::Hash, Some(Item::Hash(f))) => {
            if a.is_empty() {
                bail!("Give the field a name.");
            }
            vec![cmd(&[b"HDEL", key, f]), cmd(&[b"HSET", key, a, b])]
        }
        (KeyType::List, None) => {
            vec![cmd(&[if at_head { b"LPUSH" } else { b"RPUSH" }, key, a])]
        }
        (KeyType::List, Some(Item::List(i, _))) => {
            vec![cmd(&[b"LSET", key, i.to_string().as_bytes(), a])]
        }
        (KeyType::Set, None) => vec![cmd(&[b"SADD", key, a])],
        (KeyType::Set, Some(Item::Set(m))) if m.as_slice() == a => Vec::new(),
        (KeyType::Set, Some(Item::Set(m))) => {
            vec![cmd(&[b"SREM", key, m]), cmd(&[b"SADD", key, a])]
        }
        (KeyType::ZSet, None) => vec![cmd(&[b"ZADD", key, &score()?, a])],
        (KeyType::ZSet, Some(Item::ZSet(m))) if m.as_slice() == a => {
            vec![cmd(&[b"ZADD", key, &score()?, a])]
        }
        (KeyType::ZSet, Some(Item::ZSet(m))) => {
            let s = score()?;
            vec![cmd(&[b"ZREM", key, m]), cmd(&[b"ZADD", key, &s, a])]
        }
        (KeyType::Stream, None) => {
            if a.is_empty() {
                bail!("Give the entry a field name.");
            }
            vec![cmd(&[b"XADD", key, b"*", a, b])]
        }
        (KeyType::Stream, Some(_)) => {
            bail!("Stream entries cannot be changed, only added or deleted.")
        }
        _ => bail!("This value cannot be changed here."),
    })
}

/// A marker no real list element is expected to hold, used to delete a
/// list element by its index.
const LIST_TOMBSTONE: &[u8] = b"__tablerustin_deleted__";

/// The commands that delete one item.
pub fn delete_item_commands(key: &[u8], item: &Item) -> Vec<Cmd> {
    match item {
        Item::Hash(f) => vec![cmd(&[b"HDEL", key, f])],
        Item::List(i, _) => vec![
            cmd(&[b"LSET", key, i.to_string().as_bytes(), LIST_TOMBSTONE]),
            cmd(&[b"LREM", key, b"1", LIST_TOMBSTONE]),
        ],
        Item::Set(m) => vec![cmd(&[b"SREM", key, m])],
        Item::ZSet(m) => vec![cmd(&[b"ZREM", key, m])],
        Item::Stream(id) => vec![cmd(&[b"XDEL", key, id.as_bytes()])],
    }
}

/// Short messages for the usual connection failures.
fn friendly_error(e: &redis::RedisError) -> String {
    let text = e.to_string();
    if text.contains("WRONGPASS") || text.contains("invalid username-password") {
        return "Wrong user name or password.".into();
    }
    if text.contains("NOAUTH") {
        return "The server needs a password.".into();
    }
    if text.contains("Connection refused") {
        return "Connection refused: is the server running on that host and port?".into();
    }
    if e.is_timeout() {
        return "The server did not answer in time.".into();
    }
    text
}

/// The commands that write a key's new value from scratch.
pub fn create_commands(
    kind: KeyType,
    key: &[u8],
    first: &[u8],
    second: &[u8],
    ttl_secs: Option<u64>,
) -> Result<Vec<Vec<Vec<u8>>>> {
    let k = key.to_vec();
    let mut out = vec![match kind {
        KeyType::String => vec![b"SET".to_vec(), k.clone(), first.to_vec()],
        KeyType::Hash => {
            if first.is_empty() {
                bail!("A hash needs a field name.");
            }
            vec![b"HSET".to_vec(), k.clone(), first.to_vec(), second.to_vec()]
        }
        KeyType::List => vec![b"RPUSH".to_vec(), k.clone(), first.to_vec()],
        KeyType::Set => vec![b"SADD".to_vec(), k.clone(), first.to_vec()],
        KeyType::ZSet => {
            let score = std::str::from_utf8(second)
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .ok_or_else(|| anyhow!("The score must be a number."))?;
            vec![
                b"ZADD".to_vec(),
                k.clone(),
                score.to_string().into_bytes(),
                first.to_vec(),
            ]
        }
        KeyType::Stream | KeyType::Other => bail!("This type cannot be created here."),
    }];
    if let Some(s) = ttl_secs {
        out.push(vec![b"EXPIRE".to_vec(), k, s.to_string().into_bytes()]);
    }
    Ok(out)
}

/// Joins arguments into a console line, quoting where needed.
pub fn command_text(args: &[Vec<u8>]) -> String {
    args.iter()
        .map(|a| {
            let plain = !a.is_empty()
                && std::str::from_utf8(a).is_ok_and(|s| {
                    !s.chars()
                        .any(|c| c.is_whitespace() || c == '"' || c == '\'' || c == '\\')
                });
            if plain {
                String::from_utf8_lossy(a).into_owned()
            } else {
                format!("\"{}\"", quoted(a))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Formats a TTL in milliseconds as "1h 2m", "45s" or "120ms".
pub fn ttl_text(ms: i64) -> String {
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let s = ms / 1000;
    let (d, h, m, s) = (s / 86400, s / 3600 % 24, s / 60 % 60, s % 60);
    match (d, h, m) {
        (0, 0, 0) => format!("{s}s"),
        (0, 0, _) => format!("{m}m {s}s"),
        (0, _, _) => format!("{h}h {m}m"),
        _ => format!("{d}d {h}h"),
    }
}

/// Bytes as "512 B", "1.5 KB"...
pub fn size_text(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// Parses a TTL typed by the user: "60", "90s", "15m", "2h", "1d".
pub fn parse_ttl(text: &str) -> Result<u64> {
    let t = text.trim().to_ascii_lowercase();
    let (num, mult) = match t.chars().last() {
        Some('s') => (&t[..t.len() - 1], 1),
        Some('m') => (&t[..t.len() - 1], 60),
        Some('h') => (&t[..t.len() - 1], 3600),
        Some('d') => (&t[..t.len() - 1], 86400),
        _ => (t.as_str(), 1),
    };
    let n: u64 = num
        .trim()
        .parse()
        .context("Type a number of seconds, or a time such as 15m, 2h or 1d.")?;
    if n == 0 {
        bail!("The time to live must be more than zero.");
    }
    Ok(n * mult)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_round_trips() {
        for b in [
            b"plain".to_vec(),
            b"back\\slash".to_vec(),
            vec![0xff, 0x00, b'a', b'\\', b'x', b'4', b'1'],
            "héllo".as_bytes().to_vec(),
        ] {
            assert_eq!(unescape(&display(&b)), b, "{}", display(&b));
        }
        assert_eq!(display(&[0xfe, b'a']), "\\xfea");
        assert!(is_binary(&[0xfe]));
    }

    #[test]
    fn splits_console_lines() {
        let a = split_args(r#"SET "my key" 'it''s' "a\nb\x41""#).unwrap_err();
        assert!(a.to_string().contains("space"));
        let a = split_args(r#"SET "my key" 'it\'s' "a\nb\x41""#).unwrap();
        assert_eq!(
            a,
            vec![
                b"SET".to_vec(),
                b"my key".to_vec(),
                b"it's".to_vec(),
                b"a\nbA".to_vec()
            ]
        );
        assert!(split_args("GET \"open").is_err());
        assert_eq!(split_args("  ").unwrap().len(), 0);
        assert_eq!(command_text(&a), "SET \"my key\" \"it's\" \"a\\nbA\"");
    }

    #[test]
    fn formats_replies() {
        let v = Value::Array(vec![
            Value::BulkString(b"a".to_vec()),
            Value::Int(3),
            Value::Nil,
        ]);
        assert_eq!(format_reply(&v), "1) \"a\"\n2) (integer) 3\n3) (nil)");
        assert_eq!(format_reply(&Value::Okay), "OK");
        assert!(is_read_only_command("hgetall"));
        assert!(!is_read_only_command("FLUSHALL"));
    }

    #[test]
    fn ttls() {
        assert_eq!(parse_ttl("90").unwrap(), 90);
        assert_eq!(parse_ttl("15m").unwrap(), 900);
        assert_eq!(parse_ttl(" 2H ").unwrap(), 7200);
        assert!(parse_ttl("0").is_err());
        assert!(parse_ttl("soon").is_err());
        assert_eq!(ttl_text(3_723_000), "1h 2m");
        assert_eq!(ttl_text(45_000), "45s");
        assert_eq!(size_text(1536), "1.5 KB");
    }

    /// Needs `TABLERUSTIN_TEST_REDIS=host:port:user:password`.
    fn redis_from_env() -> Option<ConnectionConfig> {
        let v = std::env::var("TABLERUSTIN_TEST_REDIS").ok()?;
        let p: Vec<&str> = v.splitn(4, ':').collect();
        let mut c = ConnectionConfig::for_engine(crate::config::Engine::Redis);
        c.host = p[0].into();
        c.port = p[1].parse().ok()?;
        c.user = p.get(2).unwrap_or(&"").to_string();
        c.password = p.get(3).unwrap_or(&"").to_string();
        c.database = "3".into();
        Some(c)
    }

    #[tokio::test]
    async fn redis_end_to_end() {
        let Some(cfg) = redis_from_env() else { return };
        let r = Redis::connect(&cfg).await.unwrap();
        assert!(r.server_version().await.unwrap().starts_with("Redis "));
        r.exec(&["FLUSHDB"]).await.unwrap();
        for c in create_commands(KeyType::Hash, b"tr:user:1", b"name", b"Ann", Some(60)).unwrap() {
            r.exec(&c).await.unwrap();
        }
        r.exec_atomic(&[
            vec![
                b"RPUSH".to_vec(),
                b"tr:list".to_vec(),
                b"a".to_vec(),
                b"b".to_vec(),
            ],
            vec![b"SADD".to_vec(), b"tr:set".to_vec(), vec![0xff, 0x01]],
            vec![
                b"ZADD".to_vec(),
                b"tr:z".to_vec(),
                b"2.5".to_vec(),
                b"m".to_vec(),
            ],
            vec![b"SET".to_vec(), b"plain".to_vec(), b"v".to_vec()],
            vec![
                b"XADD".to_vec(),
                b"tr:s".to_vec(),
                b"*".to_vec(),
                b"f".to_vec(),
                b"1".to_vec(),
            ],
        ])
        .await
        .unwrap();
        assert_eq!(r.dbsize().await.unwrap(), 6);
        let dbs = r.databases().await.unwrap();
        assert_eq!(dbs[3], (3, 6));

        // Scan everything, then by pattern and by type.
        let mut all = Vec::new();
        let mut cursor = 0;
        loop {
            let (next, keys) = r.scan(cursor, "", None, 2).await.unwrap();
            all.extend(keys);
            cursor = next;
            if cursor == 0 {
                break;
            }
        }
        assert_eq!(all.len(), 6);
        let (_, k) = r.scan(0, "tr:user", None, 1000).await.unwrap();
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].kind, KeyType::Hash);
        assert!(k[0].ttl_ms.unwrap() > 50_000);
        let (_, k) = r.scan(0, "*", Some(KeyType::ZSet), 1000).await.unwrap();
        assert_eq!(k.len(), 1);

        let d = r.load(b"tr:user:1").await.unwrap();
        assert_eq!(
            d.value,
            KeyValue::Hash(vec![(b"name".to_vec(), b"Ann".to_vec())])
        );
        let d = r.load(b"tr:list").await.unwrap();
        assert_eq!(d.len, 2);
        let d = r.load(b"tr:set").await.unwrap();
        assert_eq!(d.value, KeyValue::Set(vec![vec![0xff, 0x01]]));
        let d = r.load(b"tr:z").await.unwrap();
        assert_eq!(d.value, KeyValue::ZSet(vec![(b"m".to_vec(), 2.5)]));
        let d = r.load(b"tr:s").await.unwrap();
        assert!(matches!(&d.value, KeyValue::Stream(e) if e.len() == 1));
        assert!(r.load(b"missing").await.is_err());

        // Item edits, as the browser makes them.
        let run = |cmds: Vec<Cmd>| {
            let r = &r;
            async move { r.exec_atomic(&cmds).await.unwrap() }
        };
        run(save_item_commands(
            KeyType::Hash,
            b"tr:user:1",
            Some(&Item::Hash(b"name".to_vec())),
            b"first",
            b"Ann",
            false,
        )
        .unwrap())
        .await;
        run(save_item_commands(KeyType::List, b"tr:list", None, b"z", b"", true).unwrap()).await;
        run(delete_item_commands(
            b"tr:list",
            &Item::List(1, b"a".to_vec()),
        ))
        .await;
        run(save_item_commands(
            KeyType::ZSet,
            b"tr:z",
            Some(&Item::ZSet(b"m".to_vec())),
            b"n",
            b"7",
            false,
        )
        .unwrap())
        .await;
        assert!(save_item_commands(KeyType::ZSet, b"tr:z", None, b"n", b"x", false).is_err());
        let d = r.load(b"tr:user:1").await.unwrap();
        assert_eq!(
            d.value,
            KeyValue::Hash(vec![(b"first".to_vec(), b"Ann".to_vec())])
        );
        let d = r.load(b"tr:list").await.unwrap();
        assert_eq!(d.value, KeyValue::List(vec![b"z".to_vec(), b"b".to_vec()]));
        let d = r.load(b"tr:z").await.unwrap();
        assert_eq!(d.value, KeyValue::ZSet(vec![(b"n".to_vec(), 7.0)]));
        let d = r.load(b"tr:s").await.unwrap();
        if let KeyValue::Stream(e) = &d.value {
            run(delete_item_commands(b"tr:s", &Item::Stream(e[0].0.clone()))).await;
        }
        assert_eq!(r.load(b"tr:s").await.unwrap().len, 0);

        let v = r.exec(&["GET", "nope"]).await.unwrap();
        assert_eq!(format_reply(&v), "(nil)");
        assert!(r.exec(&["NOTACOMMAND"]).await.is_err());
        r.exec(&["FLUSHDB"]).await.unwrap();
    }
}
