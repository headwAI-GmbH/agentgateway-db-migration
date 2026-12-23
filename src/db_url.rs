use anyhow::{Context, Result, bail};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Sqlite,
    Postgres,
}

#[derive(Debug, Clone)]
pub struct DatabaseUrl {
    pub kind: BackendKind,
    /// Canonical URL usable by sqlx / AGW (`sqlite://...` or `postgres://...`).
    pub url: String,
    /// For SQLite: host filesystem path of the DB file. For Postgres: unused.
    pub sqlite_path: Option<PathBuf>,
}

impl DatabaseUrl {
    /// Accepts `postgres://` / `postgresql://` or `sqlite://...` (no bare filesystem paths).
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            bail!("database URL must not be empty");
        }

        if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
            return Ok(Self {
                kind: BackendKind::Postgres,
                url: trimmed.to_string(),
                sqlite_path: None,
            });
        }

        let Some(rest) = trimmed.strip_prefix("sqlite://") else {
            bail!(
                "database URL must start with sqlite://, postgres://, or postgresql:// (got {trimmed:?})"
            );
        };

        // sqlite:///abs/path  or sqlite://./rel/path  or sqlite://path
        let path = PathBuf::from(rest);

        let abs = if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .context("resolve current dir for sqlite path")?
                .join(path)
        };

        // AGW / sqlx accept sqlite:////absolute (4 slashes) or sqlite:///absolute
        let url = format!("sqlite://{}", abs.display());
        Ok(Self {
            kind: BackendKind::Sqlite,
            url,
            sqlite_path: Some(abs),
        })
    }

    pub fn ensure_sqlite_parent_dir(&self) -> Result<()> {
        if let Some(path) = &self.sqlite_path {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("create sqlite parent dir {}", parent.display()))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_postgres() {
        let u = DatabaseUrl::parse("postgres://agw:agw@localhost:5432/agw").unwrap();
        assert_eq!(u.kind, BackendKind::Postgres);
    }

    #[test]
    fn parses_sqlite_url() {
        let u = DatabaseUrl::parse("sqlite:///tmp/agw.db").unwrap();
        assert_eq!(u.kind, BackendKind::Sqlite);
        assert!(u.url.contains("/tmp/agw.db"));
    }

    #[test]
    fn rejects_bare_path() {
        let err = DatabaseUrl::parse("/tmp/agw.db").unwrap_err();
        assert!(err.to_string().contains("sqlite://"));
    }
}
