use axum::{
    Json, Router,
    body::Body,
    extract::{Extension, Query, State},
    http::{Request, StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::integrations::{
    AuthenticatedIntegration, IntegrationAuthError, IntegrationScope, authenticate_integration,
};
use crate::wallet::{WalletQueryError, get_wallet_balance_by_identity};

#[derive(Clone)]
struct AppState {
    db: PgPool,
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
struct WalletLookupQuery {
    external_user_id: String,
}

#[derive(Serialize)]
struct WalletResponse {
    status: String,
    purchased: i64,
    earned: i64,
    promotional: i64,
    total: i128,
}

#[derive(Serialize)]
struct ApiErrorResponse {
    error: &'static str,
}

pub fn router(pool: PgPool) -> Router {
    let state = AppState { db: pool.clone() };
    let protected_api = Router::new()
        .route("/integration", get(current_integration))
        .route("/wallet", get(current_wallet))
        .route_layer(middleware::from_fn_with_state(pool, authenticate_request));

    Router::new()
        .route("/health", get(health))
        .route("/ready", get(readiness))
        .nest("/v1", protected_api)
        .with_state(state)
        .layer(TraceLayer::new_for_http())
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
            purchased: balance.purchased,
            earned: balance.earned,
            promotional: balance.promotional,
            total: balance.total,
        })),
        Err(WalletQueryError::InvalidExternalUserId) => {
            Err(api_error(StatusCode::BAD_REQUEST, "invalid_external_user_id"))
        }
        Err(WalletQueryError::WalletNotFound) => {
            Err(api_error(StatusCode::NOT_FOUND, "wallet_not_found"))
        }
        Err(error) => {
            tracing::error!(%error, "wallet balance query failed");
            Err(api_error(StatusCode::SERVICE_UNAVAILABLE, "wallet_unavailable"))
        }
    }
}

fn api_error(status: StatusCode, error: &'static str) -> (StatusCode, Json<ApiErrorResponse>) {
    (status, Json(ApiErrorResponse { error }))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::{CreateIntegration, IntegrationScope, create_integration};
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
                scopes: vec![IntegrationScope::IdentityRead],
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

        pool.close().await;
    }
}
