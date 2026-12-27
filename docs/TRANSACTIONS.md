# Transactions, Spending and Reservations

## 1. Financial operation model

A financial operation is a domain command that may create one or more ledger postings and update derived wallet state. It must be authorized, validated, atomic, idempotent and auditable.

The current main branch has foundational ledger and wallet tables, but no public financial mutation service or transaction endpoint.

## 2. MiPoint balance provenance

A wallet has three buckets:

- promotional: promotional credits;
- earned: credits received through eligible earning processes;
- purchased: credits acquired through purchase processes.

The project's defined purchase-consumption priority is:

1. promotional;
2. earned;
3. purchased.

A purchase consumes available balance from the higher-priority buckets first, then uses the next bucket for any remaining amount. The operation must fail if the combined eligible balance is insufficient. The policy must be enforced by the Core, not reimplemented by platform clients.

~~~mermaid
flowchart TD
    START["Purchase amount"] --> P["Consume promotional"]
    P --> R1{"Amount remaining?"}
    R1 -->|Yes| E["Consume earned"]
    R1 -->|No| DONE["Covered"]
    E --> R2{"Amount remaining?"}
    R2 -->|Yes| U["Consume purchased"]
    R2 -->|No| DONE
    U --> R3{"Enough purchased balance?"}
    R3 -->|Yes| DONE
    R3 -->|No| FAIL["Reject: insufficient funds"]
~~~

## 3. Reservation lifecycle

The agreed purchase-reservation policy uses a default TTL of two minutes. A reservation temporarily makes the relevant funds unavailable to competing purchases, without immediately posting the final debit to the ledger.

~~~mermaid
stateDiagram-v2
    [*] --> Reserved
    Reserved --> Committed: purchase confirmed
    Reserved --> Released: failed or cancelled
    Reserved --> Expired: TTL elapsed
    Expired --> [*]
    Released --> [*]
    Committed --> [*]
~~~

Required behavior:

- Reserve atomically so concurrent requests cannot commit the same funds.
- Give each logical reservation an idempotent identity.
- Commit the definitive ledger debit only after purchase completion is confirmed.
- Release the reservation on failure or cancellation.
- Expire and release abandoned reservations after the configured TTL.
- Make commit, release and expiration transitions concurrency-safe.
- Ensure duplicate callbacks cannot debit twice.

The two-minute TTL is a project policy. The reservation service and worker are not available on current main.

## 4. Transaction processing

~~~mermaid
sequenceDiagram
    participant Client
    participant Core
    participant Wallet
    participant Ledger
    Client->>Core: Purchase command + idempotency key
    Core->>Core: Authenticate, authorize, validate
    Core->>Wallet: Reserve eligible bucket balances
    Wallet-->>Core: Reservation reference
    Core-->>Client: Pending result
    Note over Core,Ledger: After authoritative completion confirmation
    Core->>Ledger: Post final debit atomically
    Core->>Wallet: Update projection and reservation state
    Core-->>Client: Committed result
~~~

## 5. Reversals and refunds

A correction to a posted financial operation should use a compensating ledger transaction linked to the original transaction. Historical postings should not be silently rewritten.

Refund, chargeback, partial reversal and promotional-credit restoration rules require explicit policy and must preserve bucket provenance. Do not assume that every refund restores the same bucket or that a provider refund automatically means an MPT reversal.

## 6. Failure and retry behavior

A timeout does not prove that an operation failed. The client must query or retry using the same idempotency key. The Core must return the original outcome for an identical request and reject conflicting reuse of the key.

If a reservation outcome is uncertain, reconciliation must determine whether it was committed, released or expired before another debit is attempted.
