# MiPointSystem

Platform-agnostic core for the MiPoint community credit system.

MiPointSystem is the source of truth for identities, wallets, accounting, payments, rewards and entitlements. Platform clients (starting with the separate Banco MisTer Discord bot) integrate through its versioned API. The core must not depend on Discord and clients must never mutate balances or access the database directly.

## Current status

**Foundation / Phase 0**

- Rust HTTP service using Axum and Tokio.
- PostgreSQL connection pool and SQLx migrations.
- Liveness endpoint: `GET /health`.
- Readiness endpoint with database check: `GET /ready`.
- Initial schema for users, linked platform identities, wallets and double-entry ledger primitives.
- Ledger hardening migration: balanced transactions, append-only history, scoped idempotency and wallet projections linked to provenance accounts.
- Funded Rewards service foundation: atomic sales-share allocation funding and idempotent earned-bucket grants backed by finite treasury capacity.
- Periodic MPT reconciliation of wallet projections and funded treasury allocations; new grants fail closed when reconciliation is unhealthy.
- Scoped integration bearer keys stored as SHA-256 hashes, with immediate revocation and per-route scopes for identity, wallet, catalog, order reads/creation, payments, and Rewards operations.
- Wallet reads and purchase debits are bound to the integration's configured platform; an integration cannot read or debit wallets belonging to another platform.
- Wallet purchase debits are atomic, idempotent and consume promotional, earned, then purchased MPT.
- Wallet purchase reservations hold bucket-specific funds for two minutes by default; only committed reservations post to the ledger, while cancelled or expired holds release availability.
- The read-only catalog API exposes active products and published, versioned BRL/MPT offers to integrations with `catalog:read`.
- The scoped `POST /v1/orders` API creates pending-payment orders with immutable product/offer snapshots, one currency per order, checked integer totals, and idempotent replay; it does not confirm payment or reserve inventory.
- BRL Pix checkout is available through the Z.PAY adapter for integrations with `payments:write`; each attempt snapshots the order total and persists a stable provider idempotency key before the remote request. The adapter enforces the provider's R$ 2–R$ 2,000 Pix range, supports production and isolated sandbox credentials, and polls pending/recently failed attempts to recover missed webhooks and detect late success.
- The public `POST /v1/webhooks/zpay` endpoint verifies timestamped HMAC-SHA256 signatures before accepting payment events. Sandbox events use a separate secret, `X-ZPay-Sandbox: 1`, `sandbox.` event names, and `livemode: false`. Duplicate events are idempotent, raw webhook payloads are not stored, and amount/currency must match the order snapshot before an order becomes paid.
- Uncertain provider request outcomes are retried with the same persisted idempotency key. Late or conflicting success events are held for manual review instead of silently reopening a closed order.
- Verified BRL and MPT payment success now enqueues one durable fulfillment task transactionally. Integration-scoped workers can claim leased tasks, read immutable order snapshots, retry failed work, and complete fulfillment idempotently; automatic delivery and entitlement APIs are not yet enabled.
- PostgreSQL integration harness for core ledger invariants.
- Non-root Docker runtime with an HTTP readiness healthcheck.
- Docker image and Compose deployment baseline.

The scoped `POST /v1/wallet/purchases` endpoint is available to integrations with `wallet:write`. It atomically debits a purchase using promotional, earned, then purchased balances, while respecting active reservations. Integrations can also create a two-minute hold with `POST /v1/wallet/reservations`, finalize it with `POST /v1/wallet/reservations/{reservation_id}/complete`, or release it with `POST /v1/wallet/reservations/{reservation_id}/cancel`. BRL checkout currently supports Pix through Z.PAY; no generic balance mutation or catalog write endpoint is exposed. Extraordinary Rewards funding remains disabled until administrative authorization is implemented.

## Commerce design

The catalog, order, payment, fulfillment, and entitlement boundaries are documented in [docs/COMMERCE_SPEC.md](docs/COMMERCE_SPEC.md). Order creation is enabled for integrations with `orders:create`. Z.PAY Pix checkout is enabled for integrations with `payments:write` when server-side credentials are configured. MPT checkout now uses the Core's two-minute wallet reservation lifecycle and promotional → earned → purchased consumption order. The durable fulfillment outbox and leased worker handoff are implemented; automatic product delivery, entitlements, refunds, and administrative catalog mutations remain pending. The authenticated worker endpoints and their `fulfillment:read` / `fulfillment:write` scopes are documented in [docs/FULFILLMENT_API.md](docs/FULFILLMENT_API.md).

## Ledger design

The current ledger model and its pending economic decisions are documented in [docs/LEDGER_SPEC.md](docs/LEDGER_SPEC.md). The internal wallet and funded Rewards services provide atomic posting, scoped idempotency and allocation-level concurrency control. BRL reconciliation remains in the Rewards Treasury domain. Wallet, catalog, order and Pix payment routes enforce integration scopes and platform ownership. Rewards HTTP operations and API-key issuance remain internal-only until their administrative authorization flows exist.

