//! Migrate agentgateway application data between SQLite and PostgreSQL.
//!
//! Both databases must already exist with schema created by the same agentgateway
//! version. This crate only copies application rows (not `_agentgateway_*_migrations`
//! ledgers).

mod backend;
mod copy;
mod db_url;
mod migrate;
mod tables;

pub use backend::Db;
pub use db_url::{BackendKind, DatabaseUrl};
pub use migrate::{MigrateOptions, migrate};
pub use tables::is_app_table;
