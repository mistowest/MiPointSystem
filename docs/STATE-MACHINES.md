# Domain State Machines

This document distinguishes implemented database status fields from agreed business lifecycle rules and future workflows. A diagram marked as a policy contract does not imply that its service, endpoint, worker or database table is present on `main`.

## Implemented status fields

The initial migration constrains the following values:

| Entity | Allowed values on main |
|---|---|
| User | `active`, `suspended`, `closed` |
| Platform identity | `pending`, `active`, `revoked` |
| Wallet | `active`, `frozen`, `closed` |

These are database constraints only. The current main branch does not expose lifecycle endpoints or transition authorization for them.

## Purchase reservation policy contract

The agreed purchase policy is to reserve funds before fulfillment, then commit the debit only after the purchase is confirmed. The default reservation lifetime is two minutes.

```mermaid
stateDiagram-v2
    [*] --> Reserved: atomically reserve available MPT
    Reserved --> Committed: purchase confirmed
    Reserved --> Released: failure or cancellation
    Reserved --> Expired: TTL elapsed
    Expired --> Released: release reserved funds
    Committed --> [*]
    Released --> [*]
```

Required invariants for the eventual implementation:

- Reservation creation must be atomic with available-balance validation.
- Concurrent purchases must not reserve the same spendable balance.
- A reservation and its terminal operation must be idempotent.
- Commit must debit the reserved amount once; release must make it spendable again.
- Expiration must not silently commit a purchase.
- The configured priority for purchase consumption is promotional, then earned, then purchased.

**Availability:** this is an agreed business contract, not an implemented main-branch state machine. The initial schema has no reservation table.

## Payment attempt policy contract

A provider payment and an MPT checkout are distinct concerns. Provider callbacks and polling responses are untrusted observations until the Core validates the provider identity, amount, currency and allowed state transition.

```mermaid
flowchart TD
    A["Payment attempt created"] --> B["Awaiting provider result"]
    B -->|"verified success"| C["Success recorded"]
    B -->|"verified failure or cancellation"| D["Failure recorded"]
    B -->|"timeout or uncertain result"| E["Reconciliation required"]
    E -->|"verified terminal result"| C
    E -->|"verified terminal result"| D
    E -->|"conflict or late success"| F["Manual review"]
```

A late success after a previously recorded failure/cancellation must not be treated as an ordinary success without review. Provider IDs and exact expected amount/currency must be checked against the immutable order/payment snapshot.

**Availability:** provider adapter and reconciliation work described in Draft pull requests are not part of `main`.

## Reward allocation policy contract

Rewards use a separately controlled Treasury budget. The defined budget is 7% of eligible net purchases after fees, refunds and chargebacks. Rewards must not write directly to the Core ledger outside the authorized financial service.

A deficit blocks new distributions. Per-reward and daily limits are required, but their numeric values must be explicitly configured rather than inferred from this document.

**Availability:** no Rewards Treasury or grant lifecycle is implemented in the initial main schema.

## Change control

When a state machine becomes executable code, document its persisted states, legal transitions, actor permissions, idempotency key, timeout/recovery behavior and audit event. Update the status labels here and in `ROADMAP.md` only after the implementation is merged into main.
