# MiPointSystem — System Overview

## 1. Purpose

MiPointSystem is the platform-independent financial and identity Core for MiPoint (MPT), a community credit system intended to operate across multiple applications and communities.

The central design principle is **one canonical Core, multiple platform clients**. A Discord bot, website or other integration may provide a user interface, but it must not become an independent source of truth for balances, transactions or financial policy.

## 2. Core responsibilities

The long-term domain is expected to include:

- MiPoint users and verified identities from external platforms.
- Global wallets and balance provenance.
- Accounting ledger and balance projections.
- Authenticated, scoped integrations.
- Financial operations and idempotency.
- Rewards funding and distribution.
- Catalog, orders, payment attempts and fulfillment.
- Reconciliation, auditability and operational controls.

Only the initial persistence and service foundation is present on the current \`main\` branch. Consult [ROADMAP.md](ROADMAP.md) before assuming any capability is live.

## 3. Key terminology

| Term | Definition |
|---|---|
| MiPoint / MPT | The community credit unit managed by the Core. |
| Core | The MiPointSystem service and its authoritative data. |
| Platform client | An external application, such as a Discord bot, that calls the Core. |
| MiPoint user | The canonical user record inside the Core. |
| Platform identity | A verified external account linked to a MiPoint user. |
| Wallet | The global MiPoint balance container belonging to one MiPoint user. |
| Bucket | A balance partition that records the provenance of credits. |
| Ledger | The accounting record of financial movements. |
| Projection | A derived balance representation optimized for reads. |

## 4. High-level domain map

~~~mermaid
flowchart TB
    PERSON["Person"] --> USER["MiPoint user"]
    USER --> IDENTITY["One or more platform identities"]
    USER --> WALLET["One global wallet"]
    WALLET --> P["Promotional bucket"]
    WALLET --> E["Earned bucket"]
    WALLET --> B["Purchased bucket"]
    WALLET -. "future financial postings" .-> LEDGER["Accounting ledger"]
    CLIENT["Platform clients"] -. "future authenticated API" .-> CORE["MiPoint Core"]
    CORE --> USER
    CORE --> WALLET
~~~

The diagram shows the intended domain relationship. The initial database schema contains users, identities, wallets, the three bucket columns, and ledger primitives; the future API and financial services are not yet available on \`main\`.

## 5. Cross-platform identity

A MiPoint user can be associated with multiple external platform identities. Each external identity is identified by its platform and external user identifier. The database enforces uniqueness for that pair, preventing the same external account from being linked to multiple MiPoint users.

Identity verification must happen at a trusted platform boundary before an identity is treated as verified. The Core must not trust a client-supplied external identifier without an authenticated integration and a verified identity flow.

## 6. Money and precision

MPT quantities are integer amounts. Floating-point values are not suitable for accounting because binary floating-point cannot represent every integer or decimal fraction exactly. API representations should preserve exact integer values across languages and runtimes.

The current schema stores bucket projections as PostgreSQL BIGINT values. Domain services must additionally validate range, sign, authorization and transaction invariants before any future mutation.

## 7. Trust and responsibility boundary

~~~mermaid
flowchart LR
    UI["Platform UI / bot"] --> ADAPTER["Platform adapter"]
    ADAPTER --> AUTH["Integration authentication"]
    AUTH --> POLICY["Core authorization and domain rules"]
    POLICY --> LEDGER["Core accounting"]
    LEDGER --> DB["Core database"]
    UI -. "must not write" .-> DB
~~~

The database is private to the Core. Integrations should call documented APIs rather than connect to PostgreSQL or calculate authoritative balances themselves.

## 8. Current implementation boundary

On \`main\` today:

- Rust/Axum/Tokio service startup and graceful shutdown.
- PostgreSQL pool initialization and SQLx migrations.
- Initial tables for users, platform identities, wallets, ledger accounts, ledger transactions, ledger postings and wallet balance projections.
- \`GET /health\` and database-backed \`GET /ready\`.

Not yet available on \`main\`:

- Public registration or identity-linking routes.
- Integration API-key management or bearer authentication.
- Wallet read/write endpoints.
- Ledger posting services or public transfers.
- Rewards, catalog, orders, payment providers or fulfillment endpoints.

## 9. Design principles

1. **Core ownership:** the Core is the only authority for balances and financial state.
2. **Platform independence:** business rules do not depend on Discord or another specific client.
3. **Exact arithmetic:** integer quantities only.
4. **Atomicity:** future financial state changes must commit as one database transaction.
5. **Idempotency:** retries must not duplicate financial effects.
6. **Auditability:** financial history must be traceable and append-oriented.
7. **Fail closed:** invalid identity, authorization, accounting or reconciliation state must not result in a financial mutation.
8. **Explicit status:** documentation distinguishes merged implementation from Draft and planned work.
