# Development

## E2E tests

Requires Docker images `cr.agentgateway.dev/agentgateway:v1.8.1` and `postgres:19`.
Tests bootstrap fixture schemas with AGW, migrate, then start AGW on the target DB
to check that migrated logs are reported and new requests are logged.

```bash
cargo test --test e2e_migrate -- --nocapture
```

## Image publishing

GitHub Actions runs the tests on every push and pull request. A successful push to `main` publishes `ghcr.io/headwai-gmbh/agentgateway-db-migration:main` and `:latest` for `linux/amd64` and `linux/arm64`. Commit SHAs are not published as image tags.

Release images use the tested agentgateway version plus a suffix, for example `1.8.1-1`. Push that value as a git tag to build and publish the same image tag:

```bash
git tag 1.8.1-1
git push origin 1.8.1-1
```
