use crate::backend::Db;
use anyhow::{Context, Result, bail};

/// Bound memory for large tables such as `request_logs`.
const PAGE_SIZE: i64 = 1_000;

pub async fn copy_data(source: &mut Db, target: &mut Db, tables: &[String]) -> Result<()> {
    suspend_constraints(target).await?;
    for table in tables {
        copy_table(source, target, table).await?;
    }
    restore_constraints(target).await?;
    Ok(())
}

/// Suspend FK / trigger checks for the bulk load. Tables are filled one-by-one;
/// child rows may land before parents would otherwise allow it.
/// `session_replication_role=replica` is Postgres's equivalent of SQLite's
/// `PRAGMA foreign_keys = OFF`.
async fn suspend_constraints(target: &mut Db) -> Result<()> {
    match target {
        Db::Sqlite(_) => target.exec("PRAGMA foreign_keys = OFF").await?,
        Db::Postgres(_) => {
            target
                .exec("SET session_replication_role = replica")
                .await?
        }
    }
    Ok(())
}

async fn restore_constraints(target: &mut Db) -> Result<()> {
    match target {
        Db::Sqlite(_) => target.exec("PRAGMA foreign_keys = ON").await?,
        Db::Postgres(_) => {
            target
                .exec("SET session_replication_role = DEFAULT")
                .await?
        }
    }
    Ok(())
}

/// Idempotent: never clear the target; INSERT ignores unique/PK conflicts so a
/// second run is a no-op for rows already present. Source is read-only.
async fn copy_table(source: &mut Db, target: &mut Db, table: &str) -> Result<()> {
    let columns = overlapping_columns(source, target, table).await?;

    let mut offset = 0_i64;
    let mut seen = 0_usize;
    let mut inserted = 0_usize;
    loop {
        let rows = source
            .fetch_rows_json_page(table, &columns, PAGE_SIZE, offset)
            .await
            .with_context(|| format!("read source {table} offset {offset}"))?;
        if rows.is_empty() {
            break;
        }
        let page_len = rows.len() as i64;
        let (page_seen, page_inserted) = target
            .insert_rows_json(table, &columns, &rows)
            .await
            .with_context(|| format!("write target {table} offset {offset}"))?;
        seen += page_seen;
        inserted += page_inserted;
        offset += page_len;
        if page_len < PAGE_SIZE {
            break;
        }
    }
    eprintln!("copied {table}: {inserted} inserted, {seen} seen");
    Ok(())
}

async fn overlapping_columns(source: &mut Db, target: &mut Db, table: &str) -> Result<Vec<String>> {
    let source_cols = source.columns(table).await?;
    let target_cols = target.columns(table).await?;
    let columns: Vec<String> = target_cols
        .into_iter()
        .filter(|c| source_cols.iter().any(|s| s == c))
        .collect();
    if columns.is_empty() {
        bail!("no overlapping columns for {table}");
    }
    Ok(columns)
}
