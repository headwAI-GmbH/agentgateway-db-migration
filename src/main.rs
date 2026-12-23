use agentgateway_db_migration::{MigrateOptions, migrate};
use anyhow::Result;
use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "agentgateway-db-migration",
    about = "Migrate agentgateway DB data between SQLite and PostgreSQL. Both DBs must already exist with schema."
)]
struct Cli {
    /// Source database URL (`sqlite://...`, `postgres://...`, or `postgresql://...`)
    #[arg(long)]
    source_db: String,

    /// Target database URL (`sqlite://...`, `postgres://...`, or `postgresql://...`)
    #[arg(long)]
    target_db: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .format_target(false)
        .init();
    let cli = Cli::parse();
    migrate(MigrateOptions {
        source_db: cli.source_db,
        target_db: cli.target_db,
    })
    .await
}
