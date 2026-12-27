# Commerce Domain Specification

**Status:** Order creation, Z.PAY Pix checkout, signed webhooks, reservation-backed MPT checkout, and a durable fulfillment task outbox/worker handoff implemented; automatic product delivery, entitlement records, refunds, and entitlement mutations remain disabled.  
**Scope:** Catalog, orders, payment linkage, fulfillment, and entitlements in MiPointSystem.

## 1. Domain boundaries

Commerce describes what can be purchased, records an immutable order snapshot, coordinates payment, and records fulfillment. It is not a second wallet or ledger.

- The MiPoint ledger remains the sole authority for MPT balances and MPT debits.
- The payment domain remains the authority for provider payment state and BRL amounts.
- Commerce owns catalog publication, order lifecycle, order-line snapshots, and fulfillment/entitlement records.
- Discord and other platform clients consume the versioned API; they do not mutate orders, payments, wallets, or entitlements directly.
- No commerce operation may write wallet projections or ledger postings directly.

## 2. Catalog

A catalog product is a sellable definition, not an inventory unit or an entitlement instance.

Proposed product fields:
- Stable UUID and immutable public SKU.
- Name and description.
- Product kind, initially digital or service.
- Publication state: draft, active, or archived.
- Creation and update timestamps.

A product may have versioned price offers. An offer identifies exactly one currency and a positive integer amount:
- BRL amounts are stored in integer centavos.
- MPT amounts are stored as positive integer MPT.
- Floating-point monetary values are forbidden.
- One offer cannot mix BRL and MPT.
- Historical order lines retain the exact offer, currency, amount, product name/SKU, and relevant fulfillment configuration captured at checkout. Editing or archiving a product must never rewrite existing orders.

Catalog write endpoints must remain unavailable until an administrative authorization mechanism exists. The initial read API requires the `catalog:read` integration scope and exposes only active products with published offers.

## 3. Orders and order snapshots

An order is an immutable commercial agreement once checkout begins. The initial POST /v1/orders endpoint creates only a pending_payment order; it does not confirm payment, reserve inventory, or mutate a wallet or ledger. It contains:
- Stable order UUID and unique human-readable order reference.
- Customer identity resolved through the authenticated integration's configured platform.
- Currency and integer total.
- Immutable line snapshots (SKU, product name, quantity, unit price, line total, and fulfillment kind).
- Idempotency scope/key and canonical request hash.
- Creation, optional expiry, and lifecycle timestamps.

The first implementation should support one currency per order. Mixed BRL/MPT carts are prohibited until an explicit conversion and accounting policy is approved.

Order-line arithmetic must use checked integer operations. Quantity must be positive and bounded. The database must enforce positive amounts and valid state transitions.

Proposed order states:
- pending_payment: created, awaiting confirmed payment.
- paid: payment provider or MPT debit has been authoritatively confirmed.
- fulfillment_pending: payment is confirmed but benefits are not yet fully delivered.
- fulfilled: every line has a recorded successful fulfillment.
- cancelled: order ended without payment.
- refund_pending: a refund has been requested and is awaiting provider confirmation.
- refunded: refund is authoritatively confirmed.

A timeout is not proof of payment failure. Expired pending orders may be cancelled only after the payment domain confirms there is no successful payment. Duplicate or out-of-order provider events must not move an order backwards. The initial order-creation stage leaves expires_at unset because the pending-order expiration and late-payment policy has not yet been approved; no automatic cancellation worker is enabled.

## 4. Payment boundary

Commerce must not treat a browser redirect, client callback, or unverified webhook as proof of payment.

- BRL payments are confirmed only by the payment adapter after provider authentication/signature validation and authoritative status verification.
- MPT checkout is exposed through `POST /v1/orders/{order_reference}/mpt` with `payments:write`. It creates an idempotent `mipoint` attempt, reserves the immutable order amount using the Core's two-minute reservation lifecycle, completes the reservation, then records payment success. Spending priority remains promotional → earned → purchased. A pending reservation is not payment; a reconciliation worker recovers committed, expired, released, or orphaned attempts after process interruption.
- Payment attempts have provider-neutral IDs and idempotency keys, with provider-specific identifiers stored separately. The internal foundation snapshots the order currency/amount, persists a stable provider idempotency key before any outbound request, allows one active attempt per order, and protects provider references from replacement.
- Provider events are append-only, deduplicated by provider event ID, payload-hashed (raw payloads are not retained), and processed idempotently. The Z.PAY webhook verifies the timestamped HMAC-SHA256 signature over the exact raw body before calling the internal verified-event service.
- Late success after a failed/cancelled attempt or a closed order is recorded for manual review; it must not silently mark the order paid. Z.PAY Pix checkout is exposed only through the authenticated payments:write route; order status and payment attempts are readable only with orders:read and the same integration/platform binding. The webhook is public but signature-verified and body-size limited.
- Payment amount and currency must match the immutable order total exactly before the order can become paid.
- Provider credentials are deployment secrets and must never be stored in catalog/order rows or logs.

