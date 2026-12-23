use crate::db_url::{BackendKind, DatabaseUrl};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Number, Value};
use sqlx::postgres::PgConnectOptions;
use sqlx::postgres::PgRow;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::sqlite::SqliteRow;
use sqlx::{
    AssertSqlSafe, Column, ConnectOptions, PgConnection, QueryBuilder, Row, SqliteConnection,
    TypeInfo,
};
use std::str::FromStr;

pub enum Db {
    Sqlite(SqliteConnection),
    Postgres(PgConnection),
}

/// Keyset cursor for stable paging on a static source.
#[derive(Debug, Clone)]
pub enum PageCursor {
    SqliteRowid(i64),
    PostgresCtid(String),
}

/// One source page plus the cursor of its last row.
#[derive(Debug)]
pub struct JsonPage {
    pub rows: Vec<Map<String, Value>>,
    pub next_cursor: Option<PageCursor>,
}

const PAGE_CURSOR_COL: &str = "__migrate_cursor";

impl Db {
    pub async fn connect(db: &DatabaseUrl) -> Result<Self> {
        match db.kind {
            BackendKind::Sqlite => {
                let path = db.sqlite_path.as_ref().context("sqlite path")?;
                if !path.exists() {
                    bail!("sqlite database does not exist: {}", path.display());
                }
                let url = format!("sqlite://{}?mode=rw", path.display());
                let opts = SqliteConnectOptions::from_str(&url)
                    .with_context(|| format!("parse sqlite {url}"))?
                    .disable_statement_logging();
                let conn = opts
                    .connect()
                    .await
                    .with_context(|| format!("connect sqlite {url}"))?;
                Ok(Self::Sqlite(conn))
            }
            BackendKind::Postgres => {
                let opts = PgConnectOptions::from_str(&db.url)
                    .with_context(|| format!("parse postgres {}", db.url))?
                    .disable_statement_logging();
                let conn = opts
                    .connect()
                    .await
                    .with_context(|| format!("connect postgres {}", db.url))?;
                Ok(Self::Postgres(conn))
            }
        }
    }

    pub async fn table_exists(&mut self, table: &str) -> Result<bool> {
        match self {
            Self::Sqlite(conn) => {
                let row: (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?",
                )
                .bind(table)
                .fetch_one(&mut *conn)
                .await?;
                Ok(row.0 > 0)
            }
            Self::Postgres(conn) => {
                let row: (bool,) = sqlx::query_as(
                    "SELECT EXISTS(SELECT 1 FROM information_schema.tables WHERE table_schema='public' AND table_name=$1)",
                )
                .bind(table)
                .fetch_one(&mut *conn)
                .await?;
                Ok(row.0)
            }
        }
    }

    pub async fn list_tables(&mut self) -> Result<Vec<String>> {
        match self {
            Self::Sqlite(conn) => {
                let rows = sqlx::query_as::<_, (String,)>(
                    "SELECT name FROM sqlite_master \
                     WHERE type='table' AND name NOT LIKE 'sqlite_%' \
                     ORDER BY name",
                )
                .fetch_all(&mut *conn)
                .await?;
                Ok(rows.into_iter().map(|(n,)| n).collect())
            }
            Self::Postgres(conn) => {
                let rows = sqlx::query_as::<_, (String,)>(
                    "SELECT table_name FROM information_schema.tables \
                     WHERE table_schema='public' AND table_type='BASE TABLE' \
                     ORDER BY table_name",
                )
                .fetch_all(&mut *conn)
                .await?;
                Ok(rows.into_iter().map(|(n,)| n).collect())
            }
        }
    }

    pub async fn list_app_tables(&mut self) -> Result<Vec<String>> {
        Ok(self
            .list_tables()
            .await?
            .into_iter()
            .filter(|t| crate::tables::is_app_table(t))
            .collect())
    }

