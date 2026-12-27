# Architecture

## 1. Current runtime

The current service is a small asynchronous Rust HTTP process. Startup loads environment configuration, establishes a PostgreSQL connection pool, applies pending SQLx migrations, constructs the Axum router and binds the configured socket address.

~~~mermaid
flowchart TD
    START["Process starts"] --> ENV["Load environment"]
    ENV --> DB["Connect PostgreSQL pool"]
    DB --> MIG["Apply SQLx migrations"]
    MIG --> ROUTER["Build Axum router"]
    ROUTER --> LISTEN["Bind APP_HOST:APP_PORT"]
    LISTEN --> SERVE["Serve HTTP"]
    SERVE --> STOP["SIGINT / SIGTERM graceful shutdown"]
~~~

Relevant implementation files:

- \`src/main.rs\`: process lifecycle, tracing and HTTP server.
- \`src/config.rs\`: environment configuration.
- \`src/db.rs\`: PostgreSQL pool and migration setup.
- \`src/http.rs\`: current HTTP routes.
- \`migrations/\`: versioned database schema changes.

## 2. Technology responsibilities

| Technology | Responsibility |
|---|---|
| Rust 2024 | Core implementation language. |
| Tokio | Async runtime and process signal handling. |
| Axum | HTTP routing and request handling. |
| SQLx | PostgreSQL access, connection pool and migrations. |
| PostgreSQL | Durable authoritative persistence. |
| Docker Compose | Local/container service orchestration. |
| GitHub Actions | Formatting, lint and test automation. |

## 3. Current HTTP surface

| Method | Path | Purpose |
|---|---|---|
| GET | \`/health\` | Process liveness response. |
| GET | \`/ready\` | Executes a database check and reports readiness. |

There is no versioned public financial API on the current \`main\` branch.

## 4. Intended logical architecture

The following is a target decomposition, not a claim that all modules already exist:

~~~mermaid
flowchart TB
    subgraph Clients["External clients"]
      BOT["Discord bot"]
      WEB["Website"]
      OTHER["Other platforms"]
    end
    subgraph Core["MiPoint Core"]
      API["Versioned API"]
      AUTH["Integration authentication"]
      ID["Identity domain"]
      WALLET["Wallet domain"]
      LEDGER["Ledger / accounting"]
      REWARDS["Rewards domain"]
      COMMERCE["Commerce domain"]
      WORKERS["Background workers"]
    end
    DB[("PostgreSQL")]
    PROVIDERS["External payment providers"]
    BOT --> API
    WEB --> API
    OTHER --> API
    API --> AUTH
    AUTH --> ID
    AUTH --> WALLET
    AUTH --> COMMERCE
    WALLET --> LEDGER
    REWARDS --> LEDGER
    COMMERCE --> LEDGER
    API --> DB
    ID --> DB
    LEDGER --> DB
    REWARDS --> DB
    COMMERCE --> DB
    WORKERS --> DB
    COMMERCE <--> PROVIDERS
~~~

## 5. Data ownership

- Core-owned data: canonical users, platform identity links, wallets, accounting records and future commerce/payment records.
- Client-owned data: platform presentation, commands, interaction state and platform-specific UX.
- Provider-owned data: payment execution and provider-side references/statuses. The Core must verify provider evidence before changing local payment state.

A client must not write directly to Core tables. A payment provider must not be treated as the authority for MiPoint wallet balances.

## 6. Transaction boundary

Any future operation that changes a financial state must keep its related records consistent in a single database transaction. For example, a wallet debit must not update a projection while omitting the corresponding ledger record, or write a ledger entry while leaving the projection unchanged.

~~~mermaid
flowchart TD
    REQ["Authorized operation request"] --> VALIDATE["Validate identity, scope and input"]
    VALIDATE --> TX["Begin database transaction"]
    TX --> LOCK["Lock affected records"]
    LOCK --> LEDGER["Write balanced ledger postings"]
    LEDGER --> PROJECTION["Update derived balance projection"]
    PROJECTION --> IDEMP["Persist idempotency result"]
    IDEMP --> COMMIT["Commit"]
    COMMIT --> RESPONSE["Return canonical result"]
    TX -. "any failure" .-> ROLLBACK["Rollback all changes"]
~~~

This diagram describes the required future service contract. It is not an implemented route on current \`main\`.

## 7. Configuration

The service reads:

| Variable | Purpose |
|---|---|
| \`APP_NAME\` | Service name used in logs. |
| \`APP_HOST\` | Bind address; defaults to loopback in code. |
| \`APP_PORT\` | HTTP port; defaults to 3000. |
| \`DATABASE_URL\` | PostgreSQL connection string; required. |
| \`RUST_LOG\` | Tracing filter. |

The example environment file is a development template. Production secrets must be injected by the deployment environment, not committed to Git.

## 8. Deployment notes

- Keep PostgreSQL on a private network.
- Terminate public TLS at a trusted reverse proxy or ingress.
- Use a least-privilege database role.
- Back up the database and periodically test restore procedures.
- Configure structured logs, metrics, alerts and resource limits before production financial workloads.
- Ensure graceful shutdown and database connection handling are exercised in deployment tests.

## 9. Evolution rules

New domains should be added behind explicit service boundaries and tested against PostgreSQL invariants. HTTP handlers should remain thin: authentication, authorization, input validation and response mapping belong at the API boundary; financial invariants belong in Core domain services and database constraints.
