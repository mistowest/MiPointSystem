# Security and Trust Boundaries

## 1. Security objective

MiPointSystem is intended to become a financial system shared by multiple external platforms. The Core must remain the sole authority for identities, balances and financial state. A compromised or buggy platform client must not be able to write directly to the database or bypass Core policy.

The current \`main\` branch is an initial foundation, not a production-ready financial service.

## 2. Trust boundary

~~~mermaid
flowchart TB
    EXT["External platform / client"]
    EDGE["Trusted API boundary"]
    CORE["Core authentication + authorization"]
    DOMAIN["Core domain services"]
    DB[("Private PostgreSQL")]
    EXT --> EDGE --> CORE --> DOMAIN --> DB
    EXT -. "no direct access" .-> DB
~~~

The intended API boundary must authenticate each integration and authorize every operation using explicit scopes and platform/user context. These mechanisms are not yet exposed on current \`main\`.

## 3. Current safeguards and limitations

Current foundation:

- Database connection settings are loaded from environment variables.
- SQLx migrations establish relational constraints and foreign keys.
- The readiness endpoint checks database connectivity.
- HTTP tracing middleware is installed.
- The example environment file contains placeholders, not production credentials.

Not yet present on \`main\`:

- Integration bearer authentication and scope enforcement.
- Public user registration or identity-linking APIs.
- Public wallet or financial mutation APIs.
- Administrative authorization workflows.
- Payment webhook signature verification.
- Rate limiting, abuse detection or a complete audit/alerting pipeline.

## 4. Secrets

- Never commit real \`.env\` files, API keys, database passwords or payment credentials.
- Inject secrets through the deployment secret manager.
- Restrict payment credentials to the exact provider environment and operations required.
- Rotate credentials after suspected exposure.
- Never log bearer tokens, API secrets, webhook secrets or sensitive provider payloads.

## 5. Database and deployment

- Do not expose PostgreSQL to the public internet.
- Use a dedicated least-privilege database role.
- Require encrypted transport across untrusted networks.
- Restrict access to backups and test restoration regularly.
- Keep production, staging and sandbox credentials/data isolated.
- Apply migrations through a controlled deployment process.

## 6. Financial operation requirements

Before any real value movement is enabled, every operation must have:

1. Authentication and explicit authorization.
2. Verified identity and ownership context.
3. Integer/range validation and overflow protection.
4. Atomic ledger and projection updates.
5. Idempotency and concurrency protection.
6. Immutable audit evidence and traceable references.
7. Reconciliation and fail-closed behavior.
8. Tests for retries, races, partial failures and unauthorized access.

## 7. Payment-provider requirements

A payment provider's response must not directly mutate a wallet. Provider events must be authenticated and validated against the expected order, amount, currency and provider reference. Duplicate events must be idempotent. Conflicting or late success must be routed to a controlled review path rather than silently overriding financial state.

No payment-provider integration is available on current \`main\`.

## 8. Incident readiness

Before production financial workloads, define operational ownership and procedures for credential compromise, database restore, accounting divergence, provider outage, duplicate event handling, suspicious activity and emergency write suspension.