    pub async fn columns(&mut self, table: &str) -> Result<Vec<String>> {
        Ok(self
            .column_types(table)
            .await?
            .into_iter()
            .map(|(n, _)| n)
            .collect())
    }

    pub async fn column_types(&mut self, table: &str) -> Result<Vec<(String, String)>> {
        match self {
            Self::Sqlite(conn) => {
                let rows = sqlx::query(AssertSqlSafe(format!(
                    "PRAGMA table_info({})",
                    quote_ident(table)
                )))
                    .fetch_all(&mut *conn)
                    .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| {
                        (
                            r.get::<String, _>("name"),
                            r.get::<String, _>("type").to_uppercase(),
                        )
                    })
                    .collect())
            }
            Self::Postgres(conn) => {
                let rows = sqlx::query(
                    "SELECT column_name, udt_name FROM information_schema.columns \
                     WHERE table_schema='public' AND table_name=$1 \
                     ORDER BY ordinal_position",
                )
                .bind(table)
                .fetch_all(&mut *conn)
                .await?;
                Ok(rows
                    .into_iter()
                    .map(|r| (r.get::<String, _>(0), r.get::<String, _>(1).to_lowercase()))
                    .collect())
            }
        }
    }

    pub async fn count(&mut self, table: &str) -> Result<i64> {
        let sql = format!("SELECT COUNT(*) FROM {}", quote_ident(table));
        match self {
            Self::Sqlite(conn) => Ok(sqlx::query_as::<_, (i64,)>(AssertSqlSafe(sql))
                .fetch_one(&mut *conn)
                .await?
                .0),
            Self::Postgres(conn) => Ok(sqlx::query_as::<_, (i64,)>(AssertSqlSafe(sql))
                .fetch_one(&mut *conn)
                .await?
                .0),
        }
    }

    pub async fn delete_all(&mut self, table: &str) -> Result<()> {
        let sql = format!("DELETE FROM {}", quote_ident(table));
        match self {
            Self::Sqlite(conn) => {
                sqlx::query(AssertSqlSafe(sql)).execute(&mut *conn).await?;
            }
            Self::Postgres(conn) => {
                sqlx::query(AssertSqlSafe(sql)).execute(&mut *conn).await?;
            }
        }
        Ok(())
    }

    /// Fetch one page of rows after `cursor`.
    ///
    /// Pages with a keyset (`rowid` / `ctid`), not `LIMIT ... OFFSET`. SQLite and
    /// Postgres implement OFFSET by walking and discarding the first N rows, so
    /// each later batch gets slower and a full table copy becomes quadratic.
    /// `WHERE rowid > last` / `WHERE ctid > last` seeks from the previous page
    /// and stays cheap on large request-log tables.
    pub async fn fetch_rows_json_page(
        &mut self,
        table: &str,
        columns: &[String],
        limit: i64,
        cursor: Option<&PageCursor>,
    ) -> Result<JsonPage> {
        if columns.is_empty() || limit <= 0 {
            return Ok(JsonPage {
                rows: vec![],
                next_cursor: None,
            });
        }
        let cols = columns
            .iter()
            .map(|c| quote_ident(c))
            .collect::<Vec<_>>()
            .join(", ");
        match self {
            Self::Sqlite(conn) => {
                if matches!(cursor, Some(PageCursor::PostgresCtid(_))) {
                    bail!("sqlite page cursor must be a rowid");
                }
                let last_rowid = match cursor {
                    Some(PageCursor::SqliteRowid(rowid)) => Some(*rowid),
                    _ => None,
                };
                // Keyset on the implicit integer PK: OFFSET would SCAN from row 1
                // on every batch. rowid order is stable while the source is idle.
                let table = quote_ident(table);
                let sql = if last_rowid.is_some() {
                    format!(
                        "SELECT rowid AS \"{PAGE_CURSOR_COL}\", {cols} FROM {table} \
                         WHERE rowid > ? ORDER BY rowid LIMIT ?"
                    )
                } else {
                    format!(
                        "SELECT rowid AS \"{PAGE_CURSOR_COL}\", {cols} FROM {table} \
                         ORDER BY rowid LIMIT ?"
                    )
                };
                let mut query = sqlx::query(AssertSqlSafe(sql));
                if let Some(rowid) = last_rowid {
                    query = query.bind(rowid);
                }
                let rows = query.bind(limit).fetch_all(&mut *conn).await?;
                sqlite_page(rows)
            }
            Self::Postgres(conn) => {
                if matches!(cursor, Some(PageCursor::SqliteRowid(_))) {
                    bail!("postgres page cursor must be a ctid");
                }
                let last_ctid = match cursor {
                    Some(PageCursor::PostgresCtid(ctid)) => Some(ctid.as_str()),
                    _ => None,
                };
                // Same keyset idea as SQLite rowid: OFFSET would re-read skipped
                // heap tuples on every page. ctid is stable for a static source.
                let table = quote_ident(table);
                let sql = if last_ctid.is_some() {
                    format!(
                        "SELECT ctid::text AS \"{PAGE_CURSOR_COL}\", {cols} FROM {table} \
                         WHERE ctid > $1::tid ORDER BY ctid LIMIT $2"
                    )
                } else {
                    format!(
                        "SELECT ctid::text AS \"{PAGE_CURSOR_COL}\", {cols} FROM {table} \
                         ORDER BY ctid LIMIT $1"
                    )
                };
                let rows = if let Some(ctid) = last_ctid {
                    sqlx::query(AssertSqlSafe(sql))
                        .bind(ctid)
                        .bind(limit)
                        .fetch_all(&mut *conn)
                        .await?
                } else {
                    sqlx::query(AssertSqlSafe(sql))
                        .bind(limit)
                        .fetch_all(&mut *conn)
                        .await?
                };
                postgres_page(rows)
            }
        }
    }

    /// Insert a batch of rows, ignoring unique/PK conflicts (idempotent re-runs).
    /// Returns `(seen, inserted)`.
    pub async fn insert_rows_json(
        &mut self,
        table: &str,
        columns: &[String],
        rows: &[Map<String, Value>],
    ) -> Result<(usize, usize)> {
        if rows.is_empty() {
            return Ok((0, 0));
        }
        let types = self.column_types(table).await?;
        let type_map: std::collections::HashMap<String, String> = types.into_iter().collect();
        let inserted = match self {
            Self::Sqlite(conn) => insert_sqlite_batch(conn, table, columns, rows).await?,
            Self::Postgres(conn) => {
                insert_postgres_batch(conn, table, columns, rows, &type_map).await?
            }
        };
        Ok((rows.len(), inserted))
    }

    pub async fn exec(&mut self, sql: &str) -> Result<()> {
        match self {
            Self::Sqlite(conn) => {
                sqlx::query(AssertSqlSafe(sql)).execute(&mut *conn).await?;
            }
            Self::Postgres(conn) => {
                sqlx::query(AssertSqlSafe(sql)).execute(&mut *conn).await?;
            }
        }
        Ok(())
    }
}

