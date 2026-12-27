# Fulfillment Worker API

**Status:** Implemented as an authenticated integration API. It exposes the durable fulfillment outbox handoff; it does not deliver products or create entitlements.

All routes use the `/v1` prefix and require an integration bearer token:

```http
Authorization: Bearer mpt_<key-id>.<secret>
```

## Authorization scopes

- `fulfillment:read`: load an order snapshot while the caller owns an active task lease.
- `fulfillment:write`: claim tasks, renew leases, retry tasks, and confirm completion.

Grant only the scopes required by the worker. These scopes are independent of `orders:read` and `payments:write`.

## Claim tasks

`POST /v1/fulfillment/tasks`

Requires `fulfillment:write`.

```json
{
  "worker_id": "delivery-worker-01",
  "batch_size": 10,
  "lease_seconds": 60
}
```

The response is an array of leased tasks. Each task includes its stable `task_id`, order reference, integration/customer context, attempt count, and lease expiry. Internal database UUIDs (`order_id`, `integration_id`, and `user_id`) are never serialized.

Example response:

```json
[
  {
    "task_id": "2a2b9d9a-6e87-4a5c-8e31-9d2f1c2a7f10",
    "order_reference": "MPT-ORDER-001",
    "platform": "discord",
    "external_user_id": "customer-001",
    "attempt_count": 1,
    "locked_until": "2026-12-27T12:01:00Z"
  }
]
```

Batch size is limited to 1–100 and leases to 15–3600 seconds. Use a unique worker ID for each concurrently running worker process. Expired leases can be reclaimed by another worker.

## Load immutable order snapshot

`GET /v1/fulfillment/tasks/{task_id}?worker_id=delivery-worker-01`

Requires `fulfillment:read`.

Returns the order currency, total, and immutable line snapshots:

```json
{
  "task_id": "2a2b9d9a-6e87-4a5c-8e31-9d2f1c2a7f10",
  "order_reference": "MPT-ORDER-001",
  "currency": "BRL",
  "total_amount": 3980,
  "lines": [
    {
      "line_number": 1,
      "sku": "DIGITAL-ITEM",
      "product_name": "Digital item",
      "product_kind": "digital",
      "quantity": 2
    }
  ]
}
```

The request succeeds only for the integration and worker that currently own the active lease. The database read holds a row-level share lock on the task until the snapshot transaction finishes, preventing concurrent lease reclamation during the read.

## Renew an active lease

`POST /v1/fulfillment/tasks/{task_id}/renew`

Requires `fulfillment:write`.

```json
{
  "worker_id": "delivery-worker-01",
  "lease_seconds": 120
}
```

Returns the new `locked_until` timestamp. Renewal is accepted only while the task is still processing, the lease is unexpired, and the worker and integration match. An expired lease cannot be resurrected; the worker must wait for a new claim. Lease duration is limited to 15–3600 seconds.

## Retry a task

`POST /v1/fulfillment/tasks/{task_id}/retry`

Requires `fulfillment:write`.

```json
{
  "worker_id": "delivery-worker-01",
  "delay_seconds": 30
}
```

The task returns to the pending queue only if the caller still owns its active lease. Delay is limited to 1–86400 seconds. A stale or foreign worker receives `409 lease_not_owned`.

## Confirm delivery

`POST /v1/fulfillment/tasks/{task_id}/complete`

Requires `fulfillment:write`.

```json
{
  "worker_id": "delivery-worker-01",
  "delivery_reference": "provider-delivery-123"
}
```

Completion and the order transition to `fulfilled` occur in one database transaction. Repeating the same delivery reference is idempotent. A different reference after completion returns `409 completion_conflict`. A first completion requires the active lease; an exact replay is accepted after completion so a worker can safely recover from a lost HTTP response.

## Error responses

Errors use a stable JSON envelope:

```json
{ "error": "lease_not_owned" }
```

| HTTP | Error | Meaning |
|---:|---|---|
| 400 | `invalid_request` | Invalid worker ID, bounds, delay, lease duration, or delivery reference. |
| 401 | — | Missing or invalid bearer token. |
| 403 | `insufficient_scope` | Token lacks the required fulfillment scope. |
| 404 | `task_not_found` | The completion route references a task not visible to this integration. |
| 409 | `lease_not_owned` | A lease-owner operation references an absent, foreign, expired, or differently owned lease. |
| 409 | `completion_conflict` | Task was completed with a different delivery reference. |
| 409 | `order_not_fulfillable` | Order is not in the expected lifecycle state. |
| 503 | `fulfillment_unavailable` | Database operation failed. |

Lease-owner operations intentionally return `lease_not_owned` for absent or out-of-scope tasks instead of distinguishing them from expired leases. This avoids exposing task existence across integration boundaries.

## Worker requirements

- Use `task_id` as the downstream provider's idempotency key.
- Keep worker IDs unique per concurrent process and stable during that process lifetime.
- Do not start delivery unless the snapshot request succeeds.
- Treat a timeout after a delivery request as an uncertain outcome; query/retry downstream using the same idempotency key before attempting a new delivery.
- Never log secrets or delivery credentials.
- Do not treat a task claim as proof that delivery succeeded.

The API is a generic handoff only. No built-in worker loop, product-specific delivery adapter, entitlement record, secret payload storage, manual override, or refund/revocation workflow is enabled.
