//! Backups: dumping a database to a file, keeping it somewhere safe
//! (a local folder, S3, SFTP or FTP), restoring it, and running all of
//! that on a schedule.

pub mod dump;
pub mod jobs;
pub mod pg;
pub mod restore;
pub mod service;
pub mod storage;