Run the schema invariant tests against an empty PostgreSQL 17 database:

```bash
TEST_DATABASE_URL=postgres://postgres:postgres@localhost:5432/mipoint_test \
  bash scripts/test-ledger-schema.sh
```

The test harness applies the migrations to the supplied database, so use a disposable database.

## Technology

- Rust 2024 edition
- Axum + Tokio
- PostgreSQL + SQLx
- Docker / Docker Compose (Dokploy deployment target)

## Run locally

1. Install Rust 1.85+ and PostgreSQL 17.
2. Create a database and user.
3. Copy `.env.example` to `.env` and set `DATABASE_URL`.
4. Start the API:

```bash
cargo run
```

The service applies pending SQLx migrations on startup.

- `GET http://localhost:3000/health`
- `GET http://localhost:3000/ready`
- `GET http://localhost:3000/v1/integration` (Bearer token required)
- `GET http://localhost:3000/v1/catalog` (`catalog:read` scope required; returns active products and published offers)
- `POST http://localhost:3000/v1/orders` (`orders:create` scope required; requires `external_user_id`, `idempotency_key`, and a `lines` array containing `sku`, `offer_version`, and `quantity`; creates a pending-payment order only)
- `GET http://localhost:3000/v1/orders/{order_reference}` (`orders:read` scope required; returns immutable line snapshots and current order/payment-attempt statuses, scoped to the creating integration and platform)
- `POST http://localhost:3000/v1/orders/{order_reference}/pix` (`payments:write` scope required; requires `payer_name` and `idempotency_key`; `description` is optional; creates or retrieves the same Z.PAY Pix charge on retries)
- `POST http://localhost:3000/v1/orders/{order_reference}/mpt` (`payments:write` scope required; requires `idempotency_key`; atomically reserves and commits MPT using promotional, earned, then purchased balances)
- `POST http://localhost:3000/v1/webhooks/zpay` (public provider callback; requires valid Z.PAY timestamp, event, and HMAC signature headers)
- `GET http://localhost:3000/v1/wallet?external_user_id=<platform-user-id>` (`wallet:read` scope required)
- `GET http://localhost:3000/v1/wallet/history?external_user_id=<platform-user-id>&limit=20` (`wallet:read` scope required)
- `POST http://localhost:3000/v1/wallet/purchases` (`wallet:write` scope required; requires `external_user_id`, positive integer `amount`, `description`, and `idempotency_key` in JSON)
- `POST http://localhost:3000/v1/wallet/reservations` (`wallet:write` scope required; same JSON fields; reserves funds for 120 seconds)
- `POST http://localhost:3000/v1/wallet/reservations/{reservation_id}/complete` (`wallet:write` scope required)
- `POST http://localhost:3000/v1/wallet/reservations/{reservation_id}/cancel` (`wallet:write` scope required)

## Run with Docker Compose

Set `POSTGRES_PASSWORD` and, when enabling production Pix, `ZPAY_CLIENT_ID`, `ZPAY_CLIENT_SECRET`, and `ZPAY_WEBHOOK_SECRET`. For sandbox, set `ZPAY_BASE_URL=https://zpaysolution.com/api/v1/sandbox`, `ZPAY_WEBHOOK_URL`, and the separate `ZPAY_SANDBOX_WEBHOOK_SECRET` from the provider's sandbox webhook-secret endpoint. Then run:

```bash
docker compose up --build
```

## Domain invariants

- One global MiPoint wallet per MiPoint user.
- External platform identities are explicitly linked and unique per platform.
- Integer amounts only; never use floating point for MiPoints.
- The ledger is the source of truth; wallet balances are projections.
- Every future financial mutation must be atomic, idempotent and auditable.
- Discord-specific behavior belongs in `banco-mister-bot-discord`, not here.

## Planned modules

1. Identity and integration authentication foundation.
2. Wallet queries and ledger posting service.
3. Versioned API contracts and scope enforcement for financial routes.
4. Rewards and economy rules.
5. Catalog, orders, payment adapters and entitlements.
6. [x] Z.PAY Pix adapter, signed webhooks, provider-status reconciliation, and MPT checkout reconciliation; remaining provider operations and accounting are pending.
7. Audit checkpoints, operational hardening and Dokploy deployment.

## Security

Do not commit secrets. Do not expose PostgreSQL publicly. Payment credentials and integration tokens must be stored as deployment secrets. Set `ZPAY_BASE_URL` only to the official HTTPS API or an approved sandbox endpoint. Configure the production webhook URL as `https://<your-domain>/v1/webhooks/zpay` in the Z.PAY dashboard. Sandbox sends only to `ZPAY_WEBHOOK_URL` and uses its own webhook secret. Production payment activation still requires provider, platform, legal and accounting review.
