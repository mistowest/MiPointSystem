use sqlx::{FromRow, PgPool};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FulfillmentTask {
    pub task_id: Uuid,
    pub order_id: Uuid,
    pub order_reference: String,
    pub integration_id: Uuid,
    pub user_id: Uuid,
    pub platform: String,
    pub external_user_id: String,
    pub attempt_count: i32,
    pub locked_until: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FulfillmentLine {
    pub line_number: i16,
    pub sku: String,
    pub product_name: String,
    pub product_kind: String,
    pub quantity: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FulfillmentOrder {
    pub task_id: Uuid,
    pub order_reference: String,
    pub currency: String,
    pub total_amount: i64,
    pub lines: Vec<FulfillmentLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
              WHERE order_row.status IN ('paid', 'fulfillment_pending')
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
    task_id: Uuid,
    worker_id: &str,
) -> Result<FulfillmentOrder, FulfillmentError> {
    if worker_id.trim().is_empty()
        || worker_id.len() > 128
        || worker_id.chars().any(char::is_whitespace)
    {
        return Err(FulfillmentError::InvalidRequest);
    }

    let header = sqlx::query_as::<_, FulfillmentOrderRow>(
        "SELECT order_row.order_reference, order_row.currency, order_row.total_amount
           FROM commerce_fulfillment_tasks AS task
           JOIN commerce_orders AS order_row ON order_row.id = task.order_id
          WHERE task.id = $1
            AND task.status = 'processing'
            AND task.locked_by = $2
            AND task.locked_until > now()
            AND order_row.status = 'fulfillment_pending'",
    )
    .bind(task_id)
    .bind(worker_id)
    .fetch_optional(pool)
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
    .fetch_all(pool)
    .await?;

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
        "SELECT task.order_id, task.status, task.locked_by, task.delivery_reference
           FROM commerce_fulfillment_tasks AS task
          WHERE task.id = $1
          FOR UPDATE",
    )
    .bind(task_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(FulfillmentError::TaskNotFound)?;

    let order_reference: String = sqlx::query_scalar(
        "SELECT order_reference FROM commerce_orders WHERE id = $1 FOR UPDATE",
    )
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

    if task.status != "processing" || task.locked_by.as_deref() != Some(worker_id) {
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

/// Returns a failed delivery to the queue with a bounded delay.
pub async fn retry_fulfillment_task(
    pool: &PgPool,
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
            AND locked_by = $2",
    )
    .bind(task_id)
    .bind(worker_id)
    .bind(delay_seconds as i32)
    .execute(pool)
    .await?;

    if result.rows_affected() != 1 {
        return Err(FulfillmentError::LeaseNotOwned);
    }
    Ok(())
}
