# Accounting and Ledger

## 1. Purpose

The ledger is the intended accounting source of truth for MiPoint financial movements. Wallet balance columns are projections used for efficient reads; they must not become an independent authority.

The current initial migration creates the ledger's foundational tables. It does not yet implement a complete posting service, account chart, public financial endpoint or operational reconciliation process on \`main\`.

## 2. Double-entry concept

A double-entry transaction records corresponding postings so that value is accounted for across accounts rather than appearing or disappearing through a direct balance edit.

~~~mermaid
flowchart LR
    OP["Business operation"] --> TX["Ledger transaction"]
    TX --> D["Debit posting"]
    TX --> C["Credit posting"]
    D --> A["Account A"]
    C --> B["Account B"]
    A --> BAL["Account balances"]
    B --> BAL
~~~

For a balanced transaction, the signed posting total must equal zero under the ledger's chosen sign convention. The precise posting convention and account chart must be defined by the ledger service and enforced by database/service invariants before real financial operations are enabled.

## 3. Initial schema

| Table | Role |
|---|---|
| \`ledger_accounts\` | Identifies accounting accounts, their codes and account types. |
| \`ledger_transactions\` | Groups postings into a business transaction and stores references/metadata. |
| \`ledger_postings\` | Stores non-zero signed integer postings against accounts. |
| \`wallet_balances\` | Stores the wallet's bucket-level balance projection. |

Account types in the initial schema are \`asset\`, \`liability\`, \`equity\`, \`income\` and \`expense\`.

A ledger transaction has an optional unique idempotency key, a transaction type, optional reference type/ID, description, JSON metadata and creation timestamp. A posting references one transaction and one account and stores a non-zero BIGINT amount.

## 4. Intended posting lifecycle

~~~mermaid
sequenceDiagram
    participant API as Core service
    participant DB as PostgreSQL
    API->>DB: Begin transaction
    API->>DB: Validate and lock affected records
    API->>DB: Insert ledger transaction
    API->>DB: Insert balanced postings
    API->>DB: Update wallet projection
    API->>DB: Store idempotency result
    API->>DB: Commit
    DB-->>API: Commit result
    API-->>API: Return canonical operation result
~~~

All related writes must be atomic. A failed step must roll back the entire operation. Retrying the same logical request must not create another financial effect.

## 5. Idempotency

Idempotency protects against duplicated effects when clients retry after timeouts or uncertain network outcomes. A future mutation service should scope an idempotency key to the caller and operation, persist enough request identity to detect conflicting reuse, and return the original result for an identical replay.

The initial schema includes a unique optional key on \`ledger_transactions\`. That column alone is not a complete idempotency protocol; request hashing, scope, conflict behavior and replay responses belong to the service/API contract.

## 6. Projection consistency

For each wallet and bucket, the projection must match the balance derived from the authoritative postings associated with the relevant liability accounts. Projection updates and ledger postings must occur in the same database transaction.

A reconciliation process should detect missing accounts, missing projections, unexpected negative values and any difference between derived and stored balances. Financial writes should fail closed when the system cannot establish a trustworthy accounting state.

## 7. Immutability and corrections

Posted financial history should be append-oriented. A correction should be represented by a compensating transaction with an explicit reference to the original operation, not by silently rewriting historical postings.

The current schema does not yet enforce every immutability or balancing rule by itself. These constraints must be completed in service logic, database constraints/triggers where appropriate, and automated tests before production use.

## 8. Precision

MPT amounts are integers. Do not use floating-point values for ledger amounts or balance calculations. Validate conversions and arithmetic for overflow; the initial schema uses PostgreSQL BIGINT for posting amounts and bucket projections.

## 9. Current implementation boundary

Implemented in the initial \`main\` migration: ledger account, transaction and posting tables, non-zero posting constraint, foreign keys and indexes.

Not implemented on current \`main\`: a public posting API, complete account chart, transaction balancing service, wallet mutation service, reversal service, idempotency replay protocol, or recurring reconciliation worker.
