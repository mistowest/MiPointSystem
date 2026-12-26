# MiPoint Ledger Specification

**Status:** Technical baseline; economic policies marked pending are not enabled.  
**Scope:** PostgreSQL accounting model for integer MPT credits and funded Rewards allocations.

## 1. Source of truth

The ledger is the authoritative record of every MPT issuance, redemption, reversal, and adjustment. Wallet balances are read projections linked to a specific liability account and provenance bucket.

No API, worker, Discord integration, or administrator may edit a balance directly. A balance change must be represented by a balanced ledger transaction.

All MPT values are signed BIGINT integers. BRL payment amounts belong to the payment/Treasury domain and must not be mixed with MPT amounts.

## 2. Provenance buckets

Each user wallet has three liability accounts:

| Bucket | Meaning |
| --- | --- |
| purchased | MPT obtained through a completed purchase |
| earned | MPT awarded through approved participation or activities |
| promotional | MPT granted through campaigns or promotional actions |

These are provenance categories of one currency, not separate currencies.

The database enforces at most one liability account per wallet and bucket. The balance projection references that exact account through a composite foreign key.

## 3. Sign convention

The `ledger_postings.amount` convention is:

- Positive amount: debit.
- Negative amount: credit.
- Every transaction must have at least two postings.
- The signed sum of all postings in one transaction must equal zero.
- Zero-value postings are forbidden.

For a liability account, its balance is `-SUM(postings.amount)`. A negative posting increases the liability balance; a positive posting decreases it.

## 4. System chart of accounts

The migrations seed these system accounts:

| Code | Account | Type | Intended use |
| --- | --- | --- | --- |
| SYS_MPT_ISSUANCE | MPT issuance control | equity | Counter-account for purchased MPT issuance |
| SYS_REWARD_EXPENSE | Legacy reward issuance expense | expense | Retained for compatibility; not the funding source for new Rewards grants |
| SYS_PROMO_EXPENSE | Promotional issuance expense | expense | Counter-account for separately authorized promotional credits |
| SYS_MPT_REDEMPTION | MPT redemption | income | Counter-account when MPT is consumed for an ecosystem benefit |
| SYS_REWARD_TREASURY | Funded MPT reward treasury | liability | Finite MPT balance backing authorized Rewards grants |
| SYS_REWARD_FUNDING | Reward treasury funding control | equity | Counter-account when funded MPT capacity is added to the treasury |

User wallet accounts are liability accounts with one of the three provenance buckets.

These are MPT-denominated operational accounts, not a substitute for BRL bookkeeping or statutory accounting. The BRL funding records and the MPT treasury ledger must be reconciled but remain separate accounting domains. A qualified accountant must validate the final chart and treatment before real payments.

## 5. Funded Rewards allocations

The Core stores finite integer-MPT allocations in `reward_mpt_allocations`. Each allocation identifies its funding origin (`sales_share` or `extraordinary`), a unique source reference, its original authorized amount, remaining amount, consumed amount, and scoped idempotency key. The Rust Rewards service creates sales-share allocations and consumes them through atomic, idempotent operations. Extraordinary funding is rejected until an administrative authorization workflow exists.

The database enforces:

`allocated_amount = remaining_amount + consumed_amount`

The immutable `reward_mpt_allocation_movements` table links each funding or grant movement to a balanced ledger transaction. Idempotent movement receipts contain immutable operation identifiers and amounts; callers query the current allocation balance separately. Deferred constraints verify that:
- A funding movement credits `SYS_REWARD_TREASURY` by exactly the recorded amount.
- A grant movement debits `SYS_REWARD_TREASURY` by exactly the recorded amount.
- Allocation counters reconcile to immutable funding and grant movement history at commit.
- Allocation identity, source reference, and original funded amount cannot be rewritten or deleted.

A funded allocation is not itself a BRL balance. Rewards Treasury remains responsible for the 7% calculation, package-price snapshot, rounding down, BRL residuals, refunds, chargebacks, and extraordinary funding authorization. It submits an authorized integer-MPT allocation to the Core; the Core records the allocation and its funding ledger transaction.

