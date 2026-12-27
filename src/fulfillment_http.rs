use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Extension, Path, Query, State},
    http::{Request, StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    fulfillment::{
        FulfillmentError, FulfillmentOrder, FulfillmentTask, claim_fulfillment_tasks,
        complete_fulfillment_task, load_fulfillment_order, renew_fulfillment_lease,
        retry_fulfillment_task,
    },
    integrations::{
        AuthenticatedIntegration, IntegrationAuthError, IntegrationScope, authenticate_integration,
    },
};

#[derive(Deserialize)]
struct ClaimTasksRequest {
    worker_id: String,
    batch_size: i64,
    lease_seconds: i64,
}

#[derive(Deserialize)]
struct WorkerIdentityRequest {
    worker_id: String,
}

#[derive(Deserialize)]
struct CompleteTaskRequest {
    worker_id: String,
    delivery_reference: String,
}

#[derive(Deserialize)]
struct RetryTaskRequest {
    worker_id: String,
    delay_seconds: i64,
}

#[derive(Deserialize)]
struct RenewLeaseRequest {
    worker_id: String,
    lease_seconds: i64,
}

#[derive(Serialize)]
struct RenewLeaseResponse {
    locked_until: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize)]
struct ApiError {
    error: &'static str,
}

pub fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/v1/fulfillment/tasks", post(claim_tasks))
        .route("/v1/fulfillment/tasks/{task_id}", get(get_task_order))
        .route(
            "/v1/fulfillment/tasks/{task_id}/complete",
            post(complete_task),
        )
        .route("/v1/fulfillment/tasks/{task_id}/retry", post(retry_task))
        .route("/v1/fulfillment/tasks/{task_id}/renew", post(renew_lease))
        .layer(DefaultBodyLimit::max(65_536))
        .route_layer(middleware::from_fn_with_state(
            pool.clone(),
            authenticate_request,
        ))
        .with_state(pool)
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
            tracing::error!(%error, "fulfillment integration authentication failed");
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    };

    request.extensions_mut().insert(integration);
    Ok(next.run(request).await)
}

async fn claim_tasks(
    State(pool): State<PgPool>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Json(request): Json<ClaimTasksRequest>,
) -> Result<Json<Vec<FulfillmentTask>>, (StatusCode, Json<ApiError>)> {
    require_scope(&integration, IntegrationScope::FulfillmentWrite)?;
    let tasks = claim_fulfillment_tasks(
        &pool,
        integration.integration_id,
        &request.worker_id,
        request.batch_size,
        request.lease_seconds,
    )
    .await
    .map_err(map_fulfillment_error)?;
    Ok(Json(tasks))
}

async fn get_task_order(
    State(pool): State<PgPool>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Path(task_id): Path<Uuid>,
    Query(request): Query<WorkerIdentityRequest>,
) -> Result<Json<FulfillmentOrder>, (StatusCode, Json<ApiError>)> {
    require_scope(&integration, IntegrationScope::FulfillmentRead)?;
    let order = load_fulfillment_order(
        &pool,
        integration.integration_id,
        task_id,
        &request.worker_id,
    )
    .await
    .map_err(map_fulfillment_error)?;
    Ok(Json(order))
}

async fn complete_task(
    State(pool): State<PgPool>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Path(task_id): Path<Uuid>,
    Json(request): Json<CompleteTaskRequest>,
) -> Result<Json<crate::fulfillment::FulfillmentCompletion>, (StatusCode, Json<ApiError>)> {
    require_scope(&integration, IntegrationScope::FulfillmentWrite)?;
    let completion = complete_fulfillment_task(
        &pool,
        integration.integration_id,
        task_id,
        &request.worker_id,
        &request.delivery_reference,
    )
    .await
    .map_err(map_fulfillment_error)?;
    Ok(Json(completion))
}

