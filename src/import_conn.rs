//! Reads the connections saved by other database clients: DBeaver's
//! `data-sources.json` and TablePlus's `Connections.plist`.

use std::path::{Path, PathBuf};

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use anyhow::{bail, Context, Result};
use serde_json::Value;

use crate::config::{ConnectionConfig, Engine, SafeMode, SslMode, Tag};
use crate::ssh::{SshAuth, SshConfig};

/// What a file held.
#[derive(Debug, Default)]
pub struct Found {
    pub app: &'static str,
    pub connections: Vec<ConnectionConfig>,
    /// Connections that cannot be taken over, and why.
    pub skipped: Vec<(String, String)>,
    /// Passwords the file has but that could not be read, and the like.
    pub notes: Vec<String>,
}

/// The files the two apps keep on this computer, if they are there.
pub fn known_files() -> Vec<PathBuf> {
    let Some(dirs) = directories::BaseDirs::new() else {
        return Vec::new();
    };
    let (home, data) = (dirs.home_dir(), dirs.data_dir());
    let dbeaver = "DBeaverData/workspace6/General/.dbeaver/data-sources.json";
    let tableplus = "Library/Application Support";
    [
        home.join("Library").join(dbeaver),
        data.join(dbeaver),
        home.join(".var/app/io.dbeaver.DBeaverCommunity/data")
            .join(dbeaver),
        home.join("snap/dbeaver-ce/current/.local/share")
            .join(dbeaver),
        home.join(tableplus)
            .join("com.tinyapp.TablePlus/Data/Connections.plist"),
        home.join(tableplus)
            .join("com.tinyapp.TablePlus-setapp/Data/Connections.plist"),
    ]
    .into_iter()
    .filter(|p| p.is_file())
    .collect()
}

/// Reads a file of either app, telling them apart by what is in it.
pub fn read(path: &Path) -> Result<Found> {
    let bytes =
        std::fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
    let beside = |name: &str| std::fs::read(path.with_file_name(name)).ok();
    if bytes.starts_with(b"bplist") || bytes.trim_ascii_start().starts_with(b"<") {
        return tableplus(&bytes, beside("ConnectionGroups.plist").as_deref());
    }
    if bytes.trim_ascii_start().starts_with(b"{") || bytes.starts_with(b"\xEF\xBB\xBF{") {
        return dbeaver(&bytes, beside("credentials-config.json").as_deref());
    }
    if path.extension().is_some_and(|e| e == "tableplusconnection") {
        bail!(
            "This TablePlus export is encrypted. On the Mac that has TablePlus, choose its \
             Connections.plist instead (Library/Application Support/com.tinyapp.TablePlus/Data)."
        );
    }
    bail!("This is not a connections file of DBeaver (data-sources.json) or TablePlus (Connections.plist).")
}

/// Whether two connections point at the same place as the same user.
pub fn same_target(a: &ConnectionConfig, b: &ConnectionConfig) -> bool {
    let place = |c: &ConnectionConfig| {
        (
            c.engine(),
            c.host.trim().to_lowercase(),
            c.port,
            c.user.trim().to_string(),
            c.database.trim().to_string(),
            c.ssh.enabled.then(|| c.ssh.host.trim().to_lowercase()),
        )
    };
    place(a) == place(b)
}

fn tag(name: &str) -> Tag {
    let n = name.to_lowercase();
    if n.contains("prod") {
        Tag::Production
    } else if n.contains("stag") {
        Tag::Staging
    } else if n.contains("test") {
        Tag::Testing
    } else if n.contains("dev") {
        Tag::Development
    } else {
        Tag::Local
    }
}

/// A connection with nothing filled in, not even the engine's defaults:
/// a user the other app did not store should show as missing.
fn blank(engine: Engine, name: &str) -> ConnectionConfig {
    ConnectionConfig {
        name: name.trim().to_string(),
        user: String::new(),
        database: String::new(),
        ..ConnectionConfig::for_engine(engine)
    }
}

/// Puts the host in, unless the engine is reached in another way.
fn place(c: &mut ConnectionConfig, host: &str, port: Option<u16>) {
    let host = host.trim();
    if !host.is_empty() {
        // The app connects to IPv4 for its own default.
        c.host = host.to_string();
    }
    if let Some(p) = port.filter(|p| *p != 0) {
        c.port = p;
    }
}

