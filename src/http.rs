use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Extension, Path, Query, State},
    http::{HeaderMap, Request, StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::catalog::{CatalogError, CatalogProduct, list_published_catalog};
use crate::history::{TransactionCursor, WalletHistoryError, get_wallet_transaction_history};
use crate::integrations::{
    AuthenticatedIntegration, IntegrationAuthError, IntegrationScope, authenticate_integration,
};
use crate::mpt_checkout::{MptCheckoutError, pay_order_with_mpt};
use crate::orders::{CreateOrder, CreateOrderLine, OrderError, create_order};
use crate::payments::{
    CreatePaymentAttempt, PaymentError, RecordVerifiedPaymentEvent, VerifiedPaymentEventKind,
    attach_provider_reference, create_payment_attempt, find_payment_attempt_for_provider_event,
    record_verified_payment_event,
};
use crate::reservations::{
    PurchaseReservationError, ReserveWalletPurchase, complete_wallet_purchase_reservation,
    release_wallet_purchase_reservation, reserve_wallet_purchase,
};
use crate::transactions::{ApplyWalletPurchase, WalletTransactionError, apply_wallet_purchase};
use crate::wallet::{WalletQueryError, get_wallet_balance_by_identity, get_wallet_by_identity};
use crate::zpay::{ZPayClient, ZPayError, parse_brl_amount_cents, verify_webhook_signature};

#[derive(Clone)]
struct AppState {
    db: PgPool,
    zpay: Option<ZPayClient>,
    zpay_webhook_secret: Option<String>,
    zpay_sandbox_webhook_secret: Option<String>,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    service: &'static str,
}

#[derive(Serialize)]
struct ReadinessResponse {
    status: &'static str,
    database: &'static str,
}

#[derive(Serialize)]
struct IntegrationResponse {
    integration_id: Uuid,
    name: String,
    platform: Option<String>,
    scopes: Vec<String>,
}

#[derive(Deserialize)]
struct WalletPurchaseRequest {
    external_user_id: String,
    amount: i64,
    description: String,
    idempotency_key: String,
}

#[derive(Deserialize)]
struct WalletPurchaseReservationRequest {
    external_user_id: String,
    amount: i64,
    description: String,
    idempotency_key: String,
}

#[derive(Deserialize)]
struct OrderLineRequest {
    sku: String,
    offer_version: i32,
    quantity: i32,
}

#[derive(Deserialize)]
struct OrderCreateRequest {
    external_user_id: String,
    idempotency_key: String,
    lines: Vec<OrderLineRequest>,
}

#[derive(Serialize)]
struct OrderResponse {
    order_reference: String,
    currency: String,
    total_amount: String,
    status: String,
    replayed: bool,
}

type OrderLineRow = (i16, String, String, String, i32, i32, i64, i64);

#[derive(Serialize)]
struct OrderLineResponse {
    line_number: i16,
    sku: String,
    name: String,
    product_kind: String,
    offer_version: i32,
    quantity: i32,
    unit_amount: String,
    line_total: String,
}

#[derive(Serialize)]
struct OrderPaymentAttemptResponse {
    provider: String,
    status: String,
    currency: String,
    amount: String,
    created_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct CommerceOrderDetailResponse {
    order_reference: String,
    currency: String,
    total_amount: String,
    status: String,
    created_at: DateTime<Utc>,
    lines: Vec<OrderLineResponse>,
    payment_attempts: Vec<OrderPaymentAttemptResponse>,
}

#[derive(Deserialize)]
struct OrderPixRequest {
    payer_name: String,
    description: Option<String>,
    idempotency_key: String,
}

#[derive(Serialize)]
struct OrderPixResponse {
    order_reference: String,
    payment_id: String,
    status: String,
    amount: String,
    currency: String,
    copy_paste: Option<String>,
    qr_code_base64: Option<String>,
    qr_code_url: Option<String>,
    replayed: bool,
}

#[derive(Deserialize)]
struct MptCheckoutRequest {
    idempotency_key: String,
}

#[derive(Serialize)]
struct MptCheckoutResponse {
    order_reference: String,
    status: String,
    currency: String,
    amount: String,
    promotional_debited: String,
    earned_debited: String,
    purchased_debited: String,
    replayed: bool,
}

#[derive(Deserialize)]
struct ZPayWebhookEnvelope {
    event: String,
    livemode: Option<bool>,
    data: ZPayWebhookData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZPayWebhookData {
    id: String,
    status: String,
    amount: serde_json::Number,
    payment_method: Option<String>,
    idempotency_key: Option<String>,
}

#[derive(Deserialize)]
struct WalletLookupQuery {
    external_user_id: String,
}

#[derive(Deserialize)]
struct WalletHistoryQuery {
    external_user_id: String,
    limit: Option<i64>,
    transaction_type: Option<String>,
    from: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    before_created_at: Option<DateTime<Utc>>,
    before_transaction_id: Option<Uuid>,
}

#[derive(Serialize)]
struct WalletResponse {
    status: String,
    purchased: String,
    earned: String,
    promotional: String,
    total: String,
}

#[derive(Serialize)]
struct WalletPurchaseResponse {
    transaction_id: Uuid,
    amount: String,
    promotional_spent: String,
    earned_spent: String,
    purchased_spent: String,
    replayed: bool,
}

#[derive(Serialize)]
struct WalletPurchaseReservationResponse {
    reservation_id: Uuid,
    amount: String,
    promotional_reserved: String,
    earned_reserved: String,
    purchased_reserved: String,
    status: String,
    expires_at: DateTime<Utc>,
    transaction_id: Option<Uuid>,
    replayed: bool,
}

#[derive(Serialize)]
struct ApiErrorResponse {
    error: &'static str,
}

#[derive(Serialize)]
struct WalletHistoryItemResponse {
    transaction_id: Uuid,
    transaction_type: String,
    description: String,
    occurred_at: DateTime<Utc>,
    amount: String,
}

#[derive(Serialize)]
struct WalletHistoryCursorResponse {
    created_at: DateTime<Utc>,
    transaction_id: Uuid,
}

#[derive(Serialize)]
struct WalletHistoryResponse {
    items: Vec<WalletHistoryItemResponse>,
    next_cursor: Option<WalletHistoryCursorResponse>,
}

pub fn router(pool: PgPool) -> Router {
    let zpay = match ZPayClient::from_env() {
        Ok(client) => client,
        Err(error) => {
            tracing::error!(%error, "Z.PAY configuration is invalid");
            None
        }
    };
    let zpay_webhook_secret = std::env::var("ZPAY_WEBHOOK_SECRET")
        .ok()
        .filter(|secret| !secret.trim().is_empty());
    let zpay_sandbox_webhook_secret = std::env::var("ZPAY_SANDBOX_WEBHOOK_SECRET")
        .ok()
        .filter(|secret| !secret.trim().is_empty());
    let state = AppState {
        db: pool.clone(),
        zpay,
        zpay_webhook_secret,
        zpay_sandbox_webhook_secret,
    };
    let public_api = Router::new()
        .route("/webhooks/zpay", post(zpay_webhook))
        .layer(DefaultBodyLimit::max(1_048_576));
    let protected_api = Router::new()
        .route("/integration", get(current_integration))
        .route("/catalog", get(published_catalog))
        .route("/orders", post(create_commerce_order))
        .route("/orders/{order_reference}", get(get_commerce_order))
        .route("/orders/{order_reference}/pix", post(create_order_pix))
        .route(
            "/orders/{order_reference}/mpt",
            post(create_order_mpt_payment),
        )
        .route("/wallet", get(current_wallet))
        .route("/wallet/history", get(wallet_history))
        .route("/wallet/purchases", post(create_wallet_purchase))
        .route(
            "/wallet/reservations",
            post(create_wallet_purchase_reservation),
        )
        .route(
            "/wallet/reservations/{reservation_id}/complete",
            post(complete_wallet_purchase),
        )
        .route(
            "/wallet/reservations/{reservation_id}/cancel",
            post(cancel_wallet_purchase),
        )
        .route_layer(middleware::from_fn_with_state(pool, authenticate_request));

    Router::new()
        .route("/health", get(health))
        .route("/ready", get(readiness))
        .nest("/v1", protected_api.merge(public_api))
        .with_state(state)
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request<Body>| {
                tracing::info_span!(
                    "http_request",
                    method = %request.method(),
                    path = %request.uri().path(),
                    version = ?request.version()
                )
            }),
        )
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        service: "mipoint-system",
    })
}

async fn readiness(
    State(state): State<AppState>,
) -> Result<Json<ReadinessResponse>, (StatusCode, Json<ReadinessResponse>)> {
    match sqlx::query("SELECT 1").execute(&state.db).await {
        Ok(_) => Ok(Json(ReadinessResponse {
            status: "ready",
            database: "connected",
        })),
        Err(error) => {
            tracing::error!(%error, "database readiness check failed");
            Err((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ReadinessResponse {
                    status: "not_ready",
                    database: "unavailable",
                }),
            ))
        }
    }
}

async fn authenticate_request(
    State(pool): State<PgPool>,
    mut request: Request<Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    let token = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| !token.trim().is_empty())
        .ok_or(StatusCode::UNAUTHORIZED)?;

    let integration = match authenticate_integration(&pool, token).await {
        Ok(integration) => integration,
        Err(IntegrationAuthError::InvalidToken) => return Err(StatusCode::UNAUTHORIZED),
        Err(error) => {
            tracing::error!(%error, "integration authentication failed");
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    };

    request.extensions_mut().insert(integration);
    Ok(next.run(request).await)
}

async fn current_integration(
    Extension(integration): Extension<AuthenticatedIntegration>,
) -> Json<IntegrationResponse> {
    Json(IntegrationResponse {
        integration_id: integration.integration_id,
        name: integration.name,
        platform: integration.platform,
        scopes: integration
            .scopes
            .iter()
            .map(|scope| scope.as_str().to_owned())
            .collect(),
    })
}

async fn published_catalog(
    State(state): State<AppState>,
    Extension(integration): Extension<AuthenticatedIntegration>,
) -> Result<Json<Vec<CatalogProduct>>, (StatusCode, Json<ApiErrorResponse>)> {
    if integration
        .require_scope(IntegrationScope::CatalogRead)
        .is_err()
    {
        return Err(api_error(StatusCode::FORBIDDEN, "insufficient_scope"));
    }

    match list_published_catalog(&state.db).await {
        Ok(products) => Ok(Json(products)),
        Err(CatalogError::Database(error)) => {
            tracing::error!(%error, "published catalog query failed");
            Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "catalog_unavailable",
            ))
        }
    }
}

