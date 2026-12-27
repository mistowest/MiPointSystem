# Documentation Index

This directory is the technical reference for MiPointSystem. Start with the repository [README](../README.md), then use this index to navigate by domain.

## Foundations

- [System overview](OVERVIEW.md)
- [Architecture](ARCHITECTURE.md)
- [Data model](DATA-MODEL.md) — implemented PostgreSQL entities, keys, constraints and projections.
- [Identity and wallets](IDENTITY-AND-WALLETS.md)
- [Accounting and ledger](LEDGER.md)
- [Security and trust boundaries](SECURITY.md)

## Domain behavior and integrations

- [API reference and contract](API.md)
- [Examples](EXAMPLES.md) — executable health/readiness requests and clearly labeled future-flow sketches.
- [Platform integrations](INTEGRATIONS.md)
- [Transactions, spending and reservations](TRANSACTIONS.md)
- [State machines](STATE-MACHINES.md) — implemented status constraints and future business lifecycle contracts.
- [Rewards](REWARDS.md)
- [Payments and provider integrations](PAYMENTS.md)
- [Commerce, orders and fulfillment](COMMERCE.md)

## Operating and maintaining the project

- [Operations and local development](OPERATIONS.md)
- [Decision register](DECISIONS.md) — confirmed policies and unresolved decisions.
- [Glossary](GLOSSARY.md)
- [Roadmap and implementation status](ROADMAP.md)

## Documentation status convention

Each page must distinguish current main-branch implementation from in-development or planned behavior. A feature in a Draft pull request is not available on main. Proposed routes and diagrams are explanatory contracts until the corresponding code is merged and verified.

When implementation changes, update the relevant domain page and ROADMAP.md in the same pull request.
