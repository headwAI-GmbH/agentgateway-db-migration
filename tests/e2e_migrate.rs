//! End-to-end migration tests (requires Docker).
//!
//! Images: `cr.agentgateway.dev/agentgateway:v1.8.1`, `postgres:19`
//! AGW creates fixture schemas, then is started again on the migrated target DB
//! to check that migrated logs are reported and new requests are logged.
//!
//! ```text
//! cargo test --test e2e_migrate -- --nocapture
//! ```

mod support;

use agentgateway_db_migration::{DatabaseUrl, MigrateOptions, migrate};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use support::{agw, data};
use tempfile::TempDir;

/// Host-network AGW boots need exclusive admin ports / docker names.
static E2E_LOCK: Mutex<()> = Mutex::new(());

const AGW_IMAGE: &str = "cr.agentgateway.dev/agentgateway:v1.8.1";
const PG_IMAGE: &str = "postgres:19";

fn fixture_config() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/agw-config.yaml")
}

fn traffic_config() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/agw-traffic.yaml")
}

fn docker(args: &[&str]) -> Result<std::process::Output> {
    Command::new("docker")
        .args(args)
        .output()
        .with_context(|| format!("docker {}", args.join(" ")))
}

struct Postgres {
    name: String,
    port: u16,
}

impl Drop for Postgres {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", &self.name]);
    }
}

