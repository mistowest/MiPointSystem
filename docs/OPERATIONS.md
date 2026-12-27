# Operations and Local Development

## 1. Requirements

- Rust 1.85 or newer.
- PostgreSQL 17.
- Docker and Docker Compose for containerized local execution.
- Git for source control.

## 2. Environment configuration

Copy .env.example to .env and set DATABASE_URL to a PostgreSQL database you control. The service reads APP_NAME, APP_HOST, APP_PORT, DATABASE_URL and RUST_LOG. The code defaults APP_HOST to 127.0.0.1 and APP_PORT to 3000; the container configuration overrides the bind host to 0.0.0.0.

Never commit .env or real credentials.

## 3. Run the service

~~~bash
cargo run
~~~

The process connects to PostgreSQL, applies pending SQLx migrations, then starts the HTTP server.

Check liveness:

~~~bash
curl -i http://127.0.0.1:3000/health
~~~

Check readiness:

~~~bash
curl -i http://127.0.0.1:3000/ready
~~~

Liveness confirms that the process responds. Readiness additionally checks database connectivity.

## 4. Docker Compose

Set POSTGRES_PASSWORD in the environment before starting the stack:

~~~bash
export POSTGRES_PASSWORD='replace-with-a-local-secret'
docker compose up --build
~~~

Compose starts PostgreSQL with a persistent named volume and waits for its health check before starting the API. The sample stack is for development and deployment adaptation; it is not a complete production hardening profile.

## 5. Quality checks

Run the same Rust quality checks used by the repository workflow:

~~~bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
~~~

The CI workflow currently runs formatting, Clippy and Rust tests. Database-backed integration coverage should be added as database-dependent domain services are implemented.

## 6. Migration practices

Migrations are versioned SQL files under migrations and are applied at service startup through SQLx. Treat applied migrations as immutable. Schema changes should use a new forward migration, include constraints/indexes intentionally, and be exercised against PostgreSQL in CI before merge.

## 7. Production checklist

Before public production deployment:

- Put the service behind HTTPS and a trusted ingress.
- Keep PostgreSQL private and use a least-privilege database role.
- Store secrets in a deployment secret manager.
- Configure backups and test restore.
- Monitor availability, database health, latency, errors and storage.
- Define alerting and incident ownership.
- Test graceful shutdown and restart behavior.
- Add rate limits and request-size limits before exposing authenticated APIs.
- Complete financial reconciliation and audit procedures before enabling money movement.