async fn create_commerce_order(
    State(state): State<AppState>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Json(request): Json<OrderCreateRequest>,
) -> Result<(StatusCode, Json<OrderResponse>), (StatusCode, Json<ApiErrorResponse>)> {
    if integration
        .require_scope(IntegrationScope::OrdersCreate)
        .is_err()
    {
        return Err(api_error(StatusCode::FORBIDDEN, "insufficient_scope"));
    }
    let Some(platform) = integration.platform.as_deref() else {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "integration_platform_not_configured",
        ));
    };
    let identity =
        match get_wallet_by_identity(&state.db, platform, &request.external_user_id).await {
            Ok(identity) => identity,
            Err(WalletQueryError::InvalidExternalUserId) => {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_external_user_id",
                ));
            }
            Err(WalletQueryError::WalletNotFound) => {
                return Err(api_error(StatusCode::NOT_FOUND, "customer_not_found"));
            }
            Err(error) => {
                tracing::error!(%error, "order customer identity lookup failed");
                return Err(api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "identity_unavailable",
                ));
            }
        };

    let receipt = create_order(
        &state.db,
        CreateOrder {
            integration_id: integration.integration_id,
            user_id: identity.user_id,
            platform: platform.to_owned(),
            external_user_id: request.external_user_id,
            idempotency_key: request.idempotency_key,
            lines: request
                .lines
                .into_iter()
                .map(|line| CreateOrderLine {
                    sku: line.sku,
                    offer_version: line.offer_version,
                    quantity: line.quantity,
                })
                .collect(),
        },
    )
    .await
    .map_err(order_api_error)?;

    let status = if receipt.replayed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((
        status,
        Json(OrderResponse {
            order_reference: receipt.order_reference,
            currency: receipt.currency,
            total_amount: receipt.total_amount.to_string(),
            status: receipt.status,
            replayed: receipt.replayed,
        }),
    ))
}

fn order_api_error(error: OrderError) -> (StatusCode, Json<ApiErrorResponse>) {
    match error {
        OrderError::InvalidRequest => api_error(StatusCode::BAD_REQUEST, "invalid_order"),
        OrderError::OfferUnavailable => api_error(StatusCode::CONFLICT, "offer_unavailable"),
        OrderError::MixedCurrency => {
            api_error(StatusCode::UNPROCESSABLE_ENTITY, "mixed_currency_order")
        }
        OrderError::AmountOverflow => {
            api_error(StatusCode::UNPROCESSABLE_ENTITY, "order_total_overflow")
        }
        OrderError::IdempotencyConflict => api_error(StatusCode::CONFLICT, "idempotency_conflict"),
        OrderError::Database(error) => {
            tracing::error!(%error, "commerce order creation failed");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "orders_unavailable")
        }
    }
}

async fn get_commerce_order(
    State(state): State<AppState>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Path(order_reference): Path<String>,
) -> Result<Json<CommerceOrderDetailResponse>, (StatusCode, Json<ApiErrorResponse>)> {
    if integration
        .require_scope(IntegrationScope::OrdersRead)
        .is_err()
    {
        return Err(api_error(StatusCode::FORBIDDEN, "insufficient_scope"));
    }
    let Some(platform) = integration.platform.as_deref() else {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "integration_platform_not_configured",
        ));
    };

    let order: Option<(Uuid, String, i64, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT id, currency, total_amount, status, created_at
           FROM commerce_orders
          WHERE order_reference = $1
            AND integration_id = $2
            AND platform = $3",
    )
    .bind(&order_reference)
    .bind(integration.integration_id)
    .bind(platform)
    .fetch_optional(&state.db)
    .await
    .map_err(|error| {
        tracing::error!(%error, "commerce order lookup failed");
        api_error(StatusCode::SERVICE_UNAVAILABLE, "orders_unavailable")
    })?;
    let Some((order_id, currency, total_amount, status, created_at)) = order else {
        return Err(api_error(StatusCode::NOT_FOUND, "order_not_found"));
    };

    let line_rows: Vec<OrderLineRow> = sqlx::query_as(
        "SELECT line_number, sku_snapshot, product_name_snapshot,
                product_kind_snapshot, offer_version_snapshot, quantity,
                unit_amount, line_total
           FROM commerce_order_lines
          WHERE order_id = $1
          ORDER BY line_number",
    )
    .bind(order_id)
    .fetch_all(&state.db)
    .await
    .map_err(|error| {
        tracing::error!(%error, "commerce order lines lookup failed");
        api_error(StatusCode::SERVICE_UNAVAILABLE, "orders_unavailable")
    })?;

    let payment_rows: Vec<(String, String, String, i64, DateTime<Utc>)> = sqlx::query_as(
        "SELECT provider, status, currency, amount, created_at
           FROM commerce_payment_attempts
          WHERE order_id = $1
          ORDER BY created_at, id",
    )
    .bind(order_id)
    .fetch_all(&state.db)
    .await
    .map_err(|error| {
        tracing::error!(%error, "commerce payment attempts lookup failed");
        api_error(StatusCode::SERVICE_UNAVAILABLE, "payments_unavailable")
    })?;

    Ok(Json(CommerceOrderDetailResponse {
        order_reference,
        currency,
        total_amount: total_amount.to_string(),
        status,
        created_at,
        lines: line_rows
            .into_iter()
            .map(
                |(
                    line_number,
                    sku,
                    name,
                    product_kind,
                    offer_version,
                    quantity,
                    unit_amount,
                    line_total,
                )| {
                    OrderLineResponse {
                        line_number,
                        sku,
                        name,
                        product_kind,
                        offer_version,
                        quantity,
                        unit_amount: unit_amount.to_string(),
                        line_total: line_total.to_string(),
                    }
                },
            )
            .collect(),
        payment_attempts: payment_rows
            .into_iter()
            .map(
                |(provider, status, currency, amount, created_at)| OrderPaymentAttemptResponse {
                    provider,
                    status,
                    currency,
                    amount: amount.to_string(),
                    created_at,
                },
            )
            .collect(),
    }))
}

async fn create_order_mpt_payment(
    State(state): State<AppState>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Path(order_reference): Path<String>,
    Json(request): Json<MptCheckoutRequest>,
) -> Result<(StatusCode, Json<MptCheckoutResponse>), (StatusCode, Json<ApiErrorResponse>)> {
    if integration
        .require_scope(IntegrationScope::PaymentsWrite)
        .is_err()
    {
        return Err(api_error(StatusCode::FORBIDDEN, "insufficient_scope"));
    }
    let Some(platform) = integration.platform.as_deref() else {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "integration_platform_not_configured",
        ));
    };
    let receipt = pay_order_with_mpt(
        &state.db,
        integration.integration_id,
        platform,
        &order_reference,
        &request.idempotency_key,
    )
    .await
    .map_err(mpt_checkout_api_error)?;
    let status = if receipt.replayed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((
        status,
        Json(MptCheckoutResponse {
            order_reference: receipt.order_reference,
            status: receipt.status,
            currency: "MPT".to_owned(),
            amount: receipt.amount.to_string(),
            promotional_debited: receipt.promotional_debited.to_string(),
            earned_debited: receipt.earned_debited.to_string(),
            purchased_debited: receipt.purchased_debited.to_string(),
            replayed: receipt.replayed,
        }),
    ))
}

fn mpt_checkout_api_error(error: MptCheckoutError) -> (StatusCode, Json<ApiErrorResponse>) {
    match error {
        MptCheckoutError::OrderNotFound => api_error(StatusCode::NOT_FOUND, "order_not_found"),
        MptCheckoutError::UnsupportedCurrency => api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "order_currency_must_be_mpt",
        ),
        MptCheckoutError::WalletNotFound => api_error(StatusCode::NOT_FOUND, "wallet_not_found"),
        MptCheckoutError::InsufficientFunds => {
            api_error(StatusCode::PAYMENT_REQUIRED, "insufficient_mpt_balance")
        }
        MptCheckoutError::WalletInactive => api_error(StatusCode::CONFLICT, "wallet_inactive"),
        MptCheckoutError::UserUnavailable => {
            api_error(StatusCode::CONFLICT, "wallet_owner_unavailable")
        }
        MptCheckoutError::AttemptNotPayable => api_error(
            StatusCode::CONFLICT,
            "payment_attempt_not_payable_use_new_key",
        ),
        MptCheckoutError::ReservationExpired => {
            api_error(StatusCode::CONFLICT, "mpt_reservation_expired_use_new_key")
        }
        MptCheckoutError::Database(error) => {
            tracing::error!(%error, "MPT checkout database error");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "payments_unavailable")
        }
        MptCheckoutError::Payment(error) => payment_api_error(error),
        MptCheckoutError::Reservation(error) => match error {
            PurchaseReservationError::InvalidAmount | PurchaseReservationError::InvalidRequest => {
                api_error(StatusCode::BAD_REQUEST, "invalid_mpt_checkout_request")
            }
            PurchaseReservationError::WalletNotFound => {
                api_error(StatusCode::NOT_FOUND, "wallet_not_found")
            }
            PurchaseReservationError::WalletInactive => {
                api_error(StatusCode::CONFLICT, "wallet_inactive")
            }
            PurchaseReservationError::UserUnavailable => {
                api_error(StatusCode::CONFLICT, "wallet_owner_unavailable")
            }
            PurchaseReservationError::InsufficientFunds => {
                api_error(StatusCode::PAYMENT_REQUIRED, "insufficient_mpt_balance")
            }
            PurchaseReservationError::IdempotencyConflict => {
                api_error(StatusCode::CONFLICT, "idempotency_conflict")
            }
            PurchaseReservationError::ReservationNotFound => {
                api_error(StatusCode::NOT_FOUND, "reservation_not_found")
            }
            PurchaseReservationError::ReservationNotPending
            | PurchaseReservationError::ReservationExpired => {
                api_error(StatusCode::CONFLICT, "mpt_reservation_not_payable")
            }
            PurchaseReservationError::LedgerAccountNotFound => {
                api_error(StatusCode::SERVICE_UNAVAILABLE, "ledger_unavailable")
            }
            PurchaseReservationError::Database(error) => {
                tracing::error!(%error, "MPT checkout reservation database error");
                api_error(StatusCode::SERVICE_UNAVAILABLE, "payments_unavailable")
            }
        },
    }
}

