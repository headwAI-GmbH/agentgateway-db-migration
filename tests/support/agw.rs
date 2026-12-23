//! Start agentgateway in Docker for e2e schema bootstrap and post-migration checks.

use agentgateway_db_migration::{BackendKind, DatabaseUrl};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tokio::time::sleep;

pub const E2E_API_KEY: &str = "e2e-test-key";
pub const MOCK_MODEL: &str = "mock-model";

pub struct AgwHandle {
    pub container_name: String,
    pub admin_port: u16,
    pub gateway_port: u16,
    work_dir: PathBuf,
    /// Original caller sqlite path to sync back into when the container stops.
    sqlite_sync_to: Option<PathBuf>,
}

impl Drop for AgwHandle {
    fn drop(&mut self) {
        let _ = self.sync_sqlite_back();
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.container_name])
            .output();
        let _ = fs::remove_dir_all(&self.work_dir);
    }
}

impl AgwHandle {
    fn sync_sqlite_back(&self) -> Result<()> {
        let Some(dst) = &self.sqlite_sync_to else {
            return Ok(());
        };
        let src = self.work_dir.join("data.db");
        if !src.exists() {
            return Ok(());
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&src, dst)
            .with_context(|| format!("sync sqlite {} -> {}", src.display(), dst.display()))?;
        for suffix in ["-wal", "-shm"] {
            let side = self.work_dir.join(format!("data.db{suffix}"));
            if side.exists() {
                let _ = fs::copy(&side, PathBuf::from(format!("{}{suffix}", dst.display())));
            }
        }
        Ok(())
    }

