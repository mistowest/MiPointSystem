use sqlx::{FromRow, PgPool};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateOrderLine {
    pub sku: String,
    pub offer_version: i32,
    pub quantity: i32,
}

#[derive(Debug, Clone)]
pub struct CreateOrder {
    pub integration_id: Uuid,
    pub user_id: Uuid,
    pub platform: String,
    pub external_user_id: String,
    pub idempotency_key: String,
    pub lines: Vec<CreateOrderLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderReceipt {
    pub order_reference: String,
    pub currency: String,
    pub total_amount: i64,
    pub status: String,
    pub replayed: bool,
}

#[derive(Debug, Error)]
pub enum OrderError {
    #[error("order request is invalid")]
    InvalidRequest,
    #[error("one or more catalog offers are not currently available")]
    OfferUnavailable,
    #[error("an order cannot contain offers in different currencies")]
    MixedCurrency,
    #[error("order total exceeds the supported integer range")]
    AmountOverflow,
    #[error("idempotency key was already used with a different request")]
    IdempotencyConflict,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(FromRow)]
struct OfferRow {
    product_id: Uuid,
    offer_id: Uuid,
    sku: String,
    product_name: String,
    product_kind: String,
    offer_version: i32,
    currency: String,
    amount: i64,
}

#[derive(FromRow)]
struct ExistingOrderRow {
    order_reference: String,
    currency: String,
    total_amount: i64,
    status: String,
    request_hash: Vec<u8>,
}

/// Creates a pending-payment order from active products and published offers.
///
/// The order and all line snapshots are committed atomically. This operation
/// never confirms payment, reserves inventory, or mutates a wallet or ledger.
pub async fn create_order(pool: &PgPool, request: CreateOrder) -> Result<OrderReceipt, OrderError> {
    validate_request(&request)?;
    let canonical_request = canonical_request(&request);
    let idempotency_scope = format!("integration:{}", request.integration_id);

    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("{idempotency_scope}:{}", request.idempotency_key))
        .execute(&mut *tx)
        .await?;

    let existing = sqlx::query_as::<_, ExistingOrderRow>(
        "SELECT order_reference, currency, total_amount, status, request_hash
           FROM commerce_orders
          WHERE idempotency_scope = $1 AND idempotency_key = $2",
    )
    .bind(&idempotency_scope)
    .bind(&request.idempotency_key)
    .fetch_optional(&mut *tx)
    .await?;

    if let Some(existing) = existing {
        let expected_hash: Vec<u8> =
            sqlx::query_scalar("SELECT digest(convert_to($1, 'UTF8'), 'sha256')")
                .bind(&canonical_request)
                .fetch_one(&mut *tx)
                .await?;
        if existing.request_hash != expected_hash {
            return Err(OrderError::IdempotencyConflict);
        }
        tx.commit().await?;
        return Ok(OrderReceipt {
            order_reference: existing.order_reference,
            currency: existing.currency,
            total_amount: existing.total_amount,
            status: existing.status,
            replayed: true,
        });
    }

    let mut snapshots = Vec::with_capacity(request.lines.len());
    let mut currency: Option<String> = None;
    let mut total_amount = 0_i64;

    for line in &request.lines {
        let offer = sqlx::query_as::<_, OfferRow>(
            "SELECT product.id AS product_id,
                    offer.id AS offer_id,
                    product.sku,
                    product.name AS product_name,
                    product.product_kind,
                    offer.version AS offer_version,
                    offer.currency,
                    offer.amount
               FROM catalog_products AS product
               JOIN catalog_offers AS offer ON offer.product_id = product.id
              WHERE product.sku = $1
                AND offer.version = $2
                AND product.status = 'active'
                AND offer.status = 'published'
              FOR SHARE OF product, offer",
        )
        .bind(&line.sku)
        .bind(line.offer_version)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(OrderError::OfferUnavailable)?;

        match currency.as_deref() {
            Some(current) if current != offer.currency => return Err(OrderError::MixedCurrency),
            None => currency = Some(offer.currency.clone()),
            _ => {}
        }

        let line_total = offer
            .amount
            .checked_mul(i64::from(line.quantity))
            .ok_or(OrderError::AmountOverflow)?;
        total_amount = total_amount
            .checked_add(line_total)
            .ok_or(OrderError::AmountOverflow)?;
        snapshots.push((line.clone(), offer, line_total));
    }

