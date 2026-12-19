//! TableRustin: a fast, native database client.
//!
//! The library half holds everything that does not need a window:
//! saved connections, SQL generation and the database drivers.
//! The GUI lives in `src/app` and is only compiled into the binary.

pub mod config;
pub mod db;
pub mod sql;
pub mod ssh;
