use crate::backend::Db;
use crate::copy::copy_data;
use crate::db_url::DatabaseUrl;
use anyhow::{Context, Result, bail};
use std::collections::HashSet;

#[derive(Debug, Clone)]
pub struct MigrateOptions {
    pub source_db: String,
    pub target_db: String,
}

pub async fn migrate(opts: MigrateOptions) -> Result<()> {
    let source_db = DatabaseUrl::parse(&opts.source_db).context("parse source db")?;
    let target_db = DatabaseUrl::parse(&opts.target_db).context("parse target db")?;

    eprintln!("source: {:?} ({})", source_db.kind, display_url(&source_db));
    eprintln!("target: {:?} ({})", target_db.kind, display_url(&target_db));

    eprintln!("1/2 connect and validate");
    let mut source = Db::connect(&source_db)
        .await
        .context("connect source (must exist and be reachable)")?;
    let mut target = Db::connect(&target_db)
        .await
        .context("connect target (must exist, be reachable, and already have AGW schema)")?;

    let tables = tables_to_copy(&mut source, &mut target).await?;
    eprintln!("tables: {}", tables.join(", "));

    eprintln!("2/2 copy application data");
    copy_data(&mut source, &mut target, &tables)
        .await
        .context("copy data")?;

    eprintln!("migration complete");
    Ok(())
}

fn display_url(db: &DatabaseUrl) -> String {
    db.sqlite_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| db.url.clone())
}

/// Application tables present on source; every one must also exist on target.
async fn tables_to_copy(source: &mut Db, target: &mut Db) -> Result<Vec<String>> {
    let source_tables = source.list_app_tables().await?;
    if source_tables.is_empty() {
        bail!(
            "source has no application tables; start agentgateway against it once so the schema exists"
        );
    }
    let target_set: HashSet<String> = target.list_app_tables().await?.into_iter().collect();
    let missing: Vec<&str> = source_tables
        .iter()
        .filter(|t| !target_set.contains(t.as_str()))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        bail!(
            "target is missing application tables present on source: {}. \
             Start agentgateway once against the target DB (same AGW version) \
             so the schema is created before migrating.",
            missing.join(", ")
        );
    }
    Ok(source_tables)
}