/// Quote a SQL identifier. Table and column names cannot be bind parameters.
fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn sqlite_page(rows: Vec<SqliteRow>) -> Result<JsonPage> {
    let mut out = Vec::with_capacity(rows.len());
    let mut next_cursor = None;
    for row in &rows {
        let rowid: i64 = row
            .try_get(PAGE_CURSOR_COL)
            .context("read sqlite page rowid")?;
        next_cursor = Some(PageCursor::SqliteRowid(rowid));
        let mut map = sqlite_row_to_json(row);
        map.remove(PAGE_CURSOR_COL);
        out.push(map);
    }
    Ok(JsonPage {
        rows: out,
        next_cursor,
    })
}

fn postgres_page(rows: Vec<PgRow>) -> Result<JsonPage> {
    let mut out = Vec::with_capacity(rows.len());
    let mut next_cursor = None;
    for row in &rows {
        let ctid: String = row
            .try_get(PAGE_CURSOR_COL)
            .context("read postgres page ctid")?;
        next_cursor = Some(PageCursor::PostgresCtid(ctid));
        let mut map = pg_row_to_json(row);
        map.remove(PAGE_CURSOR_COL);
        out.push(map);
    }
    Ok(JsonPage {
        rows: out,
        next_cursor,
    })
}

fn sqlite_row_to_json(row: &SqliteRow) -> Map<String, Value> {
    let mut map = Map::new();
    for col in row.columns() {
        let name = col.name().to_string();
        let idx = col.ordinal();
        // Prefer String before Vec<u8>: SQLite TEXT is also readable as blob.
        let value = if let Ok(v) = row.try_get::<Option<i64>, _>(idx) {
            match v {
                Some(n) => Value::Number(n.into()),
                None => Value::Null,
            }
        } else if let Ok(v) = row.try_get::<Option<f64>, _>(idx) {
            match v {
                Some(n) => Number::from_f64(n)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
                None => Value::Null,
            }
        } else if let Ok(v) = row.try_get::<Option<String>, _>(idx) {
            match v {
                Some(s) => parse_text_maybe_json(s),
                None => Value::Null,
            }
        } else if let Ok(v) = row.try_get::<Option<Vec<u8>>, _>(idx) {
            match v {
                Some(b) => Value::String(format!("base64:{}", base64_encode(&b))),
                None => Value::Null,
            }
        } else {
            Value::Null
        };
        map.insert(name, value);
    }
    map
}

