use crate::backend::Db;
use anyhow::{Context, Result, bail};

/// Default copy batch. Large enough for efficient multi-row inserts, small enough
/// that a payload batch stays in the tens of MB for typical request logs.
const PAGE_SIZE: i64 = 1_000;

pub async fn copy_data(source: &mut Db, target: &mut Db, tables: &[String]) -> Result<()> {
    suspend_constraints(target).await?;
    let mut copies = Vec::with_capacity(tables.len());
    for table in tables {
        copies.push(copy_table(source, target, table).await?);
    }
    restore_constraints(target).await?;
    print_summary(&copies);
    Ok(())
}

fn print_summary(copies: &[TableCopy]) {
    log::info!("summary:");
    let mut seen = 0_usize;
    let mut inserted = 0_usize;
    let mut batches = 0_usize;
    for copy in copies {
        log::info!(
            "  {}: {} {}, {} inserted, {} seen",
            copy.table,
            copy.batches,
            plural(copy.batches, "batch", "batches"),
            copy.inserted,
            copy.seen
        );
        seen += copy.seen;
        inserted += copy.inserted;
        batches += copy.batches;
    }
    log::info!(
        "  total: {batches} {}, {inserted} inserted, {seen} seen",
        plural(batches, "batch", "batches")
    );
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

struct TableCopy {
    table: String,
    seen: usize,
    inserted: usize,
    batches: usize,
}

/// Idempotent: never clear the target; INSERT ignores unique/PK conflicts so a
/// second run is a no-op for rows already present. Source is read-only.
/// Rows are read and written one batch at a time; the full table is never loaded.
async fn copy_table(source: &mut Db, target: &mut Db, table: &str) -> Result<TableCopy> {
    let columns = overlapping_columns(source, target, table).await?;
    let total_rows = source
        .count(table)
        .await
        .with_context(|| format!("count source {table}"))?;
    let batches = batch_count(total_rows);
    if batches == 0 {
        log::info!("{table}: 0 rows, 0 batches");
        return Ok(TableCopy {
            table: table.to_string(),
            seen: 0,
            inserted: 0,
            batches: 0,
        });
    }
    log::info!(
        "{table}: {total_rows} {}, {batches} {}",
        plural(total_rows as usize, "row", "rows"),
        plural(batches, "batch", "batches")
    );

    // Advance by the last source rowid/ctid. OFFSET paging would rescan the
    // already-copied prefix on every batch and dominate runtime on large tables.
    let mut cursor = None;
    let mut seen = 0_usize;
    let mut inserted = 0_usize;
    let mut batch = 0_usize;
    loop {
        let page = source
            .fetch_rows_json_page(table, &columns, PAGE_SIZE, cursor.as_ref())
            .await
            .with_context(|| format!("read source {table} batch {}", batch + 1))?;
        if page.rows.is_empty() {
            break;
        }
        let page_len = page.rows.len() as i64;
        batch += 1;
        let (page_seen, page_inserted) = target
            .insert_rows_json(table, &columns, &page.rows)
            .await
            .with_context(|| format!("write target {table} batch {batch}"))?;
        seen += page_seen;
        inserted += page_inserted;
        log::info!("{table}: batch {batch} of {batches} processed");
        cursor = page.next_cursor;
        if page_len < PAGE_SIZE {
            break;
        }
    }
    Ok(TableCopy {
        table: table.to_string(),
        seen,
        inserted,
        batches: batch,
    })
}

fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

fn batch_count(total_rows: i64) -> usize {
    if total_rows <= 0 {
        0
    } else {
        ((total_rows + PAGE_SIZE - 1) / PAGE_SIZE) as usize
    }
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
