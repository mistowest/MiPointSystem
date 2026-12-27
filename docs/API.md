# API Reference and Contract

## Current public HTTP routes

The current main branch exposes only operational endpoints:

| Method | Path | Behavior |
|---|---|---|
| GET | /health | Returns service liveness. |
| GET | /ready | Checks PostgreSQL connectivity and returns readiness or HTTP 503. |

There is no public user, wallet, transaction, rewards, catalog, order or payment API on main today.

## Intended API principles

Future domain APIs should be versioned under /v1 and should:

- Authenticate the calling integration.
- Authorize the requested action using explicit scopes and platform context.
- Validate ownership and resource state inside the Core.
- Use integer MPT amounts and explicit currency codes for fiat amounts.
- Require idempotency keys for retryable state-changing operations.
- Return stable machine-readable error codes.
- Avoid exposing database credentials, internal account identifiers or provider secrets.
- Keep handlers thin and delegate domain invariants to Core services.

## Proposed resource map

The following is a documentation map for planned API domains, not a declaration that these routes exist:

| Domain | Illustrative route | Intended purpose |
|---|---|---|
| Identity | GET /v1/me | Resolve the authenticated integration's user context. |
| Wallet | GET /v1/wallet | Read the caller-authorized wallet. |
| Wallet history | GET /v1/wallet/transactions | Read authorized ledger-backed history. |
| Transfers | POST /v1/transfers | Request a policy-authorized transfer. |
| Commerce | POST /v1/orders | Create an order from a published offer. |
| Checkout | POST /v1/orders/{reference}/mpt | Pay an eligible order using MPT. |
| External payment | POST /v1/orders/{reference}/payments | Start an external payment attempt. |

These route examples are conceptual. Do not build clients against them until an endpoint is implemented, reviewed and documented with its exact request/response schema.

## Request lifecycle

~~~mermaid
sequenceDiagram
    participant C as Platform client
    participant A as API boundary
    participant Z as Authorization
    participant S as Domain service
    participant D as PostgreSQL
    C->>A: HTTPS request + credentials
    A->>Z: Authenticate and resolve scopes
    Z-->>A: Authorized principal or denial
    A->>S: Validated command
    S->>D: Atomic domain operation
    D-->>S: Committed result
    S-->>A: Domain result
    A-->>C: Stable JSON response
~~~

## Error model

A future API should distinguish at least:

- Authentication failure: credentials are absent, invalid, expired or revoked.
- Authorization failure: the principal lacks the required scope or resource access.
- Validation failure: input is malformed or violates domain rules.
- Conflict: idempotency key reuse, stale state or competing transition.
- Not found: resource does not exist or must not be disclosed to this principal.
- Rate limited: caller exceeded an enforced request budget.
- Temporary failure: retry may be safe when the operation is idempotent.

Exact HTTP status codes and response envelopes must be standardized before the public API is released.
