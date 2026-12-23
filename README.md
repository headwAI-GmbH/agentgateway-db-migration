# agentgateway-db-migration

Migrate **application data** between agentgateway SQLite and PostgreSQL databases.

This tool only copies rows (paged, source is read-only). Re-runs are idempotent:
existing target rows are left alone (`INSERT OR IGNORE` / `ON CONFLICT DO NOTHING`).
It does **not** create schema and does **not** run version upgrades. Both databases
must already exist with schema created by agentgateway.

## Prerequisites

Both DBs must already exist with schema (start AGW once against the target if needed)
and be reachable. **Use the same agentgateway version** for source and target — this
tool does not upgrade or reconcile schemas.

## What is copied

Application tables discovered on the source (must also exist on the target).
`_agentgateway_*_migrations` ledgers are skipped.

## CLI

```bash
cargo run -- \
  --source-db 'sqlite:///path/to/source.db' \
  --target-db 'postgres://agw:agw@127.0.0.1:5432/agw'
```

`--source-db` / `--target-db` accept:

- `sqlite://...`
- `postgres://...` / `postgresql://...`

Same direction either way (SQLite↔Postgres, or same backend).

## E2E tests

Requires Docker images `cr.agentgateway.dev/agentgateway:v1.8.1` and `postgres:19`.
Tests bootstrap fixture schemas with AGW, migrate, then start AGW on the target DB
to check that migrated logs are reported and new requests are logged.

```bash
cargo test --test e2e_migrate -- --nocapture
```

## Docker

```bash
docker build -t agentgateway-db-migration .
docker run --rm --network host \
  -v /path/to/data:/data \
  agentgateway-db-migration \
  --source-db 'sqlite:///data/source.db' \
  --target-db 'postgres://agw:agw@127.0.0.1:5432/agw'
```

GitHub Actions runs the tests on every push and pull request. A successful push to `main` publishes `ghcr.io/<owner>/agentgateway-db-migration:main` and `:latest` for `linux/amd64` and `linux/arm64`. Commit SHAs are not published as image tags.

Release images use the tested agentgateway version plus a suffix, for example `1.8.1-1`. Push that value as a git tag to build and publish the same image tag:

```bash
git tag 1.8.1-1
git push origin 1.8.1-1
```

## License

MIT. See [LICENSE](LICENSE).