fn pg_int(row: &PgRow, idx: usize) -> Option<i64> {
    if let Ok(Some(n)) = row.try_get::<Option<i64>, _>(idx) {
        return Some(n);
    }
    if let Ok(Some(n)) = row.try_get::<Option<i32>, _>(idx) {
        return Some(i64::from(n));
    }
    if let Ok(Some(n)) = row.try_get::<Option<i16>, _>(idx) {
        return Some(i64::from(n));
    }
    None
}

fn pg_row_to_json(row: &PgRow) -> Map<String, Value> {
    let mut map = Map::new();
    for col in row.columns() {
        let name = col.name().to_string();
        let idx = col.ordinal();
        let t = col.type_info().name().to_lowercase();
        let value = if t.contains("bool") {
            match row.try_get::<Option<bool>, _>(idx) {
                Ok(Some(b)) => Value::Bool(b),
                _ => Value::Null,
            }
        } else if t.contains("int") {
            match pg_int(row, idx) {
                Some(n) => Value::Number(n.into()),
                None => Value::Null,
            }
        } else if t.contains("float") || t.contains("double") || t == "numeric" {
            match row.try_get::<Option<f64>, _>(idx) {
                Ok(Some(n)) => Number::from_f64(n)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
                _ => Value::Null,
            }
        } else if t == "json" || t == "jsonb" {
            match row.try_get::<Option<Value>, _>(idx) {
                Ok(Some(v)) => v,
                _ => Value::Null,
            }
        } else if t == "uuid" {
            match row.try_get::<Option<uuid::Uuid>, _>(idx) {
                Ok(Some(u)) => Value::String(u.to_string()),
                _ => Value::Null,
            }
        } else if t.contains("timestamp") {
            match row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>(idx) {
                Ok(Some(ts)) => Value::String(ts.to_rfc3339()),
                _ => Value::Null,
            }
        } else if t == "bytea" {
            match row.try_get::<Option<Vec<u8>>, _>(idx) {
                Ok(Some(b)) => Value::String(format!("base64:{}", base64_encode(&b))),
                _ => Value::Null,
            }
        } else {
            match row.try_get::<Option<String>, _>(idx) {
                Ok(Some(s)) => Value::String(s),
                _ => Value::Null,
            }
        };
        map.insert(name, value);
    }
    map
}

