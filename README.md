# MiPointSystem

**Platform-agnostic core for the MiPoint (MPT) community credit system.**

MiPointSystem is designed to be the single source of truth for MiPoint identities, wallets, accounting and, as the project evolves, payments, rewards and commerce. External platforms integrate with the Core through versioned APIs. Platform-specific clients — including the separate Banco MisTer Discord bot — must not implement financial rules, mutate balances directly or access the Core database.

> **Implementation status:** the current \`main\` branch is the initial foundation. It contains the Rust HTTP service, PostgreSQL connection and migration setup, initial identity/wallet/ledger schema, and health/readiness endpoints. Financial operations and public integration APIs are not yet available on \`main\`. Features described as future capabilities below are design direction, not claims of current availability.

## Documentation

The documentation is organized around the system's domain and its current implementation:

- [System overview](docs/OVERVIEW.md) — purpose, terminology, scope and status.
- [Architecture](docs/ARCHITECTURE.md) — components, boundaries and request lifecycle.
- [Identity and wallets](docs/IDENTITY-AND-WALLETS.md) — users, platform identities, wallet model and balance buckets.
- [Accounting and ledger](docs/LEDGER.md) — double-entry accounting primitives, projections and invariants.
- [Security](docs/SECURITY.md) — trust boundaries, secrets and operational requirements.
- [Roadmap and implementation status](docs/ROADMAP.md) — what exists on \`main\`, what is in development, and what remains planned.

## What is MiPoint?

MiPoint (MPT) is the community credit unit intended to be shared across participating platforms. A person should have one MiPoint identity and one global wallet, even when they interact through multiple platforms. The Core owns the canonical financial state; integrations identify the user and request permitted operations.

The three balance provenance buckets in the initial schema are:

| Bucket | Meaning |
|---|---|
| \`promotional\` | Promotional credits. |
| \`earned\` | Credits received through eligible reward or earning flows. |
| \`purchased\` | Credits acquired through purchase flows. |

These buckets are separate accounting balances. Their eventual earning, spending, expiration, refund and transfer policies must be enforced by Core services; the schema alone does not implement those policies. In particular, no public balance mutation endpoint is currently exposed on \`main\`.

## Current architecture

~~~mermaid
flowchart LR
    subgraph Runtime["Current main branch"]
      API["Axum HTTP service"]
      DB["PostgreSQL"]
      MIG["SQLx migrations"]
      API --> DB
      MIG --> DB
    end
    CLIENT["External platform clients"] -. "future versioned API" .-> API
    DB --> DATA["Users · identities · wallets · ledger primitives"]
~~~

The dotted integration path is an intended future boundary. At present, the HTTP router exposes only \`GET /health\` and \`GET /ready\`.

## Technology

- Rust 2024 edition (minimum Rust version declared as 1.85).
- Axum and Tokio for the asynchronous HTTP service.
- PostgreSQL and SQLx for persistence and migrations.
- Docker and Docker Compose for local/container deployment.
- GitHub Actions for formatting, Clippy and Rust tests.

## Run locally

Requirements: Rust 1.85 or newer and PostgreSQL 17.

1. Create a PostgreSQL database and a database user.
2. Copy \`.env.example\` to \`.env\` and set \`DATABASE_URL\`.
3. Start the service:

~~~bash
cargo run
~~~

Pending SQLx migrations are applied during startup.

- Liveness: \`GET http://localhost:3000/health\`
- Readiness: \`GET http://localhost:3000/ready\`

## Run with Docker Compose

Set \`POSTGRES_PASSWORD\` in the environment, then run:

~~~bash
docker compose up --build
~~~

Do not expose PostgreSQL publicly. Use deployment secrets for credentials and never commit a populated \`.env\` file.

## Foundational domain invariants

The initial schema and project contract establish these rules:

1. One global wallet per MiPoint user.
2. A platform identity is unique by the pair \`(platform, external_user_id)\`.
3. Platform identities are linked explicitly to a MiPoint user.
4. MPT amounts are integers; floating-point arithmetic must not be used.
5. The ledger is intended to be the accounting source of truth; wallet balances are read projections.
6. Future financial mutations must be atomic, idempotent and auditable.
7. Platform-specific behavior belongs in platform clients/adapters, not in the platform-agnostic Core.

These are foundational constraints, not a statement that all corresponding services or APIs are already implemented.

## Development status

See [ROADMAP.md](docs/ROADMAP.md) for the branch-accurate status. Work in open Draft pull requests is not part of \`main\` until merged. The repository intentionally keeps financial and administrative capabilities unavailable until their service logic, authorization, tests and operational controls are implemented.

## Security and production readiness

The current foundation is not, by itself, a production-ready financial platform. Before enabling real value movement, the project needs complete authorization, audited financial services, reconciliation, abuse controls, backup/restore procedures, monitoring, incident response and operational review. Payment-provider activation also requires provider, platform, legal and accounting review.