// ---- DBeaver -----------------------------------------------------------

/// DBeaver keeps passwords in a file encrypted with this key, which is the
/// same for everyone and part of its public source code.
const DBEAVER_KEY: [u8; 16] = [
    0xba, 0xbb, 0x4a, 0x9f, 0x77, 0x4a, 0xb8, 0x53, 0xc9, 0x6c, 0x2d, 0x65, 0x3d, 0xfe, 0x54, 0x4a,
];

fn dbeaver_credentials(file: &[u8]) -> Option<Value> {
    // The first block is the initialization vector.
    let (iv, body) = file.split_at_checked(16)?;
    let mut body = body.to_vec();
    let text = cbc::Decryptor::<aes::Aes128>::new_from_slices(&DBEAVER_KEY, iv)
        .ok()?
        .decrypt_padded_mut::<Pkcs7>(&mut body)
        .ok()?;
    serde_json::from_slice(text).ok()
}

fn dbeaver_engine(provider: &str, driver: &str) -> Option<Engine> {
    let d = driver.to_lowercase();
    let has = |s: &str| d.contains(s);
    Some(match provider.to_lowercase().as_str() {
        _ if has("cockroach") => Engine::CockroachDb,
        _ if has("redshift") => Engine::Redshift,
        _ if has("greenplum") => Engine::Greenplum,
        _ if has("mariadb") => Engine::MariaDb,
        _ if has("singlestore") || has("memsql") => Engine::SingleStore,
        _ if has("libsql") => Engine::LibSql,
        _ if has("duckdb") => Engine::DuckDb,
        _ if has("clickhouse") => Engine::ClickHouse,
        _ if has("snowflake") => Engine::Snowflake,
        _ if has("sqlite") => Engine::Sqlite,
        _ if has("mongo") => Engine::MongoDb,
        _ if has("redis") => Engine::Redis,
        "postgresql" if has("postgres") => Engine::Postgres,
        "mysql" if has("mysql") => Engine::MySql,
        "sqlserver" | "mssql" if !has("sybase") && !has("babelfish") => Engine::SqlServer,
        _ => return None,
    })
}