fn parse_text_maybe_json(s: String) -> Value {
    if (s.starts_with('{') && s.ends_with('}')) || (s.starts_with('[') && s.ends_with(']')) {
        if let Ok(v) = serde_json::from_str::<Value>(&s) {
            return v;
        }
    }
    Value::String(s)
}

/// SQLite has allowed 32766 bind parameters since 3.32.
const SQLITE_MAX_BINDS: usize = 32_766;
/// Postgres protocol limit for bind parameters.
const POSTGRES_MAX_BINDS: usize = 65_535;

fn max_rows_per_insert(n_cols: usize, max_binds: usize) -> usize {
    if n_cols == 0 {
        1
    } else {
        (max_binds / n_cols).max(1)
    }
}

async fn insert_sqlite_batch(
    conn: &mut SqliteConnection,
    table: &str,
    columns: &[String],
    rows: &[Map<String, Value>],
) -> Result<usize> {
    let chunk = max_rows_per_insert(columns.len(), SQLITE_MAX_BINDS);
    let mut inserted = 0_usize;
    for rows in rows.chunks(chunk) {
        inserted += insert_sqlite_rows(conn, table, columns, rows).await?;
    }
    Ok(inserted)
}

async fn insert_postgres_batch(
    conn: &mut PgConnection,
    table: &str,
    columns: &[String],
    rows: &[Map<String, Value>],
    type_map: &std::collections::HashMap<String, String>,
) -> Result<usize> {
    let chunk = max_rows_per_insert(columns.len(), POSTGRES_MAX_BINDS);
    let mut inserted = 0_usize;
    for rows in rows.chunks(chunk) {
        inserted += insert_postgres_rows(conn, table, columns, rows, type_map).await?;
    }
    Ok(inserted)
}

async fn insert_sqlite_rows(
    conn: &mut SqliteConnection,
    table: &str,
    columns: &[String],
    rows: &[Map<String, Value>],
) -> Result<usize> {
    let mut qb =
        QueryBuilder::<sqlx::Sqlite>::new(format!("INSERT OR IGNORE INTO {} (", quote_ident(table)));
    for (i, c) in columns.iter().enumerate() {
        if i > 0 {
            qb.push(", ");
        }
        qb.push(quote_ident(c));
    }
    qb.push(") VALUES ");
    for (ri, row) in rows.iter().enumerate() {
        if ri > 0 {
            qb.push(", ");
        }
        qb.push("(");
        for (i, c) in columns.iter().enumerate() {
            if i > 0 {
                qb.push(", ");
            }
            push_sqlite_bind(&mut qb, row.get(c).unwrap_or(&Value::Null))?;
        }
        qb.push(")");
    }
    let result = qb
        .build()
        .execute(&mut *conn)
        .await
        .with_context(|| format!("sqlite insert {table}"))?;
    Ok(result.rows_affected() as usize)
}

fn push_sqlite_bind(qb: &mut QueryBuilder<sqlx::Sqlite>, v: &Value) -> Result<()> {
    match v {
        Value::Null => {
            qb.push_bind(None::<String>);
        }
        Value::Bool(b) => {
            qb.push_bind(if *b { 1_i64 } else { 0_i64 });
        }
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                qb.push_bind(i);
            } else if let Some(f) = n.as_f64() {
                qb.push_bind(f);
            } else {
                qb.push_bind(n.to_string());
            }
        }
        Value::String(s) => {
            if let Some(b64) = s.strip_prefix("base64:") {
                qb.push_bind(base64_decode(b64)?);
            } else {
                qb.push_bind(s.clone());
            }
        }
        Value::Array(_) | Value::Object(_) => {
            qb.push_bind(v.to_string());
        }
    }
    Ok(())
}

