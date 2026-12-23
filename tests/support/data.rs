//! Seed and assert helpers for e2e fixtures.

use agentgateway_db_migration::{DatabaseUrl, Db};
use anyhow::Result;
use serde_json::json;

pub async fn clear_app_tables(db: &DatabaseUrl) -> Result<()> {
    let mut conn = Db::connect(db).await?;
    let mut tables = conn.list_app_tables().await?;
    tables.reverse();
    for table in &tables {
        conn.delete_all(table).await?;
    }
    Ok(())
}

pub async fn seed_sample_data(db: &DatabaseUrl) -> Result<()> {
    clear_app_tables(db).await?;
    let mut conn = Db::connect(db).await?;

    let now = chrono::Utc::now().to_rfc3339();
    let rows = vec![serde_json::Map::from_iter([
        ("id".into(), json!(1)),
        ("generation".into(), json!(7)),
    ])];
    if conn.table_exists("agw_config_meta").await? {
        let cols = conn.columns("agw_config_meta").await?;
        conn.insert_rows_json("agw_config_meta", &cols, &rows)
            .await?;
    }

    if conn.table_exists("agw_config_resources").await? {
        let cols = conn.columns("agw_config_resources").await?;
        let uid = uuid::Uuid::new_v4().to_string();
        let resource = serde_json::Map::from_iter([
            ("uid".into(), json!(uid)),
            ("kind".into(), json!("mcp.target")),
            ("id".into(), json!("seed-mcp")),
            (
                "value_json".into(),
                json!({"name":"seed-mcp","mcp":{"host":"http://example.com/mcp"}}),
            ),
            ("revision".into(), json!(1)),
            ("created_at".into(), json!(now)),
            ("updated_at".into(), json!(now)),
            ("deleted_at".into(), json!(null)),
        ]);
        conn.insert_rows_json("agw_config_resources", &cols, &[resource])
            .await?;
    }

    if conn.table_exists("budget_usage").await? {
        let cols = conn.columns("budget_usage").await?;
        let row = serde_json::Map::from_iter([
            ("budget_id".into(), json!("api-key:seed:token-cap")),
            ("window_start".into(), json!(4_000_000_000_000_i64)),
            ("window_end".into(), json!(5_000_000_000_000_i64)),
            ("unit".into(), json!("Tokens")),
            ("used_amount".into(), json!(42)),
            ("updated_at".into(), json!(4_000_000_111_000_i64)),
        ]);
        conn.insert_rows_json("budget_usage", &cols, &[row]).await?;
    }

    if conn.table_exists("request_logs").await? {
        let cols = conn.columns("request_logs").await?;
        for (i, id) in ["seed-log-1", "seed-log-2"].into_iter().enumerate() {
            let row = serde_json::Map::from_iter([
                ("id".into(), json!(id)),
                ("started_at".into(), json!(now)),
                ("completed_at".into(), json!(now)),
                ("duration_ms".into(), json!(10 + i as i64)),
                ("trace_id".into(), json!(null)),
                ("span_id".into(), json!(null)),
                ("http_status".into(), json!(200)),
                ("error".into(), json!(null)),
                ("gen_ai_operation_name".into(), json!("chat")),
                ("gen_ai_provider_name".into(), json!("seed")),
                ("gen_ai_request_model".into(), json!("seed-model")),
                ("gen_ai_response_model".into(), json!("seed-model")),
                ("input_tokens".into(), json!(3)),
                ("output_tokens".into(), json!(5)),
                ("total_tokens".into(), json!(8)),
                ("cost".into(), json!(0.01)),
                ("agentgateway_user".into(), json!("seed-user")),
                ("agentgateway_group".into(), json!(null)),
                ("user_agent_name".into(), json!("e2e")),
                ("has_payload".into(), json!(i == 0)),
                ("attributes_json".into(), json!({"seed": true, "n": i})),
                ("cache_read_input_tokens".into(), json!(null)),
                ("cache_creation_input_tokens".into(), json!(null)),
                ("reasoning_tokens".into(), json!(null)),
                ("time_to_first_token_ms".into(), json!(null)),
                ("time_per_output_token_ms".into(), json!(null)),
            ]);
            let filtered: serde_json::Map<String, serde_json::Value> = cols
                .iter()
                .filter_map(|c| row.get(c).map(|v| (c.clone(), v.clone())))
                .collect();
            conn.insert_rows_json("request_logs", &cols, &[filtered])
                .await?;
        }
    }

    if conn.table_exists("request_log_payloads").await? {
        let cols = conn.columns("request_log_payloads").await?;
        let row = serde_json::Map::from_iter([
            ("log_id".into(), json!("seed-log-1")),
            (
                "request_prompt_json".into(),
                json!([{"role":"user","content":"seed-prompt"}]),
            ),
            (
                "response_completion_json".into(),
                json!({"role":"assistant","content":"seed-completion"}),
            ),
        ]);
        let filtered: serde_json::Map<String, serde_json::Value> = cols
            .iter()
            .filter_map(|c| row.get(c).map(|v| (c.clone(), v.clone())))
            .collect();
        conn.insert_rows_json("request_log_payloads", &cols, &[filtered])
            .await?;
    }

    Ok(())
}

pub async fn counts(db: &DatabaseUrl) -> Result<Vec<(String, i64)>> {
    let mut conn = Db::connect(db).await?;
    let mut out = Vec::new();
    for table in conn.list_app_tables().await? {
        out.push((table.clone(), conn.count(&table).await?));
    }
    Ok(out)
}

pub async fn sample_request_ids(db: &DatabaseUrl) -> Result<Vec<String>> {
    let mut conn = Db::connect(db).await?;
    if !conn.table_exists("request_logs").await? {
        return Ok(vec![]);
    }
    let cols = vec!["id".to_string()];
    let mut ids = Vec::new();
    // Same keyset pager as the migrator; OFFSET would rescan skipped rows.
    let mut cursor = None;
    loop {
        let page = conn
            .fetch_rows_json_page("request_logs", &cols, 1_000, cursor.as_ref())
            .await?;
        if page.rows.is_empty() {
            break;
        }
        let n = page.rows.len() as i64;
        ids.extend(
            page.rows
                .into_iter()
                .filter_map(|r| r.get("id").and_then(|v| v.as_str()).map(str::to_string)),
        );
        cursor = page.next_cursor;
        if n < 1_000 {
            break;
        }
    }
    ids.sort();
    Ok(ids)
}
