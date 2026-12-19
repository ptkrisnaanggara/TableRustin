//! MongoDB: collections, documents, indexes and a small shell.
//!
//! Documents are shown and edited in mongosh-like syntax: unquoted keys,
//! `ObjectId("…")`, `ISODate("…")`, `NumberLong(…)` and so on. [`parse_value`]
//! reads that syntax back, keeping each value's BSON type.

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use mongodb::bson::{
    doc, oid::ObjectId, spec::BinarySubtype, Binary, Bson, DateTime, Decimal128, Document, Regex,
    Timestamp,
};
use mongodb::options::{ClientOptions, Credential, ServerAddress, Tls, TlsOptions};
use mongodb::{Client, IndexModel};

use crate::config::ConnectionConfig;

/// How many documents a page or a shell result holds at most.
pub const PAGE_LIMIT: u64 = 100;
const SHELL_LIMIT: usize = 1000;

pub struct Mongo {
    client: Client,
    _tunnel: Option<crate::ssh::Tunnel>,
    /// The database the connection opened.
    pub database: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CollectionInfo {
    pub name: String,
    /// "collection", "view" or "timeseries".
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IndexInfo {
    pub name: String,
    pub keys: Document,
    pub unique: bool,
}

/// What a shell command returned.
#[derive(Clone, Debug, Default)]
pub struct ShellOutput {
    pub docs: Vec<Document>,
    /// A summary such as "Inserted 1 document.".
    pub message: String,
}

/// One page of a collection.
#[derive(Clone, Debug)]
pub struct FindOptions {
    pub filter: Document,
    pub sort: Option<Document>,
    pub skip: u64,
    pub limit: u64,
}

impl Mongo {
    pub async fn connect(cfg: &ConnectionConfig) -> Result<Self> {
        crate::init_tls();
        cfg.validate().map_err(|e| anyhow!(e))?;
        let uri = crate::config::is_mongo_uri(&cfg.host);
        let tunnel = if cfg.ssh.enabled {
            // With a URI, tunnel to its first host.
            let (host, port) = if uri {
                let opts = ClientOptions::parse(cfg.host.trim()).await?;
                match opts.hosts.first() {
                    Some(ServerAddress::Tcp { host, port }) => {
                        (host.clone(), port.unwrap_or(27017))
                    }
                    _ => bail!("The URI has no host to tunnel to."),
                }
            } else {
                (cfg.host.trim().to_string(), cfg.port)
            };
            let known_hosts = crate::config::ConnectionStore::known_hosts_path();
            Some(crate::ssh::open(&cfg.ssh, &host, port, &known_hosts).await?)
        } else {
            None
        };
        let mut opts = if uri {
            ClientOptions::parse(cfg.host.trim())
                .await
                .map_err(|e| anyhow!("The connection string is not valid: {e}"))?
        } else {
            ClientOptions::default()
        };
        if !uri || tunnel.is_some() {
            let port = tunnel.as_ref().map(|t| t.local_port).unwrap_or(cfg.port);
            let host = if tunnel.is_some() {
                "127.0.0.1".to_string()
            } else {
                cfg.host.trim().to_string()
            };
            opts.hosts = vec![ServerAddress::Tcp {
                host,
                port: Some(port),
            }];
        }
        if tunnel.is_some() {
            // The replica set's members are not reachable through one tunnel.
            opts.direct_connection = Some(true);
            opts.repl_set_name = None;
        }
        if !cfg.user.trim().is_empty() {
            let source = opts
                .credential
                .as_ref()
                .and_then(|c| c.source.clone())
                .unwrap_or_else(|| "admin".into());
            opts.credential = Some(
                Credential::builder()
                    .username(cfg.user.trim().to_string())
                    .password(cfg.password.clone())
                    .source(source)
                    .build(),
            );
        }
        if cfg.https {
            let mut tls = TlsOptions::default();
            if cfg.trust_server_cert || tunnel.is_some() {
                tls.allow_invalid_certificates = Some(true);
            }
            opts.tls = Some(Tls::Enabled(tls));
        }
        opts.app_name = Some("TableRustin".into());
        opts.server_selection_timeout = Some(Duration::from_secs(10));
        opts.connect_timeout = Some(Duration::from_secs(10));
        let database = if cfg.database.trim().is_empty() {
            opts.default_database
                .clone()
                .unwrap_or_else(|| "test".into())
        } else {
            cfg.database.trim().to_string()
        };
        let client = Client::with_options(opts)?;
        // Fails fast on a wrong host or password instead of at first use.
        client
            .database(&database)
            .run_command(doc! { "ping": 1 })
            .await
            .map_err(|e| anyhow!(friendly_error(&e)))?;
        Ok(Self {
            client,
            _tunnel: tunnel,
            database,
        })
    }

    fn db(&self, name: &str) -> mongodb::Database {
        self.client.database(name)
    }

    pub async fn server_version(&self) -> Result<String> {
        let info = self
            .db(&self.database)
            .run_command(doc! { "buildInfo": 1 })
            .await?;
        Ok(format!(
            "MongoDB {}",
            info.get_str("version").unwrap_or_default()
        ))
    }

    /// Database names. Users without the listDatabases right get only
    /// the database they connected to.
    pub async fn databases(&self) -> Result<Vec<String>> {
        match self
            .client
            .list_database_names()
            .authorized_databases(true)
            .await
        {
            Ok(mut names) => {
                if !names.contains(&self.database) {
                    names.push(self.database.clone());
                }
                names.sort();
                Ok(names)
            }
            Err(_) => Ok(vec![self.database.clone()]),
        }
    }

    pub async fn collections(&self, db: &str) -> Result<Vec<CollectionInfo>> {
        let mut cursor = self.db(db).list_collections().await?;
        let mut out = Vec::new();
        while cursor.advance().await? {
            let spec = cursor.deserialize_current()?;
            let kind = match spec.collection_type {
                mongodb::results::CollectionType::View => "view",
                mongodb::results::CollectionType::Timeseries => "timeseries",
                _ => "collection",
            };
            if spec.name.starts_with("system.") {
                continue;
            }
            out.push(CollectionInfo {
                name: spec.name,
                kind: kind.into(),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn coll(&self, db: &str, name: &str) -> mongodb::Collection<Document> {
        self.db(db).collection(name)
    }

    /// One page of documents, and the number matching the filter.
    pub async fn find(
        &self,
        db: &str,
        coll: &str,
        opts: &FindOptions,
    ) -> Result<(Vec<Document>, u64)> {
        let c = self.coll(db, coll);
        let mut find = c
            .find(opts.filter.clone())
            .skip(opts.skip)
            .limit(opts.limit as i64);
        if let Some(s) = &opts.sort {
            find = find.sort(s.clone());
        }
        let mut cursor = find.await?;
        let mut docs = Vec::new();
        while cursor.advance().await? {
            docs.push(cursor.deserialize_current()?);
        }
        let total = if opts.filter.is_empty() {
            match c.estimated_document_count().await {
                Ok(n) => n,
                Err(_) => c.count_documents(doc! {}).await?,
            }
        } else {
            c.count_documents(opts.filter.clone()).await?
        };
        Ok((docs, total))
    }

    /// Replaces the document with the same `_id`.
    pub async fn replace(&self, db: &str, coll: &str, id: &Bson, new: Document) -> Result<()> {
        if new.get("_id").is_some_and(|n| n != id) {
            bail!("The _id of a document cannot be changed. Insert a copy and delete the old one instead.");
        }
        let r = self
            .coll(db, coll)
            .replace_one(doc! { "_id": id.clone() }, new)
            .await?;
        if r.matched_count == 0 {
            bail!("The document no longer exists.");
        }
        Ok(())
    }

    /// Inserts a document and returns its `_id`.
    pub async fn insert(&self, db: &str, coll: &str, new: Document) -> Result<Bson> {
        Ok(self.coll(db, coll).insert_one(new).await?.inserted_id)
    }

    pub async fn delete(&self, db: &str, coll: &str, ids: &[Bson]) -> Result<u64> {
        let r = self
            .coll(db, coll)
            .delete_many(doc! { "_id": { "$in": ids.to_vec() } })
            .await?;
        Ok(r.deleted_count)
    }

    pub async fn indexes(&self, db: &str, coll: &str) -> Result<Vec<IndexInfo>> {
        let mut cursor = self.coll(db, coll).list_indexes().await?;
        let mut out = Vec::new();
        while cursor.advance().await? {
            let m: IndexModel = cursor.deserialize_current()?;
            let o = m.options.unwrap_or_default();
            out.push(IndexInfo {
                name: o.name.unwrap_or_default(),
                keys: m.keys,
                unique: o.unique.unwrap_or(false),
            });
        }
        Ok(out)
    }

    pub async fn create_index(
        &self,
        db: &str,
        coll: &str,
        keys: Document,
        name: Option<String>,
        unique: bool,
    ) -> Result<String> {
        if keys.is_empty() {
            bail!("Give at least one field, such as {{ email: 1 }}.");
        }
        let options = mongodb::options::IndexOptions::builder()
            .name(name.filter(|n| !n.trim().is_empty()))
            .unique(unique.then_some(true))
            .build();
        let model = IndexModel::builder().keys(keys).options(options).build();
        Ok(self.coll(db, coll).create_index(model).await?.index_name)
    }

    pub async fn drop_index(&self, db: &str, coll: &str, name: &str) -> Result<()> {
        if name == "_id_" {
            bail!("The _id index cannot be dropped.");
        }
        Ok(self.coll(db, coll).drop_index(name).await?)
    }

    pub async fn create_collection(&self, db: &str, name: &str) -> Result<()> {
        if name.trim().is_empty() {
            bail!("Give the collection a name.");
        }
        Ok(self.db(db).create_collection(name.trim()).await?)
    }

    pub async fn drop_collection(&self, db: &str, name: &str) -> Result<()> {
        Ok(self.coll(db, name).drop().await?)
    }

    pub async fn rename_collection(&self, db: &str, from: &str, to: &str) -> Result<()> {
        if to.trim().is_empty() {
            bail!("Give the collection a name.");
        }
        self.client
            .database("admin")
            .run_command(doc! {
                "renameCollection": format!("{db}.{from}"),
                "to": format!("{db}.{}", to.trim()),
            })
            .await?;
        Ok(())
    }

    /// Runs a mongosh-style command, such as
    /// `db.users.find({ age: { $gt: 30 } }).sort({ name: 1 }).limit(5)`.
    pub async fn shell(&self, db: &str, text: &str) -> Result<ShellOutput> {
        let call = parse_shell(text)?;
        self.run_call(db, call).await
    }

    async fn run_call(&self, db_name: &str, call: ShellCall) -> Result<ShellOutput> {
        let db = self.db(db_name);
        let one = |docs: Vec<Document>| ShellOutput {
            message: format!("{} document{}", docs.len(), plural(docs.len())),
            docs,
        };
        let msg = |m: String| ShellOutput {
            docs: Vec::new(),
            message: m,
        };
        let Some(coll_name) = call.collection.clone() else {
            let mut args = call.method.args.clone().into_iter();
            return match call.method.name.as_str() {
                "runCommand" | "adminCommand" => {
                    let d = as_doc(args.next(), "a command document")?;
                    let target = if call.method.name == "adminCommand" {
                        self.db("admin")
                    } else {
                        db
                    };
                    Ok(one(vec![target.run_command(d).await?]))
                }
                "getCollectionNames" => {
                    let names = self.collections(db_name).await?;
                    Ok(one(names.into_iter().map(|c| doc! { "name": c.name, "type": c.kind }).collect()))
                }
                "createCollection" => {
                    let name = as_str(args.next(), "a collection name")?;
                    db.create_collection(&name).await?;
                    Ok(msg(format!("Created collection {name}.")))
                }
                "stats" => Ok(one(vec![db.run_command(doc! { "dbStats": 1 }).await?])),
                "dropDatabase" => {
                    db.drop().await?;
                    Ok(msg(format!("Dropped database {db_name}.")))
                }
                "show" => {
                    let what = as_str(args.next(), "")?;
                    match what.as_str() {
                        "dbs" | "databases" => Ok(one(
                            self.databases().await?.into_iter().map(|n| doc! { "name": n }).collect(),
                        )),
                        _ => {
                            let names = self.collections(db_name).await?;
                            Ok(one(names.into_iter().map(|c| doc! { "name": c.name, "type": c.kind }).collect()))
                        }
                    }
                }
                other => bail!("db.{other}() is not supported. Try db.collection.find(), db.runCommand() or db.getCollectionNames()."),
            };
        };
        let c = db.collection::<Document>(&coll_name);
        let mut args = call.method.args.clone().into_iter();
        let opt_doc = |v: Option<Bson>| -> Result<Document> {
            match v {
                None => Ok(Document::new()),
                Some(b) => as_doc(Some(b), "a document"),
            }
        };
        let chain = |name: &str| {
            call.chain
                .iter()
                .find(|m| m.name == name)
                .map(|m| m.args.clone())
        };
        for m in &call.chain {
            if !matches!(
                m.name.as_str(),
                "sort" | "limit" | "skip" | "projection" | "toArray" | "pretty" | "count"
            ) {
                bail!(
                    ".{}() is not supported after {}().",
                    m.name,
                    call.method.name
                );
            }
        }
        match call.method.name.as_str() {
            "find" | "findOne" => {
                let filter = opt_doc(args.next())?;
                let mut find = c.find(filter.clone());
                if let Some(p) = args.next() {
                    find = find.projection(as_doc(Some(p), "a projection")?);
                }
                if let Some(a) = chain("projection") {
                    find = find.projection(as_doc(a.into_iter().next(), "a projection")?);
                }
                if let Some(a) = chain("sort") {
                    find = find.sort(as_doc(a.into_iter().next(), "a sort document")?);
                }
                if let Some(a) = chain("skip") {
                    find = find.skip(as_int(a.into_iter().next(), "skip")? as u64);
                }
                let limit = if call.method.name == "findOne" {
                    1
                } else {
                    match chain("limit") {
                        Some(a) => as_int(a.into_iter().next(), "limit")?.clamp(0, SHELL_LIMIT as i64),
                        None => SHELL_LIMIT as i64,
                    }
                };
                if chain("count").is_some() {
                    let n = c.count_documents(filter).await?;
                    return Ok(msg(format!("{n}")));
                }
                let mut cursor = find.limit(limit).await?;
                let mut docs = Vec::new();
                while cursor.advance().await? {
                    docs.push(cursor.deserialize_current()?);
                }
                let mut out = one(docs);
                if out.docs.len() == SHELL_LIMIT {
                    out.message = format!("First {SHELL_LIMIT} documents; add .limit() or .skip() to see others.");
                }
                Ok(out)
            }
            "aggregate" => {
                let pipeline = match args.next() {
                    Some(Bson::Array(a)) => a
                        .into_iter()
                        .map(|s| as_doc(Some(s), "a pipeline stage"))
                        .collect::<Result<Vec<_>>>()?,
                    Some(Bson::Document(d)) => {
                        let mut v = vec![d];
                        for s in args.by_ref() {
                            v.push(as_doc(Some(s), "a pipeline stage")?);
                        }
                        v
                    }
                    None => Vec::new(),
                    _ => bail!("aggregate() takes an array of stages."),
                };
                let mut cursor = c.aggregate(pipeline).await?;
                let mut docs = Vec::new();
                while docs.len() < SHELL_LIMIT && cursor.advance().await? {
                    docs.push(cursor.deserialize_current()?);
                }
                Ok(one(docs))
            }
            "countDocuments" | "count" => {
                let n = c.count_documents(opt_doc(args.next())?).await?;
                Ok(msg(n.to_string()))
            }
            "estimatedDocumentCount" => Ok(msg(c.estimated_document_count().await?.to_string())),
            "distinct" => {
                let field = as_str(args.next(), "a field name")?;
                let values = c.distinct(&field, opt_doc(args.next())?).await?;
                Ok(one(values.into_iter().map(|v| doc! { field.clone(): v }).collect()))
            }
            "insertOne" => {
                let d = as_doc(args.next(), "a document")?;
                let id = c.insert_one(d).await?.inserted_id;
                Ok(msg(format!("Inserted 1 document with _id {}.", to_shell(&id, false))))
            }
            "insertMany" => {
                let docs = match args.next() {
                    Some(Bson::Array(a)) => a
                        .into_iter()
                        .map(|d| as_doc(Some(d), "a document"))
                        .collect::<Result<Vec<_>>>()?,
                    _ => bail!("insertMany() takes an array of documents."),
                };
                let n = c.insert_many(docs).await?.inserted_ids.len();
                Ok(msg(format!("Inserted {n} document{}.", plural(n))))
            }
            "updateOne" | "updateMany" => {
                let filter = as_doc(args.next(), "a filter")?;
                let update = args.next().ok_or_else(|| anyhow!("{}() needs a filter and an update.", call.method.name))?;
                let upsert = upsert_option(args.next())?;
                let r = match (call.method.name.as_str(), update) {
                    ("updateOne", Bson::Array(p)) => {
                        let p = p.into_iter().map(|s| as_doc(Some(s), "a pipeline stage")).collect::<Result<Vec<_>>>()?;
                        c.update_one(filter, p).upsert(upsert).await?
                    }
                    ("updateOne", u) => c.update_one(filter, as_doc(Some(u), "an update")?).upsert(upsert).await?,
                    (_, Bson::Array(p)) => {
                        let p = p.into_iter().map(|s| as_doc(Some(s), "a pipeline stage")).collect::<Result<Vec<_>>>()?;
                        c.update_many(filter, p).upsert(upsert).await?
                    }
                    (_, u) => c.update_many(filter, as_doc(Some(u), "an update")?).upsert(upsert).await?,
                };
                Ok(msg(update_message(r.matched_count, r.modified_count, r.upserted_id.is_some())))
            }
            "replaceOne" => {
                let filter = as_doc(args.next(), "a filter")?;
                let d = as_doc(args.next(), "a replacement document")?;
                let upsert = upsert_option(args.next())?;
                let r = c.replace_one(filter, d).upsert(upsert).await?;
                Ok(msg(update_message(r.matched_count, r.modified_count, r.upserted_id.is_some())))
            }
            "deleteOne" => {
                let n = c.delete_one(as_doc(args.next(), "a filter")?).await?.deleted_count;
                Ok(msg(format!("Deleted {n} document{}.", plural(n as usize))))
            }
            "deleteMany" => {
                let n = c.delete_many(as_doc(args.next(), "a filter (use {} for all)")?).await?.deleted_count;
                Ok(msg(format!("Deleted {n} document{}.", plural(n as usize))))
            }
            "getIndexes" => {
                let list = self.indexes(db_name, &coll_name).await?;
                Ok(one(
                    list.into_iter()
                        .map(|i| doc! { "name": i.name, "key": i.keys, "unique": i.unique })
                        .collect(),
                ))
            }
            "createIndex" => {
                let keys = as_doc(args.next(), "the index keys")?;
                let o = opt_doc(args.next())?;
                let name = o.get_str("name").ok().map(String::from);
                let unique = o.get_bool("unique").unwrap_or(false);
                let n = self.create_index(db_name, &coll_name, keys, name, unique).await?;
                Ok(msg(format!("Created index {n}.")))
            }
            "dropIndex" => {
                let name = as_str(args.next(), "an index name")?;
                self.drop_index(db_name, &coll_name, &name).await?;
                Ok(msg(format!("Dropped index {name}.")))
            }
            "drop" => {
                c.drop().await?;
                Ok(msg(format!("Dropped collection {coll_name}.")))
            }
            "stats" => Ok(one(vec![db.run_command(doc! { "collStats": coll_name }).await?])),
            other => bail!(
                "{other}() is not supported. Supported: find, findOne, aggregate, countDocuments, distinct, \
                 insertOne, insertMany, updateOne, updateMany, replaceOne, deleteOne, deleteMany, \
                 getIndexes, createIndex, dropIndex, drop."
            ),
        }
    }
}

fn update_message(matched: u64, modified: u64, upserted: bool) -> String {
    if upserted {
        return "Inserted 1 document (upsert).".into();
    }
    format!("Matched {matched}, modified {modified}.")
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

fn upsert_option(v: Option<Bson>) -> Result<bool> {
    match v {
        None => Ok(false),
        Some(b) => Ok(as_doc(Some(b), "an options document")?
            .get_bool("upsert")
            .unwrap_or(false)),
    }
}

fn as_doc(v: Option<Bson>, what: &str) -> Result<Document> {
    match v {
        Some(Bson::Document(d)) => Ok(d),
        Some(other) => bail!("Expected {what}, got {}.", to_shell(&other, false)),
        None => bail!("Missing {what}."),
    }
}

fn as_str(v: Option<Bson>, what: &str) -> Result<String> {
    match v {
        Some(Bson::String(s)) => Ok(s),
        _ => bail!("Expected {what} in quotes."),
    }
}

fn as_int(v: Option<Bson>, what: &str) -> Result<i64> {
    match v {
        Some(Bson::Int32(i)) => Ok(i64::from(i)),
        Some(Bson::Int64(i)) => Ok(i),
        Some(Bson::Double(d)) if d.fract() == 0.0 => Ok(d as i64),
        _ => bail!("{what}() takes a whole number."),
    }
}

/// Whether a shell command only reads, for the connection's safe mode.
pub fn is_read_only(text: &str) -> bool {
    let Ok(call) = parse_shell(text) else {
        return true;
    };
    let name = call.method.name.as_str();
    if call.collection.is_none() {
        return match name {
            "runCommand" | "adminCommand" => {
                const READ: &[&str] = &[
                    "ping",
                    "buildInfo",
                    "buildinfo",
                    "serverStatus",
                    "dbStats",
                    "collStats",
                    "listCollections",
                    "listIndexes",
                    "listDatabases",
                    "count",
                    "find",
                    "distinct",
                    "hello",
                    "isMaster",
                    "ismaster",
                    "connectionStatus",
                    "hostInfo",
                    "getParameter",
                    "explain",
                    "usersInfo",
                    "rolesInfo",
                ];
                match call.method.args.first() {
                    Some(Bson::Document(d)) => {
                        d.keys().next().is_some_and(|k| READ.contains(&k.as_str()))
                    }
                    _ => false,
                }
            }
            "getCollectionNames" | "stats" | "show" => true,
            _ => false,
        };
    }
    match name {
        "find"
        | "findOne"
        | "countDocuments"
        | "count"
        | "estimatedDocumentCount"
        | "distinct"
        | "getIndexes"
        | "stats" => true,
        "aggregate" => !text.contains("$out") && !text.contains("$merge"),
        _ => false,
    }
}

/// Short messages for the usual connection failures.
fn friendly_error(e: &mongodb::error::Error) -> String {
    use mongodb::error::{ErrorKind, WriteFailure};
    match &*e.kind {
        ErrorKind::Authentication { .. } => {
            "Wrong user name or password, or the wrong authentication database.".into()
        }
        ErrorKind::ServerSelection { message, .. } => {
            if message.contains("Connection refused") {
                "Connection refused: is the server running on that host and port?".into()
            } else {
                format!(
                    "Could not reach the server: {}",
                    message.lines().next().unwrap_or(message)
                )
            }
        }
        ErrorKind::Write(WriteFailure::WriteError(w)) => server_message(w.code, &w.message),
        ErrorKind::Write(WriteFailure::WriteConcernError(w)) => w.message.clone(),
        ErrorKind::Command(c) => server_message(c.code, &c.message),
        ErrorKind::InsertMany(m) => match m.write_errors.as_ref().and_then(|w| w.first()) {
            Some(w) => server_message(w.code, &w.message),
            None => e.to_string(),
        },
        _ => {
            let text = e.to_string();
            text.strip_prefix("Kind: ")
                .map(|t| t.split(", labels:").next().unwrap_or(t).to_string())
                .unwrap_or(text)
        }
    }
}

/// The text of a server error, with duplicate key errors shortened to the
/// part a person needs: which value is taken, and by which index.
fn server_message(code: i32, message: &str) -> String {
    if code == 11000 {
        let index = message
            .split(" index: ")
            .nth(1)
            .and_then(|r| r.split_whitespace().next())
            .unwrap_or("");
        let key = message.split(" dup key: ").nth(1).unwrap_or("").trim();
        return match (index.is_empty(), key.is_empty()) {
            (false, false) => format!("Duplicate key: {key} already exists (index {index})."),
            _ => "Duplicate key: a document with that value already exists.".into(),
        };
    }
    message.to_string()
}

/// The short text for a MongoDB error anywhere in an error chain.
pub fn error_text(e: &anyhow::Error) -> Option<String> {
    e.chain()
        .find_map(|c| c.downcast_ref::<mongodb::error::Error>())
        .map(friendly_error)
}

// ---------------------------------------------------------------------------
// The shell syntax.

#[derive(Clone, Debug, PartialEq)]
struct Method {
    name: String,
    args: Vec<Bson>,
}

#[derive(Clone, Debug, PartialEq)]
struct ShellCall {
    /// `None` for a method on `db` itself.
    collection: Option<String>,
    method: Method,
    /// Methods chained after the first one: `.sort()`, `.limit()`…
    chain: Vec<Method>,
}

fn parse_shell(text: &str) -> Result<ShellCall> {
    let text = text.trim().trim_end_matches(';').trim();
    if let Some(rest) = text.strip_prefix("show ") {
        return Ok(ShellCall {
            collection: None,
            method: Method {
                name: "show".into(),
                args: vec![Bson::String(rest.trim().to_string())],
            },
            chain: Vec::new(),
        });
    }
    let mut p = Parser::new(text);
    p.skip_ws();
    if p.ident()? != "db" {
        bail!("Start with db., for example db.users.find({{}}).");
    }
    p.expect('.')?;
    let first = p.ident()?;
    let mut collection = None;
    let method;
    if first == "getCollection" {
        p.expect('(')?;
        let args = p.args()?;
        collection = Some(match args.into_iter().next() {
            Some(Bson::String(s)) => s,
            _ => bail!("getCollection() takes a collection name in quotes."),
        });
        p.expect('.')?;
        let name = p.ident()?;
        p.expect('(')?;
        method = Method {
            name,
            args: p.args()?,
        };
    } else if p.peek() == Some('(') {
        p.expect('(')?;
        method = Method {
            name: first,
            args: p.args()?,
        };
    } else {
        // db.coll.method(), where a collection name may contain dots.
        let mut parts = vec![first];
        loop {
            p.expect('.')?;
            let part = p.ident()?;
            p.skip_ws();
            if p.peek() == Some('(') {
                p.expect('(')?;
                method = Method {
                    name: part,
                    args: p.args()?,
                };
                break;
            }
            parts.push(part);
        }
        collection = Some(parts.join("."));
    }
    let mut chain = Vec::new();
    loop {
        p.skip_ws();
        if p.at_end() {
            break;
        }
        p.expect('.')?;
        let name = p.ident()?;
        p.expect('(')?;
        chain.push(Method {
            name,
            args: p.args()?,
        });
    }
    Ok(ShellCall {
        collection,
        method,
        chain,
    })
}

/// Parses one value in shell syntax: `{ name: "Ann", born: ISODate("…") }`.
pub fn parse_value(text: &str) -> Result<Bson> {
    let mut p = Parser::new(text);
    let v = p.value()?;
    p.skip_ws();
    if !p.at_end() {
        bail!("Unexpected text at {}: {}", p.position(), p.rest_preview());
    }
    Ok(v)
}

/// Parses a document; empty text is an empty document.
pub fn parse_document(text: &str) -> Result<Document> {
    if text.trim().is_empty() {
        return Ok(Document::new());
    }
    match parse_value(text)? {
        Bson::Document(d) => Ok(d),
        other => bail!(
            "Expected a document in braces, got {}.",
            to_shell(&other, false)
        ),
    }
}

struct Parser<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Self { s, i: 0 }
    }

    fn peek(&self) -> Option<char> {
        self.s[self.i..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += c.len_utf8();
        Some(c)
    }

    fn at_end(&self) -> bool {
        self.i >= self.s.len()
    }

    /// "line 2, column 5".
    fn position(&self) -> String {
        let before = &self.s[..self.i];
        let line = before.matches('\n').count() + 1;
        let col = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        format!("line {line}, column {col}")
    }

    fn rest_preview(&self) -> String {
        self.s[self.i..].chars().take(20).collect()
    }

    fn skip_ws(&mut self) {
        loop {
            while self.peek().is_some_and(char::is_whitespace) {
                self.bump();
            }
            let rest = &self.s[self.i..];
            if rest.starts_with("//") {
                self.i += rest.find('\n').unwrap_or(rest.len());
            } else if rest.starts_with("/*") {
                self.i += rest.find("*/").map(|e| e + 2).unwrap_or(rest.len());
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, c: char) -> Result<()> {
        self.skip_ws();
        if self.peek() == Some(c) {
            self.bump();
            Ok(())
        } else {
            bail!(
                "Expected '{c}' at {}{}",
                self.position(),
                if self.at_end() {
                    String::from(" (the text ended)")
                } else {
                    format!(", found '{}'", self.rest_preview())
                }
            )
        }
    }

    fn ident(&mut self) -> Result<String> {
        self.skip_ws();
        let start = self.i;
        while self
            .peek()
            .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$')
        {
            self.bump();
        }
        if start == self.i {
            bail!("Expected a name at {}", self.position());
        }
        Ok(self.s[start..self.i].to_string())
    }

    /// Comma-separated values up to the closing parenthesis.
    fn args(&mut self) -> Result<Vec<Bson>> {
        let mut out = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(')') {
                self.bump();
                return Ok(out);
            }
            out.push(self.value()?);
            self.skip_ws();
            match self.bump() {
                Some(',') => {}
                Some(')') => return Ok(out),
                _ => bail!("Expected ',' or ')' at {}", self.position()),
            }
        }
    }

    fn string(&mut self, quote: char) -> Result<String> {
        let mut out = String::new();
        loop {
            match self.bump() {
                None => bail!("A string is missing its closing quote."),
                Some(c) if c == quote => return Ok(out),
                Some('\\') => match self.bump() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('b') => out.push('\u{8}'),
                    Some('f') => out.push('\u{c}'),
                    Some('0') => out.push('\0'),
                    Some('u') => {
                        let hex: String = (0..4).filter_map(|_| self.bump()).collect();
                        let code = u32::from_str_radix(&hex, 16)
                            .map_err(|_| anyhow!("Invalid \\u escape at {}", self.position()))?;
                        // Surrogate pairs: \uD83D\uDE00.
                        if (0xD800..0xDC00).contains(&code) && self.s[self.i..].starts_with("\\u") {
                            self.i += 2;
                            let hex: String = (0..4).filter_map(|_| self.bump()).collect();
                            let low = u32::from_str_radix(&hex, 16).unwrap_or(0);
                            let c = 0x10000
                                + ((code - 0xD800) << 10)
                                + (low.wrapping_sub(0xDC00) & 0x3ff);
                            out.push(char::from_u32(c).unwrap_or('\u{fffd}'));
                        } else {
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                    }
                    Some(c) => out.push(c),
                    None => bail!("A string is missing its closing quote."),
                },
                Some(c) => out.push(c),
            }
        }
    }

    fn number(&mut self) -> Result<Bson> {
        let start = self.i;
        if matches!(self.peek(), Some('-' | '+')) {
            self.bump();
        }
        let rest = &self.s[self.i..];
        for word in ["Infinity", "NaN"] {
            if rest.starts_with(word) {
                self.i += word.len();
                let neg = self.s[start..].starts_with('-');
                return Ok(Bson::Double(match word {
                    "NaN" => f64::NAN,
                    _ if neg => f64::NEG_INFINITY,
                    _ => f64::INFINITY,
                }));
            }
        }
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '-' | '+' | '_'))
        {
            // A sign is only part of the number right after an exponent.
            if matches!(self.peek(), Some('-' | '+'))
                && !matches!(self.s[..self.i].chars().last(), Some('e' | 'E'))
            {
                break;
            }
            self.bump();
        }
        let text: String = self.s[start..self.i]
            .chars()
            .filter(|c| *c != '_')
            .collect();
        if text.contains(['.', 'e', 'E']) {
            text.parse::<f64>()
                .map(Bson::Double)
                .map_err(|_| anyhow!("Invalid number {text}"))
        } else if let Ok(i) = text.parse::<i32>() {
            Ok(Bson::Int32(i))
        } else if let Ok(i) = text.parse::<i64>() {
            Ok(Bson::Int64(i))
        } else {
            text.parse::<f64>()
                .map(Bson::Double)
                .map_err(|_| anyhow!("Invalid number '{text}' at {}", self.position()))
        }
    }

    fn value(&mut self) -> Result<Bson> {
        self.skip_ws();
        match self.peek() {
            None => bail!("Expected a value, but the text ended."),
            Some('{') => {
                self.bump();
                let mut d = Document::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some('}') {
                        self.bump();
                        break;
                    }
                    let key = match self.peek() {
                        Some(q @ ('"' | '\'')) => {
                            self.bump();
                            self.string(q)?
                        }
                        Some(c) if c.is_ascii_digit() => {
                            let s = self.i;
                            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                                self.bump();
                            }
                            self.s[s..self.i].to_string()
                        }
                        _ => self.ident()?,
                    };
                    self.expect(':')?;
                    let v = self.value()?;
                    d.insert(key, v);
                    self.skip_ws();
                    match self.bump() {
                        Some(',') => {}
                        Some('}') => break,
                        _ => bail!("Expected ',' or '}}' at {}", self.position()),
                    }
                }
                Ok(extended(d))
            }
            Some('[') => {
                self.bump();
                let mut a = Vec::new();
                loop {
                    self.skip_ws();
                    if self.peek() == Some(']') {
                        self.bump();
                        break;
                    }
                    a.push(self.value()?);
                    self.skip_ws();
                    match self.bump() {
                        Some(',') => {}
                        Some(']') => break,
                        _ => bail!("Expected ',' or ']' at {}", self.position()),
                    }
                }
                Ok(Bson::Array(a))
            }
            Some(q @ ('"' | '\'')) => {
                self.bump();
                Ok(Bson::String(self.string(q)?))
            }
            Some('/') => {
                self.bump();
                let mut pattern = String::new();
                let mut in_class = false;
                loop {
                    match self.bump() {
                        None => bail!("A /regex/ is missing its closing slash."),
                        Some('\\') => {
                            pattern.push('\\');
                            if let Some(c) = self.bump() {
                                pattern.push(c);
                            }
                        }
                        Some('[') => {
                            in_class = true;
                            pattern.push('[');
                        }
                        Some(']') => {
                            in_class = false;
                            pattern.push(']');
                        }
                        Some('/') if !in_class => break,
                        Some(c) => pattern.push(c),
                    }
                }
                let mut options = String::new();
                while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
                    options.push(self.bump().unwrap_or_default());
                }
                let mut opts: Vec<char> = options.chars().collect();
                opts.sort_unstable();
                Ok(Bson::RegularExpression(Regex {
                    pattern,
                    options: opts.into_iter().collect(),
                }))
            }
            Some(c) if c.is_ascii_digit() || c == '-' || c == '+' || c == '.' => self.number(),
            Some(_) => {
                let word = self.ident()?;
                match word.as_str() {
                    "true" => return Ok(Bson::Boolean(true)),
                    "false" => return Ok(Bson::Boolean(false)),
                    "null" => return Ok(Bson::Null),
                    "undefined" => return Ok(Bson::Undefined),
                    "Infinity" => return Ok(Bson::Double(f64::INFINITY)),
                    "NaN" => return Ok(Bson::Double(f64::NAN)),
                    _ => {}
                }
                let word = if word == "new" { self.ident()? } else { word };
                self.expect('(')
                    .with_context(|| format!("Unknown word '{word}': put text in quotes."))?;
                let args = self.args()?;
                helper(&word, args).with_context(|| format!("In {word}(…)"))
            }
        }
    }
}

/// Builds a value from a helper call such as `ObjectId("…")`.
fn helper(name: &str, args: Vec<Bson>) -> Result<Bson> {
    let mut it = args.into_iter();
    let first = it.next();
    let text = |v: &Option<Bson>| -> Option<String> {
        match v {
            Some(Bson::String(s)) => Some(s.clone()),
            Some(Bson::Int32(i)) => Some(i.to_string()),
            Some(Bson::Int64(i)) => Some(i.to_string()),
            Some(Bson::Double(d)) => Some(d.to_string()),
            _ => None,
        }
    };
    Ok(match name {
        "ObjectId" => match text(&first) {
            Some(s) => Bson::ObjectId(
                ObjectId::parse_str(&s).map_err(|_| anyhow!("'{s}' is not a 24-digit hex id."))?,
            ),
            None => Bson::ObjectId(ObjectId::new()),
        },
        "ISODate" | "Date" => match &first {
            None => Bson::DateTime(DateTime::now()),
            Some(Bson::String(s)) => Bson::DateTime(parse_date(s)?),
            Some(Bson::Int32(_) | Bson::Int64(_) | Bson::Double(_)) => {
                Bson::DateTime(DateTime::from_millis(as_int(first.clone(), "Date")?))
            }
            _ => bail!("Expected a date in quotes."),
        },
        "NumberLong" | "Long" => {
            let s = text(&first).ok_or_else(|| anyhow!("Expected a number."))?;
            Bson::Int64(
                s.trim()
                    .parse()
                    .map_err(|_| anyhow!("'{s}' is not a whole number."))?,
            )
        }
        "NumberInt" | "Int32" => {
            let s = text(&first).ok_or_else(|| anyhow!("Expected a number."))?;
            Bson::Int32(
                s.trim()
                    .parse()
                    .map_err(|_| anyhow!("'{s}' is not a 32-bit whole number."))?,
            )
        }
        "Double" => {
            let s = text(&first).ok_or_else(|| anyhow!("Expected a number."))?;
            Bson::Double(
                s.trim()
                    .parse()
                    .map_err(|_| anyhow!("'{s}' is not a number."))?,
            )
        }
        "NumberDecimal" | "Decimal128" => {
            let s = text(&first).ok_or_else(|| anyhow!("Expected a number in quotes."))?;
            Bson::Decimal128(
                s.trim()
                    .parse::<Decimal128>()
                    .map_err(|_| anyhow!("'{s}' is not a decimal number."))?,
            )
        }
        "UUID" => {
            let u = match text(&first) {
                Some(s) => {
                    uuid::Uuid::parse_str(&s).map_err(|_| anyhow!("'{s}' is not a UUID."))?
                }
                None => uuid::Uuid::new_v4(),
            };
            Bson::Binary(Binary {
                subtype: BinarySubtype::Uuid,
                bytes: u.as_bytes().to_vec(),
            })
        }
        "BinData" | "Binary" => {
            use base64::Engine as _;
            let sub = as_int(first, "BinData subtype")?;
            let data = match it.next() {
                Some(Bson::String(s)) => base64::engine::general_purpose::STANDARD
                    .decode(s.trim())
                    .map_err(|_| anyhow!("The data is not valid base64."))?,
                _ => bail!("BinData(subtype, \"base64\")"),
            };
            Bson::Binary(Binary {
                subtype: BinarySubtype::from(sub as u8),
                bytes: data,
            })
        }
        "Timestamp" => {
            let (t, i) = match first {
                Some(Bson::Document(d)) => (
                    as_int(d.get("t").cloned(), "t")?,
                    as_int(d.get("i").cloned(), "i")?,
                ),
                other => (as_int(other, "Timestamp")?, as_int(it.next(), "Timestamp")?),
            };
            Bson::Timestamp(Timestamp {
                time: t as u32,
                increment: i as u32,
            })
        }
        "MinKey" => Bson::MinKey,
        "MaxKey" => Bson::MaxKey,
        "RegExp" => {
            let pattern = text(&first).unwrap_or_default();
            let options = text(&it.next()).unwrap_or_default();
            Bson::RegularExpression(Regex { pattern, options })
        }
        other => bail!("Unknown function {other}()."),
    })
}

/// Turns extended JSON written as a document (`{ "$oid": "…" }`) into the
/// value it stands for, so pasted JSON keeps its types.
fn extended(d: Document) -> Bson {
    if d.len() <= 2 && d.keys().all(|k| k.starts_with('$')) {
        let json = Bson::Document(d.clone()).into_relaxed_extjson();
        if let Ok(b) = Bson::try_from(json) {
            if !matches!(b, Bson::Document(_)) {
                return b;
            }
        }
    }
    Bson::Document(d)
}

fn parse_date(s: &str) -> Result<DateTime> {
    let s = s.trim();
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
        return Ok(DateTime::from_millis(d.timestamp_millis()));
    }
    for f in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(s, f) {
            return Ok(DateTime::from_millis(d.and_utc().timestamp_millis()));
        }
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(DateTime::from_millis(
            d.and_hms_opt(0, 0, 0)
                .unwrap_or_default()
                .and_utc()
                .timestamp_millis(),
        ));
    }
    bail!("'{s}' is not a date: use 2024-05-17 or 2024-05-17T08:30:00Z.")
}