impl Postgres {
    async fn start() -> Result<Self> {
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let name = format!("agw-mig-pg-{}-{port}", std::process::id());
        let _ = docker(&["rm", "-f", &name]);
        let out = docker(&[
            "run",
            "-d",
            "--name",
            &name,
            "-e",
            "POSTGRES_USER=agw",
            "-e",
            "POSTGRES_PASSWORD=agw",
            "-e",
            "POSTGRES_DB=agw",
            "-p",
            &format!("{port}:5432"),
            PG_IMAGE,
        ])?;
        if !out.status.success() {
            bail!(
                "postgres start failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let pg = Self {
            name: name.clone(),
            port,
        };
        let deadline = Instant::now() + Duration::from_secs(45);
        while Instant::now() < deadline {
            if docker(&["exec", &name, "pg_isready", "-U", "agw", "-d", "agw"])?
                .status
                .success()
            {
                tokio::time::sleep(Duration::from_secs(1)).await;
                return Ok(pg);
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        bail!("postgres not ready");
    }

    fn url(&self) -> String {
        format!("postgres://agw:agw@127.0.0.1:{}/agw", self.port)
    }
}

async fn assert_seeded(db: &DatabaseUrl) -> Result<()> {
    let counts = data::counts(db).await?;
    let get = |name: &str| {
        counts
            .iter()
            .find(|(t, _)| t == name)
            .map(|(_, n)| *n)
            .unwrap_or(0)
    };
    assert_eq!(get("request_logs"), 2, "counts={counts:?}");
    assert_eq!(get("request_log_payloads"), 1, "counts={counts:?}");
    assert_eq!(get("budget_usage"), 1, "counts={counts:?}");
    assert!(get("agw_config_resources") >= 1, "counts={counts:?}");
    Ok(())
}

async fn assert_migrated(
    source: &DatabaseUrl,
    target: &DatabaseUrl,
    request_ids: &[String],
) -> Result<()> {
    let src = data::counts(source).await?;
    let dst = data::counts(target).await?;
    let get = |counts: &[(String, i64)], name: &str| {
        counts
            .iter()
            .find(|(t, _)| t == name)
            .map(|(_, n)| *n)
            .unwrap_or(0)
    };
    assert_eq!(get(&src, "request_logs"), get(&dst, "request_logs"));
    assert_eq!(
        get(&src, "request_log_payloads"),
        get(&dst, "request_log_payloads")
    );
    assert_eq!(get(&src, "budget_usage"), get(&dst, "budget_usage"));
    assert_eq!(get(&dst, "budget_usage"), 1);
    assert_eq!(get(&dst, "request_logs"), 2);
    assert_eq!(get(&dst, "request_log_payloads"), 1);
    assert_eq!(
        get(&src, "agw_config_resources"),
        get(&dst, "agw_config_resources"),
        "src={src:?} dst={dst:?}"
    );
    assert_eq!(
        request_ids.to_vec(),
        data::sample_request_ids(target).await?
    );
    Ok(())
}

fn log_id(log: &serde_json::Value) -> Option<&str> {
    log.get("id").and_then(|v| v.as_str())
}

fn log_model(log: &serde_json::Value) -> Option<&str> {
    log.pointer("/genAi/requestModel")
        .and_then(|v| v.as_str())
        .or_else(|| log.get("genAiRequestModel").and_then(|v| v.as_str()))
}

fn log_status(log: &serde_json::Value) -> Option<i64> {
    log.get("httpStatus")
        .and_then(|v| v.as_i64())
        .or_else(|| log.get("http_status").and_then(|v| v.as_i64()))
}

/// Start AGW on the migrated target DB and check reporting of old and new requests.
async fn assert_agw_reports_migrated_and_new_logs(
    target: &DatabaseUrl,
    migrated_ids: &[String],
) -> Result<()> {
    let mock = support::mock_llm::MockLlm::start()?;
    let agw = agw::start_agw_for_traffic(AGW_IMAGE, &traffic_config(), target, mock.port).await?;

    let reported = agw.search_logs(20)?;
    for id in migrated_ids {
        assert!(
            reported.iter().any(|log| log_id(log) == Some(id.as_str())),
            "migrated log {id} not returned by /api/logs/search: {reported:?}"
        );
        let log = agw.get_log(id)?;
        assert_eq!(log_status(&log), Some(200), "migrated log {id}: {log}");
        assert_eq!(
            log_model(&log),
            Some("seed-model"),
            "migrated log {id}: {log}"
        );
    }

    let seeded = agw.get_log("seed-log-1")?;
    let prompt = seeded
        .pointer("/payload/requestPrompt")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    assert!(
        prompt.to_string().contains("seed-prompt"),
        "migrated payload not reported: {seeded}"
    );

    let chat = agw.chat_completion("Reply with pong.")?;
    assert_eq!(
        chat.pointer("/choices/0/message/content")
            .and_then(|v| v.as_str()),
        Some("pong"),
        "chat response: {chat}"
    );

    let new_log = agw
        .wait_for_log(|log| log_model(log) == Some(agw::MOCK_MODEL) && log_status(log) == Some(200))
        .await?;
    let new_id = log_id(&new_log)
        .context("new request log missing id")?
        .to_string();
    let stored = agw.get_log(&new_id)?;
    assert_eq!(log_model(&stored), Some(agw::MOCK_MODEL));
    assert_eq!(log_status(&stored), Some(200));

    for id in migrated_ids {
        let log = agw.get_log(id)?;
        assert_eq!(log_model(&log), Some("seed-model"));
    }
    Ok(())
}

#[tokio::test]
async fn sqlite_to_postgres() -> Result<()> {
    let _guard = E2E_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_images()?;
    let pg = Postgres::start().await?;
    let tmp = TempDir::new()?;
    let sqlite_url = format!("sqlite://{}", tmp.path().join("source.db").display());
    let config = fixture_config();

    let source = DatabaseUrl::parse(&sqlite_url)?;
    let target = DatabaseUrl::parse(&pg.url())?;

    agw::bootstrap_schema(AGW_IMAGE, &config, &source).await?;
    agw::bootstrap_schema(AGW_IMAGE, &config, &target).await?;
    data::clear_app_tables(&target).await?;
    data::seed_sample_data(&source).await?;

    assert_seeded(&source).await?;
    let request_ids = data::sample_request_ids(&source).await?;

    migrate(MigrateOptions {
        source_db: sqlite_url,
        target_db: pg.url(),
    })
    .await?;

    assert_migrated(&source, &target, &request_ids).await?;
    assert_agw_reports_migrated_and_new_logs(&target, &request_ids).await?;
    Ok(())
}

#[tokio::test]
async fn postgres_to_sqlite() -> Result<()> {
    let _guard = E2E_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_images()?;
    let pg = Postgres::start().await?;
    let tmp = TempDir::new()?;
    let sqlite_url = format!("sqlite://{}", tmp.path().join("target.db").display());
    let config = fixture_config();

    let source = DatabaseUrl::parse(&pg.url())?;
    let target = DatabaseUrl::parse(&sqlite_url)?;

    agw::bootstrap_schema(AGW_IMAGE, &config, &source).await?;
    agw::bootstrap_schema(AGW_IMAGE, &config, &target).await?;
    data::clear_app_tables(&target).await?;
    data::seed_sample_data(&source).await?;

    assert_seeded(&source).await?;
    let request_ids = data::sample_request_ids(&source).await?;

    migrate(MigrateOptions {
        source_db: pg.url(),
        target_db: sqlite_url.clone(),
    })
    .await?;

    assert_migrated(&source, &target, &request_ids).await?;
    assert_agw_reports_migrated_and_new_logs(&target, &request_ids).await?;
    Ok(())
}

fn ensure_images() -> Result<()> {
    for image in [AGW_IMAGE, PG_IMAGE] {
        let out = docker(&["image", "inspect", image])?;
        if !out.status.success() {
            bail!("missing docker image {image}; pull it first");
        }
    }
    Ok(())
}
