# MiPoint Ledger Specification

**Status:** Technical baseline; economic policies marked pending are not enabled.
**Scope:** PostgreSQL accounting model for integer MPT credits.

## 1. Source of truth

The ledger is the authoritative record of every MPT issuance, redemption, reversal, and adjustment. Wallet balances are read projections linked to a specific liability account and provenance bucket.

No API, worker, Discord integration, or administrator may edit a balance directly. A balance change must be represented by a balanced ledger transaction.

All MPT values are signed BIGINT integers. BRL payment amounts belong to the payment domain and must not be mixed with MPT amounts.

## 2. Provenance buckets

Each user wallet has three liability accounts:

| Bucket | Meaning |
| --- | --- |
| purchased | MPT obtained through a completed purchase |
| earned | MPT awarded through approved participation or activities |
| promotional | MPT granted through campaigns or promotional actions |

These are provenance categories of one currency, not separate currencies.

The database enforces at most one liability account per wallet and bucket. The balance projection references that exact account through a composite foreign key.

**Pending economic decisions:** spending priority, promotional expiry, and treatment of a payment refund after some purchased MPT have already been redeemed. Until approved, no spending or refund policy is implied by this schema.

## 3. Sign convention

The ledger_postings.amount convention is:

- Positive amount: debit.
- Negative amount: credit.
- Every transaction must have at least two postings.
- The signed sum of all postings in one transaction must equal zero.
- Zero-value postings are forbidden.

For a wallet liability account, the user-visible balance is:

balance = -SUM(postings.amount)

A negative posting increases the user's MPT liability balance. A positive posting decreases it.

## 4. System chart of accounts

The migration seeds these system accounts:

| Code | Account | Type | Intended use |
| --- | --- | --- | --- |
| SYS_MPT_ISSUANCE | MPT issuance control | equity | Counter-account for purchased MPT issuance |
| SYS_REWARD_EXPENSE | Reward issuance expense | expense | Counter-account for earned MPT |
| SYS_PROMO_EXPENSE | Promotional issuance expense | expense | Counter-account for promotional MPT |
| SYS_MPT_REDEMPTION | MPT redemption | income | Counter-account when MPT is consumed for an ecosystem benefit |

User wallet accounts are liability accounts with one of the three provenance buckets.

These are MPT-denominated operational accounts, not a substitute for BRL bookkeeping or statutory accounting. A qualified accountant must validate the final chart and treatment before real payments.

## 5. Balanced transaction examples

### Purchased issuance: 500 MPT

| Account | Amount |
| --- | ---: |
| SYS_MPT_ISSUANCE | +500 |
| User purchased liability | -500 |
| **Total** | **0** |

### Earned reward: 100 MPT

| Account | Amount |
| --- | ---: |
| SYS_REWARD_EXPENSE | +100 |
| User earned liability | -100 |
| **Total** | **0** |

### Promotional grant: 50 MPT

| Account | Amount |
| --- | ---: |
| SYS_PROMO_EXPENSE | +50 |
| User promotional liability | -50 |
| **Total** | **0** |

### Redemption: 120 MPT

If the approved spending policy allocates 20 promotional, 40 earned, and 60 purchased MPT:

| Account | Amount |
| --- | ---: |
| User promotional liability | +20 |
| User earned liability | +40 |
| User purchased liability | +60 |
| SYS_MPT_REDEMPTION | -120 |
| **Total** | **0** |

The last example illustrates accounting only; the bucket allocation is not yet approved.

## 6. Idempotency

Every financial write must provide:

- idempotency_scope: stable integration/client identifier.
- idempotency_key: stable operation key, e.g. the originating Discord interaction ID.
- request_hash: SHA-256 of a canonical representation of the request.
- Optional external provider and payment identifiers.

The database enforces uniqueness of (idempotency_scope, idempotency_key) and, when present, (external_provider, external_payment_id).

Application behavior must be:

1. Same scope, key, and hash: return the original operation result.
2. Same scope and key with a different hash: return a conflict; do not mutate the ledger.
3. Repeated provider payment identifier: never issue MPT twice.
4. Missing key or invalid hash: reject the request.

The database stores the hash but does not canonicalize arbitrary request JSON. Canonicalization and hash comparison belong to the application service.

## 7. Atomic posting and concurrency

A future posting service must use one PostgreSQL transaction for:

1. Claiming the idempotency key.
2. Locking affected wallet projection rows using SELECT FOR UPDATE in a deterministic order.
3. Checking wallet status and available bucket balances.
4. Creating the ledger transaction and all postings.
5. Updating the linked projection rows.
6. Committing the operation result.

If any step fails, the entire transaction rolls back.

Concurrent spends against one wallet must serialize on the projection rows. A transaction must never rely on a balance read performed before acquiring the row locks.

## 8. Projection and reconciliation

For each wallet and bucket, the projection is linked to its corresponding ledger liability account.

The expected projection value is:

expected_balance = -SUM(ledger_postings.amount)

A reconciliation job must compare every projection row with the aggregate of its ledger postings, including accounts whose aggregate is zero. Divergence must alert operators and place the affected wallet into a safe operational state; automatic balance rewriting is prohibited.

## 9. Immutability and corrections

The database migration enforces:

- At least two postings and zero signed sum at commit.
- No zero-value postings.
- No UPDATE, DELETE, or TRUNCATE of ledger history.
- No posting may be appended after the transaction that created its parent ledger transaction has committed.
- Corrections must use compensating transactions.

These protections are defense in depth, not protection against a PostgreSQL superuser or an attacker who controls the database host. Production must use separate migration and runtime roles, restricted network access, external backups, and independently stored audit checkpoints.

## 10. Refunds, reversals, and expiry

A reversal must reference the original transaction and create new balanced postings. It must never erase the original history.

The schema does not decide what happens when purchased credits have already been spent, whether promotional credits expire, or whether an entitlement can be revoked after delivery. Those are product, consumer-protection, and accounting policies requiring explicit approval.

## 11. Cryptographic audit evolution

A later phase may add canonical transaction digests, Merkle roots, and signed periodic checkpoints. Checkpoint metadata must identify the hash/signature algorithm, key version, and canonical encoding version.

Post-quantum signatures such as ML-DSA-65 may be evaluated for checkpoint signatures after reviewing maintained, audited implementations. This is not required for the initial ledger invariants and must not delay them.

## 12. Acceptance tests

The PostgreSQL integration harness in scripts/test-ledger-schema.sh verifies core schema invariants. Before any financial API is released, add application-level tests for concurrent spends, idempotency races, request-hash conflicts, projection reconciliation, wallet freezing, payment webhook replay, and complete rollback after injected failures.