fn date_text(d: &DateTime) -> String {
    match chrono::DateTime::from_timestamp_millis(d.timestamp_millis()) {
        Some(t) => format!("ISODate(\"{}\")", t.format("%Y-%m-%dT%H:%M:%S%.3fZ")),
        None => format!("Date({})", d.timestamp_millis()),
    }
}

fn is_ident(k: &str) -> bool {
    let mut c = k.chars();
    c.next()
        .is_some_and(|f| f.is_alphabetic() || f == '_' || f == '$')
        && c.all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$')
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

/// Writes a value in shell syntax; `pretty` spreads documents over lines.
pub fn to_shell(v: &Bson, pretty: bool) -> String {
    let mut out = String::new();
    write_value(v, pretty, 0, &mut out);
    out
}

/// A document in shell syntax, spread over lines.
pub fn doc_to_shell(d: &Document) -> String {
    to_shell(&Bson::Document(d.clone()), true)
}

fn write_value(v: &Bson, pretty: bool, indent: usize, out: &mut String) {
    let pad = |n: usize| "  ".repeat(n);
    match v {
        Bson::Document(d) => {
            if d.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, val)) in d.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if pretty {
                    out.push('\n');
                    out.push_str(&pad(indent + 1));
                } else {
                    out.push(' ');
                }
                if is_ident(k) {
                    out.push_str(k);
                } else {
                    out.push_str(&quote(k));
                }
                out.push_str(": ");
                write_value(val, pretty, indent + 1, out);
            }
            if pretty {
                out.push('\n');
                out.push_str(&pad(indent));
            } else {
                out.push(' ');
            }
            out.push('}');
        }
        Bson::Array(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return;
            }
            // Short arrays of plain values stay on one line.
            let flat = !pretty
                || (a.len() <= 8
                    && a.iter()
                        .all(|x| !matches!(x, Bson::Document(_) | Bson::Array(_))));
            out.push('[');
            for (i, val) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                    if flat {
                        out.push(' ');
                    }
                }
                if !flat {
                    out.push('\n');
                    out.push_str(&pad(indent + 1));
                }
                write_value(val, pretty, indent + 1, out);
            }
            if !flat {
                out.push('\n');
                out.push_str(&pad(indent));
            }
            out.push(']');
        }
        Bson::String(s) => out.push_str(&quote(s)),
        Bson::Int32(i) => out.push_str(&i.to_string()),
        Bson::Int64(i) => out.push_str(&format!("NumberLong({i})")),
        Bson::Double(d) => {
            if d.is_nan() {
                out.push_str("NaN");
            } else if d.is_infinite() {
                out.push_str(if *d > 0.0 { "Infinity" } else { "-Infinity" });
            } else if d.fract() == 0.0 && d.abs() < 1e16 {
                // Keep the ".0" so it reads back as a double, not an int.
                out.push_str(&format!("{d:.1}"));
            } else {
                out.push_str(&d.to_string());
            }
        }
        Bson::Decimal128(d) => out.push_str(&format!("NumberDecimal(\"{d}\")")),
        Bson::Boolean(b) => out.push_str(&b.to_string()),
        Bson::Null => out.push_str("null"),
        Bson::Undefined => out.push_str("undefined"),
        Bson::ObjectId(o) => out.push_str(&format!("ObjectId(\"{}\")", o.to_hex())),
        Bson::DateTime(d) => out.push_str(&date_text(d)),
        Bson::Binary(b) if b.subtype == BinarySubtype::Uuid && b.bytes.len() == 16 => {
            let u = uuid::Uuid::from_slice(&b.bytes).unwrap_or_default();
            out.push_str(&format!("UUID(\"{u}\")"));
        }
        Bson::Binary(b) => {
            use base64::Engine as _;
            let sub: u8 = b.subtype.into();
            out.push_str(&format!(
                "BinData({sub}, \"{}\")",
                base64::engine::general_purpose::STANDARD.encode(&b.bytes)
            ));
        }
        Bson::Timestamp(t) => out.push_str(&format!("Timestamp({}, {})", t.time, t.increment)),
        Bson::RegularExpression(r) => out.push_str(&format!("/{}/{}", r.pattern, r.options)),
        Bson::MinKey => out.push_str("MinKey()"),
        Bson::MaxKey => out.push_str("MaxKey()"),
        other => {
            // Code, symbols and DB pointers: extended JSON reads back.
            let json = other.clone().into_relaxed_extjson();
            out.push_str(&json.to_string());
        }
    }
}

