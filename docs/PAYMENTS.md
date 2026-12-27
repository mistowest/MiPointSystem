# Payments and Provider Integrations

## 1. Responsibility boundary

External payment providers process fiat payment methods. MiPointSystem owns the local order/payment state and must validate provider evidence before considering an order paid or allowing a downstream financial action.

A provider success response is not, by itself, authorization to credit MPT or deliver a product.

## 2. Intended payment lifecycle

~~~mermaid
sequenceDiagram
    participant Buyer
    participant Core
    participant Provider
    participant Webhook as Webhook endpoint
    participant Reconcile as Reconciliation worker
    Buyer->>Core: Request checkout
    Core->>Provider: Create payment
    Provider-->>Core: Provider payment reference
    Core-->>Buyer: Pending payment instructions
    Provider->>Webhook: Payment event
    Webhook->>Core: Verify signature and event
    Core->>Core: Validate reference, amount and currency
    Reconcile->>Provider: Read payment status when needed
    Provider-->>Reconcile: Current provider status
    Reconcile->>Core: Submit verified status observation
    Core->>Core: Apply allowed state transition
~~~

## 3. Validation requirements

Before accepting a provider event or reconciliation result, the Core must verify:

- Authenticity of the event or trusted provider response.
- Expected provider and environment.
- Provider payment identifier matches the local attempt.
- Exact fiat amount and currency match the immutable order/payment snapshot.
- Event is not a duplicate or conflicting replay.
- State transition is valid and concurrency-safe.

Late or conflicting success after a local failure/cancellation must enter a controlled manual-review path; it must not silently mark an order paid.

## 4. Webhooks and reconciliation

Webhooks are notifications, not a guaranteed delivery mechanism. Providers may retry, delay or omit events. A reconciliation worker should query the provider for unresolved attempts and route the resulting observation through the same validation and state-transition service as webhooks.

A read-only provider status query must not directly mutate wallet balances. The validated local payment transition and any associated order transition must be atomic and auditable.

## 5. Z.PAY and Pix

Z.PAY Pix support is being developed in a feature branch / Draft pull request, not in the current main branch. The work includes a provider adapter, payment creation and lookup, webhook verification and status reconciliation. Until merged and released, these capabilities must be treated as unavailable in the default branch.

Provider credentials and sandbox/production environments must remain isolated. No live provider credential belongs in source control or documentation.

## 6. MPT checkout versus external payment

These are different payment paths:

- MPT checkout spends an existing MiPoint wallet balance, subject to reservation and ledger rules.
- External Pix checkout records a fiat payment attempt with a provider and requires verified settlement before downstream order processing.

A fiat payment does not automatically become MPT. Any conversion, issuance or refund relationship requires a separately approved and implemented accounting policy.

## 7. Current implementation status

Current main has no payment API, provider adapter, webhook route, payment reconciliation worker or live payment capability. Open Draft PRs are development work and must not be represented as deployed functionality.