async fn insert_postgres_rows(
    conn: &mut PgConnection,
    table: &str,
    columns: &[String],
    rows: &[Map<String, Value>],
    type_map: &std::collections::HashMap<String, String>,
) -> Result<usize> {
    let mut qb =
        QueryBuilder::<sqlx::Postgres>::new(format!("INSERT INTO {} (", quote_ident(table)));
    for (i, c) in columns.iter().enumerate() {
        if i > 0 {
            qb.push(", ");
        }
        qb.push(quote_ident(c));
    }
    qb.push(") VALUES ");
    for (ri, row) in rows.iter().enumerate() {
        if ri > 0 {
            qb.push(", ");
        }
        qb.push("(");
        for (i, c) in columns.iter().enumerate() {
            if i > 0 {
                qb.push(", ");
            }
            let udt = type_map.get(c).map(String::as_str).unwrap_or("text");
            let v = row.get(c).unwrap_or(&Value::Null);
            let cast = pg_cast(udt);
            qb.push("(");
            push_pg_bind(&mut qb, v, udt)?;
            qb.push(format!("){cast}"));
        }
        qb.push(")");
    }
    qb.push(" ON CONFLICT DO NOTHING");
    let result = qb
        .build()
        .execute(&mut *conn)
        .await
        .with_context(|| format!("postgres insert {table}"))?;
    Ok(result.rows_affected() as usize)
}

fn pg_cast(udt: &str) -> String {
    match udt {
        "json" | "jsonb" => format!("::{udt}"),
        "uuid" => "::uuid".into(),
        "bool" => "::bool".into(),
        "int2" | "int4" | "int8" | "int" => format!("::{udt}"),
        "float4" | "float8" | "numeric" => format!("::{udt}"),
        "timestamp" | "timestamptz" => format!("::{udt}"),
        "bytea" => "::bytea".into(),
        _ => String::new(),
    }
}

fn push_pg_bind(qb: &mut QueryBuilder<sqlx::Postgres>, v: &Value, udt: &str) -> Result<()> {
    match v {
        Value::Null => {
            qb.push("NULL");
        }
        Value::Bool(b) => {
            qb.push_bind(*b);
        }
        Value::Number(n) => {
            if udt == "bool" {
                qb.push_bind(n.as_i64().unwrap_or(0) != 0);
            } else if let Some(i) = n.as_i64() {
                qb.push_bind(i);
            } else if let Some(f) = n.as_f64() {
                qb.push_bind(f);
            } else {
                qb.push_bind(n.to_string());
            }
        }
        Value::String(s) => {
            if udt == "bytea" {
                if let Some(b64) = s.strip_prefix("base64:") {
                    qb.push_bind(base64_decode(b64)?);
                } else {
                    qb.push_bind(s.as_bytes().to_vec());
                }
            } else {
                qb.push_bind(s.clone());
            }
        }
        Value::Array(_) | Value::Object(_) => {
            qb.push_bind(v.to_string());
        }
    }
    Ok(())
}

fn base64_encode(bytes: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (a << 16) | (b << 8) | c;
        out.push(T[((triple >> 18) & 63) as usize] as char);
        out.push(T[((triple >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            T[((triple >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[(triple & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(s: &str) -> Result<Vec<u8>> {
    fn val(c: u8) -> Result<u8> {
        Ok(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => bail!("bad base64 char"),
        })
    }
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < bytes.len() {
        let a = val(bytes[i])? as u32;
        let b = val(bytes[i + 1])? as u32;
        let c = if bytes[i + 2] == b'=' {
            0
        } else {
            val(bytes[i + 2])? as u32
        };
        let d = if bytes[i + 3] == b'=' {
            0
        } else {
            val(bytes[i + 3])? as u32
        };
        let triple = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((triple >> 16) & 0xff) as u8);
        if bytes[i + 2] != b'=' {
            out.push(((triple >> 8) & 0xff) as u8);
        }
        if bytes[i + 3] != b'=' {
            out.push((triple & 0xff) as u8);
        }
        i += 4;
    }
    Ok(out)
}
