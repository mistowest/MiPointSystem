use sqlx::{FromRow, PgPool};
use thiserror::Error;
use uuid::Uuid;

/// Create a provider-neutral payment attempt for a pending order.
///
/// This is an internal service primitive. A public payment endpoint must not
/// expose provider selection until a configured adapter can create the remote
/// payment and return its authoritative instructions.
#[derive(Debug, Clone)]
pub struct CreatePaymentAttempt {
    pub order_reference: String,
    pub provider: String,
    pub idempotency_key: String,
    pub request_context: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentAttemptReceipt {
    pub attempt_id: Uuid,
    pub order_reference: String,
    pub provider: String,
    pub provider_idempotency_key: String,
    pub provider_reference: Option<String>,
    pub currency: String,
    pub amount: i64,
    pub status: String,
    pub replayed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifiedPaymentEventKind {
    Processing,
    Succeeded,
    Failed,
    Cancelled,
}

impl VerifiedPaymentEventKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Processing => "payment.processing",
            Self::Succeeded => "payment.succeeded",
            Self::Failed => "payment.failed",
            Self::Cancelled => "payment.cancelled",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecordVerifiedPaymentEvent {
    pub attempt_id: Uuid,
    pub provider: String,
    pub provider_event_id: String,
    pub kind: VerifiedPaymentEventKind,
    pub currency: String,
    pub amount: i64,
    /// Raw provider payload is hashed in PostgreSQL and never persisted/logged.
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentEventReceipt {
    pub attempt_id: Uuid,
    pub status: String,
    pub disposition: String,
    pub replayed: bool,
}

#[derive(Debug, Error)]
pub enum PaymentError {
    #[error("payment request is invalid")]
    InvalidRequest,
    #[error("order does not exist")]
    OrderNotFound,
    #[error("order is not awaiting payment")]
    OrderNotPayable,
    #[error("payment attempt does not exist")]
    AttemptNotFound,
    #[error("payment provider does not match the attempt")]
    ProviderMismatch,
    #[error("payment provider reference cannot be replaced")]
    ProviderReferenceConflict,
    #[error("payment attempt is not pending or processing")]
    AttemptNotPayable,
    #[error("idempotency key was already used with a different request")]
    IdempotencyConflict,
    #[error("provider event identifier was reused with a different payload")]
    EventConflict,
    #[error("verified payment event currency does not match the order")]
    CurrencyMismatch,
    #[error("verified payment event amount does not match the order")]
    AmountMismatch,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(FromRow)]
struct OrderRow {
    id: Uuid,
    currency: String,
    total_amount: i64,
    status: String,
}

#[derive(FromRow)]
struct ExistingAttemptRow {
    id: Uuid,
    provider: String,
    provider_idempotency_key: String,
    provider_reference: Option<String>,
    currency: String,
    amount: i64,
    status: String,
    request_hash: Vec<u8>,
}

#[derive(FromRow)]
struct AttemptStateRow {
    order_id: Uuid,
    provider: String,
    currency: String,
    amount: i64,
    status: String,
    order_status: String,
}

#[derive(FromRow)]
struct ExistingEventRow {
    attempt_id: Uuid,
    event_type: String,
    payload_hash: Vec<u8>,
    disposition: String,
}

/// Creates an attempt using the immutable currency and amount of its order.
///
/// Only one pending, processing, or manual-review attempt may exist per order. Replays with
/// the same idempotency key return the original attempt; conflicting payloads
/// are rejected.
pub async fn create_payment_attempt(
    pool: &PgPool,
    request: CreatePaymentAttempt,
) -> Result<PaymentAttemptReceipt, PaymentError> {
    validate_attempt_request(&request)?;
    let mut tx = pool.begin().await?;

    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!(
            "payment-attempt:{}:{}",
            request.order_reference, request.idempotency_key
        ))
        .execute(&mut *tx)
        .await?;

    let order = sqlx::query_as::<_, OrderRow>(
        "SELECT id, currency, total_amount, status
           FROM commerce_orders
          WHERE order_reference = $1
          FOR UPDATE",
    )
    .bind(&request.order_reference)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PaymentError::OrderNotFound)?;

    let idempotency_scope = format!("order:{}", order.id);
    let canonical_request = format!(
        "order:{}:provider:{}:context:{}:{}",
        request.order_reference.len(),
        request.order_reference,
        request.provider.len(),
        request.provider,
    ) + &format!(
        ":{}:{}",
        request.request_context.len(),
        request.request_context
    );
    let request_hash: Vec<u8> =
        sqlx::query_scalar("SELECT digest(convert_to($1, 'UTF8'), 'sha256')")
            .bind(&canonical_request)
            .fetch_one(&mut *tx)
            .await?;

    let existing = sqlx::query_as::<_, ExistingAttemptRow>(
        "SELECT id, provider, provider_idempotency_key, provider_reference, currency, amount, status, request_hash
           FROM commerce_payment_attempts
          WHERE idempotency_scope = $1 AND idempotency_key = $2",
    )
    .bind(&idempotency_scope)
    .bind(&request.idempotency_key)
    .fetch_optional(&mut *tx)
    .await?;

    if let Some(existing) = existing {
        if existing.request_hash != request_hash || existing.provider != request.provider {
            return Err(PaymentError::IdempotencyConflict);
        }
        tx.commit().await?;
        return Ok(PaymentAttemptReceipt {
            attempt_id: existing.id,
            order_reference: request.order_reference,
            provider: existing.provider,
            provider_idempotency_key: existing.provider_idempotency_key,
            provider_reference: existing.provider_reference,
            currency: existing.currency,
            amount: existing.amount,
            status: existing.status,
            replayed: true,
        });
    }

    if order.status != "pending_payment" {
        return Err(PaymentError::OrderNotPayable);
    }
    let active_attempt: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM commerce_payment_attempts
             WHERE order_id = $1 AND status IN ('pending', 'processing', 'manual_review')
        )",
    )
    .bind(order.id)
    .fetch_one(&mut *tx)
    .await?;
    if active_attempt {
        return Err(PaymentError::OrderNotPayable);
    }

    let attempt_id = Uuid::new_v4();
    let provider_idempotency_key = format!("mpt-{}", attempt_id.simple());
    let attempt = sqlx::query_as::<_, ExistingAttemptRow>(
        "INSERT INTO commerce_payment_attempts
            (id, order_id, provider, provider_idempotency_key, currency, amount,
             idempotency_scope, idempotency_key, request_hash)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         RETURNING id, provider, provider_idempotency_key, provider_reference, currency, amount, status, request_hash",
    )
    .bind(attempt_id)
    .bind(order.id)
    .bind(&request.provider)
    .bind(&provider_idempotency_key)
    .bind(&order.currency)
    .bind(order.total_amount)
    .bind(&idempotency_scope)
    .bind(&request.idempotency_key)
    .bind(request_hash)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(PaymentAttemptReceipt {
        attempt_id: attempt.id,
        order_reference: request.order_reference,
        provider: attempt.provider,
        provider_idempotency_key: attempt.provider_idempotency_key,
        provider_reference: attempt.provider_reference,
        currency: attempt.currency,
        amount: attempt.amount,
        status: attempt.status,
        replayed: false,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentAttemptLookup {
    pub attempt_id: Uuid,
    pub provider_reference: Option<String>,
    pub provider_idempotency_key: String,
    pub currency: String,
    pub amount: i64,
    pub status: String,
}

/// Resolves a provider webhook by its persisted idempotency key and/or remote
/// payment reference. If both identifiers are supplied they must identify the
/// same attempt.
pub async fn find_payment_attempt_for_provider_event(
    pool: &PgPool,
    provider: &str,
    provider_reference: Option<&str>,
    provider_idempotency_key: Option<&str>,
) -> Result<Option<PaymentAttemptLookup>, PaymentError> {
    if !(2..=32).contains(&provider.len())
        || !provider
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
        || provider_reference.is_none() && provider_idempotency_key.is_none()
    {
        return Err(PaymentError::InvalidRequest);
    }

    let by_reference = if let Some(reference) = provider_reference {
        Some(
            sqlx::query_as::<_, ExistingAttemptRow>(
                "SELECT id, provider, provider_idempotency_key, provider_reference,
                        currency, amount, status, request_hash
                   FROM commerce_payment_attempts
                  WHERE provider = $1 AND provider_reference = $2",
            )
            .bind(provider)
            .bind(reference)
            .fetch_optional(pool)
            .await?,
        )
        .flatten()
    } else {
        None
    };

    let by_key = if let Some(key) = provider_idempotency_key {
        Some(
            sqlx::query_as::<_, ExistingAttemptRow>(
                "SELECT id, provider, provider_idempotency_key, provider_reference,
                        currency, amount, status, request_hash
                   FROM commerce_payment_attempts
                  WHERE provider = $1 AND provider_idempotency_key = $2",
            )
            .bind(provider)
            .bind(key)
            .fetch_optional(pool)
            .await?,
        )
        .flatten()
    } else {
        None
    };

    if let (Some(reference_attempt), Some(key_attempt)) = (&by_reference, &by_key) {
        if reference_attempt.id != key_attempt.id {
            return Err(PaymentError::ProviderReferenceConflict);
        }
    }
    let Some(attempt) = by_key.or(by_reference) else {
        return Ok(None);
    };
    if provider_idempotency_key.is_some_and(|key| attempt.provider_idempotency_key != key)
        || provider_reference.is_some_and(|reference| {
            attempt
                .provider_reference
                .as_deref()
                .is_some_and(|stored| stored != reference)
        })
    {
        return Err(PaymentError::ProviderReferenceConflict);
    }
    Ok(Some(PaymentAttemptLookup {
        attempt_id: attempt.id,
        provider_reference: attempt.provider_reference,
        provider_idempotency_key: attempt.provider_idempotency_key,
        currency: attempt.currency,
        amount: attempt.amount,
        status: attempt.status,
    }))
}

/// Attach the remote provider reference exactly once after a provider adapter
/// has successfully created the remote payment. Replays with the same reference
/// are safe; replacing a reference is rejected.
pub async fn attach_provider_reference(
    pool: &PgPool,
    attempt_id: Uuid,
    provider: &str,
    provider_reference: &str,
) -> Result<(), PaymentError> {
    if !(2..=32).contains(&provider.len())
        || !provider
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
        || provider_reference.trim().is_empty()
        || provider_reference.len() > 200
        || provider_reference.chars().any(char::is_whitespace)
    {
        return Err(PaymentError::InvalidRequest);
    }

    let mut tx = pool.begin().await?;
    let row: Option<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT provider, provider_reference, status
           FROM commerce_payment_attempts
          WHERE id = $1
          FOR UPDATE",
    )
    .bind(attempt_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (stored_provider, current_reference, status) = row.ok_or(PaymentError::AttemptNotFound)?;
    if stored_provider != provider {
        return Err(PaymentError::ProviderMismatch);
    }

    match current_reference {
        Some(current) if current == provider_reference => {
            tx.commit().await?;
            Ok(())
        }
        Some(_) => Err(PaymentError::ProviderReferenceConflict),
        None if matches!(status.as_str(), "pending" | "processing") => {
            sqlx::query(
                "UPDATE commerce_payment_attempts
                    SET provider_reference = $2, updated_at = now()
                  WHERE id = $1",
            )
            .bind(attempt_id)
            .bind(provider_reference)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(())
        }
        None => Err(PaymentError::AttemptNotPayable),
    }
}

/// Records an event only after a provider adapter or local payment service has
/// verified the authoritative payment outcome. The raw payload is hashed, never stored.
///
/// Provider event IDs are globally deduplicated per provider. A late success
/// after failure/cancellation is retained as manual_review and never silently
/// changes a cancelled or otherwise closed order to paid.
pub async fn record_verified_payment_event(
    pool: &PgPool,
    request: RecordVerifiedPaymentEvent,
) -> Result<PaymentEventReceipt, PaymentError> {
    validate_event_request(&request)?;
    let mut tx = pool.begin().await?;

    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!(
            "payment-event:{}:{}",
            request.provider, request.provider_event_id
        ))
        .execute(&mut *tx)
        .await?;

    let payload_hash: Vec<u8> = sqlx::query_scalar("SELECT digest($1, 'sha256')")
        .bind(&request.payload)
        .fetch_one(&mut *tx)
        .await?;

    let existing = sqlx::query_as::<_, ExistingEventRow>(
        "SELECT attempt_id, event_type, payload_hash, disposition
           FROM commerce_payment_events
          WHERE provider = $1 AND provider_event_id = $2",
    )
    .bind(&request.provider)
    .bind(&request.provider_event_id)
    .fetch_optional(&mut *tx)
    .await?;

    if let Some(existing) = existing {
        if existing.payload_hash != payload_hash
            || existing.attempt_id != request.attempt_id
            || existing.event_type != request.kind.as_str()
        {
            return Err(PaymentError::EventConflict);
        }
        let status: String =
            sqlx::query_scalar("SELECT status FROM commerce_payment_attempts WHERE id = $1")
                .bind(existing.attempt_id)
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        return Ok(PaymentEventReceipt {
            attempt_id: existing.attempt_id,
            status,
            disposition: existing.disposition,
            replayed: true,
        });
    }

    let attempt = sqlx::query_as::<_, AttemptStateRow>(
        "SELECT attempt.order_id, attempt.provider, attempt.currency, attempt.amount,
                attempt.status, orders.status AS order_status
           FROM commerce_payment_attempts AS attempt
           JOIN commerce_orders AS orders ON orders.id = attempt.order_id
          WHERE attempt.id = $1
          FOR UPDATE OF attempt, orders",
    )
    .bind(request.attempt_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PaymentError::AttemptNotFound)?;

    if attempt.provider != request.provider {
        return Err(PaymentError::ProviderMismatch);
    }
    if attempt.currency != request.currency {
        return Err(PaymentError::CurrencyMismatch);
    }
    if attempt.amount != request.amount {
        return Err(PaymentError::AmountMismatch);
    }

    let mut next_status = attempt.status.clone();
    let mut disposition = "duplicate_state";
    match request.kind {
        VerifiedPaymentEventKind::Processing => {
            if attempt.status == "pending" {
                next_status = "processing".to_owned();
                disposition = "applied";
            }
        }
        VerifiedPaymentEventKind::Succeeded => {
            if matches!(attempt.status.as_str(), "pending" | "processing")
                && attempt.order_status == "pending_payment"
            {
                next_status = "succeeded".to_owned();
                disposition = "applied";
            } else if attempt.status == "succeeded" && attempt.order_status == "paid" {
                // A distinct but consistent success notification after payment
                // has already been applied is an idempotent duplicate, not a conflict.
            } else if matches!(attempt.status.as_str(), "failed" | "cancelled")
                || (matches!(attempt.status.as_str(), "pending" | "processing")
                    && attempt.order_status != "pending_payment")
                || (attempt.status == "succeeded" && attempt.order_status != "paid")
            {
                next_status = "manual_review".to_owned();
                disposition = "manual_review";
            }
        }
        VerifiedPaymentEventKind::Failed | VerifiedPaymentEventKind::Cancelled => {
            if matches!(attempt.status.as_str(), "pending" | "processing") {
                next_status = if request.kind == VerifiedPaymentEventKind::Failed {
                    "failed".to_owned()
                } else {
                    "cancelled".to_owned()
                };
                disposition = "applied";
            } else if attempt.status == "succeeded" {
                next_status = "manual_review".to_owned();
                disposition = "manual_review";
            }
        }
    }

    if next_status != attempt.status {
        sqlx::query(
            "UPDATE commerce_payment_attempts
                SET status = $2,
                    succeeded_at = CASE WHEN $2 = 'succeeded' THEN now() ELSE succeeded_at END,
                    updated_at = now()
              WHERE id = $1",
        )
        .bind(request.attempt_id)
        .bind(&next_status)
        .execute(&mut *tx)
        .await?;
    }

    if next_status == "succeeded" && attempt.status != "succeeded" {
        let updated = sqlx::query(
            "UPDATE commerce_orders
                SET status = 'paid', updated_at = now()
              WHERE id = $1 AND status = 'pending_payment'",
        )
        .bind(attempt.order_id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            sqlx::query(
                "UPDATE commerce_payment_attempts
                    SET status = 'manual_review', updated_at = now()
                  WHERE id = $1",
            )
            .bind(request.attempt_id)
            .execute(&mut *tx)
            .await?;
            next_status = "manual_review".to_owned();
            disposition = "manual_review";
        } else {
            sqlx::query(
                "INSERT INTO commerce_fulfillment_tasks (order_id)
                 VALUES ($1)
                 ON CONFLICT (order_id) DO NOTHING",
            )
            .bind(attempt.order_id)
            .execute(&mut *tx)
            .await?;
        }
    }

    sqlx::query(
        "INSERT INTO commerce_payment_events
            (attempt_id, provider, provider_event_id, event_type, payload_hash, disposition)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(request.attempt_id)
    .bind(&request.provider)
    .bind(&request.provider_event_id)
    .bind(request.kind.as_str())
    .bind(payload_hash)
    .bind(disposition)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(PaymentEventReceipt {
        attempt_id: request.attempt_id,
        status: next_status,
        disposition: disposition.to_owned(),
        replayed: false,
    })
}

fn validate_attempt_request(request: &CreatePaymentAttempt) -> Result<(), PaymentError> {
    if request.order_reference.len() != 36
        || !request.order_reference.starts_with("ORD-")
        || !request.order_reference[4..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_lowercase())
        || !(2..=32).contains(&request.provider.len())
        || !request
            .provider
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
        || request.idempotency_key.trim().is_empty()
        || request.idempotency_key.len() > 128
        || request.idempotency_key.chars().any(char::is_whitespace)
        || request.request_context.len() > 512
        || request.request_context.contains('\0')
    {
        return Err(PaymentError::InvalidRequest);
    }
    Ok(())
}

fn validate_event_request(request: &RecordVerifiedPaymentEvent) -> Result<(), PaymentError> {
    if !(2..=32).contains(&request.provider.len())
        || !request
            .provider
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
        || request.provider_event_id.trim().is_empty()
        || request.provider_event_id.len() > 200
        || request.provider_event_id.chars().any(char::is_whitespace)
        || !matches!(request.currency.as_str(), "BRL" | "MPT")
        || request.amount <= 0
        || request.payload.is_empty()
        || request.payload.len() > 1_048_576
    {
        return Err(PaymentError::InvalidRequest);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_provider_identifiers_and_event_payloads() {
        let request = CreatePaymentAttempt {
            order_reference: "ORD-00000000000040008000000000000070".to_owned(),
            provider: "zpay".to_owned(),
            idempotency_key: "attempt-001".to_owned(),
            request_context: String::new(),
        };
        assert!(validate_attempt_request(&request).is_ok());

        let mut invalid = request;
        invalid.provider = "ZPAY".to_owned();
        assert!(matches!(
            validate_attempt_request(&invalid),
            Err(PaymentError::InvalidRequest)
        ));

        let event = RecordVerifiedPaymentEvent {
            attempt_id: Uuid::new_v4(),
            provider: "zpay".to_owned(),
            provider_event_id: "evt-001".to_owned(),
            kind: VerifiedPaymentEventKind::Succeeded,
            currency: "BRL".to_owned(),
            amount: 1000,
            payload: b"verified provider payload".to_vec(),
        };
        assert!(validate_event_request(&event).is_ok());

        let mut invalid_event = event;
        invalid_event.payload.clear();
        assert!(matches!(
            validate_event_request(&invalid_event),
            Err(PaymentError::InvalidRequest)
        ));
    }

    async fn create_test_order(pool: &PgPool, suffix: &str) -> String {
        use crate::identity::register_verified_identity;
        use crate::integrations::{CreateIntegration, IntegrationScope, create_integration};
        use crate::orders::{CreateOrder, CreateOrderLine, create_order};

        let platform = format!("paytest-{}", &suffix[..8]);
        let external_user_id = format!("payment-user-{suffix}");
        let identity = register_verified_identity(pool, &platform, &external_user_id)
            .await
            .expect("register verified payment identity");
        let integration = create_integration(
            pool,
            CreateIntegration {
                name: "Payment test integration".to_owned(),
                platform: platform.clone(),
                scopes: vec![IntegrationScope::OrdersCreate],
                expires_at: None,
            },
        )
        .await
        .expect("create payment test integration");
        let sku = format!("PAYMENT-{}", &suffix[..12].to_ascii_uppercase());
        sqlx::query(
            "INSERT INTO catalog_products (sku, name, product_kind, status)
             VALUES ($1, 'Payment test product', 'digital', 'active')",
        )
        .bind(&sku)
        .execute(pool)
        .await
        .expect("create payment test product");
        sqlx::query(
            "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
             SELECT id, 1, 'BRL', 2450, 'published'
               FROM catalog_products WHERE sku = $1",
        )
        .bind(&sku)
        .execute(pool)
        .await
        .expect("publish payment test offer");
        create_order(
            pool,
            CreateOrder {
                integration_id: integration.integration_id,
                user_id: identity.user_id,
                platform,
                external_user_id,
                idempotency_key: format!("payment-order-{suffix}"),
                lines: vec![CreateOrderLine {
                    sku,
                    offer_version: 1,
                    quantity: 1,
                }],
            },
        )
        .await
        .expect("create payment test order")
        .order_reference
    }

    #[tokio::test]
    async fn payment_attempts_and_verified_events_are_idempotent_and_order_safe() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let order_reference = create_test_order(&pool, &suffix).await;
        let request = CreatePaymentAttempt {
            order_reference: order_reference.clone(),
            provider: "zpay".to_owned(),
            idempotency_key: format!("attempt-{suffix}"),
            request_context: String::new(),
        };
        let first = create_payment_attempt(&pool, request.clone())
            .await
            .expect("create payment attempt");
        assert_eq!(first.amount, 2450);
        assert_eq!(first.currency, "BRL");
        assert_eq!(first.status, "pending");
        assert!(first.provider_idempotency_key.starts_with("mpt-"));
        assert!(!first.replayed);
        assert!(matches!(
            create_payment_attempt(
                &pool,
                CreatePaymentAttempt {
                    order_reference: order_reference.clone(),
                    provider: "zpay".to_owned(),
                    idempotency_key: format!("second-attempt-{suffix}"),
                    request_context: String::new(),
                },
            )
            .await,
            Err(PaymentError::OrderNotPayable)
        ));
        let early_webhook_lookup = find_payment_attempt_for_provider_event(
            &pool,
            "zpay",
            Some("zpay-ref-not-attached-yet"),
            Some(first.provider_idempotency_key.as_str()),
        )
        .await
        .expect("resolve early webhook by provider idempotency key")
        .expect("find early webhook payment attempt");
        assert_eq!(early_webhook_lookup.attempt_id, first.attempt_id);
        assert!(early_webhook_lookup.provider_reference.is_none());
        attach_provider_reference(
            &pool,
            first.attempt_id,
            "zpay",
            &format!("zpay-ref-{suffix}"),
        )
        .await
        .expect("attach provider reference");
        attach_provider_reference(
            &pool,
            first.attempt_id,
            "zpay",
            &format!("zpay-ref-{suffix}"),
        )
        .await
        .expect("replay provider reference");
        assert!(matches!(
            attach_provider_reference(&pool, first.attempt_id, "zpay", "different-reference").await,
            Err(PaymentError::ProviderReferenceConflict)
        ));
        let provider_reference = format!("zpay-ref-{suffix}");
        let lookup = find_payment_attempt_for_provider_event(
            &pool,
            "zpay",
            Some(provider_reference.as_str()),
            Some(first.provider_idempotency_key.as_str()),
        )
        .await
        .expect("resolve provider webhook identifiers")
        .expect("find payment attempt");
        assert_eq!(lookup.attempt_id, first.attempt_id);
        assert_eq!(lookup.amount, 2450);
        assert!(matches!(
            find_payment_attempt_for_provider_event(
                &pool,
                "zpay",
                Some(provider_reference.as_str()),
                Some("mpt-wrong-attempt"),
            )
            .await,
            Err(PaymentError::ProviderReferenceConflict)
        ));

        let replay = create_payment_attempt(&pool, request.clone())
            .await
            .expect("replay payment attempt");
        assert_eq!(
            replay,
            PaymentAttemptReceipt {
                provider_reference: Some(provider_reference.clone()),
                replayed: true,
                ..first.clone()
            }
        );
        let mut conflicting_context = request.clone();
        conflicting_context.request_context = "different-payer-context".to_owned();
        assert!(matches!(
            create_payment_attempt(&pool, conflicting_context).await,
            Err(PaymentError::IdempotencyConflict)
        ));
        let mut conflicting = request;
        conflicting.provider = "other-provider".to_owned();
        assert!(matches!(
            create_payment_attempt(&pool, conflicting).await,
            Err(PaymentError::IdempotencyConflict)
        ));

        let amount_mismatch = record_verified_payment_event(
            &pool,
            RecordVerifiedPaymentEvent {
                attempt_id: first.attempt_id,
                provider: "zpay".to_owned(),
                provider_event_id: format!("evt-wrong-amount-{suffix}"),
                kind: VerifiedPaymentEventKind::Succeeded,
                currency: "BRL".to_owned(),
                amount: 2449,
                payload: b"wrong amount".to_vec(),
            },
        )
        .await;
        assert!(matches!(amount_mismatch, Err(PaymentError::AmountMismatch)));

        let currency_mismatch = record_verified_payment_event(
            &pool,
            RecordVerifiedPaymentEvent {
                attempt_id: first.attempt_id,
                provider: "zpay".to_owned(),
                provider_event_id: format!("evt-wrong-currency-{suffix}"),
                kind: VerifiedPaymentEventKind::Succeeded,
                currency: "MPT".to_owned(),
                amount: 2450,
                payload: b"wrong currency".to_vec(),
            },
        )
        .await;
        assert!(matches!(
            currency_mismatch,
            Err(PaymentError::CurrencyMismatch)
        ));

        let event = RecordVerifiedPaymentEvent {
            attempt_id: first.attempt_id,
            provider: "zpay".to_owned(),
            provider_event_id: format!("evt-success-{suffix}"),
            kind: VerifiedPaymentEventKind::Succeeded,
            currency: "BRL".to_owned(),
            amount: 2450,
            payload: format!("verified-success-{suffix}").into_bytes(),
        };
        let applied = record_verified_payment_event(&pool, event.clone())
            .await
            .expect("record verified success");
        assert_eq!(applied.status, "succeeded");
        assert_eq!(applied.disposition, "applied");
        assert!(!applied.replayed);

        let event_replay = record_verified_payment_event(&pool, event.clone())
            .await
            .expect("replay verified success");
        assert!(event_replay.replayed);
        assert_eq!(event_replay.status, "succeeded");

        let order_status: String =
            sqlx::query_scalar("SELECT status FROM commerce_orders WHERE order_reference = $1")
                .bind(&order_reference)
                .fetch_one(&pool)
                .await
                .expect("read paid order status");
        assert_eq!(order_status, "paid");

        let mut conflicting_event = event;
        conflicting_event.payload = b"different payload".to_vec();
        assert!(matches!(
            record_verified_payment_event(&pool, conflicting_event).await,
            Err(PaymentError::EventConflict)
        ));
        let conflicting_kind = RecordVerifiedPaymentEvent {
            attempt_id: first.attempt_id,
            provider: "zpay".to_owned(),
            provider_event_id: format!("evt-success-{suffix}"),
            kind: VerifiedPaymentEventKind::Failed,
            currency: "BRL".to_owned(),
            amount: 2450,
            payload: format!("verified-success-{suffix}").into_bytes(),
        };
        assert!(matches!(
            record_verified_payment_event(&pool, conflicting_kind).await,
            Err(PaymentError::EventConflict)
        ));

        let late_order = create_test_order(&pool, &format!("late{suffix}")).await;
        let late_attempt = create_payment_attempt(
            &pool,
            CreatePaymentAttempt {
                order_reference: late_order.clone(),
                provider: "zpay".to_owned(),
                idempotency_key: format!("late-attempt-{suffix}"),
                request_context: String::new(),
            },
        )
        .await
        .expect("create late-payment attempt");
        let failed = record_verified_payment_event(
            &pool,
            RecordVerifiedPaymentEvent {
                attempt_id: late_attempt.attempt_id,
                provider: "zpay".to_owned(),
                provider_event_id: format!("evt-failed-{suffix}"),
                kind: VerifiedPaymentEventKind::Failed,
                currency: "BRL".to_owned(),
                amount: 2450,
                payload: b"verified failure".to_vec(),
            },
        )
        .await
        .expect("record verified failure");
        assert_eq!(failed.status, "failed");

        let late_success = record_verified_payment_event(
            &pool,
            RecordVerifiedPaymentEvent {
                attempt_id: late_attempt.attempt_id,
                provider: "zpay".to_owned(),
                provider_event_id: format!("evt-late-success-{suffix}"),
                kind: VerifiedPaymentEventKind::Succeeded,
                currency: "BRL".to_owned(),
                amount: 2450,
                payload: b"verified late success".to_vec(),
            },
        )
        .await
        .expect("record late verified success");
        assert_eq!(late_success.status, "manual_review");
        assert_eq!(late_success.disposition, "manual_review");

        let late_order_status: String =
            sqlx::query_scalar("SELECT status FROM commerce_orders WHERE order_reference = $1")
                .bind(late_order)
                .fetch_one(&pool)
                .await
                .expect("read late order status");
        assert_eq!(late_order_status, "pending_payment");
        pool.close().await;
    }
}