fn dbeaver(file: &[u8], credentials: Option<&[u8]>) -> Result<Found> {
    let v: Value = serde_json::from_slice(file.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(file))
        .context("this is not a valid JSON file")?;
    let list = v
        .get("connections")
        .and_then(Value::as_object)
        .context("there are no DBeaver connections in this file")?;
    let mut found = Found {
        app: "DBeaver",
        ..Default::default()
    };
    let secrets = credentials.and_then(dbeaver_credentials);
    if credentials.is_some() && secrets.is_none() {
        found
            .notes
            .push("DBeaver's passwords could not be read, so they are left empty.".into());
    } else if credentials.is_none() {
        found.notes.push(
            "There is no credentials-config.json beside this file, so users and passwords may be missing."
                .into(),
        );
    }
    for (id, c) in list {
        let text = |v: Option<&Value>| match v {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        let name = text(c.get("name"));
        let (provider, driver) = (text(c.get("provider")), text(c.get("driver")));
        let Some(engine) = dbeaver_engine(&provider, &driver) else {
            found
                .skipped
                .push((name, format!("{provider} is not supported")));
            continue;
        };
        let empty = Value::Null;
        let conf = c.get("configuration").unwrap_or(&empty);
        let get = |k: &str| text(conf.get(k));
        let secret =
            |part: &str, k: &str| text(secrets.as_ref().and_then(|s| s.get(id)?.get(part)?.get(k)));
        let mut out = blank(engine, &name);
        let url = get("url");
        let by_url = get("configurationType") == "URL" || get("host").is_empty();
        if engine.is_file_based() {
            out.database = get("database");
            if out.database.is_empty() {
                out.database = url.splitn(3, ':').nth(2).unwrap_or_default().to_string();
            }
        } else if engine == Engine::LibSql {
            out.host = url
                .strip_prefix("jdbc:dbeaver:libsql:")
                .unwrap_or(&url)
                .to_string();
        } else {
            let mut place_ = (get("host"), get("port"), get("database"));
            if by_url {
                if let Some(p) = jdbc_url(&url) {
                    place_ = p;
                }
            }
            place(&mut out, &place_.0, place_.1.parse().ok());
            out.database = place_.2;
        }
        out.user = [secret("#connection", "user"), get("user")]
            .into_iter()
            .find(|u| !u.is_empty())
            .unwrap_or_default();
        out.password = secret("#connection", "password");
        out.group = text(c.get("folder"));
        out.tag = tag(&get("type"));
        if c.get("read-only").and_then(Value::as_bool) == Some(true) {
            out.safe_mode = SafeMode::ReadOnly;
        }
        for (hid, h) in conf
            .get("handlers")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if h.get("enabled").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let prop = |k: &str| text(h.get("properties").and_then(|p| p.get(k)));
            let part = format!("network/{hid}");
            if hid == "ssh_tunnel" {
                let key = prop("authType") == "PUBLIC_KEY";
                let pass = secret(&part, "password");
                let user = [secret(&part, "user"), text(h.get("user"))]
                    .into_iter()
                    .find(|u| !u.is_empty())
                    .unwrap_or_default();
                out.ssh = SshConfig {
                    enabled: true,
                    host: prop("host"),
                    port: prop("port").parse().unwrap_or(22),
                    user,
                    auth: if key {
                        SshAuth::PrivateKey
                    } else {
                        SshAuth::Password
                    },
                    password: if key { String::new() } else { pass.clone() },
                    key_path: if key { prop("keyPath") } else { String::new() },
                    key_passphrase: if key { pass } else { String::new() },
                };
                if prop("jumpServer.count").parse::<u32>().unwrap_or(0) > 0 {
                    found.notes.push(format!(
                        "{} goes through several SSH servers in DBeaver; only the last was taken over.",
                        out.display_name()
                    ));
                }
            } else if hid.contains("ssl") && out.uses_ssl_mode() {
                out.ssl_mode = match prop("ssl.sslMode")
                    .or_else_empty(|| prop("sslMode"))
                    .as_str()
                {
                    "disable" => SslMode::Disable,
                    "allow" | "prefer" => SslMode::Prefer,
                    "verify-ca" => SslMode::VerifyCa,
                    "verify-full" => SslMode::VerifyFull,
                    _ => SslMode::Require,
                };
                out.ssl_ca = prop("ssl.ca.cert").or_else_empty(|| prop("sslRootCert"));
            }
        }
        found.connections.push(out);
    }
    Ok(found)
}

trait OrElseEmpty {
    fn or_else_empty(self, f: impl FnOnce() -> String) -> String;
}

impl OrElseEmpty for String {
    fn or_else_empty(self, f: impl FnOnce() -> String) -> String {
        if self.is_empty() {
            f()
        } else {
            self
        }
    }
}

/// Host, port and database of `jdbc:kind://host:port/database?...` and of
/// SQL Server's `jdbc:sqlserver://host:port;databaseName=name`.
fn jdbc_url(url: &str) -> Option<(String, String, String)> {
    let rest = url.split_once("://")?.1;
    let end = rest.find(['/', ';', '?']).unwrap_or(rest.len());
    let (server, tail) = rest.split_at(end);
    let server = server.rsplit('@').next().unwrap_or(server);
    let (host, port) = match server.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p),
        _ => (server, ""),
    };
    let database = if let Some(path) = tail.strip_prefix('/') {
        path.split(['?', ';'])
            .next()
            .unwrap_or_default()
            .to_string()
    } else {
        tail.split(';')
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| k.eq_ignore_ascii_case("databaseName"))
            .map(|(_, v)| v.to_string())
            .unwrap_or_default()
    };
    Some((host.to_string(), port.to_string(), database))
}

// ---- TablePlus ---------------------------------------------------------

fn tableplus_engine(driver: &str) -> Option<Engine> {
    let d: String = driver
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    Some(match d.as_str() {
        "postgresql" | "postgres" => Engine::Postgres,
        "mysql" => Engine::MySql,
        "mariadb" => Engine::MariaDb,
        "microsoftsqlserver" | "sqlserver" | "mssql" => Engine::SqlServer,
        "sqlite" => Engine::Sqlite,
        "duckdb" => Engine::DuckDb,
        "clickhouse" => Engine::ClickHouse,
        "cockroach" | "cockroachdb" => Engine::CockroachDb,
        "redshift" | "amazonredshift" => Engine::Redshift,
        "greenplum" => Engine::Greenplum,
        "redis" => Engine::Redis,
        "mongo" | "mongodb" => Engine::MongoDb,
        "libsql" => Engine::LibSql,
        "snowflake" => Engine::Snowflake,
        "cloudflared1" => Engine::CloudflareD1,
        _ => return None,
    })
}