async fn create_order_pix(
    State(state): State<AppState>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Path(order_reference): Path<String>,
    Json(request): Json<OrderPixRequest>,
) -> Result<Json<OrderPixResponse>, (StatusCode, Json<ApiErrorResponse>)> {
    if integration
        .require_scope(IntegrationScope::PaymentsWrite)
        .is_err()
    {
        return Err(api_error(StatusCode::FORBIDDEN, "insufficient_scope"));
    }
    let Some(platform) = integration.platform.as_deref() else {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "integration_platform_not_configured",
        ));
    };
    let Some(zpay) = state.zpay.as_ref() else {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "payment_provider_unavailable",
        ));
    };

    let order: Option<(String, i64)> = sqlx::query_as(
        "SELECT currency, total_amount
           FROM commerce_orders
          WHERE order_reference = $1
            AND integration_id = $2
            AND platform = $3",
    )
    .bind(&order_reference)
    .bind(integration.integration_id)
    .bind(platform)
    .fetch_optional(&state.db)
    .await
    .map_err(|error| {
        tracing::error!(%error, "Pix order lookup failed");
        api_error(StatusCode::SERVICE_UNAVAILABLE, "orders_unavailable")
    })?;
    let Some((currency, order_amount)) = order else {
        return Err(api_error(StatusCode::NOT_FOUND, "order_not_found"));
    };
    if currency != "BRL" {
        return Err(api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "zpay_pix_requires_brl_order",
        ));
    }
    if !(200..=200_000).contains(&order_amount) {
        return Err(api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "zpay_pix_amount_out_of_range",
        ));
    }
    let description = request
        .description
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("Pedido {order_reference}"));
    if request.payer_name.trim().is_empty()
        || request.payer_name.len() > 120
        || description.len() > 200
    {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid_pix_request"));
    }

    let attempt = create_payment_attempt(
        &state.db,
        CreatePaymentAttempt {
            order_reference: order_reference.clone(),
            provider: zpay.provider_key().to_owned(),
            idempotency_key: request.idempotency_key,
            request_context: format!(
                "payer_name:{}:{}:description:{}:{}",
                request.payer_name.len(),
                request.payer_name,
                description.len(),
                description
            ),
        },
    )
    .await
    .map_err(payment_api_error)?;

    let payment = if let Some(provider_reference) = attempt.provider_reference.as_deref() {
        zpay.get_payment(provider_reference)
            .await
            .map_err(zpay_api_error)?
    } else {
        zpay.create_pix(
            attempt.amount,
            &request.payer_name,
            &description,
            &attempt.provider_idempotency_key,
        )
        .await
        .map_err(zpay_api_error)?
    };

    attach_provider_reference(
        &state.db,
        attempt.attempt_id,
        zpay.provider_key(),
        &payment.payment_id,
    )
    .await
    .map_err(payment_api_error)?;
    apply_zpay_payment_status(
        &state.db,
        zpay.provider_key(),
        attempt.attempt_id,
        attempt.amount,
        &payment,
    )
    .await
    .map_err(payment_api_error)?;
    let attempt_status: String =
        sqlx::query_scalar("SELECT status FROM commerce_payment_attempts WHERE id = $1")
            .bind(attempt.attempt_id)
            .fetch_one(&state.db)
            .await
            .map_err(|error| {
                tracing::error!(%error, "payment status lookup failed");
                api_error(StatusCode::SERVICE_UNAVAILABLE, "payments_unavailable")
            })?;
    let response_status = match attempt_status.as_str() {
        "succeeded" => "paid",
        "failed" => "failed",
        "cancelled" => "expired",
        "manual_review" => "manual_review",
        _ => payment.status.as_str(),
    };

    Ok(Json(OrderPixResponse {
        order_reference,
        payment_id: payment.payment_id,
        status: response_status.to_owned(),
        amount: format!("{}.{:02}", attempt.amount / 100, attempt.amount % 100),
        currency: "BRL".to_owned(),
        copy_paste: payment.copy_paste,
        qr_code_base64: payment.qr_code_base64,
        qr_code_url: payment.qr_code_url,
        replayed: attempt.replayed,
    }))
}

async fn zpay_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    let sandbox = headers
        .get("x-zpay-sandbox")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == "1");
    let secret = if sandbox {
        state.zpay_sandbox_webhook_secret.as_deref()
    } else {
        state.zpay_webhook_secret.as_deref()
    };
    let Some(secret) = secret else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    let timestamp = headers
        .get("x-zpay-timestamp")
        .and_then(|value| value.to_str().ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let signature = headers
        .get("x-zpay-signature")
        .and_then(|value| value.to_str().ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if headers
        .get("x-zpay-signature-alg")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|algorithm| !algorithm.eq_ignore_ascii_case("sha256"))
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    verify_webhook_signature(secret, timestamp, signature, &body, Utc::now().timestamp())
        .map_err(|_| StatusCode::UNAUTHORIZED)?;

    let envelope: ZPayWebhookEnvelope =
        serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let event_header = headers
        .get("x-zpay-event")
        .and_then(|value| value.to_str().ok())
        .ok_or(StatusCode::BAD_REQUEST)?;
    if event_header != envelope.event {
        return Err(StatusCode::BAD_REQUEST);
    }
    let event_name = if sandbox {
        if envelope.livemode != Some(false) || !envelope.event.starts_with("sandbox.") {
            return Err(StatusCode::UNAUTHORIZED);
        }
        &envelope.event["sandbox.".len()..]
    } else {
        if envelope.livemode == Some(false) || envelope.event.starts_with("sandbox.") {
            return Err(StatusCode::UNAUTHORIZED);
        }
        envelope.event.as_str()
    };
    let provider = if sandbox { "zpay_sandbox" } else { "zpay" };
    if envelope
        .data
        .payment_method
        .as_deref()
        .is_some_and(|method| !method.eq_ignore_ascii_case("pix"))
        || (event_name == "payment.paid"
            && !envelope
                .data
                .payment_method
                .as_deref()
                .is_some_and(|method| method.eq_ignore_ascii_case("pix")))
    {
        return Err(StatusCode::BAD_REQUEST);
    }

    let kind = match (event_name, envelope.data.status.as_str()) {
        ("payment.created", "pending" | "processing") => VerifiedPaymentEventKind::Processing,
        ("payment.paid", "paid") => VerifiedPaymentEventKind::Succeeded,
        ("payment.failed", "failed") => VerifiedPaymentEventKind::Failed,
        ("payment.expired", "expired") => VerifiedPaymentEventKind::Cancelled,
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    let amount = parse_brl_amount_cents(&envelope.data.amount)
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    let attempt = find_payment_attempt_for_provider_event(
        &state.db,
        provider,
        Some(&envelope.data.id),
        envelope.data.idempotency_key.as_deref(),
    )
    .await
    .map_err(payment_webhook_status)?
    .ok_or(StatusCode::NOT_FOUND)?;

    if attempt.currency != "BRL" || attempt.amount != amount {
        tracing::error!(
            attempt_id = %attempt.attempt_id,
            expected_amount = attempt.amount,
            received_amount = amount,
            received_currency = %attempt.currency,
            "Z.PAY webhook amount or currency does not match the order snapshot"
        );
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    attach_provider_reference(&state.db, attempt.attempt_id, provider, &envelope.data.id)
        .await
        .map_err(payment_webhook_status)?;

    let event_id = format!("{}:{}", envelope.data.id, envelope.event);
    record_verified_payment_event(
        &state.db,
        RecordVerifiedPaymentEvent {
            attempt_id: attempt.attempt_id,
            provider: provider.to_owned(),
            provider_event_id: event_id,
            kind,
            currency: "BRL".to_owned(),
            amount,
            payload: body.to_vec(),
        },
    )
    .await
    .map_err(payment_webhook_status)?;

    Ok(StatusCode::NO_CONTENT)
}

async fn apply_zpay_payment_status(
    pool: &PgPool,
    provider: &str,
    attempt_id: Uuid,
    expected_amount: i64,
    payment: &crate::zpay::ZPayPayment,
) -> Result<(), PaymentError> {
    let kind = match payment.status.as_str() {
        "paid" => VerifiedPaymentEventKind::Succeeded,
        "failed" => VerifiedPaymentEventKind::Failed,
        "expired" => VerifiedPaymentEventKind::Cancelled,
        "pending" | "processing" => return Ok(()),
        _ => return Ok(()),
    };
    let Some(amount) = payment.amount_cents else {
        return Err(PaymentError::AmountMismatch);
    };
    if amount != expected_amount {
        return Err(PaymentError::AmountMismatch);
    }
    let payload = format!(
        "authenticated-zpay-read:{}:{}:BRL:{}",
        payment.payment_id, payment.status, amount
    )
    .into_bytes();
    record_verified_payment_event(
        pool,
        RecordVerifiedPaymentEvent {
            attempt_id,
            provider: provider.to_owned(),
            provider_event_id: format!("sync:{}:{}", payment.payment_id, payment.status),
            kind,
            currency: "BRL".to_owned(),
            amount,
            payload,
        },
    )
    .await?;
    Ok(())
}

fn zpay_api_error(error: ZPayError) -> (StatusCode, Json<ApiErrorResponse>) {
    match error {
        ZPayError::InvalidRequest => api_error(StatusCode::BAD_REQUEST, "invalid_pix_request"),
        ZPayError::HttpStatus(status) => {
            tracing::warn!(%status, "Z.PAY rejected Pix request");
            api_error(StatusCode::BAD_GATEWAY, "payment_provider_rejected_request")
        }
        ZPayError::OutcomeUnknown => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "payment_outcome_unknown_retry_same_key",
        ),
        ZPayError::Transport(error) => {
            tracing::error!(%error, "Z.PAY request failed");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "payment_provider_unavailable",
            )
        }
        ZPayError::InvalidBaseUrl
        | ZPayError::MissingCredentials
        | ZPayError::MissingWebhookUrl
        | ZPayError::InvalidWebhookUrl
        | ZPayError::InvalidCredentials => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "payment_provider_unavailable",
        ),
        ZPayError::InvalidResponse => {
            api_error(StatusCode::BAD_GATEWAY, "invalid_payment_provider_response")
        }
    }
}

