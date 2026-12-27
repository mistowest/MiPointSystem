# Commerce, Orders and Fulfillment

## 1. Domain overview

The planned commerce domain supports products/offers, customer orders, payment attempts and eventual fulfillment. It must preserve a strict boundary between payment confirmation and delivery of a benefit.

~~~mermaid
flowchart LR
    CATALOG["Catalog and published offer"] --> ORDER["Order snapshot"]
    ORDER --> CHECKOUT["Checkout"]
    CHECKOUT --> PAYMENT["Payment attempt"]
    PAYMENT -->|verified settlement| PAID["Paid order"]
    PAID --> FULFILL["Authorized fulfillment"]
    FULFILL --> ENTITLEMENT["Entitlement / delivery record"]
~~~

This is the target lifecycle. The current main branch does not expose commerce endpoints or fulfillment capabilities.

## 2. Catalog concepts

A product describes what is offered. An offer is a versioned commercial definition with price and currency. Published offers should be immutable snapshots for new orders; changes should create a new offer version rather than silently changing the terms of an existing order.

The intended catalog model distinguishes draft, published and retired offers, and product types such as digital goods and services. Exact product schemas and publication rules must be confirmed against the merged implementation before clients depend on them.

## 3. Order snapshot

An order should retain the exact commercial terms accepted at creation: product/offer reference, description, quantity, price, currency and relevant version identifiers. Checkout must use this immutable order snapshot as its source of truth, not a client-supplied amount.

## 4. Checkout paths

~~~mermaid
flowchart TD
    ORDER["Pending order"] --> METHOD{"Selected payment method"}
    METHOD -->|MiPoint| MPT["Reserve wallet balance"]
    METHOD -->|Pix / fiat| FIAT["Create provider payment attempt"]
    MPT --> MPTSTATE{"MPT reservation outcome"}
    MPTSTATE -->|confirmed| PAID["Paid"]
    MPTSTATE -->|failed / expired| PENDING["Remain unpaid or require retry"]
    FIAT --> PROVIDER["Provider settlement"]
    PROVIDER --> VALIDATE["Validate provider evidence"]
    VALIDATE -->|verified success| PAID
    VALIDATE -->|pending / failed| PENDING
    PAID --> DELIVERY["Future authorized fulfillment"]
~~~

MPT checkout and fiat checkout are distinct paths. A fiat payment does not imply an MPT credit conversion unless a separate approved policy and implementation explicitly provide it.

## 5. Fulfillment boundary

Payment settlement and fulfillment are separate state transitions. A paid order may be eligible for fulfillment, but delivery must still be authorized, idempotent and auditable. The system should record attempts, external delivery references and outcomes so retries do not deliver the same entitlement twice.

The exact entitlement types, administrative roles, approval requirements and first supported delivery categories require explicit product/security decisions. No automated delivery should be enabled by inference.

## 6. Failure handling

- Checkout failure must not mark an order paid.
- Payment provider uncertainty must be reconciled.
- Duplicate settlement events must not duplicate order transitions.
- Fulfillment retries must use a stable idempotency identity.
- A delivery failure must remain visible and recoverable.
- Manual review must be available for conflicting or ambiguous outcomes.

## 7. Current implementation status

The current main branch has no public catalog, order, checkout or fulfillment API. These domain descriptions document intended behavior and approved design direction; they are not claims of live commerce functionality.