### Funding a 100 MPT allocation

| Account | Amount |
| --- | ---: |
| SYS_REWARD_FUNDING | +100 |
| SYS_REWARD_TREASURY | -100 |
| **Total** | **0** |

### Granting 40 MPT from that allocation

| Account | Amount |
| --- | ---: |
| SYS_REWARD_TREASURY | +40 |
| User earned liability | -40 |
| **Total** | **0** |

After the grant, the allocation has 60 MPT remaining and 40 MPT consumed. The treasury liability balance is reduced by 40 MPT.

The legacy `SYS_REWARD_EXPENSE` account is not a source of new funded reward credits. The generic wallet transaction service rejects credits to the `earned` bucket; earned credits must go through the funded Rewards grant operation, which locks the allocation and wallet, checks available capacity, writes the ledger postings and movement record, updates both projections, and commits them together. The database guard in migration `0004_funded_earned_credit_guard.sql` rejects any new credit to an earned wallet liability unless the same balanced transaction debits `SYS_REWARD_TREASURY` for the exact amount and has exactly one matching immutable `grant` movement in `reward_mpt_allocation_movements`. This prevents generic wallet-credit paths and direct treasury postings from bypassing funded allocations at the ledger boundary.

## 6. Idempotency

Every financial write must provide:
- `idempotency_scope`: stable integration/client identifier.
- `idempotency_key`: stable operation key.
- `request_hash`: SHA-256 of a canonical representation of the request.
- Optional external provider and payment identifiers.

The database enforces uniqueness of `(idempotency_scope, idempotency_key)` and, when present, `(external_provider, external_payment_id)`.

Application behavior:
1. Same scope, key, and hash: return the original operation result.
2. Same scope and key with a different hash: return a conflict; do not mutate the ledger.
3. Repeated provider payment identifier: never issue MPT twice.
4. Missing key or invalid hash: reject the request.

The database stores the hash but does not canonicalize arbitrary request JSON. Canonicalization and hash comparison belong to the application service.

## 7. Atomic posting and concurrency

A financial write must use one PostgreSQL transaction for:
1. Claiming the idempotency key.
2. Locking affected allocation and wallet rows in a deterministic order.
3. Checking allocation capacity, wallet status, and applicable limits.
4. Creating the ledger transaction and all postings.
5. Updating allocation counters and wallet projections.
6. Inserting immutable allocation movement records.
7. Committing the operation result.

If any step fails, the entire transaction rolls back. Concurrent grants against one allocation must serialize on its allocation row. A transaction must never rely on a balance read performed before acquiring the row locks.

## 8. Projection and reconciliation

For each wallet and bucket, the projection is linked to its corresponding ledger liability account.

The expected projection value is:

`expected_balance = -SUM(ledger_postings.amount)`

The Core runs an MPT reconciliation worker at startup and every 60 seconds. It compares every wallet liability projection with the aggregate of its ledger postings, including accounts whose aggregate is zero, and compares the `SYS_REWARD_TREASURY` liability balance with the sum of remaining funded allocations. Each run is persisted with its mismatch count and treasury totals. A singleton health state is updated transactionally. New reward grants take a shared lock on that state and are rejected until a successful reconciliation has completed; an unhealthy run therefore blocks new grants. Reconciliation takes an exclusive lock, so a grant cannot race past a newly detected divergence. Idempotent replays of already committed grants remain readable. Divergence is logged at error level for operational monitoring; automatic balance rewriting is prohibited.

## 9. Immutability and corrections

The database migration enforces:
- At least two postings and zero signed sum at commit.
- No zero-value postings.
- No UPDATE, DELETE, or TRUNCATE of ledger history.
- No posting may be appended after the transaction that created its parent ledger transaction has committed.
- Reward allocation source identity and original amount are immutable.
- Allocation movement history is append-only.
- Corrections require compensating transactions and explicit allocation adjustments; historical records are never erased.

These protections are defense in depth, not protection against a PostgreSQL superuser or an attacker who controls the database host. Production must use separate migration and runtime roles, restricted network access, external backups, and independently stored audit checkpoints.