fn payment_api_error(error: PaymentError) -> (StatusCode, Json<ApiErrorResponse>) {
    match error {
        PaymentError::InvalidRequest => {
            api_error(StatusCode::BAD_REQUEST, "invalid_payment_request")
        }
        PaymentError::OrderNotFound | PaymentError::AttemptNotFound => {
            api_error(StatusCode::NOT_FOUND, "payment_resource_not_found")
        }
        PaymentError::OrderNotPayable | PaymentError::AttemptNotPayable => {
            api_error(StatusCode::CONFLICT, "order_not_payable")
        }
        PaymentError::IdempotencyConflict
        | PaymentError::EventConflict
        | PaymentError::ProviderReferenceConflict => {
            api_error(StatusCode::CONFLICT, "payment_idempotency_conflict")
        }
        PaymentError::ProviderMismatch
        | PaymentError::CurrencyMismatch
        | PaymentError::AmountMismatch => api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "payment_snapshot_mismatch",
        ),
        PaymentError::Database(error) => {
            tracing::error!(%error, "payment operation failed");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "payments_unavailable")
        }
    }
}

fn payment_webhook_status(error: PaymentError) -> StatusCode {
    match error {
        PaymentError::OrderNotFound | PaymentError::AttemptNotFound => StatusCode::NOT_FOUND,
        PaymentError::OrderNotPayable
        | PaymentError::AttemptNotPayable
        | PaymentError::IdempotencyConflict
        | PaymentError::EventConflict
        | PaymentError::ProviderReferenceConflict => StatusCode::CONFLICT,
        PaymentError::ProviderMismatch
        | PaymentError::CurrencyMismatch
        | PaymentError::AmountMismatch
        | PaymentError::InvalidRequest => StatusCode::UNPROCESSABLE_ENTITY,
        PaymentError::Database(error) => {
            tracing::error!(%error, "Z.PAY webhook persistence failed");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

async fn current_wallet(
    State(state): State<AppState>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Query(query): Query<WalletLookupQuery>,
) -> Result<Json<WalletResponse>, (StatusCode, Json<ApiErrorResponse>)> {
    if integration
        .require_scope(IntegrationScope::WalletRead)
        .is_err()
    {
        return Err(api_error(StatusCode::FORBIDDEN, "insufficient_scope"));
    }

    let Some(platform) = integration.platform.as_deref() else {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "integration_platform_not_configured",
        ));
    };

    match get_wallet_balance_by_identity(&state.db, platform, &query.external_user_id).await {
        Ok(balance) => Ok(Json(WalletResponse {
            status: balance.wallet_status,
            purchased: balance.purchased.to_string(),
            earned: balance.earned.to_string(),
            promotional: balance.promotional.to_string(),
            total: balance.total.to_string(),
        })),
        Err(WalletQueryError::InvalidExternalUserId) => Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_external_user_id",
        )),
        Err(WalletQueryError::WalletNotFound) => {
            Err(api_error(StatusCode::NOT_FOUND, "wallet_not_found"))
        }
        Err(error) => {
            tracing::error!(%error, "wallet balance query failed");
            Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "wallet_unavailable",
            ))
        }
    }
}

async fn create_wallet_purchase_reservation(
    State(state): State<AppState>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Json(request): Json<WalletPurchaseReservationRequest>,
) -> Result<Json<WalletPurchaseReservationResponse>, (StatusCode, Json<ApiErrorResponse>)> {
    if integration
        .require_scope(IntegrationScope::WalletWrite)
        .is_err()
    {
        return Err(api_error(StatusCode::FORBIDDEN, "insufficient_scope"));
    }
    let Some(platform) = integration.platform.as_deref() else {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "integration_platform_not_configured",
        ));
    };
    let wallet = match get_wallet_by_identity(&state.db, platform, &request.external_user_id).await
    {
        Ok(wallet) => wallet,
        Err(WalletQueryError::InvalidExternalUserId) => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "invalid_external_user_id",
            ));
        }
        Err(WalletQueryError::WalletNotFound) => {
            return Err(api_error(StatusCode::NOT_FOUND, "wallet_not_found"));
        }
        Err(error) => {
            tracing::error!(%error, "wallet reservation identity lookup failed");
            return Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "wallet_unavailable",
            ));
        }
    };
    let receipt = match reserve_wallet_purchase(
        &state.db,
        ReserveWalletPurchase {
            wallet_id: wallet.wallet_id,
            integration_id: integration.integration_id,
            amount: request.amount,
            description: request.description,
            idempotency_scope: format!("integration:{}", integration.integration_id),
            idempotency_key: request.idempotency_key,
        },
    )
    .await
    {
        Ok(receipt) => receipt,
        Err(error) => return Err(reservation_api_error(error)),
    };
    Ok(Json(reservation_response(receipt)))
}

async fn complete_wallet_purchase(
    State(state): State<AppState>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Path(reservation_id): Path<Uuid>,
) -> Result<Json<WalletPurchaseReservationResponse>, (StatusCode, Json<ApiErrorResponse>)> {
    if integration
        .require_scope(IntegrationScope::WalletWrite)
        .is_err()
    {
        return Err(api_error(StatusCode::FORBIDDEN, "insufficient_scope"));
    }
    let receipt =
        complete_wallet_purchase_reservation(&state.db, integration.integration_id, reservation_id)
            .await
            .map_err(reservation_api_error)?;
    Ok(Json(reservation_response(receipt)))
}

async fn cancel_wallet_purchase(
    State(state): State<AppState>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Path(reservation_id): Path<Uuid>,
) -> Result<Json<WalletPurchaseReservationResponse>, (StatusCode, Json<ApiErrorResponse>)> {
    if integration
        .require_scope(IntegrationScope::WalletWrite)
        .is_err()
    {
        return Err(api_error(StatusCode::FORBIDDEN, "insufficient_scope"));
    }
    let receipt =
        release_wallet_purchase_reservation(&state.db, integration.integration_id, reservation_id)
            .await
            .map_err(reservation_api_error)?;
    Ok(Json(reservation_response(receipt)))
}

fn reservation_response(
    receipt: crate::reservations::PurchaseReservationReceipt,
) -> WalletPurchaseReservationResponse {
    WalletPurchaseReservationResponse {
        reservation_id: receipt.reservation_id,
        amount: receipt.amount.to_string(),
        promotional_reserved: receipt.promotional_reserved.to_string(),
        earned_reserved: receipt.earned_reserved.to_string(),
        purchased_reserved: receipt.purchased_reserved.to_string(),
        status: receipt.status,
        expires_at: receipt.expires_at,
        transaction_id: receipt.transaction_id,
        replayed: receipt.replayed,
    }
}

fn reservation_api_error(error: PurchaseReservationError) -> (StatusCode, Json<ApiErrorResponse>) {
    match error {
        PurchaseReservationError::InvalidAmount | PurchaseReservationError::InvalidRequest => {
            api_error(StatusCode::BAD_REQUEST, "invalid_reservation")
        }
        PurchaseReservationError::WalletNotFound
        | PurchaseReservationError::ReservationNotFound => {
            api_error(StatusCode::NOT_FOUND, "reservation_not_found")
        }
        PurchaseReservationError::WalletInactive | PurchaseReservationError::UserUnavailable => {
            api_error(StatusCode::CONFLICT, "wallet_unavailable")
        }
        PurchaseReservationError::InsufficientFunds => {
            api_error(StatusCode::CONFLICT, "insufficient_available_funds")
        }
        PurchaseReservationError::IdempotencyConflict => {
            api_error(StatusCode::CONFLICT, "idempotency_conflict")
        }
        PurchaseReservationError::ReservationExpired => {
            api_error(StatusCode::CONFLICT, "reservation_expired")
        }
        PurchaseReservationError::ReservationNotPending => {
            api_error(StatusCode::CONFLICT, "reservation_not_pending")
        }
        PurchaseReservationError::LedgerAccountNotFound => {
            api_error(StatusCode::SERVICE_UNAVAILABLE, "ledger_unavailable")
        }
        PurchaseReservationError::Database(error) => {
            tracing::error!(%error, "wallet purchase reservation operation failed");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "reservation_unavailable")
        }
    }
}

async fn create_wallet_purchase(
    State(state): State<AppState>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Json(request): Json<WalletPurchaseRequest>,
) -> Result<Json<WalletPurchaseResponse>, (StatusCode, Json<ApiErrorResponse>)> {
    if integration
        .require_scope(IntegrationScope::WalletWrite)
        .is_err()
    {
        return Err(api_error(StatusCode::FORBIDDEN, "insufficient_scope"));
    }

    let Some(platform) = integration.platform.as_deref() else {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "integration_platform_not_configured",
        ));
    };

    let wallet = match get_wallet_by_identity(&state.db, platform, &request.external_user_id).await
    {
        Ok(wallet) => wallet,
        Err(WalletQueryError::InvalidExternalUserId) => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "invalid_external_user_id",
            ));
        }
        Err(WalletQueryError::WalletNotFound) => {
            return Err(api_error(StatusCode::NOT_FOUND, "wallet_not_found"));
        }
        Err(error) => {
            tracing::error!(%error, "wallet purchase identity lookup failed");
            return Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "wallet_unavailable",
            ));
        }
    };

    let receipt = match apply_wallet_purchase(
        &state.db,
        ApplyWalletPurchase {
            wallet_id: wallet.wallet_id,
            amount: request.amount,
            description: request.description,
            idempotency_scope: format!("integration:{}", integration.integration_id),
            idempotency_key: request.idempotency_key,
        },
    )
    .await
    {
        Ok(receipt) => receipt,
        Err(WalletTransactionError::InvalidAmount | WalletTransactionError::InvalidRequest) => {
            return Err(api_error(StatusCode::BAD_REQUEST, "invalid_purchase"));
        }
        Err(WalletTransactionError::InsufficientFunds) => {
            return Err(api_error(StatusCode::CONFLICT, "insufficient_funds"));
        }
        Err(WalletTransactionError::WalletInactive | WalletTransactionError::UserUnavailable) => {
            return Err(api_error(StatusCode::CONFLICT, "wallet_unavailable"));
        }
        Err(WalletTransactionError::IdempotencyConflict) => {
            return Err(api_error(StatusCode::CONFLICT, "idempotency_conflict"));
        }
        Err(error) => {
            tracing::error!(%error, "wallet purchase failed");
            return Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "purchase_unavailable",
            ));
        }
    };

    Ok(Json(WalletPurchaseResponse {
        transaction_id: receipt.transaction_id,
        amount: receipt.amount.to_string(),
        promotional_spent: receipt.promotional_spent.to_string(),
        earned_spent: receipt.earned_spent.to_string(),
        purchased_spent: receipt.purchased_spent.to_string(),
        replayed: receipt.replayed,
    }))
}

