# Roadmap and Implementation Status

This document describes the state of the repository without conflating the default branch with open pull requests.

## Status definitions

- **Implemented on main:** merged and present in the default branch.
- **In development:** present only in an open pull request or feature branch.
- **Planned / not confirmed:** not available as an integrated feature. A design or proposal does not make it implemented.

## 1. Current main branch

The current \`main\` branch contains:

- Rust 2024 service using Axum and Tokio.
- Environment-based service configuration.
- PostgreSQL connection pool and SQLx migrations.
- Initial schema for users, platform identities, wallets and wallet balance buckets.
- Initial ledger account, transaction and posting tables.
- Liveness endpoint \`GET /health\`.
- Database-backed readiness endpoint \`GET /ready\`.
- Dockerfile and Docker Compose baseline.
- GitHub Actions checks for formatting, Clippy and Rust tests.

## 2. Not yet available on main

The following are not part of the current default branch:

- Public registration and identity-linking API.
- Integration API-key lifecycle and bearer authentication.
- Scoped wallet read/history/write endpoints.
- Financial posting and purchase debit services.
- Purchase reservation lifecycle and reconciliation.
- Rewards treasury, funded allocations and grant operations.
- Catalog read API, order creation and checkout.
- Payment attempts, Z.PAY Pix adapter and webhook/reconciliation flows.
- Fulfillment and entitlement delivery.
- Administrative roles, permissions and approval workflows.

Some of these capabilities may exist in open Draft pull requests. They remain in development until merged.

## 3. Development sequence

~~~mermaid
flowchart TD
    A["Initial service and database foundation"] --> B["Identity and wallet provisioning"]
    B --> C["Ledger posting and wallet services"]
    C --> D["Integration authentication and scoped APIs"]
    D --> E["Rewards and reconciliation"]
    E --> F["Catalog and order lifecycle"]
    F --> G["Payment providers and checkout"]
    G --> H["Fulfillment and entitlements"]
    H --> I["Operational hardening and production review"]
~~~

This is a high-level sequence, not a promise of delivery dates. Dependencies and business approvals may change the order.

## 4. Business and security decisions

Some capabilities require explicit policy decisions before they can be enabled. Examples include administrative roles, who can publish products, who can approve financial adjustments, reward eligibility/limits, refund and chargeback treatment, and fulfillment authorization.

Documentation must not invent these rules. Unresolved decisions should be recorded as unresolved and the corresponding write paths should remain disabled.

## 5. Release readiness checklist

A feature is not production-ready merely because its endpoint exists. Before enabling financial capabilities, verify:

- [ ] Domain rules and invariants are documented.
- [ ] Authentication and authorization are enforced.
- [ ] Database constraints and atomicity are tested against PostgreSQL.
- [ ] Idempotency and concurrent requests are covered.
- [ ] Failure recovery and reconciliation are implemented.
- [ ] Audit events and operational alerts are defined.
- [ ] Secrets and environment separation are reviewed.
- [ ] Backup and restore procedures are tested.
- [ ] CI passes on the exact commit intended for release.
- [ ] Provider, platform, legal and accounting reviews are complete where applicable.

## 6. Keeping this document accurate

When a pull request is merged, update this page and the relevant domain documentation in the same change. Do not mark a capability as implemented based only on a feature branch, a Draft PR description or a local test result.