async fn retry_task(
    State(pool): State<PgPool>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Path(task_id): Path<Uuid>,
    Json(request): Json<RetryTaskRequest>,
) -> Result<StatusCode, (StatusCode, Json<ApiError>)> {
    require_scope(&integration, IntegrationScope::FulfillmentWrite)?;
    retry_fulfillment_task(
        &pool,
        integration.integration_id,
        task_id,
        &request.worker_id,
        request.delay_seconds,
    )
    .await
    .map_err(map_fulfillment_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn renew_lease(
    State(pool): State<PgPool>,
    Extension(integration): Extension<AuthenticatedIntegration>,
    Path(task_id): Path<Uuid>,
    Json(request): Json<RenewLeaseRequest>,
) -> Result<Json<RenewLeaseResponse>, (StatusCode, Json<ApiError>)> {
    require_scope(&integration, IntegrationScope::FulfillmentWrite)?;
    let locked_until = renew_fulfillment_lease(
        &pool,
        integration.integration_id,
        task_id,
        &request.worker_id,
        request.lease_seconds,
    )
    .await
    .map_err(map_fulfillment_error)?;
    Ok(Json(RenewLeaseResponse { locked_until }))
}

fn require_scope(
    integration: &AuthenticatedIntegration,
    scope: IntegrationScope,
) -> Result<(), (StatusCode, Json<ApiError>)> {
    integration
        .require_scope(scope)
        .map_err(|_| api_error(StatusCode::FORBIDDEN, "insufficient_scope"))
}

fn map_fulfillment_error(error: FulfillmentError) -> (StatusCode, Json<ApiError>) {
    match error {
        FulfillmentError::InvalidRequest => api_error(StatusCode::BAD_REQUEST, "invalid_request"),
        FulfillmentError::TaskNotFound => api_error(StatusCode::NOT_FOUND, "task_not_found"),
        FulfillmentError::LeaseNotOwned => api_error(StatusCode::CONFLICT, "lease_not_owned"),
        FulfillmentError::CompletionConflict => {
            api_error(StatusCode::CONFLICT, "completion_conflict")
        }
        FulfillmentError::OrderNotFulfillable => {
            api_error(StatusCode::CONFLICT, "order_not_fulfillable")
        }
        FulfillmentError::Database(error) => {
            tracing::error!(%error, "fulfillment API database operation failed");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "fulfillment_unavailable")
        }
    }
}

fn api_error(status: StatusCode, error: &'static str) -> (StatusCode, Json<ApiError>) {
    (status, Json(ApiError { error }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn task_response_omits_internal_database_identifiers() {
        let task = FulfillmentTask {
            task_id: Uuid::new_v4(),
            order_id: Uuid::new_v4(),
            order_reference: "MPT-ORDER-001".to_owned(),
            integration_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            platform: "discord".to_owned(),
            external_user_id: "customer-001".to_owned(),
            attempt_count: 1,
            locked_until: Utc::now(),
        };

        let value = serde_json::to_value(task).expect("serialize fulfillment task");
        let object = value.as_object().expect("task response object");

        assert!(object.contains_key("task_id"));
        assert!(object.contains_key("order_reference"));
        assert!(object.contains_key("platform"));
        assert!(object.contains_key("external_user_id"));
        assert!(object.contains_key("attempt_count"));
        assert!(object.contains_key("locked_until"));
        assert!(!object.contains_key("order_id"));
        assert!(!object.contains_key("integration_id"));
        assert!(!object.contains_key("user_id"));
    }

    #[tokio::test]
    async fn fulfillment_routes_enforce_independent_scopes() {
        use axum::http::{Method, Request, header::CONTENT_TYPE};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect test database");

        let write_denied = crate::integrations::create_integration(
            &pool,
            crate::integrations::CreateIntegration {
                name: "Fulfillment scope test".to_owned(),
                platform: format!("fulfill-{}", &Uuid::new_v4().simple().to_string()[..8]),
                scopes: vec![IntegrationScope::WalletRead],
                expires_at: None,
            },
        )
        .await
        .expect("create integration without fulfillment scopes");

        let response = router(pool.clone())
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/fulfillment/tasks")
                    .header(CONTENT_TYPE, "application/json")
                    .header(AUTHORIZATION, format!("Bearer {}", write_denied.token))
                    .body(Body::from(
                        r#"{"worker_id":"scope-test-worker","batch_size":1,"lease_seconds":60}"#,
                    ))
                    .expect("build claim request"),
            )
            .await
            .expect("call fulfillment claim route");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = response
            .into_body()
            .collect()
            .await
            .expect("read forbidden response")
            .to_bytes();
        let error: serde_json::Value =
            serde_json::from_slice(&body).expect("decode forbidden response");
        assert_eq!(error["error"], "insufficient_scope");

        let response = router(pool.clone())
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!(
                        "/v1/fulfillment/tasks/{}/renew",
                        Uuid::new_v4()
                    ))
                    .header(CONTENT_TYPE, "application/json")
                    .header(AUTHORIZATION, format!("Bearer {}", write_denied.token))
                    .body(Body::from(
                        r#"{"worker_id":"scope-test-worker","lease_seconds":60}"#,
                    ))
                    .expect("build lease renewal request"),
            )
            .await
            .expect("call fulfillment lease renewal route");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let read_allowed = crate::integrations::create_integration(
            &pool,
            crate::integrations::CreateIntegration {
                name: "Fulfillment read scope test".to_owned(),
                platform: format!("fulfill-{}", &Uuid::new_v4().simple().to_string()[..8]),
                scopes: vec![IntegrationScope::FulfillmentRead],
                expires_at: None,
            },
        )
        .await
        .expect("create read-only fulfillment integration");

        let response = router(pool.clone())
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!(
                        "/v1/fulfillment/tasks/{}?worker_id=scope-test-worker",
                        Uuid::new_v4()
                    ))
                    .header(AUTHORIZATION, format!("Bearer {}", read_allowed.token))
                    .body(Body::empty())
                    .expect("build snapshot request"),
            )
            .await
            .expect("call fulfillment snapshot route");
        assert_eq!(response.status(), StatusCode::CONFLICT);

        let response = router(pool.clone())
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/fulfillment/tasks")
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"worker_id":"anonymous","batch_size":1,"lease_seconds":60}"#,
                    ))
                    .expect("build unauthenticated request"),
            )
            .await
            .expect("call unauthenticated fulfillment route");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        pool.close().await;
    }
}