fn tableplus(file: &[u8], groups: Option<&[u8]>) -> Result<Found> {
    let parse = |b: &[u8]| plist::Value::from_reader(std::io::Cursor::new(b.to_vec()));
    let v = parse(file).context("this is not a valid property list")?;
    let list = v
        .as_array()
        .context("there are no TablePlus connections in this file")?;
    let text = |d: &plist::Dictionary, k: &str| match d.get(k) {
        Some(plist::Value::String(s)) => s.trim().to_string(),
        Some(plist::Value::Integer(i)) => i.to_string(),
        _ => String::new(),
    };
    let yes = |d: &plist::Dictionary, k: &str| match d.get(k) {
        Some(plist::Value::Boolean(b)) => *b,
        Some(plist::Value::Integer(i)) => i.as_signed() == Some(1),
        _ => false,
    };
    let names: std::collections::HashMap<String, String> = groups
        .and_then(|g| parse(g).ok())
        .and_then(|g| g.into_array())
        .into_iter()
        .flatten()
        .filter_map(|g| {
            let d = g.into_dictionary()?;
            Some((text(&d, "ID"), text(&d, "Name")))
        })
        .collect();
    let mut found = Found {
        app: "TablePlus",
        ..Default::default()
    };
    for d in list.iter().filter_map(plist::Value::as_dictionary) {
        let name = text(d, "ConnectionName");
        let driver = text(d, "Driver");
        if driver.is_empty() {
            continue;
        }
        let Some(engine) = tableplus_engine(&driver) else {
            found
                .skipped
                .push((name, format!("{driver} is not supported")));
            continue;
        };
        let mut out = blank(engine, &name);
        if engine.is_file_based() {
            out.database = text(d, "DatabasePath");
        } else {
            place(
                &mut out,
                &text(d, "DatabaseHost"),
                text(d, "DatabasePort").parse().ok(),
            );
            out.database = text(d, "DatabaseName");
        }
        out.user = text(d, "DatabaseUser");
        out.group = names.get(&text(d, "GroupID")).cloned().unwrap_or_default();
        out.tag = tag(&text(d, "Enviroment"));
        // The number is a place in the menu of each driver's form.
        out.ssl_mode = match (engine, text(d, "tLSMode").as_str()) {
            (Engine::MySql, "1") => SslMode::Disable,
            (Engine::MySql, "2") => SslMode::Require,
            (Engine::MySql, "3") => SslMode::VerifyCa,
            (Engine::MySql, "4") => SslMode::VerifyFull,
            (Engine::MariaDb, "1") => SslMode::Require,
            (Engine::MariaDb, "2") => SslMode::VerifyFull,
            (Engine::Postgres | Engine::CockroachDb | Engine::Redshift, "1") => SslMode::Disable,
            (Engine::Postgres | Engine::CockroachDb | Engine::Redshift, "2") => SslMode::Require,
            (Engine::Postgres | Engine::CockroachDb | Engine::Redshift, "4") => SslMode::VerifyCa,
            (Engine::Postgres | Engine::CockroachDb | Engine::Redshift, "5") => SslMode::VerifyFull,
            _ => SslMode::Prefer,
        };
        if yes(d, "isOverSSH") && engine.is_server() {
            let key = yes(d, "isUsePrivateKey");
            out.ssh = SshConfig {
                enabled: true,
                host: text(d, "ServerAddress"),
                port: text(d, "ServerPort").parse().unwrap_or(22),
                user: text(d, "ServerUser"),
                auth: if key {
                    SshAuth::PrivateKey
                } else {
                    SshAuth::Password
                },
                key_path: if key {
                    // A bare name is a key in the usual folder.
                    let k = text(d, "ServerPrivateKeyName");
                    if k.is_empty() || k.contains('/') {
                        k
                    } else {
                        format!("~/.ssh/{k}")
                    }
                } else {
                    String::new()
                },
                ..Default::default()
            };
        }
        found.connections.push(out);
    }
    if !found.connections.is_empty() {
        found.notes.push(
            "TablePlus keeps passwords in the macOS Keychain, so they are not in this file: type them in once."
                .into(),
        );
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncryptMut;

    const SOURCES: &str = r##"{"folders": {"Shop": {}}, "connections": {
      "pg-1": {"provider": "postgresql", "driver": "postgres-jdbc", "name": "Orders", "folder": "Shop",
        "read-only": true, "configuration": {"host": "db.example.com", "port": "5433", "database": "app",
        "url": "jdbc:postgresql://db.example.com:5433/app", "configurationType": "MANUAL", "type": "prod",
        "handlers": {
          "ssh_tunnel": {"type": "TUNNEL", "enabled": true, "properties": {"host": "jump.example.com",
            "port": 2222, "authType": "PUBLIC_KEY", "keyPath": "/k/id"}},
          "postgre_ssl": {"type": "CONFIG", "enabled": true, "properties": {"ssl.ca.cert": "/k/ca.pem",
            "sslMode": "verify-ca"}}}}},
      "my-1": {"provider": "mysql", "driver": "mariaDB", "name": "", "configuration": {
        "url": "jdbc:mariadb://10.0.0.5:3307/shop?x=1", "configurationType": "URL", "type": "dev",
        "handlers": {"ssh_tunnel": {"enabled": false, "properties": {"host": "x"}}}}},
      "ms-1": {"provider": "sqlserver", "driver": "microsoft", "name": "MS", "configuration": {
        "url": "jdbc:sqlserver://ms.example.com:1444;databaseName=crm;encrypt=true"}},
      "lt-1": {"provider": "sqlite", "driver": "sqlite_jdbc", "name": "File", "configuration": {
        "database": "/data/a.db", "url": "jdbc:sqlite:/data/a.db"}},
      "or-1": {"provider": "oracle", "driver": "oracle_thin", "name": "Old", "configuration": {}}}}"##;

    fn encrypted(text: &str) -> Vec<u8> {
        let iv = [7u8; 16];
        let mut buf = text.as_bytes().to_vec();
        let len = buf.len();
        buf.resize(len + 16, 0);
        let body = cbc::Encryptor::<aes::Aes128>::new_from_slices(&DBEAVER_KEY, &iv)
            .unwrap()
            .encrypt_padded_mut::<Pkcs7>(&mut buf, len)
            .unwrap();
        [&iv[..], body].concat()
    }

    #[test]
    fn dbeaver_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data-sources.json");
        std::fs::write(&path, SOURCES).unwrap();
        std::fs::write(
            dir.path().join("credentials-config.json"),
            encrypted(
                r##"{"pg-1": {"#connection": {"user": "ann", "password": "p w"},
                "network/ssh_tunnel": {"user": "deploy", "password": "phrase"}},
                "my-1": {"#connection": {"user": "root"}}}"##,
            ),
        )
        .unwrap();
        let f = read(&path).unwrap();
        assert_eq!((f.app, f.connections.len()), ("DBeaver", 4));
        assert_eq!(f.skipped.len(), 1);
        assert_eq!(f.skipped[0].0, "Old");
        assert!(f.notes.is_empty(), "{:?}", f.notes);
        let by = |n: &str| f.connections.iter().find(|c| c.name == n).unwrap();

        let pg = by("Orders");
        assert_eq!(pg.engine(), Engine::Postgres);
        assert_eq!((pg.host.as_str(), pg.port), ("db.example.com", 5433));
        assert_eq!((pg.user.as_str(), pg.password.as_str()), ("ann", "p w"));
        assert_eq!((pg.group.as_str(), pg.tag), ("Shop", Tag::Production));
        assert_eq!(pg.safe_mode, SafeMode::ReadOnly);
        assert_eq!(pg.ssl_mode, SslMode::VerifyCa);
        assert_eq!(pg.ssl_ca, "/k/ca.pem");
        assert!(pg.ssh.enabled && pg.ssh.auth == SshAuth::PrivateKey);
        assert_eq!((pg.ssh.user.as_str(), pg.ssh.port), ("deploy", 2222));
        assert_eq!(pg.ssh.key_passphrase, "phrase");
        assert_eq!(pg.validate(), Ok(()));

        let my = by("");
        assert_eq!(my.engine(), Engine::MariaDb);
        assert_eq!(
            (my.host.as_str(), my.port, my.database.as_str()),
            ("10.0.0.5", 3307, "shop")
        );
        assert!(!my.ssh.enabled);
        let ms = by("MS");
        assert_eq!(
            (ms.host.as_str(), ms.port, ms.database.as_str()),
            ("ms.example.com", 1444, "crm")
        );
        assert_eq!(by("File").database, "/data/a.db");
        assert!(same_target(pg, &pg.clone()) && !same_target(pg, my));
    }

    #[test]
    fn dbeaver_without_passwords() {
        let f = dbeaver(SOURCES.as_bytes(), None).unwrap();
        assert_eq!(f.notes.len(), 1);
        assert!(f.connections.iter().all(|c| c.password.is_empty()));
        let f = dbeaver(SOURCES.as_bytes(), Some(b"some other encryption....")).unwrap();
        assert!(f.notes[0].contains("could not be read"));
    }

    fn connections() -> plist::Value {
        let entry = |pairs: Vec<(&str, plist::Value)>| {
            let mut d = plist::Dictionary::new();
            for (k, v) in pairs {
                d.insert(k.to_string(), v);
            }
            plist::Value::Dictionary(d)
        };
        plist::Value::Array(vec![
            entry(vec![
                ("ConnectionName", "Main".into()),
                ("Driver", "PostgreSQL".into()),
                ("DatabaseHost", "db.example.com".into()),
                ("DatabasePort", "5433".into()),
                ("DatabaseUser", "ann".into()),
                ("DatabaseName", "app".into()),
                ("Enviroment", "production".into()),
                ("GroupID", "g1".into()),
                ("tLSMode", 2.into()),
                ("isOverSSH", true.into()),
                ("ServerAddress", "jump.example.com".into()),
                ("ServerPort", "2222".into()),
                ("ServerUser", "deploy".into()),
                ("isUsePrivateKey", true.into()),
                ("ServerPrivateKeyName", "id_rsa".into()),
            ]),
            entry(vec![
                ("ConnectionName", "Local".into()),
                ("Driver", "SQLite".into()),
                ("DatabasePath", "/data/a.db".into()),
            ]),
            entry(vec![
                ("ConnectionName", "Other".into()),
                ("Driver", "Cassandra".into()),
            ]),
        ])
    }

    #[test]
    fn tableplus_files() {
        let mut xml = Vec::new();
        connections().to_writer_xml(&mut xml).unwrap();
        let mut binary = Vec::new();
        connections().to_writer_binary(&mut binary).unwrap();
        let groups = br#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><array><dict>
            <key>ID</key><string>g1</string><key>Name</key><string>Shop</string></dict></array></plist>"#;
        for file in [xml, binary] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("Connections.plist");
            std::fs::write(&path, file).unwrap();
            std::fs::write(dir.path().join("ConnectionGroups.plist"), groups).unwrap();
            let f = read(&path).unwrap();
            assert_eq!((f.app, f.connections.len()), ("TablePlus", 2));
            assert_eq!(f.skipped[0].1, "Cassandra is not supported");
            let c = &f.connections[0];
            assert_eq!((c.host.as_str(), c.port), ("db.example.com", 5433));
            assert_eq!((c.group.as_str(), c.tag), ("Shop", Tag::Production));
            assert_eq!(c.ssl_mode, SslMode::Require);
            assert_eq!(c.ssh.key_path, "~/.ssh/id_rsa");
            assert_eq!(c.validate(), Ok(()));
            assert_eq!(f.connections[1].database, "/data/a.db");
        }
    }

    #[test]
    fn other_files() {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in [
            ("a.txt", "hello"),
            ("a.json", "{\"a\": 1}"),
            ("a.json", "{broken"),
            ("a.plist", "<plist version=\"1.0\"><dict/></plist>"),
            ("a.tableplusconnection", "\u{3}\u{1}xx"),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            assert!(read(&path).is_err(), "{name} {body}");
        }
    }
}