    let currency = currency.ok_or(OrderError::InvalidRequest)?;
    let order_id = Uuid::new_v4();
    let order_reference = format!("ORD-{}", order_id.simple().to_string().to_ascii_uppercase());
    let request_hash: Vec<u8> =
        sqlx::query_scalar("SELECT digest(convert_to($1, 'UTF8'), 'sha256')")
            .bind(&canonical_request)
            .fetch_one(&mut *tx)
            .await?;

    sqlx::query(
        "INSERT INTO commerce_orders
            (id, order_reference, integration_id, user_id, platform, external_user_id,
             currency, total_amount, idempotency_scope, idempotency_key, request_hash)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(order_id)
    .bind(&order_reference)
    .bind(request.integration_id)
    .bind(request.user_id)
    .bind(&request.platform)
    .bind(&request.external_user_id)
    .bind(&currency)
    .bind(total_amount)
    .bind(&idempotency_scope)
    .bind(&request.idempotency_key)
    .bind(request_hash)
    .execute(&mut *tx)
    .await?;

    for (index, (line, offer, line_total)) in snapshots.iter().enumerate() {
        let line_number = i16::try_from(index + 1).map_err(|_| OrderError::InvalidRequest)?;
        sqlx::query(
            "INSERT INTO commerce_order_lines
                (order_id, line_number, product_id, offer_id, sku_snapshot,
                 product_name_snapshot, product_kind_snapshot, offer_version_snapshot,
                 currency, quantity, unit_amount, line_total)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(order_id)
        .bind(line_number)
        .bind(offer.product_id)
        .bind(offer.offer_id)
        .bind(&offer.sku)
        .bind(&offer.product_name)
        .bind(&offer.product_kind)
        .bind(offer.offer_version)
        .bind(&offer.currency)
        .bind(line.quantity)
        .bind(offer.amount)
        .bind(line_total)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(OrderReceipt {
        order_reference,
        currency,
        total_amount,
        status: "pending_payment".to_owned(),
        replayed: false,
    })
}

fn validate_request(request: &CreateOrder) -> Result<(), OrderError> {
    if request.platform.len() < 2
        || request.platform.len() > 32
        || !request
            .platform
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
        || request.external_user_id.is_empty()
        || request.external_user_id.len() > 128
        || request.external_user_id.chars().any(char::is_whitespace)
        || request.idempotency_key.trim().is_empty()
        || request.idempotency_key.len() > 128
        || request.idempotency_key.chars().any(char::is_whitespace)
        || request.lines.is_empty()
        || request.lines.len() > 20
    {
        return Err(OrderError::InvalidRequest);
    }

    for (index, line) in request.lines.iter().enumerate() {
        if !(2..=64).contains(&line.sku.len())
            || !line.sku.bytes().all(|byte| {
                byte.is_ascii_uppercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
            })
            || line.offer_version <= 0
            || !(1..=100).contains(&line.quantity)
            || request.lines[..index].iter().any(|previous| {
                previous.sku == line.sku && previous.offer_version == line.offer_version
            })
        {
            return Err(OrderError::InvalidRequest);
        }
    }
    Ok(())
}

fn canonical_request(request: &CreateOrder) -> String {
    let mut canonical = format!(
        "platform:{}:{}:external:{}:{}:lines:{}:",
        request.platform.len(),
        request.platform,
        request.external_user_id.len(),
        request.external_user_id,
        request.lines.len()
    );
    for line in &request.lines {
        canonical.push_str(&format!(
            "{}:{}:{}:{};",
            line.sku.len(),
            line.sku,
            line.offer_version,
            line.quantity
        ));
    }
    canonical
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::register_verified_identity;
    use crate::integrations::{CreateIntegration, IntegrationScope, create_integration};

    #[tokio::test]
    async fn order_creation_snapshots_offers_and_replays_idempotently() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("order-test-{}", &suffix[..8]);
        let external_user_id = format!("order-user-{suffix}");
        let identity = register_verified_identity(&pool, &platform, &external_user_id)
            .await
            .expect("provision verified identity");
        let integration = create_integration(
            &pool,
            CreateIntegration {
                name: "Order test integration".to_owned(),
                platform: platform.clone(),
                scopes: vec![IntegrationScope::OrdersCreate],
                expires_at: None,
            },
        )
        .await
        .expect("create order integration");
        let sku = format!("ORDER-{}", &suffix[..12].to_ascii_uppercase());
        sqlx::query(
            "INSERT INTO catalog_products (sku, name, product_kind, status)
             VALUES ($1, 'Order snapshot fixture', 'digital', 'active')",
        )
        .bind(&sku)
        .execute(&pool)
        .await
        .expect("create order product");
        sqlx::query(
            "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
             SELECT id, 1, 'BRL', 1290, 'published'
               FROM catalog_products WHERE sku = $1",
        )
        .bind(&sku)
        .execute(&pool)
        .await
        .expect("create order offer");

        let request = CreateOrder {
            integration_id: integration.integration_id,
            user_id: identity.user_id,
            platform,
            external_user_id,
            idempotency_key: format!("order-{suffix}"),
            lines: vec![CreateOrderLine {
                sku: sku.clone(),
                offer_version: 1,
                quantity: 2,
            }],
        };
        let first = create_order(&pool, request.clone())
            .await
            .expect("create pending order");
        assert_eq!(first.currency, "BRL");
        assert_eq!(first.total_amount, 2580);
        assert_eq!(first.status, "pending_payment");
        assert!(!first.replayed);

        let replay = create_order(&pool, request.clone())
            .await
            .expect("replay order");
        assert_eq!(
            replay,
            OrderReceipt {
                replayed: true,
                ..first.clone()
            }
        );

        let mut conflicting = request;
        conflicting.lines[0].quantity = 3;
        assert!(matches!(
            create_order(&pool, conflicting).await,
            Err(OrderError::IdempotencyConflict)
        ));

        let snapshot_name: String = sqlx::query_scalar(
            "SELECT product_name_snapshot FROM commerce_order_lines
              WHERE order_id = (SELECT id FROM commerce_orders WHERE order_reference = $1)",
        )
        .bind(first.order_reference)
        .fetch_one(&pool)
        .await
        .expect("read immutable order line snapshot");
        assert_eq!(snapshot_name, "Order snapshot fixture");
        pool.close().await;
    }

    #[test]
    fn rejects_invalid_order_lines_and_duplicate_offer_lines() {
        let base = CreateOrder {
            integration_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            platform: "discord".to_owned(),
            external_user_id: "123".to_owned(),
            idempotency_key: "order-key".to_owned(),
            lines: vec![CreateOrderLine {
                sku: "GAME-01".to_owned(),
                offer_version: 1,
                quantity: 1,
            }],
        };
        assert!(validate_request(&base).is_ok());
        let mut invalid = base.clone();
        invalid.lines[0].quantity = 0;
        assert!(matches!(
            validate_request(&invalid),
            Err(OrderError::InvalidRequest)
        ));
        let mut duplicate = base;
        duplicate.lines.push(duplicate.lines[0].clone());
        assert!(matches!(
            validate_request(&duplicate),
            Err(OrderError::InvalidRequest)
        ));
    }
}
