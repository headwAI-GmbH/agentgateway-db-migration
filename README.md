# agentgateway-db-migration

Migrate **application data** between agentgateway SQLite and PostgreSQL databases.

This tool only copies rows in batches (source is read-only). Re-runs are idempotent:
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

## Run with Docker

```bash
docker image pull ghcr.io/headwai-gmbh/agentgateway-db-migration:latest

docker container run --rm --network host \
  -v /path/to/data:/data \
  ghcr.io/headwai-gmbh/agentgateway-db-migration:latest \
  --source-db 'sqlite:///data/source.db' \
  --target-db 'postgres://agw:agw@127.0.0.1:5432/agw'
```

`--source-db` / `--target-db` accept:

- `sqlite://...`
- `postgres://...` / `postgresql://...`

Same direction either way (SQLite↔Postgres, or same backend).

`--network host` lets the container reach a Postgres instance on the host.
Mount every SQLite file the URLs refer to.

Pin a release image with a tag such as `1.8.1-1` when you need the build tested against that agentgateway version.

## License

MIT. See [LICENSE](LICENSE).