fn api_error(status: StatusCode, error: &'static str) -> (StatusCode, Json<ApiErrorResponse>) {
    (status, Json(ApiErrorResponse { error }))
}
async fn wallet_history(
    State(state): State<AppState>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Query(query): Query<WalletHistoryQuery>,
) -> Result<Json<WalletHistoryResponse>, (StatusCode, Json<ApiErrorResponse>)> {
    if integration
        .require_scope(IntegrationScope::WalletRead)
        .is_err()
    {
        return Err(api_error(StatusCode::FORBIDDEN, "insufficient_scope"));
    }

    let Some(platform) = integration.platform.as_deref() else {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "integration_platform_not_configured",
        ));
    };

    if let (Some(from), Some(until)) = (&query.from, &query.until) {
        if from >= until {
            return Err(api_error(StatusCode::BAD_REQUEST, "invalid_time_range"));
        }
    }
    if query
        .transaction_type
        .as_deref()
        .is_some_and(|value| value.trim().is_empty() || value.len() > 64)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid_transaction_type",
        ));
    }

    let before = match (query.before_created_at, query.before_transaction_id) {
        (Some(created_at), Some(transaction_id)) => Some(TransactionCursor {
            created_at,
            transaction_id,
        }),
        (None, None) => None,
        _ => return Err(api_error(StatusCode::BAD_REQUEST, "invalid_cursor")),
    };

    let wallet = match get_wallet_by_identity(&state.db, platform, &query.external_user_id).await {
        Ok(wallet) => wallet,
        Err(WalletQueryError::InvalidExternalUserId) => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "invalid_external_user_id",
            ));
        }
        Err(WalletQueryError::WalletNotFound) => {
            return Err(api_error(StatusCode::NOT_FOUND, "wallet_not_found"));
        }
        Err(error) => {
            tracing::error!(%error, "wallet history identity lookup failed");
            return Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "wallet_unavailable",
            ));
        }
    };

    let history = match get_wallet_transaction_history(
        &state.db,
        wallet.wallet_id,
        before,
        query.limit.unwrap_or(20),
        query.transaction_type.as_deref().map(str::trim),
        query.from,
        query.until,
    )
    .await
    {
        Ok(history) => history,
        Err(WalletHistoryError::WalletNotFound) => {
            return Err(api_error(StatusCode::NOT_FOUND, "wallet_not_found"));
        }
        Err(WalletHistoryError::InvalidLimit) => {
            return Err(api_error(StatusCode::BAD_REQUEST, "invalid_limit"));
        }
        Err(error) => {
            tracing::error!(%error, "wallet transaction history query failed");
            return Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "history_unavailable",
            ));
        }
    };

    Ok(Json(WalletHistoryResponse {
        items: history
            .items
            .into_iter()
            .map(|item| WalletHistoryItemResponse {
                transaction_id: item.transaction_id,
                transaction_type: item.transaction_type,
                description: item.description,
                occurred_at: item.occurred_at,
                amount: item.amount.to_string(),
            })
            .collect(),
        next_cursor: history
            .next_cursor
            .map(|cursor| WalletHistoryCursorResponse {
                created_at: cursor.created_at,
                transaction_id: cursor.transaction_id,
            }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::register_verified_identity;
    use crate::integrations::{CreateIntegration, IntegrationScope, create_integration};
    use crate::mpt_checkout::reconcile_mpt_payment_attempts;
    use crate::orders::{CreateOrder, CreateOrderLine, create_order};
    use crate::payments::{
        CreatePaymentAttempt, RecordVerifiedPaymentEvent, VerifiedPaymentEventKind,
        attach_provider_reference, create_payment_attempt, record_verified_payment_event,
    };
    use crate::transactions::{
        ApplyWalletTransaction, WalletBucket, WalletTransactionDirection, apply_wallet_transaction,
    };
    use crate::zpay::reconcile_zpay_payment_attempts;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn versioned_integration_route_requires_a_valid_bearer_key() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let receipt = create_integration(
            &pool,
            CreateIntegration {
                name: "HTTP test integration".to_owned(),
                platform: "http-test".to_owned(),
                scopes: vec![IntegrationScope::IdentityRead, IntegrationScope::WalletRead],
                expires_at: None,
            },
        )
        .await
        .expect("create integration API key");
        let app = router(pool.clone());

        let unauthorized = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/integration")
                    .body(Body::empty())
                    .expect("build unauthenticated request"),
            )
            .await
            .expect("execute unauthenticated request");
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let authenticated = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/integration")
                    .header(AUTHORIZATION, format!("Bearer {}", receipt.token))
                    .body(Body::empty())
                    .expect("build authenticated request"),
            )
            .await
            .expect("execute authenticated request");
        assert_eq!(authenticated.status(), StatusCode::OK);

        let external_user_id = format!("http-user-{}", Uuid::new_v4());
        let wallet = register_verified_identity(&pool, "http-test", &external_user_id)
            .await
            .expect("register platform-bound wallet identity");
        let wallet_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/wallet?external_user_id={external_user_id}"))
                    .header(AUTHORIZATION, format!("Bearer {}", receipt.token))
                    .body(Body::empty())
                    .expect("build wallet request"),
            )
            .await
            .expect("execute wallet request");
        assert_eq!(wallet_response.status(), StatusCode::OK);
        let wallet_body = wallet_response
            .into_body()
            .collect()
            .await
            .expect("collect wallet response")
            .to_bytes();
        assert!(
            String::from_utf8(wallet_body.to_vec())
                .expect("wallet response is UTF-8")
                .contains("\"purchased\":\"0\"")
        );

        apply_wallet_transaction(
            &pool,
            ApplyWalletTransaction {
                wallet_id: wallet.wallet_id,
                bucket: WalletBucket::Purchased,
                direction: WalletTransactionDirection::Credit,
                amount: 25,
                transaction_type: "purchase".to_owned(),
                description: "HTTP history test purchase".to_owned(),
                idempotency_scope: format!("http-history-{external_user_id}"),
                idempotency_key: "purchase-1".to_owned(),
            },
        )
        .await
        .expect("create wallet history transaction");
        let history_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/v1/wallet/history?external_user_id={external_user_id}&limit=10"
                    ))
                    .header(AUTHORIZATION, format!("Bearer {}", receipt.token))
                    .body(Body::empty())
                    .expect("build wallet history request"),
            )
            .await
            .expect("execute wallet history request");
        assert_eq!(history_response.status(), StatusCode::OK);
        let history_body = history_response
            .into_body()
            .collect()
            .await
            .expect("collect wallet history response")
            .to_bytes();
        assert!(
            String::from_utf8(history_body.to_vec())
                .expect("history response is UTF-8")
                .contains("\"amount\":\"25\"")
        );

        let invalid_cursor = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/wallet/history?external_user_id={external_user_id}&before_created_at=2026-01-01T00:00:00Z"))
                    .header(AUTHORIZATION, format!("Bearer {}", receipt.token))
                    .body(Body::empty())
                    .expect("build invalid cursor request"),
            )
            .await
            .expect("execute invalid cursor request");
        assert_eq!(invalid_cursor.status(), StatusCode::BAD_REQUEST);

        let no_wallet_scope = create_integration(
            &pool,
            CreateIntegration {
                name: "Read-only identity integration".to_owned(),
                platform: "http-test".to_owned(),
                scopes: vec![IntegrationScope::IdentityRead],
                expires_at: None,
            },
        )
        .await
        .expect("create integration without wallet scope");
        let forbidden = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/wallet?external_user_id={external_user_id}"))
                    .header(AUTHORIZATION, format!("Bearer {}", no_wallet_scope.token))
                    .body(Body::empty())
                    .expect("build insufficient-scope request"),
            )
            .await
            .expect("execute insufficient-scope request");
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

        let other_platform_user_id = format!("other-user-{}", Uuid::new_v4());
        register_verified_identity(&pool, "other-platform", &other_platform_user_id)
            .await
            .expect("register identity on another platform");
        let cross_platform = app
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/v1/wallet?external_user_id={other_platform_user_id}"
                    ))
                    .header(AUTHORIZATION, format!("Bearer {}", receipt.token))
                    .body(Body::empty())
                    .expect("build cross-platform request"),
            )
            .await
            .expect("execute cross-platform request");
        assert_eq!(cross_platform.status(), StatusCode::NOT_FOUND);

        pool.close().await;
    }

    #[tokio::test]
    async fn wallet_purchase_route_spends_promotional_first_and_replays_idempotently() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("purchase-test-{}", &suffix[..8]);
        let external_user_id = format!("purchase-user-{suffix}");
        let wallet = register_verified_identity(&pool, &platform, &external_user_id)
            .await
            .expect("register purchase test wallet");
        let integration = create_integration(
            &pool,
            CreateIntegration {
                name: "Wallet purchase integration".to_owned(),
                platform,
                scopes: vec![IntegrationScope::WalletWrite],
                expires_at: None,
            },
        )
        .await
        .expect("create wallet-write integration");

        for (bucket, amount, key) in [
            (WalletBucket::Promotional, 70, "promo"),
            (WalletBucket::Purchased, 100, "purchased"),
        ] {
            apply_wallet_transaction(
                &pool,
                ApplyWalletTransaction {
                    wallet_id: wallet.wallet_id,
                    bucket,
                    direction: WalletTransactionDirection::Credit,
                    amount,
                    transaction_type: "test_credit".to_owned(),
                    description: "Wallet purchase route fixture".to_owned(),
                    idempotency_scope: format!("wallet-purchase-test-{suffix}"),
                    idempotency_key: format!("{key}-{suffix}"),
                },
            )
            .await
            .expect("fund purchase test bucket");
        }

        let app = router(pool.clone());
        let request_body = format!(
            r#"{{"external_user_id":"{external_user_id}","amount":80,"description":"Test ecosystem purchase","idempotency_key":"purchase-{suffix}"}}"#
        );
        let first = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/wallet/purchases")
                    .header(AUTHORIZATION, format!("Bearer {}", integration.token))
                    .header("content-type", "application/json")
                    .body(Body::from(request_body.clone()))
                    .expect("build wallet purchase request"),
            )
            .await
            .expect("execute wallet purchase");
        assert_eq!(first.status(), StatusCode::OK);
        let first_body = first
            .into_body()
            .collect()
            .await
            .expect("collect purchase response")
            .to_bytes();
        let first_text = String::from_utf8(first_body.to_vec()).expect("response is UTF-8");
        assert!(first_text.contains("\"promotional_spent\":\"70\""));
        assert!(first_text.contains("\"purchased_spent\":\"10\""));
        assert!(first_text.contains("\"replayed\":false"));

        let replay = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/wallet/purchases")
                    .header(AUTHORIZATION, format!("Bearer {}", integration.token))
                    .header("content-type", "application/json")
                    .body(Body::from(request_body))
                    .expect("build purchase replay request"),
            )
            .await
            .expect("execute purchase replay");
        assert_eq!(replay.status(), StatusCode::OK);
        let replay_body = replay
            .into_body()
            .collect()
            .await
            .expect("collect purchase replay response")
            .to_bytes();
        let replay_text = String::from_utf8(replay_body.to_vec()).expect("response is UTF-8");
        assert!(replay_text.contains("\"promotional_spent\":\"70\""));
        assert!(replay_text.contains("\"purchased_spent\":\"10\""));
        assert!(replay_text.contains("\"replayed\":true"));

        let balance = crate::wallet::get_wallet_balance(&pool, wallet.wallet_id)
            .await
            .expect("read wallet after purchase");
        assert_eq!(balance.promotional, 0);
        assert_eq!(balance.purchased, 90);
        assert_eq!(balance.total, 90);
        pool.close().await;
    }
    #[tokio::test]
    async fn catalog_route_returns_only_published_offers_and_requires_scope() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("catalog-test-{}", &suffix[..8]);
        let integration = create_integration(
            &pool,
            CreateIntegration {
                name: "Catalog reader".to_owned(),
                platform: platform.clone(),
                scopes: vec![IntegrationScope::CatalogRead],
                expires_at: None,
            },
        )
        .await
        .expect("create catalog reader integration");
        let sku = format!("CAT-{}", &suffix[..12].to_ascii_uppercase());
        let product_id: Uuid = sqlx::query_scalar(
            "INSERT INTO catalog_products (sku, name, description, product_kind, status)
             VALUES ($1, 'Published test product', 'Catalog API fixture', 'digital', 'active')
             RETURNING id",
        )
        .bind(&sku)
        .fetch_one(&pool)
        .await
        .expect("create active catalog product");
        sqlx::query(
            "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
             VALUES ($1, 1, 'BRL', 3490, 'published'),
                    ($1, 2, 'MPT', 120, 'draft')",
        )
        .bind(product_id)
        .execute(&pool)
        .await
        .expect("create catalog offers");

        let app = router(pool.clone());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/catalog")
                    .header(AUTHORIZATION, format!("Bearer {}", integration.token))
                    .body(Body::empty())
                    .expect("build catalog request"),
            )
            .await
            .expect("execute catalog request");
        assert_eq!(response.status(), StatusCode::OK);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("collect catalog response")
            .to_bytes();
        let body = String::from_utf8(body.to_vec()).expect("catalog response is UTF-8");
        assert!(body.contains(&sku));
        assert!(body.contains(r#""currency":"BRL""#));
        assert!(body.contains(r#""amount":"3490""#));
        assert!(!body.contains(r#""currency":"MPT""#));

        let no_scope = create_integration(
            &pool,
            CreateIntegration {
                name: "No catalog scope".to_owned(),
                platform,
                scopes: vec![IntegrationScope::IdentityRead],
                expires_at: None,
            },
        )
        .await
        .expect("create integration without catalog scope");
        let forbidden = app
            .oneshot(
                Request::builder()
                    .uri("/v1/catalog")
                    .header(AUTHORIZATION, format!("Bearer {}", no_scope.token))
                    .body(Body::empty())
                    .expect("build forbidden catalog request"),
            )
            .await
            .expect("execute forbidden catalog request");
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        pool.close().await;
    }

    #[tokio::test]
    async fn order_creation_route_is_scoped_and_idempotent() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("order-http-{}", &suffix[..8]);
        let external_user_id = format!("order-http-user-{suffix}");
        register_verified_identity(&pool, &platform, &external_user_id)
            .await
            .expect("register order customer identity");
        let integration = create_integration(
            &pool,
            CreateIntegration {
                name: "Order creator".to_owned(),
                platform,
                scopes: vec![IntegrationScope::OrdersCreate],
                expires_at: None,
            },
        )
        .await
        .expect("create order integration");
        let sku = format!("HTTP-ORDER-{}", &suffix[..8].to_ascii_uppercase());
        let product_id: Uuid = sqlx::query_scalar(
            "INSERT INTO catalog_products (sku, name, product_kind, status)
             VALUES ($1, 'HTTP order product', 'digital', 'active')
             RETURNING id",
        )
        .bind(&sku)
        .fetch_one(&pool)
        .await
        .expect("create order product");
        sqlx::query(
            "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
             VALUES ($1, 1, 'BRL', 1590, 'published')",
        )
        .bind(product_id)
        .execute(&pool)
        .await
        .expect("publish order offer");

        let app = router(pool.clone());
        let body = format!(
            r#"{{"external_user_id":"{external_user_id}","idempotency_key":"order-{suffix}","lines":[{{"sku":"{sku}","offer_version":1,"quantity":2}}]}}"#
        );
        let created = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/orders")
                    .header(AUTHORIZATION, format!("Bearer {}", integration.token))
                    .header("content-type", "application/json")
                    .body(Body::from(body.clone()))
                    .expect("build order request"),
            )
            .await
            .expect("execute order request");
        assert_eq!(created.status(), StatusCode::CREATED);
        let created_body = created
            .into_body()
            .collect()
            .await
            .expect("collect created order response")
            .to_bytes();
        let created_text =
            String::from_utf8(created_body.to_vec()).expect("order response is UTF-8");
        assert!(created_text.contains(r#""currency":"BRL""#));
        assert!(created_text.contains(r#""total_amount":"3180""#));
        assert!(created_text.contains(r#""status":"pending_payment""#));
        assert!(created_text.contains(r#""replayed":false"#));

        let replay = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/orders")
                    .header(AUTHORIZATION, format!("Bearer {}", integration.token))
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .expect("build order replay request"),
            )
            .await
            .expect("execute order replay");
        assert_eq!(replay.status(), StatusCode::OK);
        let replay_body = replay
            .into_body()
            .collect()
            .await
            .expect("collect order replay response")
            .to_bytes();
        assert!(
            String::from_utf8(replay_body.to_vec())
                .expect("replay response is UTF-8")
                .contains(r#""replayed":true"#)
        );

        let no_scope = create_integration(
            &pool,
            CreateIntegration {
                name: "Order scope denied".to_owned(),
                platform: "order-denied".to_owned(),
                scopes: vec![IntegrationScope::IdentityRead],
                expires_at: None,
            },
        )
        .await
        .expect("create integration without order scope");
        let forbidden = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/orders")
                    .header(AUTHORIZATION, format!("Bearer {}", no_scope.token))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"external_user_id":"scope-test-user","idempotency_key":"scope-test-order","lines":[{"sku":"HTTP-ORDER-TEST","offer_version":1,"quantity":1}]}"#,
                    ))
                    .expect("build forbidden order request"),
            )
            .await
            .expect("execute forbidden order request");
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        pool.close().await;
    }

    #[tokio::test]
    async fn pix_creation_requires_payments_write_scope_before_provider_access() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let integration = create_integration(
            &pool,
            CreateIntegration {
                name: "Pix scope denied".to_owned(),
                platform: "pix-scope-test".to_owned(),
                scopes: vec![IntegrationScope::IdentityRead],
                expires_at: None,
            },
        )
        .await
        .expect("create integration without payments scope");
        let app = router(pool.clone());
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/orders/ORD-00000000000040008000000000000070/pix")
                    .header(AUTHORIZATION, format!("Bearer {}", integration.token))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"payer_name":"Test Customer","description":"Test Pix order","idempotency_key":"pix-scope-test"}"#,
                    ))
                    .expect("build Pix scope request"),
            )
            .await
            .expect("execute Pix scope request");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        pool.close().await;
    }

    #[tokio::test]
    async fn zpay_webhook_route_is_public_and_fails_closed_without_secret() {
        if std::env::var("ZPAY_WEBHOOK_SECRET").is_ok() {
            return;
        }
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let app = router(pool.clone());
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/webhooks/zpay")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .expect("build public webhook request"),
            )
            .await
            .expect("execute public webhook request");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        pool.close().await;
    }

    #[tokio::test]
    async fn signed_sandbox_zpay_webhook_marks_matching_order_paid_idempotently() {
        use hmac::{Hmac, Mac};
        use sha2::Sha256;

        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("zpay-hook-{}", &suffix[..8]);
        let external_user_id = format!("zpay-hook-user-{suffix}");
        let identity = register_verified_identity(&pool, &platform, &external_user_id)
            .await
            .expect("register webhook customer identity");
        let integration = create_integration(
            &pool,
            CreateIntegration {
                name: "Z.PAY webhook test".to_owned(),
                platform: platform.clone(),
                scopes: vec![IntegrationScope::OrdersCreate, IntegrationScope::OrdersRead],
                expires_at: None,
            },
        )
        .await
        .expect("create order integration");
        let sku = format!("ZPAY-{}", &suffix[..12].to_ascii_uppercase());
        sqlx::query(
            "INSERT INTO catalog_products (sku, name, product_kind, status)
             VALUES ($1, 'Z.PAY webhook product', 'digital', 'active')",
        )
        .bind(&sku)
        .execute(&pool)
        .await
        .expect("create webhook product");
        sqlx::query(
            "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
             SELECT id, 1, 'BRL', 2450, 'published'
               FROM catalog_products WHERE sku = $1",
        )
        .bind(&sku)
        .execute(&pool)
        .await
        .expect("publish webhook offer");
        let order = create_order(
            &pool,
            CreateOrder {
                integration_id: integration.integration_id,
                user_id: identity.user_id,
                platform,
                external_user_id,
                idempotency_key: format!("zpay-order-{suffix}"),
                lines: vec![CreateOrderLine {
                    sku,
                    offer_version: 1,
                    quantity: 1,
                }],
            },
        )
        .await
        .expect("create webhook order");
        let attempt = create_payment_attempt(
            &pool,
            CreatePaymentAttempt {
                order_reference: order.order_reference.clone(),
                provider: "zpay_sandbox".to_owned(),
                idempotency_key: format!("zpay-attempt-{suffix}"),
                request_context: String::new(),
            },
        )
        .await
        .expect("create sandbox payment attempt");
        attach_provider_reference(
            &pool,
            attempt.attempt_id,
            "zpay_sandbox",
            "sandbox-payment-123",
        )
        .await
        .expect("attach sandbox payment reference");

        let body = format!(
            r#"{{"event":"sandbox.payment.paid","livemode":false,"data":{{"id":"sandbox-payment-123","status":"paid","amount":24.50,"paymentMethod":"pix","idempotencyKey":"{}"}}}}"#,
            attempt.provider_idempotency_key
        );
        let timestamp = Utc::now().timestamp().to_string();
        let secret = "zwhsec-sandbox-test-secret";
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("build HMAC");
        mac.update(timestamp.as_bytes());
        mac.update(b".");
        mac.update(body.as_bytes());
        let signature = crate::zpay::encode_hex(&mac.finalize().into_bytes());
        let mut headers = HeaderMap::new();
        headers.insert("x-zpay-sandbox", "1".parse().unwrap());
        headers.insert("x-zpay-timestamp", timestamp.parse().unwrap());
        headers.insert("x-zpay-signature", signature.parse().unwrap());
        headers.insert("x-zpay-event", "sandbox.payment.paid".parse().unwrap());
        let state = AppState {
            db: pool.clone(),
            zpay: None,
            zpay_webhook_secret: None,
            zpay_sandbox_webhook_secret: Some(secret.to_owned()),
        };
        let response = zpay_webhook(
            State(state.clone()),
            headers.clone(),
            Bytes::from(body.clone()),
        )
        .await
        .expect("process signed sandbox webhook");
        assert_eq!(response, StatusCode::NO_CONTENT);

        let replay = zpay_webhook(
            State(state.clone()),
            headers.clone(),
            Bytes::from(body.clone()),
        )
        .await
        .expect("replay signed sandbox webhook");
        assert_eq!(replay, StatusCode::NO_CONTENT);

        let mut invalid_headers = headers;
        invalid_headers.insert("x-zpay-signature", "00".parse().unwrap());
        assert_eq!(
            zpay_webhook(State(state), invalid_headers, Bytes::from(body)).await,
            Err(StatusCode::UNAUTHORIZED)
        );

        let order_status: String =
            sqlx::query_scalar("SELECT status FROM commerce_orders WHERE order_reference = $1")
                .bind(&order.order_reference)
                .fetch_one(&pool)
                .await
                .expect("read webhook order status");
        assert_eq!(order_status, "paid");
        let attempt_status: String =
            sqlx::query_scalar("SELECT status FROM commerce_payment_attempts WHERE id = $1")
                .bind(attempt.attempt_id)
                .fetch_one(&pool)
                .await
                .expect("read webhook attempt status");
        assert_eq!(attempt_status, "succeeded");

        let app = router(pool.clone());
        let order_response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/v1/orders/{}", order.order_reference))
                    .header(AUTHORIZATION, format!("Bearer {}", integration.token))
                    .body(Body::empty())
                    .expect("build order status request"),
            )
            .await
            .expect("execute order status request");
        assert_eq!(order_response.status(), StatusCode::OK);
        let order_body = order_response
            .into_body()
            .collect()
            .await
            .expect("collect order status response")
            .to_bytes();
        let order_json =
            String::from_utf8(order_body.to_vec()).expect("order status response is UTF-8");
        assert!(order_json.contains(r#""status":"paid""#));
        assert!(order_json.contains(r#""provider":"zpay_sandbox""#));
        assert!(order_json.contains(r#""status":"succeeded""#));
        pool.close().await;
    }

    #[tokio::test]
    async fn mpt_order_checkout_uses_bucket_priority_and_is_idempotent() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("mpt-checkout-{}", &suffix[..8]);
        let external_user_id = format!("mpt-checkout-user-{suffix}");
        let identity = register_verified_identity(&pool, &platform, &external_user_id)
            .await
            .expect("register MPT checkout customer");
        let integration = create_integration(
            &pool,
            CreateIntegration {
                name: "MPT checkout integration".to_owned(),
                platform: platform.clone(),
                scopes: vec![
                    IntegrationScope::PaymentsWrite,
                    IntegrationScope::OrdersRead,
                ],
                expires_at: None,
            },
        )
        .await
        .expect("create MPT checkout integration");

        for (bucket, key) in [
            (WalletBucket::Promotional, "promo-fund"),
            (WalletBucket::Purchased, "purchased-fund"),
        ] {
            apply_wallet_transaction(
                &pool,
                ApplyWalletTransaction {
                    wallet_id: identity.wallet_id,
                    bucket,
                    direction: WalletTransactionDirection::Credit,
                    amount: 100,
                    transaction_type: "test_credit".to_owned(),
                    description: "MPT checkout test funding".to_owned(),
                    idempotency_scope: format!("mpt-checkout-funding:{suffix}"),
                    idempotency_key: key.to_owned(),
                },
            )
            .await
            .expect("fund MPT checkout wallet");
        }

        let sku = format!("MPT-CHECKOUT-{}", &suffix[..8].to_ascii_uppercase());
        sqlx::query(
            "INSERT INTO catalog_products (sku, name, product_kind, status)
             VALUES ($1, 'MPT checkout product', 'digital', 'active')",
        )
        .bind(&sku)
        .execute(&pool)
        .await
        .expect("create MPT checkout product");
        sqlx::query(
            "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
             SELECT id, 1, 'MPT', 150, 'published'
               FROM catalog_products WHERE sku = $1",
        )
        .bind(&sku)
        .execute(&pool)
        .await
        .expect("publish MPT checkout offer");
        let order = create_order(
            &pool,
            CreateOrder {
                integration_id: integration.integration_id,
                user_id: identity.user_id,
                platform: platform.clone(),
                external_user_id: external_user_id.clone(),
                idempotency_key: format!("mpt-order-{suffix}"),
                lines: vec![CreateOrderLine {
                    sku: sku.clone(),
                    offer_version: 1,
                    quantity: 1,
                }],
            },
        )
        .await
        .expect("create MPT order");

        let app = router(pool.clone());
        let payment_body = format!(r#"{{"idempotency_key":"mpt-payment-{suffix}"}}"#);
        let first = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/orders/{}/mpt", order.order_reference))
                    .header(AUTHORIZATION, format!("Bearer {}", integration.token))
                    .header("content-type", "application/json")
                    .body(Body::from(payment_body.clone()))
                    .expect("build MPT checkout request"),
            )
            .await
            .expect("execute MPT checkout");
        assert_eq!(first.status(), StatusCode::CREATED);
        let first_body = first
            .into_body()
            .collect()
            .await
            .expect("collect MPT checkout response")
            .to_bytes();
        let first_json =
            String::from_utf8(first_body.to_vec()).expect("MPT checkout response is UTF-8");
        assert!(first_json.contains(r#""status":"paid""#));
        assert!(first_json.contains(r#""promotional_debited":"100""#));
        assert!(first_json.contains(r#""earned_debited":"0""#));
        assert!(first_json.contains(r#""purchased_debited":"50""#));
        assert!(first_json.contains(r#""replayed":false"#));

        let replay = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/orders/{}/mpt", order.order_reference))
                    .header(AUTHORIZATION, format!("Bearer {}", integration.token))
                    .header("content-type", "application/json")
                    .body(Body::from(payment_body))
                    .expect("build MPT checkout replay"),
            )
            .await
            .expect("execute MPT checkout replay");
        assert_eq!(replay.status(), StatusCode::OK);
        let replay_body = replay
            .into_body()
            .collect()
            .await
            .expect("collect MPT replay response")
            .to_bytes();
        assert!(
            String::from_utf8(replay_body.to_vec())
                .expect("MPT replay response is UTF-8")
                .contains(r#""replayed":true"#)
        );

        let balances: Vec<(String, i64)> =
            sqlx::query_as("SELECT bucket, balance FROM wallet_balances WHERE wallet_id = $1")
                .bind(identity.wallet_id)
                .fetch_all(&pool)
                .await
                .expect("read wallet balances after MPT checkout");
        assert_eq!(
            balances
                .iter()
                .find(|(bucket, _)| bucket == "promotional")
                .unwrap()
                .1,
            0
        );
        assert_eq!(
            balances
                .iter()
                .find(|(bucket, _)| bucket == "earned")
                .unwrap()
                .1,
            0
        );
        assert_eq!(
            balances
                .iter()
                .find(|(bucket, _)| bucket == "purchased")
                .unwrap()
                .1,
            50
        );

        let order_status: String =
            sqlx::query_scalar("SELECT status FROM commerce_orders WHERE order_reference = $1")
                .bind(&order.order_reference)
                .fetch_one(&pool)
                .await
                .expect("read MPT order status");
        assert_eq!(order_status, "paid");
        let purchase_count: i64 = sqlx::query_scalar(
            "SELECT count(*)
               FROM ledger_transactions
              WHERE transaction_type = 'purchase'
                AND description = $1",
        )
        .bind(format!("Commerce order {}", order.order_reference))
        .fetch_one(&pool)
        .await
        .expect("count MPT purchase ledger transactions");
        assert_eq!(purchase_count, 1);

        let detail = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/v1/orders/{}", order.order_reference))
                    .header(AUTHORIZATION, format!("Bearer {}", integration.token))
                    .body(Body::empty())
                    .expect("build MPT order read"),
            )
            .await
            .expect("execute MPT order read");
        assert_eq!(detail.status(), StatusCode::OK);
        let detail_body = detail
            .into_body()
            .collect()
            .await
            .expect("collect MPT order read")
            .to_bytes();
        let detail_json =
            String::from_utf8(detail_body.to_vec()).expect("MPT order detail is UTF-8");
        assert!(detail_json.contains(r#""provider":"mipoint""#));
        assert!(detail_json.contains(r#""status":"succeeded""#));

        let insufficient_sku = format!("MPT-INSUFFICIENT-{}", &suffix[..8].to_ascii_uppercase());
        sqlx::query(
            "INSERT INTO catalog_products (sku, name, product_kind, status)
             VALUES ($1, 'MPT insufficient product', 'digital', 'active')",
        )
        .bind(&insufficient_sku)
        .execute(&pool)
        .await
        .expect("create insufficient funds product");
        sqlx::query(
            "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
             SELECT id, 1, 'MPT', 100, 'published'
               FROM catalog_products WHERE sku = $1",
        )
        .bind(&insufficient_sku)
        .execute(&pool)
        .await
        .expect("publish insufficient funds offer");
        let insufficient_order = create_order(
            &pool,
            CreateOrder {
                integration_id: integration.integration_id,
                user_id: identity.user_id,
                platform: platform.clone(),
                external_user_id: external_user_id.clone(),
                idempotency_key: format!("mpt-insufficient-order-{suffix}"),
                lines: vec![CreateOrderLine {
                    sku: insufficient_sku,
                    offer_version: 1,
                    quantity: 1,
                }],
            },
        )
        .await
        .expect("create insufficient funds MPT order");
        let insufficient = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/v1/orders/{}/mpt",
                        insufficient_order.order_reference
                    ))
                    .header(AUTHORIZATION, format!("Bearer {}", integration.token))
                    .header("content-type", "application/json")
                    .body(Body::from(format!(
                        r#"{{"idempotency_key":"mpt-insufficient-{suffix}"}}"#
                    )))
                    .expect("build insufficient funds checkout"),
            )
            .await
            .expect("execute insufficient funds checkout");
        assert_eq!(insufficient.status(), StatusCode::PAYMENT_REQUIRED);
        let remaining_purchased: i64 = sqlx::query_scalar(
            "SELECT balance FROM wallet_balances WHERE wallet_id = $1 AND bucket = 'purchased'",
        )
        .bind(identity.wallet_id)
        .fetch_one(&pool)
        .await
        .expect("read remaining purchased balance");
        assert_eq!(remaining_purchased, 50);

        let worker_sku = format!("MPT-WORKER-{}", &suffix[..8].to_ascii_uppercase());
        sqlx::query(
            "INSERT INTO catalog_products (sku, name, product_kind, status)
             VALUES ($1, 'MPT worker product', 'digital', 'active')",
        )
        .bind(&worker_sku)
        .execute(&pool)
        .await
        .expect("create MPT worker product");
        sqlx::query(
            "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
             SELECT id, 1, 'MPT', 25, 'published'
               FROM catalog_products WHERE sku = $1",
        )
        .bind(&worker_sku)
        .execute(&pool)
        .await
        .expect("publish MPT worker offer");
        let worker_order = create_order(
            &pool,
            CreateOrder {
                integration_id: integration.integration_id,
                user_id: identity.user_id,
                platform: platform.clone(),
                external_user_id: external_user_id.clone(),
                idempotency_key: format!("mpt-worker-order-{suffix}"),
                lines: vec![CreateOrderLine {
                    sku: worker_sku,
                    offer_version: 1,
                    quantity: 1,
                }],
            },
        )
        .await
        .expect("create MPT worker order");
        let worker_attempt = create_payment_attempt(
            &pool,
            CreatePaymentAttempt {
                order_reference: worker_order.order_reference.clone(),
                provider: "mipoint".to_owned(),
                idempotency_key: format!("mpt-worker-payment-{suffix}"),
                request_context: format!("wallet:{}", identity.wallet_id),
            },
        )
        .await
        .expect("create worker payment attempt");
        let worker_order_id: Uuid =
            sqlx::query_scalar("SELECT id FROM commerce_orders WHERE order_reference = $1")
                .bind(&worker_order.order_reference)
                .fetch_one(&pool)
                .await
                .expect("read worker order ID");
        let worker_reservation = reserve_wallet_purchase(
            &pool,
            ReserveWalletPurchase {
                wallet_id: identity.wallet_id,
                integration_id: integration.integration_id,
                amount: worker_attempt.amount,
                description: format!("Commerce order {}", worker_order.order_reference),
                idempotency_scope: format!("commerce-order:{worker_order_id}"),
                idempotency_key: format!("payment:{}", worker_attempt.attempt_id),
            },
        )
        .await
        .expect("reserve worker MPT payment");
        complete_wallet_purchase_reservation(
            &pool,
            integration.integration_id,
            worker_reservation.reservation_id,
        )
        .await
        .expect("commit worker MPT reservation");
        let reconciled = reconcile_mpt_payment_attempts(&pool, 100)
            .await
            .expect("reconcile committed MPT payment");
        assert!(reconciled >= 1);
        let worker_order_status: String =
            sqlx::query_scalar("SELECT status FROM commerce_orders WHERE order_reference = $1")
                .bind(&worker_order.order_reference)
                .fetch_one(&pool)
                .await
                .expect("read reconciled worker order status");
        assert_eq!(worker_order_status, "paid");
        let worker_attempt_status: String =
            sqlx::query_scalar("SELECT status FROM commerce_payment_attempts WHERE id = $1")
                .bind(worker_attempt.attempt_id)
                .fetch_one(&pool)
                .await
                .expect("read reconciled worker attempt status");
        assert_eq!(worker_attempt_status, "succeeded");
        pool.close().await;
    }

    #[tokio::test]
    async fn zpay_reconciliation_recovers_missed_webhooks_and_flags_late_success() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("zpay-reconcile-{}", &suffix[..8]);
        let external_user_id = format!("zpay-reconcile-user-{suffix}");
        let identity = register_verified_identity(&pool, &platform, &external_user_id)
            .await
            .expect("register Z.PAY reconciliation customer");
        let integration = create_integration(
            &pool,
            CreateIntegration {
                name: "Z.PAY reconciliation integration".to_owned(),
                platform: platform.clone(),
                scopes: vec![IntegrationScope::PaymentsWrite],
                expires_at: None,
            },
        )
        .await
        .expect("create Z.PAY reconciliation integration");

        let mut orders = Vec::new();
        for index in 0..2 {
            let sku = format!("ZPAY-RECON-{index}-{}", &suffix[..8].to_ascii_uppercase());
            sqlx::query(
                "INSERT INTO catalog_products (sku, name, product_kind, status)
                 VALUES ($1, 'Z.PAY reconciliation product', 'digital', 'active')",
            )
            .bind(&sku)
            .execute(&pool)
            .await
            .expect("create Z.PAY reconciliation product");
            sqlx::query(
                "INSERT INTO catalog_offers (product_id, version, currency, amount, status)
                 SELECT id, 1, 'BRL', 2450, 'published'
                   FROM catalog_products WHERE sku = $1",
            )
            .bind(&sku)
            .execute(&pool)
            .await
            .expect("publish Z.PAY reconciliation offer");
            let order = create_order(
                &pool,
                CreateOrder {
                    integration_id: integration.integration_id,
                    user_id: identity.user_id,
                    platform: platform.clone(),
                    external_user_id: external_user_id.clone(),
                    idempotency_key: format!("zpay-reconcile-order-{index}-{suffix}"),
                    lines: vec![CreateOrderLine {
                        sku,
                        offer_version: 1,
                        quantity: 1,
                    }],
                },
            )
            .await
            .expect("create Z.PAY reconciliation order");
            let attempt = create_payment_attempt(
                &pool,
                CreatePaymentAttempt {
                    order_reference: order.order_reference.clone(),
                    provider: "zpay_sandbox".to_owned(),
                    idempotency_key: format!("zpay-reconcile-attempt-{index}-{suffix}"),
                    request_context: "payer:Reconciliation Test".to_owned(),
                },
            )
            .await
            .expect("create Z.PAY reconciliation attempt");
            let provider_reference = if index == 0 {
                "mock-zpay-paid"
            } else {
                "mock-zpay-late"
            };
            attach_provider_reference(
                &pool,
                attempt.attempt_id,
                "zpay_sandbox",
                provider_reference,
            )
            .await
            .expect("attach mock Z.PAY payment reference");
            if index == 1 {
                record_verified_payment_event(
                    &pool,
                    RecordVerifiedPaymentEvent {
                        attempt_id: attempt.attempt_id,
                        provider: "zpay_sandbox".to_owned(),
                        provider_event_id: format!("mock-failed-{suffix}"),
                        kind: VerifiedPaymentEventKind::Failed,
                        currency: "BRL".to_owned(),
                        amount: 2450,
                        payload: b"mock-failed-payment".to_vec(),
                    },
                )
                .await
                .expect("record initial failed payment");
            }
            orders.push((order.order_reference, attempt.attempt_id));
        }

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock Z.PAY reconciliation server");
        let address = listener.local_addr().expect("read mock Z.PAY address");
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener
                    .accept()
                    .await
                    .expect("accept Z.PAY reconciliation request");
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                loop {
                    let read = stream
                        .read(&mut chunk)
                        .await
                        .expect("read Z.PAY reconciliation request");
                    assert!(read > 0);
                    request.extend_from_slice(&chunk[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&request);
                let path = request.split_whitespace().nth(1).expect("request path");
                let payment_id = path.rsplit('/').next().expect("payment ID in path");
                let body =
                    format!(r#"{{"paymentId":"{payment_id}","status":"paid","amount":24.50}}"#);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream
                    .write_all(response.as_bytes())
                    .await
                    .expect("write Z.PAY reconciliation response");
            }
        });

        let client = ZPayClient::new(
            "client-id".to_owned(),
            "client-secret".to_owned(),
            format!("http://{address}/api/v1/sandbox"),
            Some("https://shop.example.test/v1/webhooks/zpay".to_owned()),
        )
        .expect("build mock Z.PAY client");
        let reconciled = reconcile_zpay_payment_attempts(&pool, &client, 100)
            .await
            .expect("reconcile Z.PAY payments");
        assert_eq!(reconciled, 2);
        server.await.expect("mock Z.PAY server completed");

        let first_status: String =
            sqlx::query_scalar("SELECT status FROM commerce_orders WHERE order_reference = $1")
                .bind(&orders[0].0)
                .fetch_one(&pool)
                .await
                .expect("read reconciled paid order");
        assert_eq!(first_status, "paid");
        let first_attempt_status: String =
            sqlx::query_scalar("SELECT status FROM commerce_payment_attempts WHERE id = $1")
                .bind(orders[0].1)
                .fetch_one(&pool)
                .await
                .expect("read reconciled successful attempt");
        assert_eq!(first_attempt_status, "succeeded");

        let repeated_success = record_verified_payment_event(
            &pool,
            RecordVerifiedPaymentEvent {
                attempt_id: orders[0].1,
                provider: "zpay_sandbox".to_owned(),
                provider_event_id: format!("mock-repeated-success-{suffix}"),
                kind: VerifiedPaymentEventKind::Succeeded,
                currency: "BRL".to_owned(),
                amount: 2450,
                payload: b"mock-repeated-success".to_vec(),
            },
        )
        .await
        .expect("record a distinct repeated success notification");
        assert_eq!(repeated_success.status, "succeeded");
        assert_eq!(repeated_success.disposition, "duplicate_state");
        assert!(!repeated_success.replayed);

        let late_order_status: String =
            sqlx::query_scalar("SELECT status FROM commerce_orders WHERE order_reference = $1")
                .bind(&orders[1].0)
                .fetch_one(&pool)
                .await
                .expect("read late-success order");
        assert_eq!(late_order_status, "pending_payment");
        let late_attempt_status: String =
            sqlx::query_scalar("SELECT status FROM commerce_payment_attempts WHERE id = $1")
                .bind(orders[1].1)
                .fetch_one(&pool)
                .await
                .expect("read late-success attempt");
        assert_eq!(late_attempt_status, "manual_review");
        pool.close().await;
    }
}
