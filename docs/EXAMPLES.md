# Examples

Examples are intentionally split into executable requests against the current service and conceptual sketches for future capabilities.

## Current endpoints

### Liveness

```bash
curl --include http://localhost:3000/health
```

Successful response:

```http
HTTP/1.1 200 OK
content-type: application/json

{"status":"ok","service":"mipoint-system"}
```

This endpoint reports that the HTTP process is responding. It does not prove database readiness.

### Readiness

```bash
curl --include http://localhost:3000/ready
```

When PostgreSQL accepts the probe query:

```http
HTTP/1.1 200 OK
content-type: application/json

{"status":"ready","database":"connected"}
```

When the database probe fails, the handler returns HTTP 503:

```json
{"status":"not_ready","database":"unavailable"}
```

The error is logged by the service. Do not expose internal database error details to callers.

## Conceptual integration boundary (not an available API)

A platform client should authenticate to the Core and identify a platform user through a verified identity mapping. It should never calculate or mutate a wallet balance locally.

The following is pseudocode only; no route, token format or request schema is promised by current `main`:

```text
platform event
    -> platform adapter authenticates its caller
    -> Core resolves (platform, external_user_id)
    -> Core authorizes the requested operation
    -> Core applies domain rules and records accounting effects
    -> Core returns a canonical result
    -> platform adapter presents the result
```

## Conceptual purchase flow (not executable)

1. The commerce service loads the authoritative order snapshot.
2. The Core validates the caller's scope and idempotency key.
3. The wallet service reserves available MPT using the agreed bucket priority.
4. The commerce workflow confirms the purchase outcome.
5. The Core commits the reservation or releases it on failure/cancellation.
6. An audit trail and reconciliation process make uncertain outcomes recoverable.

No public checkout endpoint or reservation API is available on `main` today. See [Transactions](TRANSACTIONS.md) and [Commerce](COMMERCE.md) for the policy contract.
