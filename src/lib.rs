//! TableRustin: a fast, native database client.
//!
//! The library half holds everything that does not need a window:
//! saved connections, SQL generation and the database drivers.
//! The GUI lives in `src/app` and is only compiled into the binary.

pub mod backup;
pub mod clickhouse;
pub mod complete;
pub mod config;
pub mod d1;
pub mod db;
pub mod ddl;
pub mod duck;
pub mod editing;
pub mod erd;
pub mod explain;
pub mod export;
pub mod history;
pub mod import_conn;
pub mod libsql;
pub mod mongo;
pub mod mssql;
pub mod multicursor;
pub mod params;
pub mod plugins;
pub mod redisdb;
pub mod relations;
pub mod secret;
pub mod session;
pub mod snowflake;
pub mod source;
pub mod sql;
pub mod ssh;

/// Pretty-prints SQL: one clause per line, keywords in upper case.
pub fn format_sql(sql: &str) -> String {
    let options = sqlformat::FormatOptions {
        uppercase: Some(true),
        lines_between_queries: 2,
        ..Default::default()
    };
    sqlformat::format(sql, &sqlformat::QueryParams::None, &options)
}

/// Picks the TLS crypto backend once. Several crates bring their own, and
/// rustls refuses to choose between them on its own.
#[allow(deprecated)] // ring has no post-quantum key exchange; fine for a client.
pub fn init_tls() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
