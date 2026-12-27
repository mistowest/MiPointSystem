# Data Model

This page describes the schema present in `main` migration `0001_initial_schema.sql`. It is not a specification of tables that may exist only in feature branches.

## Entity relationship diagram

```mermaid
erDiagram
    USERS ||--o{ PLATFORM_IDENTITIES : links
    USERS ||--o| WALLETS : owns
    WALLETS ||--o{ LEDGER_ACCOUNTS : controls
    WALLETS ||--o| WALLET_BALANCES : projects
    LEDGER_TRANSACTIONS ||--|{ LEDGER_POSTINGS : contains
    LEDGER_ACCOUNTS ||--o{ LEDGER_POSTINGS : receives

    USERS {
      uuid id PK
      text status
      timestamptz created_at
      timestamptz updated_at
    }
    PLATFORM_IDENTITIES {
      uuid id PK
      uuid user_id FK
      text platform
      text external_user_id
      text status
      timestamptz verified_at
    }
    WALLETS {
      uuid id PK
      uuid user_id FK
      text status
      timestamptz created_at
      timestamptz updated_at
    }
    LEDGER_ACCOUNTS {
      uuid id PK
      text code UK
      text name
      text account_type
      uuid owner_wallet_id FK
    }
    LEDGER_TRANSACTIONS {
      uuid id PK
      text idempotency_key UK
      text transaction_type
      text reference_type
      text reference_id
      text description
      jsonb metadata
      timestamptz created_at
    }
    LEDGER_POSTINGS {
      uuid id PK
      uuid transaction_id FK
      uuid account_id FK
      bigint amount
      timestamptz created_at
    }
    WALLET_BALANCES {
      uuid wallet_id PK,FK
      bigint purchased
      bigint earned
      bigint promotional
      timestamptz updated_at
    }
```

## Tables and constraints

| Table | Purpose | Enforced constraints |
|---|---|---|
| `users` | Global MiPoint person/account record. | UUID primary key; status is active, suspended or closed. |
| `platform_identities` | Maps an external platform account to a MiPoint user. | Foreign key to users; unique `(platform, external_user_id)`; status is pending, active or revoked. |
| `wallets` | One global wallet per user. | Unique user foreign key; status is active, frozen or closed. |
| `ledger_accounts` | Accounting accounts, optionally owned by a wallet. | Unique code; account type is asset, liability, equity, income or expense. |
| `ledger_transactions` | Header and metadata for an accounting transaction. | Unique nullable idempotency key; JSONB metadata defaults to an empty object. |
| `ledger_postings` | Signed integer postings against ledger accounts. | Foreign keys to transaction and account; amount cannot be zero. |
| `wallet_balances` | Fast balance projection by provenance bucket. | One row per wallet; each bucket is non-negative. |

All MPT quantities use integer `BIGINT` values. Floating-point amounts are not part of the data model.

## Important interpretation

- The schema enforces one wallet per user, but does not automatically create that wallet.
- The identity uniqueness constraint prevents the same external platform identity from being linked twice. It does not itself prove ownership or verification.
- `verified_at` is nullable metadata; verification workflows are not implemented by this migration.
- `ledger_postings.amount` is signed. The migration does not add a deferred constraint or trigger that guarantees each transaction balances to zero.
- `wallet_balances` is explicitly a projection. The migration does not implement projection maintenance or prove that it matches the ledger.
- The database does not yet encode the purchase spending priority, reward budget, reservation TTL or payment-provider state machine.

## Indexes in the initial migration

- `platform_identities(user_id)`
- `ledger_transactions(created_at DESC)`
- `ledger_postings(transaction_id)`
- `ledger_postings(account_id)`

## Schema evolution

SQLx applies migrations from the repository's `migrations/` directory at service startup. Schema changes must be additive/reviewable migrations; do not edit an already-applied migration to represent a later production change. Update this page and the domain documentation alongside every schema change.
