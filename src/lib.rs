//! TableRustin: a fast, native database client.
//!
//! The library half holds everything that does not need a window:
//! saved connections, SQL generation and the database drivers.
//! The GUI lives in `src/app` and is only compiled into the binary.

pub mod backup;
pub mod clickhouse;
pub mod complete;
pub mod config;
pub mod db;
pub mod ddl;
pub mod duck;
pub mod export;
pub mod history;
pub mod libsql;
pub mod mssql;
pub mod secret;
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
