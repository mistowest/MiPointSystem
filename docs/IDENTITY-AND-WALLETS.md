# Identity and Wallets

## 1. Identity model

The initial schema separates a canonical MiPoint user from the external accounts through which that person accesses participating platforms.

~~~mermaid
erDiagram
    USERS ||--o{ PLATFORM_IDENTITIES : links
    USERS ||--|| WALLETS : owns
    WALLETS ||--|| WALLET_BALANCES : projects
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
    }
    WALLET_BALANCES {
      uuid wallet_id PK,FK
      bigint purchased
      bigint earned
      bigint promotional
    }
~~~

### User

A row in \`users\` represents the canonical MiPoint account. Its current status constraint permits \`active\`, \`suspended\` or \`closed\`.

### Platform identity

A row in \`platform_identities\` links one canonical user to an external account. The pair \`(platform, external_user_id)\` is unique. Identity status is constrained to \`pending\`, \`active\` or \`revoked\`; \`verified_at\` records when verification occurred.

The schema provides storage and constraints. It does not currently expose a public registration or identity-linking endpoint on \`main\`.

### Wallet

A row in \`wallets\` belongs to exactly one MiPoint user, and \`user_id\` is unique. The initial status constraint permits \`active\`, \`frozen\` or \`closed\`.

The intended invariant is one global wallet per MiPoint user, not one wallet per platform.

## 2. Balance buckets

The \`wallet_balances\` projection contains three non-negative BIGINT values:

| Bucket | Provenance represented |
|---|---|
| \`promotional\` | Promotional credits. |
| \`earned\` | Credits received through eligible earning/reward processes. |
| \`purchased\` | Credits acquired through purchase processes. |

The buckets preserve provenance. They should not be collapsed into one number when a policy depends on where credits came from.

The initial schema does **not** define complete earning, spending, expiration, transfer, refund or chargeback policies. Those rules must be implemented by Core services and documented when approved. Do not infer a spending priority from the existence or order of database columns.

## 3. Balance projection

A projection is a read-optimized representation of a balance. The accounting ledger is intended to be authoritative; the projection must be reproducible and reconcilable from ledger postings once financial posting services are implemented.

~~~mermaid
flowchart LR
    EVENT["Future financial event"] --> POST["Ledger postings"]
    POST --> PROJECTION["Wallet balance projection"]
    PROJECTION --> READ["Fast wallet read"]
    POST --> AUDIT["Audit / reconciliation"]
    AUDIT -. "detect divergence" .-> PROJECTION
~~~

The current \`main\` schema creates both ledger primitives and the projection table, but does not yet contain the financial service that applies postings and updates wallet balances.

## 4. Identity safety requirements

Future identity APIs must:

- Authenticate the calling integration.
- Verify the external identity at the platform boundary.
- Bind an integration to its authorized platform context.
- Prevent one platform client from accessing another platform's identities.
- Reject suspended/closed users or revoked identities where policy requires.
- Avoid exposing internal database identifiers unnecessarily.

These are requirements for future routes and services, not currently exposed endpoints.

## 5. Wallet safety requirements

Before enabling balance reads or mutations, the Core must enforce:

- Wallet ownership and status checks.
- Exact integer arithmetic and checked overflow handling.
- Non-negative available balances.
- Atomic updates across ledger and projections.
- Idempotency for retryable financial requests.
- Concurrency control to prevent double spending.
- Reconciliation and auditable history.

## 6. Current database status

The initial migration creates \`users\`, \`platform_identities\`, \`wallets\` and \`wallet_balances\`. The initial migration also creates ledger account, transaction and posting tables; see [LEDGER.md](LEDGER.md).
