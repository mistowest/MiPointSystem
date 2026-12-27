use serde::Serialize;
use sqlx::{FromRow, PgPool};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FulfillmentTask {
    pub task_id: Uuid,
    #[serde(skip_serializing)]
    pub order_id: Uuid,
    pub order_reference: String,
    #[serde(skip_serializing)]
    pub integration_id: Uuid,
    #[serde(skip_serializing)]
    pub user_id: Uuid,
    pub platform: String,
    pub external_user_id: String,
    pub attempt_count: i32,
    pub locked_until: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FulfillmentLine {
    pub line_number: i16,
    pub sku: String,
    pub product_name: String,
    pub product_kind: String,
    pub quantity: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FulfillmentOrder {
    pub task_id: Uuid,
    pub order_reference: String,
    pub currency: String,
    pub total_amount: i64,
    pub lines: Vec<FulfillmentLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FulfillmentCompletion {
    pub task_id: Uuid,
    pub order_reference: String,
    pub delivery_reference: String,
    pub replayed: bool,
}

#[derive(Debug, Error)]
pub enum FulfillmentError {
    #[error("fulfillment request is invalid")]
    InvalidRequest,
    #[error("fulfillment task does not exist")]
    TaskNotFound,
    #[error("fulfillment task is not leased to this worker")]
    LeaseNotOwned,
    #[error("fulfillment task has already been completed with another reference")]
    CompletionConflict,
    #[error("order is not in a fulfillable state")]
    OrderNotFulfillable,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(FromRow)]
struct ClaimedTaskRow {
    task_id: Uuid,
    order_id: Uuid,
    attempt_count: i32,
    locked_until: chrono::DateTime<chrono::Utc>,
}

#[derive(FromRow)]
struct FulfillmentOrderRow {
    order_reference: String,
    currency: String,
    total_amount: i64,
}

#[derive(FromRow)]
struct FulfillmentLineRow {
    line_number: i16,
    sku_snapshot: String,
    product_name_snapshot: String,
    product_kind_snapshot: String,
    quantity: i32,
}

#[derive(FromRow)]
struct CompletionRow {
    order_id: Uuid,
    status: String,
    locked_by: Option<String>,
    delivery_reference: Option<String>,
    lease_valid: bool,
}

#[derive(FromRow)]
struct TaskOrderRow {
    order_reference: String,
    integration_id: Uuid,
    user_id: Uuid,
    platform: String,
    external_user_id: String,
}

/// Atomically leases ready tasks. Expired leases can be reclaimed by another
/// worker; callers must use task_id as the downstream idempotency key.
pub async fn claim_fulfillment_tasks(
    pool: &PgPool,
    integration_id: Uuid,
    worker_id: &str,
    batch_size: i64,
    lease_seconds: i64,
) -> Result<Vec<FulfillmentTask>, FulfillmentError> {
    if worker_id.trim().is_empty()
        || worker_id.len() > 128
        || worker_id.chars().any(char::is_whitespace)
        || !(1..=100).contains(&batch_size)
        || !(15..=3600).contains(&lease_seconds)
    {
        return Err(FulfillmentError::InvalidRequest);
    }

    let mut tx = pool.begin().await?;
    let claimed: Vec<ClaimedTaskRow> = sqlx::query_as(
        "WITH candidates AS (
             SELECT task.id
               FROM commerce_fulfillment_tasks AS task
               JOIN commerce_orders AS order_row ON order_row.id = task.order_id
              WHERE order_row.integration_id = $4
                AND order_row.status IN ('paid', 'fulfillment_pending')
                AND (
                    (task.status = 'pending' AND task.available_at <= now())
                    OR (task.status = 'processing' AND task.locked_until <= now())
                )
              ORDER BY task.available_at, task.created_at, task.id
              LIMIT $1
              FOR UPDATE OF task SKIP LOCKED
         )
         UPDATE commerce_fulfillment_tasks AS task
            SET status = 'processing',
                attempt_count = task.attempt_count + 1,
                locked_by = $2,
                locked_until = now() + make_interval(secs => $3::int),
                updated_at = now()
           FROM candidates
          WHERE task.id = candidates.id
         RETURNING task.id AS task_id, task.order_id, task.attempt_count, task.locked_until",
    )
    .bind(batch_size)
    .bind(worker_id)
    .bind(lease_seconds as i32)
    .bind(integration_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut tasks = Vec::with_capacity(claimed.len());
    for task in claimed {
        sqlx::query(
            "UPDATE commerce_orders
                SET status = 'fulfillment_pending', updated_at = now()
              WHERE id = $1 AND status = 'paid'",
        )
        .bind(task.order_id)
        .execute(&mut *tx)
        .await?;

        let order = sqlx::query_as::<_, TaskOrderRow>(
            "SELECT order_reference, integration_id, user_id, platform, external_user_id
               FROM commerce_orders
              WHERE id = $1 AND status = 'fulfillment_pending'",
        )
        .bind(task.order_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(FulfillmentError::OrderNotFulfillable)?;

        tasks.push(FulfillmentTask {
            task_id: task.task_id,
            order_id: task.order_id,
            order_reference: order.order_reference,
            integration_id: order.integration_id,
            user_id: order.user_id,
            platform: order.platform,
            external_user_id: order.external_user_id,
            attempt_count: task.attempt_count,
            locked_until: task.locked_until,
        });
    }

    tx.commit().await?;
    Ok(tasks)
}

/// Loads immutable order-line snapshots only while the caller owns an active lease.
pub async fn load_fulfillment_order(
    pool: &PgPool,
    integration_id: Uuid,
    task_id: Uuid,
    worker_id: &str,
) -> Result<FulfillmentOrder, FulfillmentError> {
    if worker_id.trim().is_empty()
        || worker_id.len() > 128
        || worker_id.chars().any(char::is_whitespace)
    {
        return Err(FulfillmentError::InvalidRequest);
    }

    let mut tx = pool.begin().await?;
    let header = sqlx::query_as::<_, FulfillmentOrderRow>(
        "SELECT order_row.order_reference, order_row.currency, order_row.total_amount
           FROM commerce_fulfillment_tasks AS task
           JOIN commerce_orders AS order_row ON order_row.id = task.order_id
          WHERE task.id = $1
            AND task.status = 'processing'
            AND task.locked_by = $2
            AND task.locked_until > now()
            AND order_row.integration_id = $3
            AND order_row.status = 'fulfillment_pending'
          FOR SHARE OF task",
    )
    .bind(task_id)
    .bind(worker_id)
    .bind(integration_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(FulfillmentError::LeaseNotOwned)?;

    let lines: Vec<FulfillmentLineRow> = sqlx::query_as(
        "SELECT line_number, sku_snapshot, product_name_snapshot,
                product_kind_snapshot, quantity
           FROM commerce_order_lines
          WHERE order_id = (
              SELECT order_id FROM commerce_fulfillment_tasks WHERE id = $1
          )
          ORDER BY line_number",
    )
    .bind(task_id)
    .fetch_all(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(FulfillmentOrder {
        task_id,
        order_reference: header.order_reference,
        currency: header.currency,
        total_amount: header.total_amount,
        lines: lines
            .into_iter()
            .map(|line| FulfillmentLine {
                line_number: line.line_number,
                sku: line.sku_snapshot,
                product_name: line.product_name_snapshot,
                product_kind: line.product_kind_snapshot,
                quantity: line.quantity,
            })
            .collect(),
    })
}

/// Completes a task and the order transition in one transaction. Replays with
/// the same delivery reference are safe; a different reference is a conflict.
pub async fn complete_fulfillment_task(
    pool: &PgPool,
    integration_id: Uuid,
    task_id: Uuid,
    worker_id: &str,
    delivery_reference: &str,
) -> Result<FulfillmentCompletion, FulfillmentError> {
    if worker_id.trim().is_empty()
        || worker_id.len() > 128
        || worker_id.chars().any(char::is_whitespace)
        || delivery_reference.trim().is_empty()
        || delivery_reference.len() > 200
        || delivery_reference.chars().any(char::is_whitespace)
    {
        return Err(FulfillmentError::InvalidRequest);
    }

    let mut tx = pool.begin().await?;
    let task = sqlx::query_as::<_, CompletionRow>(
        "SELECT task.order_id, task.status, task.locked_by, task.delivery_reference,
                COALESCE(task.locked_until > now(), false) AS lease_valid
           FROM commerce_fulfillment_tasks AS task
           JOIN commerce_orders AS order_row ON order_row.id = task.order_id
          WHERE task.id = $1 AND order_row.integration_id = $2
          FOR UPDATE OF task",
    )
    .bind(task_id)
    .bind(integration_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(FulfillmentError::TaskNotFound)?;

    let order_reference: String =
        sqlx::query_scalar("SELECT order_reference FROM commerce_orders WHERE id = $1 FOR UPDATE")
            .bind(task.order_id)
            .fetch_one(&mut *tx)
            .await?;

    if task.status == "completed" {
        if task.delivery_reference.as_deref() != Some(delivery_reference) {
            return Err(FulfillmentError::CompletionConflict);
        }
        tx.commit().await?;
        return Ok(FulfillmentCompletion {
            task_id,
            order_reference,
            delivery_reference: delivery_reference.to_owned(),
            replayed: true,
        });
    }

    if task.status != "processing"
        || task.locked_by.as_deref() != Some(worker_id)
        || !task.lease_valid
    {
        return Err(FulfillmentError::LeaseNotOwned);
    }

    let updated = sqlx::query(
        "UPDATE commerce_orders
            SET status = 'fulfilled', updated_at = now()
          WHERE id = $1 AND status = 'fulfillment_pending'",
    )
    .bind(task.order_id)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(FulfillmentError::OrderNotFulfillable);
    }

    sqlx::query(
        "UPDATE commerce_fulfillment_tasks
            SET status = 'completed',
                locked_by = NULL,
                locked_until = NULL,
                delivery_reference = $2,
                completed_at = now(),
                updated_at = now()
          WHERE id = $1",
    )
    .bind(task_id)
    .bind(delivery_reference)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(FulfillmentCompletion {
        task_id,
        order_reference,
        delivery_reference: delivery_reference.to_owned(),
        replayed: false,
    })
}

/// Extends an active lease without allowing a stale worker to resurrect it.
pub async fn renew_fulfillment_lease(
    pool: &PgPool,
    integration_id: Uuid,
    task_id: Uuid,
    worker_id: &str,
    lease_seconds: i64,
) -> Result<chrono::DateTime<chrono::Utc>, FulfillmentError> {
    if worker_id.trim().is_empty()
        || worker_id.len() > 128
        || worker_id.chars().any(char::is_whitespace)
        || !(15..=3600).contains(&lease_seconds)
    {
        return Err(FulfillmentError::InvalidRequest);
    }

    sqlx::query_scalar(
        "UPDATE commerce_fulfillment_tasks AS task
            SET locked_until = now() + make_interval(secs => $4::int),
                updated_at = now()
           FROM commerce_orders AS order_row
          WHERE task.id = $1
            AND task.order_id = order_row.id
            AND order_row.integration_id = $2
            AND task.status = 'processing'
            AND task.locked_by = $3
            AND task.locked_until > now()
         RETURNING task.locked_until",
    )
    .bind(task_id)
    .bind(integration_id)
    .bind(worker_id)
    .bind(lease_seconds as i32)
    .fetch_optional(pool)
    .await?
    .ok_or(FulfillmentError::LeaseNotOwned)
}

/// Returns a failed delivery to the queue with a bounded delay.
pub async fn retry_fulfillment_task(
    pool: &PgPool,
    integration_id: Uuid,
    task_id: Uuid,
    worker_id: &str,
    delay_seconds: i64,
) -> Result<(), FulfillmentError> {
    if worker_id.trim().is_empty()
        || worker_id.len() > 128
        || worker_id.chars().any(char::is_whitespace)
        || !(1..=86_400).contains(&delay_seconds)
    {
        return Err(FulfillmentError::InvalidRequest);
    }

    let result = sqlx::query(
        "UPDATE commerce_fulfillment_tasks
            SET status = 'pending',
                available_at = now() + make_interval(secs => $3::int),
                locked_by = NULL,
                locked_until = NULL,
                updated_at = now()
          WHERE id = $1
            AND status = 'processing'
            AND locked_by = $2
            AND locked_until > now()
            AND EXISTS (
                SELECT 1 FROM commerce_orders
                 WHERE id = commerce_fulfillment_tasks.order_id
                   AND integration_id = $4
            )",
    )
    .bind(task_id)
    .bind(worker_id)
    .bind(delay_seconds as i32)
    .bind(integration_id)
    .execute(pool)
    .await?;

    if result.rows_affected() != 1 {
        return Err(FulfillmentError::LeaseNotOwned);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        identity::register_verified_identity,
        integrations::{CreateIntegration, IntegrationScope, create_integration},
        orders::{CreateOrder, CreateOrderLine, create_order},
        payments::{
            CreatePaymentAttempt, RecordVerifiedPaymentEvent, VerifiedPaymentEventKind,
            attach_provider_reference, create_payment_attempt, record_verified_payment_event,
        },
    };

    #[tokio::test]
    async fn verified_payment_enqueues_and_fulfills_order_idempotently() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect test database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("fulfill-{}", &suffix[..8]);
        let external_user_id = format!("fulfillment-user-{suffix}");
        let identity = register_verified_identity(&pool, &platform, &external_user_id)
            .await
            .expect("register verified identity");
        let integration = create_integration(
            &pool,
            CreateIntegration {
                name: "Fulfillment test integration".to_owned(),
                platform: platform.clone(),
                scopes: vec![
                    IntegrationScope::OrdersCreate,
                    IntegrationScope::PaymentsWrite,
                ],
                expires_at: None,
            },
        )
        .await
        .expect("create integration");

        let sku = format!("FULFILL-{}", &suffix[..12].to_ascii_uppercase());
        sqlx::query(
            "INSERT INTO catalog_products (sku, name, product_kind, status)
             VALUES ($1, 'Fulfillment fixture', 'digital', 'active')",
        )
        .bind(&sku)
        .execute(&pool)
        .await
        .expect("create product");
        sqlx::query(
            "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
             SELECT id, 1, 'BRL', 1990, 'published'
               FROM catalog_products WHERE sku = $1",
        )
        .bind(&sku)
        .execute(&pool)
        .await
        .expect("publish offer");

        let order = create_order(
            &pool,
            CreateOrder {
                integration_id: integration.integration_id,
                user_id: identity.user_id,
                platform,
                external_user_id,
                idempotency_key: format!("fulfillment-order-{suffix}"),
                lines: vec![CreateOrderLine {
                    sku: sku.clone(),
                    offer_version: 1,
                    quantity: 2,
                }],
            },
        )
        .await
        .expect("create order");
        let attempt = create_payment_attempt(
            &pool,
            CreatePaymentAttempt {
                order_reference: order.order_reference.clone(),
                provider: "zpay_sandbox".to_owned(),
                idempotency_key: format!("fulfillment-payment-{suffix}"),
                request_context: "payer:Fulfillment Test".to_owned(),
            },
        )
        .await
        .expect("create payment attempt");
        attach_provider_reference(
            &pool,
            attempt.attempt_id,
            "zpay_sandbox",
            &format!("fulfillment-provider-{suffix}"),
        )
        .await
        .expect("attach provider reference");
        record_verified_payment_event(
            &pool,
            RecordVerifiedPaymentEvent {
                attempt_id: attempt.attempt_id,
                provider: "zpay_sandbox".to_owned(),
                provider_event_id: format!("fulfillment-success-{suffix}"),
                kind: VerifiedPaymentEventKind::Succeeded,
                currency: "BRL".to_owned(),
                amount: 3980,
                payload: format!("verified-fulfillment-payment-{suffix}").into_bytes(),
            },
        )
        .await
        .expect("record verified payment");

        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM commerce_fulfillment_tasks
              WHERE order_id = (SELECT id FROM commerce_orders WHERE order_reference = $1)",
        )
        .bind(&order.order_reference)
        .fetch_one(&pool)
        .await
        .expect("count fulfillment tasks");
        assert_eq!(queued, 1);

        let unrelated_claims =
            claim_fulfillment_tasks(&pool, Uuid::new_v4(), "unrelated-worker", 10, 60)
                .await
                .expect("claim with unrelated integration");
        assert!(unrelated_claims.is_empty());

        let claimed =
            claim_fulfillment_tasks(&pool, integration.integration_id, "worker-a", 10, 60)
                .await
                .expect("claim fulfillment task");
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].order_reference, order.order_reference);
        assert_eq!(claimed[0].attempt_count, 1);
        assert!(matches!(
            load_fulfillment_order(&pool, Uuid::new_v4(), claimed[0].task_id, "worker-a").await,
            Err(FulfillmentError::LeaseNotOwned)
        ));

        let renewed_until = renew_fulfillment_lease(
            &pool,
            integration.integration_id,
            claimed[0].task_id,
            "worker-a",
            120,
        )
        .await
        .expect("renew active fulfillment lease");
        assert!(renewed_until > claimed[0].locked_until);
        assert!(matches!(
            renew_fulfillment_lease(
                &pool,
                Uuid::new_v4(),
                claimed[0].task_id,
                "worker-a",
                120
            )
            .await,
            Err(FulfillmentError::LeaseNotOwned)
        ));

        sqlx::query(
            "UPDATE commerce_fulfillment_tasks
                SET locked_until = now() - interval '1 second'
              WHERE id = $1",
        )
        .bind(claimed[0].task_id)
        .execute(&pool)
        .await
        .expect("expire worker lease");
        assert!(matches!(
            renew_fulfillment_lease(
                &pool,
                integration.integration_id,
                claimed[0].task_id,
                "worker-a",
                120
            )
            .await,
            Err(FulfillmentError::LeaseNotOwned)
        ));

        assert!(matches!(
            load_fulfillment_order(
                &pool,
                integration.integration_id,
                claimed[0].task_id,
                "worker-a"
            )
            .await,
            Err(FulfillmentError::LeaseNotOwned)
        ));
        assert!(matches!(
            retry_fulfillment_task(
                &pool,
                integration.integration_id,
                claimed[0].task_id,
                "worker-a",
                30
            )
            .await,
            Err(FulfillmentError::LeaseNotOwned)
        ));

        let reclaimed =
            claim_fulfillment_tasks(&pool, integration.integration_id, "worker-b", 10, 60)
                .await
                .expect("reclaim expired fulfillment lease");
        assert_eq!(reclaimed.len(), 1);
        assert_eq!(reclaimed[0].task_id, claimed[0].task_id);
        assert_eq!(reclaimed[0].attempt_count, 2);

        let payload = load_fulfillment_order(
            &pool,
            integration.integration_id,
            reclaimed[0].task_id,
            "worker-b",
        )
        .await
        .expect("load immutable fulfillment order");
        assert_eq!(payload.total_amount, 3980);
        assert_eq!(payload.lines.len(), 1);
        assert_eq!(payload.lines[0].sku, sku);
        assert_eq!(payload.lines[0].product_name, "Fulfillment fixture");
        assert_eq!(payload.lines[0].quantity, 2);

        sqlx::query(
            "UPDATE commerce_fulfillment_tasks
                SET locked_until = now() - interval '1 second'
              WHERE id = $1",
        )
        .bind(reclaimed[0].task_id)
        .execute(&pool)
        .await
        .expect("expire completion lease");
        assert!(matches!(
            complete_fulfillment_task(
                &pool,
                integration.integration_id,
                reclaimed[0].task_id,
                "worker-b",
                "delivery-reference-001",
            )
            .await,
            Err(FulfillmentError::LeaseNotOwned)
        ));

        let final_claim =
            claim_fulfillment_tasks(&pool, integration.integration_id, "worker-c", 10, 60)
                .await
                .expect("reclaim task for completion");
        assert_eq!(final_claim.len(), 1);
        assert_eq!(final_claim[0].attempt_count, 3);

        let completed = complete_fulfillment_task(
            &pool,
            integration.integration_id,
            final_claim[0].task_id,
            "worker-c",
            "delivery-reference-001",
        )
        .await
        .expect("complete fulfillment task");
        assert!(!completed.replayed);
        let replay = complete_fulfillment_task(
            &pool,
            integration.integration_id,
            final_claim[0].task_id,
            "worker-c",
            "delivery-reference-001",
        )
        .await
        .expect("replay fulfillment completion");
        assert!(replay.replayed);
        assert!(matches!(
            complete_fulfillment_task(
                &pool,
                integration.integration_id,
                final_claim[0].task_id,
                "worker-c",
                "different-delivery-reference",
            )
            .await,
            Err(FulfillmentError::CompletionConflict)
        ));

        let status: String =
            sqlx::query_scalar("SELECT status FROM commerce_orders WHERE order_reference = $1")
                .bind(&order.order_reference)
                .fetch_one(&pool)
                .await
                .expect("read final order status");
        assert_eq!(status, "fulfilled");
        pool.close().await;
    }
}