The current Z.PAY adapter creates and retrieves Pix charges through the provider API, uses a persisted provider idempotency key across uncertain retries, and accepts payment.created, payment.paid, payment.failed, and payment.expired events only after signature and snapshot validation. A 30-second reconciliation worker polls referenced pending/processing attempts and recently failed/cancelled attempts, validates provider reference and exact BRL amount, and recovers missed webhooks; late success after failure enters manual review. Production and sandbox attempts use separate provider namespaces and webhook secrets. Sandbox events additionally require X-ZPay-Sandbox: 1, a sandbox. event prefix, and livemode=false. Pix amounts are constrained to the provider's documented R$ 2–R$ 2,000 range; provider expiry cancels the attempt but does not automatically cancel the order. Provider settlement timing, fee accounting, refunds, and chargebacks remain outside this implementation.

## 5. Entitlements and fulfillment

An entitlement is a durable record that a customer is authorized to receive or use a purchased benefit. It is distinct from an MPT wallet balance and from the order itself.

Each successful fulfillment must reference:
- The originating order and order line.
- The customer identity.
- The entitlement kind and a stable external/internal reference.
- A unique idempotency key.
- Grant timestamp and current lifecycle state.

The database must prevent duplicate fulfillment for the same order line and fulfillment operation. A retry after a timeout must return the original fulfillment result rather than issue a second key, license, role, or benefit.

The initial entitlement model should support a generic grant record and typed metadata, but must not assume that every digital product is a game key. Sensitive delivery material (for example, a license key) must be encrypted at rest, excluded from logs, and revealed only to the entitled customer through an authorized read operation.

Fulfillment workers must claim work safely under concurrency. Payment confirmation and entitlement creation must be recoverable across process restarts; do not rely on an in-memory task or a single HTTP request to finish delivery.

The current implementation adds a durable `commerce_fulfillment_tasks` outbox row in the same database transaction that accepts a verified payment and transitions its order to `paid`. The unique order constraint makes enqueue idempotent. A worker claims tasks with an integration-scoped lease using `FOR UPDATE SKIP LOCKED`; expired leases can be reclaimed. Worker IDs must be unique per concurrently running worker process. Snapshot loading holds a row-level share lock on the leased task for the duration of the read transaction, preventing lease reclamation between authorization and loading order lines. Workers load only immutable order-line snapshots while holding an active lease, then complete the task and transition the order to `fulfilled` atomically. Completion replays with the same delivery reference are idempotent; a different reference is rejected. Failed attempts can be returned to the queue with a bounded retry delay.

This is a generic handoff mechanism, not an automatic delivery integration. No worker is currently started by the service, no entitlement is created, no secret delivery material is stored, and the authenticated integration worker API is exposed through dedicated fulfillment scopes; no administrative override is available. A downstream adapter must use the stable task UUID as its own idempotency key and enforce its own authorization and secret-handling requirements.

## 6. Refunds, reversals, and revocation

Refund confirmation and entitlement revocation are separate facts.

- A refund request does not itself reverse a ledger entry or revoke an entitlement.
- A provider-confirmed refund is recorded as a new immutable event.
- MPT refunds, when supported, must be new balanced ledger transactions; historical postings are never edited or deleted.
- Whether an entitlement is revoked, retained, or manually reviewed after a refund depends on product type and the applicable commercial policy. This must be explicit per product/offer before automated revocation is enabled.
- Chargebacks and provider disputes must be represented independently from ordinary refunds.

No automated refund or entitlement-revocation endpoint should be enabled until these policies and authorization requirements are implemented.

## 7. Security and API constraints

- Every customer-facing order/entitlement lookup is scoped by the integration's platform and verified external identity.
- Never accept arbitrary wallet, user, order-owner, or entitlement-owner UUIDs from an untrusted client.
- Mutating operations require explicit scopes and idempotency.
- Administrative catalog changes, manual fulfillment, refunds, and overrides require an administrative authorization flow with audit records.
- Responses must not expose provider secrets, raw payment credentials, encrypted delivery material, or internal database identifiers unnecessarily.
- All financial and fulfillment transitions must be auditable and append-only where they represent historical facts.

## 8. Implementation sequence

1. [x] Add catalog product and versioned offer schema, constraints, and scoped read-only active catalog API.
2. [x] Add scoped order creation with immutable catalog snapshots and idempotency, without claiming payment success.
3. [x] Add internal provider-neutral payment attempts and verified event inbox.
4. [x] Add Z.PAY Pix charge creation, retry-safe provider idempotency, signed webhook processing, scoped order status reads, and provider-status reconciliation.
5. [x] Integrate MPT checkout using the existing wallet reservation lifecycle; do not treat a Z.PAY Pix payment as an MPT wallet credit.
6. [~] Add durable idempotent fulfillment task outbox and leased worker handoff; automatic delivery and entitlement records remain pending.
7. Add refund/dispute workflows only after product-specific revocation and accounting policies are approved.

Each stage must include PostgreSQL invariant tests, service tests for concurrency/idempotency, scoped HTTP tests, and CI validation on the final commit.

## 9. Decisions required before enabling production commerce

The following are deliberately not guessed by this technical contract:
- Which product kinds and fulfillment mechanisms are enabled first.
- Whether catalog offers may be priced in both BRL and MPT at launch.
- Whether any offer has finite inventory, and how inventory is reserved/released.
- Pending-order expiration and late-payment handling rules.
- [x] MPT is an accepted payment method for MPT-priced orders; the Core wallet reservation lifecycle is authoritative for debits.
- Per-product refund eligibility and entitlement revocation/retention policy.
- Which administrative roles may publish products, adjust offers, fulfill manually, and approve refunds.

These decisions must be recorded before the corresponding production write paths are enabled.