/// Grid columns for documents: `_id` first, then every top-level field in
/// the order it first appears.
pub fn columns(docs: &[Document]) -> Vec<String> {
    let mut cols: Vec<String> = Vec::new();
    if docs.iter().any(|d| d.contains_key("_id")) {
        cols.push("_id".into());
    }
    for d in docs {
        for k in d.keys() {
            if !cols.iter().any(|c| c == k) {
                cols.push(k.clone());
            }
        }
    }
    cols
}

/// One grid cell: the value in one line, `None` for null, and empty text
/// when the document has no such field.
pub fn cell(d: &Document, column: &str) -> Option<String> {
    let Some(v) = d.get(column) else {
        return Some(String::new());
    };
    Some(match v {
        Bson::Null => return None,
        Bson::String(s) => s.clone(),
        Bson::ObjectId(o) => o.to_hex(),
        Bson::DateTime(d) => chrono::DateTime::from_timestamp_millis(d.timestamp_millis())
            .map(|t| t.format("%Y-%m-%d %H:%M:%S%.3f").to_string())
            .unwrap_or_else(|| d.timestamp_millis().to_string()),
        Bson::Int64(i) => i.to_string(),
        other => to_shell(other, false),
    })
}

/// Sorting by a column, the way the grid header toggles it.
pub fn sort_doc(column: &str, ascending: bool) -> Document {
    doc! { column: if ascending { 1 } else { -1 } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shell_values() {
        let v = parse_document(
            r#"{ _id: ObjectId("65a1b2c3d4e5f60718293a4b"), name: 'Ann', "full name": "A \"B\"",
                 age: 42, big: 5000000000, ratio: 1.0, born: ISODate("2001-02-03T04:05:06.789Z"),
                 day: new Date("2024-01-02"), tags: ["a", 'b'], re: /^a[/]b/i, n: null,
                 l: NumberLong("7"), d: NumberDecimal("1.10"), u: UUID("0e4d5c3f-1f0b-4c0e-9c0a-2a7b8f6d5e4c"),
                 bin: BinData(0, "AAE="), ts: Timestamp(1, 2), ext: { "$oid": "65a1b2c3d4e5f60718293a4b" },
                 // a comment
                 nested: { deep: [ { x: -1.5e3 } ] }, }"#,
        )
        .unwrap();
        assert_eq!(
            v.get_object_id("_id").unwrap().to_hex(),
            "65a1b2c3d4e5f60718293a4b"
        );
        assert_eq!(v.get_str("full name").unwrap(), "A \"B\"");
        assert_eq!(v.get("age"), Some(&Bson::Int32(42)));
        assert_eq!(v.get("big"), Some(&Bson::Int64(5_000_000_000)));
        assert_eq!(v.get("ratio"), Some(&Bson::Double(1.0)));
        assert_eq!(
            v.get_datetime("born").unwrap().timestamp_millis(),
            981_173_106_789
        );
        assert_eq!(
            v.get_datetime("day").unwrap().timestamp_millis(),
            1_704_153_600_000
        );
        assert!(
            matches!(v.get("re"), Some(Bson::RegularExpression(r)) if r.pattern == "^a[/]b" && r.options == "i")
        );
        assert_eq!(v.get("l"), Some(&Bson::Int64(7)));
        assert!(matches!(v.get("u"), Some(Bson::Binary(b)) if b.subtype == BinarySubtype::Uuid));
        assert!(matches!(v.get("ext"), Some(Bson::ObjectId(_))));
        assert!(parse_document("{ a: }").is_err());
        assert!(parse_document("{ a: hello }")
            .unwrap_err()
            .to_string()
            .contains("quotes"));
        assert!(parse_document("[1]").is_err());
        assert!(parse_document("").unwrap().is_empty());

        // Writing and reading back keeps every type.
        let text = doc_to_shell(&v);
        assert_eq!(parse_document(&text).unwrap(), v, "{text}");
        let flat = to_shell(&Bson::Document(v.clone()), false);
        assert!(!flat.contains('\n'));
        assert_eq!(parse_document(&flat).unwrap(), v);
        assert!(text.contains("ratio: 1.0") && text.contains("\"full name\""));
    }

    #[test]
    fn parses_shell_commands() {
        let c = parse_shell(
            "db.users.find({ age: { $gt: 30 } }, { name: 1 }).sort({ name: -1 }).limit(5);",
        )
        .unwrap();
        assert_eq!(c.collection.as_deref(), Some("users"));
        assert_eq!(c.method.name, "find");
        assert_eq!(c.method.args.len(), 2);
        assert_eq!(c.chain.len(), 2);
        let c = parse_shell("db.getCollection('my coll').countDocuments()").unwrap();
        assert_eq!(c.collection.as_deref(), Some("my coll"));
        let c = parse_shell("db.system.profile.find()").unwrap();
        assert_eq!(c.collection.as_deref(), Some("system.profile"));
        let c = parse_shell("db.runCommand({ ping: 1 })").unwrap();
        assert!(c.collection.is_none());
        assert!(parse_shell("users.find()").is_err());
        assert!(is_read_only("db.users.find()"));
        assert!(is_read_only("db.runCommand({ ping: 1 })"));
        assert!(!is_read_only("db.users.deleteMany({})"));
        assert!(!is_read_only("db.users.aggregate([{ $out: 'x' }])"));
        assert!(!is_read_only("db.runCommand({ drop: 'users' })"));
    }

    #[test]
    fn grid_cells() {
        let docs = vec![
            doc! { "a": 1, "_id": 2 },
            doc! { "b": { "c": [1, 2] }, "_id": 3 },
        ];
        assert_eq!(columns(&docs), vec!["_id", "a", "b"]);
        assert_eq!(cell(&docs[1], "a").as_deref(), Some(""));
        assert_eq!(cell(&doc! { "a": Bson::Null }, "a"), None);
        assert_eq!(cell(&docs[1], "b").unwrap(), "{ c: [1, 2] }");
    }

    /// Needs `TABLERUSTIN_TEST_MONGO=host:port:user:password`.
    fn mongo_from_env() -> Option<ConnectionConfig> {
        let v = std::env::var("TABLERUSTIN_TEST_MONGO").ok()?;
        let p: Vec<&str> = v.splitn(4, ':').collect();
        let mut c = ConnectionConfig::for_engine(crate::config::Engine::MongoDb);
        c.host = p[0].into();
        c.port = p[1].parse().ok()?;
        c.user = p.get(2).unwrap_or(&"").to_string();
        c.password = p.get(3).unwrap_or(&"").to_string();
        c.database = "trtest".into();
        Some(c)
    }

    #[tokio::test]
    async fn mongo_end_to_end() {
        let Some(cfg) = mongo_from_env() else { return };
        let mut bad = cfg.clone();
        bad.password = "wrong".into();
        let e = Mongo::connect(&bad).await.err().unwrap().to_string();
        assert!(e.contains("Wrong user name or password"), "{e}");

        let m = Mongo::connect(&cfg).await.unwrap();
        assert!(m.server_version().await.unwrap().starts_with("MongoDB "));
        let db = "trtest";
        let _ = m.drop_collection(db, "people").await;
        m.create_collection(db, "people").await.unwrap();
        assert!(m.databases().await.unwrap().contains(&"trtest".to_string()));
        let out = m
            .shell(db, r#"db.people.insertMany([{ name: "Ann", age: 31 }, { name: "Bob", age: 25 }, { name: "Cy", age: 40, tags: ["x"] }])"#)
            .await
            .unwrap();
        assert_eq!(out.message, "Inserted 3 documents.");
        let id = m
            .insert(
                db,
                "people",
                doc! { "name": "Di", "born": DateTime::from_millis(0) },
            )
            .await
            .unwrap();

        let (docs, total) = m
            .find(
                db,
                "people",
                &FindOptions {
                    filter: parse_document("{ age: { $gte: 30 } }").unwrap(),
                    sort: Some(sort_doc("age", false)),
                    skip: 0,
                    limit: 10,
                },
            )
            .await
            .unwrap();
        assert_eq!(total, 2);
        assert_eq!(docs[0].get_str("name").unwrap(), "Cy");
        let (all, total) = m
            .find(
                db,
                "people",
                &FindOptions {
                    filter: Document::new(),
                    sort: None,
                    skip: 1,
                    limit: 2,
                },
            )
            .await
            .unwrap();
        assert_eq!((all.len(), total), (2, 4));

        // Edit a document as text, the way the app does.
        let (mut di, _) = m
            .find(
                db,
                "people",
                &FindOptions {
                    filter: doc! { "_id": id.clone() },
                    sort: None,
                    skip: 0,
                    limit: 1,
                },
            )
            .await
            .unwrap();
        let text = doc_to_shell(&di.remove(0)).replace("\"Di\"", "\"Dee\"");
        m.replace(db, "people", &id, parse_document(&text).unwrap())
            .await
            .unwrap();
        let out = m
            .shell(db, "db.people.findOne({ name: 'Dee' })")
            .await
            .unwrap();
        assert_eq!(
            out.docs[0].get_datetime("born").unwrap().timestamp_millis(),
            0
        );
        let mut changed = parse_document(&text).unwrap();
        changed.insert("_id", ObjectId::new());
        assert!(m.replace(db, "people", &id, changed).await.is_err());

        // Indexes.
        let name = m
            .create_index(db, "people", doc! { "name": 1 }, None, true)
            .await
            .unwrap();
        assert_eq!(name, "name_1");
        let idx = m.indexes(db, "people").await.unwrap();
        assert!(idx.iter().any(|i| i.name == "name_1" && i.unique));
        assert!(m
            .shell(db, "db.people.insertOne({ name: 'Ann' })")
            .await
            .is_err());
        m.drop_index(db, "people", "name_1").await.unwrap();
        assert!(m.drop_index(db, "people", "_id_").await.is_err());

        // The shell.
        let out = m
            .shell(
                db,
                "db.people.aggregate([{ $group: { _id: null, n: { $sum: 1 } } }])",
            )
            .await
            .unwrap();
        assert_eq!(out.docs[0].get_i32("n").unwrap(), 4);
        let out = m
            .shell(
                db,
                "db.people.updateMany({ age: { $lt: 35 } }, { $inc: { age: 1 } })",
            )
            .await
            .unwrap();
        assert_eq!(out.message, "Matched 2, modified 2.");
        let out = m
            .shell(
                db,
                "db.people.find({ age: { $exists: true } }).sort({ age: 1 }).limit(1)",
            )
            .await
            .unwrap();
        assert_eq!(out.docs[0].get_i32("age").unwrap(), 26);
        let out = m
            .shell(db, "db.people.countDocuments({ tags: 'x' })")
            .await
            .unwrap();
        assert_eq!(out.message, "1");
        let out = m.shell(db, "db.people.distinct('name')").await.unwrap();
        assert_eq!(out.docs.len(), 4);
        let out = m.shell(db, "db.runCommand({ ping: 1 })").await.unwrap();
        assert_eq!(out.docs[0].get_f64("ok").unwrap_or(1.0), 1.0);
        assert!(m.shell(db, "db.people.explode()").await.is_err());

        assert_eq!(m.delete(db, "people", &[id]).await.unwrap(), 1);
        m.rename_collection(db, "people", "folks").await.unwrap();
        let names: Vec<String> = m
            .collections(db)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert!(names.contains(&"folks".to_string()));
        m.drop_collection(db, "folks").await.unwrap();
    }
}