## 10. Refunds, reversals, and expiry

A payment adjustment must reference the original sale and its original package-price snapshot. A BRL refund or chargeback changes the Rewards funding calculation in the Treasury domain. It does not directly rewrite an MPT allocation or erase a grant.

If the affected MPT has already been distributed, Treasury records the resulting deficit and blocks further distribution until it is covered by future eligible funding or an authorized extraordinary top-up. Legitimate recipients are not automatically debited. Any correction to MPT ledger history requires a compensating transaction.

## 11. Cryptographic audit evolution

A later phase may add canonical transaction digests, Merkle roots, and signed periodic checkpoints. Checkpoint metadata must identify the hash/signature algorithm, key version, and canonical encoding version.

Post-quantum signatures such as ML-DSA-65 may be evaluated for checkpoint signatures after reviewing maintained, audited implementations. This is not required for the initial ledger invariants.

## 12. Integration authentication

Platform clients authenticate with bearer API keys issued to an integration identity bound to one external platform. Existing integrations created before platform binding may remain unconfigured until an internal one-time platform assignment; they cannot use wallet lookup while the platform is null. The raw token is returned once at issuance; PostgreSQL stores only its SHA-256 digest. Keys carry a fixed, validated scope set and may have an expiry. Revocation is permanent and takes effect on the next authentication attempt. Key identity, hash, scopes and expiry are immutable; key and integration records cannot be deleted.

The versioned API middleware rejects missing, malformed, expired, revoked, or suspended-client credentials before entering protected routes. Database failures return service-unavailable rather than being treated as invalid credentials. The authenticated integration identity and scopes are attached to the request context; route handlers must explicitly require the scope appropriate to each operation. `GET /v1/integration` returns only the authenticated caller's integration identity, bound platform and granted scopes. `GET /v1/wallet` additionally requires `wallet:read`, accepts an external user ID, and resolves it only within the integration's bound platform; it does not accept an arbitrary wallet UUID. `GET /v1/wallet/history` uses the same identity and scope boundary, supports keyset pagination with the paired `before_created_at` and `before_transaction_id` cursor, and optional `transaction_type`, `from`, and `until` filters. `POST /v1/wallet/purchases` requires `wallet:write`, resolves the wallet through the integration's platform-bound verified identity, and debits promotional, earned, then purchased balances in that exact order. It writes one balanced ledger transaction and updates only the consumed bucket projections atomically. The response records the immutable per-bucket debit breakdown; an idempotent replay returns the original breakdown. MPT amounts in JSON responses are decimal strings so JavaScript clients cannot lose integer precision.

API-key issuance and revocation remain internal administrative operations. No public endpoint can create keys, issue arbitrary credits, fund Rewards, grant MPT, or trigger payments until a separate administrative authorization flow and route-specific scope checks are implemented. The wallet purchase endpoint is a constrained debit-only operation; it cannot select a bucket or spend more than the combined unreserved balance. Purchase reservations hold a bucket-level allocation for 120 seconds by default. Reservation creation serializes on the wallet, subtracts all unexpired pending holds before allocating promotional, earned, then purchased balances, and stores immutable per-bucket allocations. A successful completion posts the balanced ledger transaction and updates projections atomically; cancellation or expiry releases the hold without creating ledger postings. The expiry worker sweeps stale holds every 15 seconds. All other wallet debit paths also exclude active reservation holds.

## 13. Acceptance tests

The PostgreSQL integration harness in `scripts/test-ledger-schema.sh` verifies ledger invariants, funded treasury allocations, partial grant consumption, allocation reconciliation, immutability, and rejection of unfunded earned credits. Application-level tests must additionally cover concurrent grants, idempotency races, request-hash conflicts, projection reconciliation, wallet freezing, integration-key authentication and revocation, route authentication, scope rejection, platform isolation, wallet-history pagination, ordered promotional/earned/purchased purchase debits, purchase idempotency and replay, payment webhook replay, and complete rollback after injected failures.