    pub fn search_logs(&self, limit: u64) -> Result<Vec<Value>> {
        let body = curl_json(
            "POST",
            &format!("http://127.0.0.1:{}/api/logs/search", self.admin_port),
            Some(&json!({ "limit": limit })),
            None,
        )?;
        let parsed: Value = serde_json::from_str(&body).context("parse logs/search")?;
        Ok(parsed
            .get("logs")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub fn get_log(&self, id: &str) -> Result<Value> {
        let body = curl_json(
            "POST",
            &format!("http://127.0.0.1:{}/api/logs/get", self.admin_port),
            Some(&json!({ "id": id, "includePayload": true })),
            None,
        )?;
        let parsed: Value = serde_json::from_str(&body).context("parse logs/get")?;
        parsed
            .get("log")
            .cloned()
            .filter(|v| !v.is_null())
            .with_context(|| format!("migrated/new log {id} not reported"))
    }

    pub fn chat_completion(&self, prompt: &str) -> Result<Value> {
        let body = curl_json(
            "POST",
            &format!("http://127.0.0.1:{}/v1/chat/completions", self.gateway_port),
            Some(&json!({
                "model": MOCK_MODEL,
                "messages": [{"role": "user", "content": prompt}],
                "max_tokens": 16
            })),
            Some(E2E_API_KEY),
        )?;
        serde_json::from_str(&body).context("parse chat completion")
    }

    pub async fn wait_for_log<F>(&self, mut pred: F) -> Result<Value>
    where
        F: FnMut(&Value) -> bool,
    {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut last = Vec::new();
        while Instant::now() < deadline {
            last = self.search_logs(20)?;
            if let Some(found) = last.iter().find(|log| pred(log)) {
                return Ok(found.clone());
            }
            sleep(Duration::from_millis(200)).await;
        }
        bail!("timed out waiting for request log; last search={last:?}")
    }
}

fn free_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

fn docker(args: &[&str]) -> Result<std::process::Output> {
    Command::new("docker")
        .args(args)
        .output()
        .with_context(|| format!("docker {}", args.join(" ")))
}

fn rewrite_database_url(yaml: &str, new_url: &str) -> Result<String> {
    let mut out = String::new();
    let mut in_database = false;
    let mut replaced = false;
    for line in yaml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("database:") {
            in_database = true;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if in_database && trimmed.starts_with("url:") && !replaced {
            let indent = line.len() - line.trim_start().len();
            out.push_str(&format!("{}url: {new_url}\n", " ".repeat(indent)));
            replaced = true;
            in_database = false;
            continue;
        }
        if in_database
            && !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && !line.starts_with(' ')
            && !line.starts_with('\t')
        {
            in_database = false;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !replaced {
        bail!("could not find config.database.url to rewrite");
    }
    Ok(out)
}

fn rewrite_admin_addr(yaml: &str, port: u16) -> String {
    let mut out = String::new();
    let mut replaced = false;
    for line in yaml.lines() {
        if !replaced && line.trim().starts_with("adminAddr:") {
            let indent = line.len() - line.trim_start().len();
            out.push_str(&format!(
                "{}adminAddr: 0.0.0.0:{port}\n",
                " ".repeat(indent)
            ));
            replaced = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !replaced {
        out.push_str("# adminAddr injected\n");
    }
    out
}

fn rewrite_gateway_port(yaml: &str, port: u16) -> String {
    let mut out = String::new();
    let mut in_default = false;
    let mut replaced = false;
    for line in yaml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("default:") {
            in_default = true;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if in_default && !replaced && trimmed.starts_with("port:") {
            let indent = line.len() - line.trim_start().len();
            out.push_str(&format!("{}port: {port}\n", " ".repeat(indent)));
            replaced = true;
            in_default = false;
            continue;
        }
        if in_default && !trimmed.is_empty() && !line.starts_with(' ') && !line.starts_with('\t') {
            in_default = false;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn rewrite_mock_base_url(yaml: &str, mock_port: u16) -> String {
    yaml.replace(
        "http://127.0.0.1:18080/v1",
        &format!("http://127.0.0.1:{mock_port}/v1"),
    )
}

fn prepare_sqlite_mount(
    database: &DatabaseUrl,
    work_dir: &Path,
) -> Result<(String, Option<PathBuf>)> {
    let src = database
        .sqlite_path
        .as_ref()
        .context("sqlite path required")?;
    let dst = work_dir.join("data.db");
    if src.exists() {
        fs::copy(src, &dst)
            .with_context(|| format!("copy sqlite {} -> {}", src.display(), dst.display()))?;
        for suffix in ["-wal", "-shm"] {
            let side = PathBuf::from(format!("{}{suffix}", src.display()));
            if side.exists() {
                let _ = fs::copy(&side, work_dir.join(format!("data.db{suffix}")));
            }
        }
    }
    let _ = Command::new("chmod")
        .args(["666", dst.to_str().unwrap_or("/dev/null")])
        .output();
    Ok(("sqlite:///config/data.db".to_string(), Some(src.clone())))
}

fn work_dir() -> Result<PathBuf> {
    let work_dir = tempfile::tempdir()
        .context("temp dir for AGW config")?
        .keep();
    let _ = Command::new("chmod")
        .args(["777", work_dir.to_str().unwrap()])
        .output();
    Ok(work_dir)
}

/// Start AGW against `database`. For SQLite, copies the DB into a temp mount and syncs back on drop.
pub async fn start_agw(
    image: &str,
    baseline_config: &Path,
    database: &DatabaseUrl,
    purpose: &str,
) -> Result<AgwHandle> {
    start_agw_inner(image, baseline_config, database, purpose, None).await
}

/// Start AGW on a migrated target DB with a mock LLM so traffic can be logged.
pub async fn start_agw_for_traffic(
    image: &str,
    traffic_config: &Path,
    database: &DatabaseUrl,
    mock_port: u16,
) -> Result<AgwHandle> {
    start_agw_inner(image, traffic_config, database, "traffic", Some(mock_port)).await
}

async fn start_agw_inner(
    image: &str,
    baseline_config: &Path,
    database: &DatabaseUrl,
    purpose: &str,
    mock_port: Option<u16>,
) -> Result<AgwHandle> {
    database.ensure_sqlite_parent_dir()?;
    let work_dir = work_dir()?;

    let admin_port = free_port()?;
    let gateway_port = free_port()?;
    // Host networking is required for Postgres loopback URLs and for reaching the mock LLM.
    let use_host_network = database.kind == BackendKind::Postgres || mock_port.is_some();

    let (container_db_url, sqlite_sync_to) = match database.kind {
        BackendKind::Sqlite => prepare_sqlite_mount(database, &work_dir)?,
        BackendKind::Postgres => (database.url.clone(), None),
    };

    let yaml = fs::read_to_string(baseline_config)
        .with_context(|| format!("read config {}", baseline_config.display()))?;
    let yaml = rewrite_database_url(&yaml, &container_db_url)?;
    let yaml = if use_host_network {
        let yaml = rewrite_admin_addr(&yaml, admin_port);
        rewrite_gateway_port(&yaml, gateway_port)
    } else {
        yaml
    };
    let yaml = if let Some(port) = mock_port {
        rewrite_mock_base_url(&yaml, port)
    } else {
        yaml
    };
    fs::write(work_dir.join("config.yaml"), yaml)?;

    let name = format!("agw-migrate-{purpose}-{}-{admin_port}", std::process::id());
    let _ = docker(&["rm", "-f", &name]);

    let mount = format!("{}:/config", work_dir.display());
    let output = if use_host_network {
        docker(&[
            "run",
            "-d",
            "--name",
            &name,
            "--user",
            "1000:1000",
            "--network",
            "host",
            "-v",
            &mount,
            image,
            "-f",
            "/config/config.yaml",
        ])?
    } else {
        docker(&[
            "run",
            "-d",
            "--name",
            &name,
            "--user",
            "1000:1000",
            "--add-host",
            "host.docker.internal:host-gateway",
            "-p",
            &format!("{admin_port}:15000"),
            "-p",
            &format!("{gateway_port}:4000"),
            "-v",
            &mount,
            image,
            "-f",
            "/config/config.yaml",
        ])?
    };
    if !output.status.success() {
        bail!(
            "failed to start AGW ({purpose}): {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let handle = AgwHandle {
        container_name: name.clone(),
        admin_port,
        gateway_port,
        work_dir,
        sqlite_sync_to,
    };

    wait_for_admin(admin_port).await.with_context(|| {
        let logs = docker(&["logs", &name])
            .map(|o| {
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )
            })
            .unwrap_or_default();
        format!("AGW ({purpose}) did not become ready; logs:\n{logs}")
    })?;

    Ok(handle)
}

pub async fn bootstrap_schema(image: &str, config: &Path, db: &DatabaseUrl) -> Result<()> {
    let handle = start_agw(image, config, db, "bootstrap").await?;
    drop(handle);
    Ok(())
}

async fn wait_for_admin(port: u16) -> Result<()> {
    let url = format!("http://127.0.0.1:{port}/api/runtime");
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut last_err = String::new();
    while Instant::now() < deadline {
        match curl_get(&url) {
            Ok(body) if body.contains('{') => return Ok(()),
            Ok(body) => last_err = format!("unexpected body: {body}"),
            Err(e) => last_err = e.to_string(),
        }
        sleep(Duration::from_millis(400)).await;
    }
    bail!("timeout waiting for {url}: {last_err}")
}

fn curl_get(url: &str) -> Result<String> {
    curl_json("GET", url, None, None)
}

fn curl_json(
    method: &str,
    url: &str,
    body: Option<&Value>,
    api_key: Option<&str>,
) -> Result<String> {
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "-o", "-", "-w", "\n%{http_code}", "-X", method, url]);
    if body.is_some() {
        cmd.args(["-H", "Content-Type: application/json"]);
    }
    if let Some(key) = api_key {
        cmd.args(["-H", &format!("Authorization: Bearer {key}")]);
    }
    let body_str;
    if let Some(body) = body {
        body_str = body.to_string();
        cmd.args(["-d", &body_str]);
    }
    let output = cmd.output().context("curl")?;
    if !output.status.success() {
        bail!(
            "curl failed for {url}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let (resp_body, status) = stdout
        .rsplit_once('\n')
        .with_context(|| format!("curl response missing status for {url}"))?;
    if status != "200" {
        bail!("curl {method} {url} returned HTTP {status}: {resp_body}");
    }
    Ok(resp_body.to_string())
}
