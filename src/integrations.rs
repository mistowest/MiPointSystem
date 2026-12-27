use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

/// Authorization scope granted to one integration API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum IntegrationScope {
    IdentityRead,
    IdentityWrite,
    WalletRead,
    WalletWrite,
    RewardsFund,
    RewardsGrant,
    PaymentsWrite,
    CatalogRead,
    OrdersCreate,
    OrdersRead,
    FulfillmentRead,
    FulfillmentWrite,
}

impl IntegrationScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IdentityRead => "identity:read",
            Self::IdentityWrite => "identity:write",
            Self::WalletRead => "wallet:read",
            Self::WalletWrite => "wallet:write",
            Self::RewardsFund => "rewards:fund",
            Self::RewardsGrant => "rewards:grant",
            Self::PaymentsWrite => "payments:write",
            Self::CatalogRead => "catalog:read",
            Self::OrdersCreate => "orders:create",
            Self::OrdersRead => "orders:read",
            Self::FulfillmentRead => "fulfillment:read",
            Self::FulfillmentWrite => "fulfillment:write",
        }
    }
}

/// Data required to create a platform integration and its first API key.
#[derive(Debug, Clone)]
pub struct CreateIntegration {
    pub name: String,
    pub platform: String,
    pub scopes: Vec<IntegrationScope>,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Returned once when an integration API key is issued. The token is never stored.
#[derive(PartialEq, Eq)]
pub struct IntegrationApiKeyReceipt {
    pub integration_id: Uuid,
    pub key_id: Uuid,
    pub token: String,
}

/// Identity and scopes authenticated from a bearer API key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedIntegration {
    pub integration_id: Uuid,
    pub name: String,
    pub platform: Option<String>,
    pub scopes: Vec<IntegrationScope>,
}

impl AuthenticatedIntegration {
    pub fn has_scope(&self, required: IntegrationScope) -> bool {
        self.scopes.contains(&required)
    }

    pub fn require_scope(&self, required: IntegrationScope) -> Result<(), IntegrationAuthError> {
        if self.has_scope(required) {
            Ok(())
        } else {
            Err(IntegrationAuthError::InsufficientScope)
        }
    }
}

#[derive(Debug, Error)]
pub enum IntegrationAuthError {
    #[error("integration name must contain 1-80 non-whitespace characters")]
    InvalidName,
    #[error("integration platform must be 2-32 lowercase ASCII letters, digits, '-' or '_'")]
    InvalidPlatform,
    #[error("at least one valid, unique integration scope is required")]
    InvalidScopes,
    #[error("integration does not exist or is not active")]
    IntegrationNotFound,
    #[error("integration API key expiry must be in the future")]
    InvalidExpiry,
    #[error("integration platform is already assigned and cannot be changed")]
    PlatformAlreadyAssigned,
    #[error("integration API key does not exist, is expired, or was revoked")]
    InvalidToken,
    #[error("integration API key was not found or was already revoked")]
    ApiKeyNotFound,
    #[error("integration does not have the required authorization scope")]
    InsufficientScope,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Create an integration and issue its first scoped bearer API key.
///
/// Only trusted administrative/bootstrap code should call this function. There
/// is deliberately no public API-key creation endpoint in this phase.
pub async fn create_integration(
    pool: &PgPool,
    request: CreateIntegration,
) -> Result<IntegrationApiKeyReceipt, IntegrationAuthError> {
    let name = request.name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(IntegrationAuthError::InvalidName);
    }
    let platform = normalize_platform(&request.platform)?;
    validate_scopes(&request.scopes)?;
    validate_expiry(request.expires_at)?;

    let mut tx = pool.begin().await?;
    let integration_id: Uuid = sqlx::query_scalar(
        "INSERT INTO integration_clients (name, platform)
         VALUES ($1, $2)
         RETURNING id",
    )
    .bind(name)
    .bind(platform)
    .fetch_one(&mut *tx)
    .await?;

    let receipt =
        insert_api_key(&mut tx, integration_id, &request.scopes, request.expires_at).await?;

    tx.commit().await?;
    Ok(receipt)
}

/// Issue another key for an existing active integration.
pub async fn issue_integration_api_key(
    pool: &PgPool,
    integration_id: Uuid,
    scopes: Vec<IntegrationScope>,
    expires_at: Option<DateTime<Utc>>,
) -> Result<IntegrationApiKeyReceipt, IntegrationAuthError> {
    validate_scopes(&scopes)?;
    validate_expiry(expires_at)?;

    let mut tx = pool.begin().await?;
    let active: bool = sqlx::query_scalar(
        "SELECT status = 'active'
           FROM integration_clients
          WHERE id = $1
          FOR UPDATE",
    )
    .bind(integration_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(IntegrationAuthError::IntegrationNotFound)?;
    if !active {
        return Err(IntegrationAuthError::IntegrationNotFound);
    }

    let receipt = insert_api_key(&mut tx, integration_id, &scopes, expires_at).await?;
    tx.commit().await?;
    Ok(receipt)
}

/// Assign the platform for a legacy integration that predates platform binding.
/// The assignment is one-time; repeating the same value is idempotent.
pub async fn configure_integration_platform(
    pool: &PgPool,
    integration_id: Uuid,
    platform: &str,
) -> Result<(), IntegrationAuthError> {
    let platform = normalize_platform(platform)?;
    let mut tx = pool.begin().await?;
    let current: Option<String> =
        sqlx::query_scalar("SELECT platform FROM integration_clients WHERE id = $1 FOR UPDATE")
            .bind(integration_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(IntegrationAuthError::IntegrationNotFound)?;

    match current {
        Some(current) if current == platform => {
            tx.commit().await?;
            Ok(())
        }
        Some(_) => Err(IntegrationAuthError::PlatformAlreadyAssigned),
        None => {
            sqlx::query(
                "UPDATE integration_clients SET platform = $2, updated_at = now() WHERE id = $1",
            )
            .bind(integration_id)
            .bind(platform)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(())
        }
    }
}

/// Authenticate a bearer token and update its last-used timestamp.
///
/// The database stores only SHA-256(token); the raw token is returned only at
/// issuance and must be kept by the integration owner as a deployment secret.
pub async fn authenticate_integration(
    pool: &PgPool,
    token: &str,
) -> Result<AuthenticatedIntegration, IntegrationAuthError> {
    let token = token.trim();
    let (key_prefix, secret) = token
        .split_once('.')
        .ok_or(IntegrationAuthError::InvalidToken)?;
    let key_id = key_prefix
        .strip_prefix("mpt_")
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or(IntegrationAuthError::InvalidToken)?;
    if secret.len() != 64 || !secret.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(IntegrationAuthError::InvalidToken);
    }

    let row = sqlx::query_as::<_, (Uuid, String, Option<String>, Vec<String>)>(
        "UPDATE integration_api_keys AS api_key
            SET last_used_at = now()
           FROM integration_clients AS client
          WHERE api_key.id = $1
            AND api_key.integration_id = client.id
            AND api_key.secret_hash = digest(convert_to($2, 'UTF8'), 'sha256')
            AND api_key.revoked_at IS NULL
            AND (api_key.expires_at IS NULL OR api_key.expires_at > now())
            AND client.status = 'active'
          RETURNING client.id, client.name, client.platform, api_key.scopes",
    )
    .bind(key_id)
    .bind(token)
    .fetch_optional(pool)
    .await?
    .ok_or(IntegrationAuthError::InvalidToken)?;

    Ok(AuthenticatedIntegration {
        integration_id: row.0,
        name: row.1,
        platform: row.2,
        scopes: row
            .3
            .iter()
            .map(|scope| parse_scope(scope))
            .collect::<Result<Vec<_>, _>>()?,
    })
}

/// Revoke a key permanently. The secret hash and key history remain stored.
pub async fn revoke_integration_api_key(
    pool: &PgPool,
    key_id: Uuid,
) -> Result<(), IntegrationAuthError> {
    let result = sqlx::query(
        "UPDATE integration_api_keys
            SET revoked_at = now()
          WHERE id = $1 AND revoked_at IS NULL",
    )
    .bind(key_id)
    .execute(pool)
    .await?;
    if result.rows_affected() != 1 {
        return Err(IntegrationAuthError::ApiKeyNotFound);
    }
    Ok(())
}

async fn insert_api_key(
    tx: &mut Transaction<'_, Postgres>,
    integration_id: Uuid,
    scopes: &[IntegrationScope],
    expires_at: Option<DateTime<Utc>>,
) -> Result<IntegrationApiKeyReceipt, IntegrationAuthError> {
    let key_id = Uuid::new_v4();
    let secret = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let token = format!("mpt_{key_id}.{secret}");
    let scope_values = scopes
        .iter()
        .map(|scope| scope.as_str().to_owned())
        .collect::<Vec<_>>();

    sqlx::query(
        "INSERT INTO integration_api_keys
            (id, integration_id, secret_hash, scopes, expires_at)
         VALUES ($1, $2, digest(convert_to($3, 'UTF8'), 'sha256'), $4, $5)",
    )
    .bind(key_id)
    .bind(integration_id)
    .bind(&token)
    .bind(scope_values)
    .bind(expires_at)
    .execute(&mut **tx)
    .await?;

    Ok(IntegrationApiKeyReceipt {
        integration_id,
        key_id,
        token,
    })
}

fn normalize_platform(platform: &str) -> Result<String, IntegrationAuthError> {
    let normalized = platform.trim().to_ascii_lowercase();
    let valid = (2..=32).contains(&normalized.len())
        && normalized.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte)
        });
    if !valid {
        return Err(IntegrationAuthError::InvalidPlatform);
    }
    Ok(normalized)
}

fn validate_scopes(scopes: &[IntegrationScope]) -> Result<(), IntegrationAuthError> {
    if scopes.is_empty() {
        return Err(IntegrationAuthError::InvalidScopes);
    }
    for (index, scope) in scopes.iter().enumerate() {
        if scopes[..index].contains(scope) {
            return Err(IntegrationAuthError::InvalidScopes);
        }
    }
    Ok(())
}

fn validate_expiry(expires_at: Option<DateTime<Utc>>) -> Result<(), IntegrationAuthError> {
    if expires_at.is_some_and(|expires_at| expires_at <= Utc::now()) {
        return Err(IntegrationAuthError::InvalidExpiry);
    }
    Ok(())
}

fn parse_scope(value: &str) -> Result<IntegrationScope, IntegrationAuthError> {
    match value {
        "identity:read" => Ok(IntegrationScope::IdentityRead),
        "identity:write" => Ok(IntegrationScope::IdentityWrite),
        "wallet:read" => Ok(IntegrationScope::WalletRead),
        "wallet:write" => Ok(IntegrationScope::WalletWrite),
        "rewards:fund" => Ok(IntegrationScope::RewardsFund),
        "rewards:grant" => Ok(IntegrationScope::RewardsGrant),
        "payments:write" => Ok(IntegrationScope::PaymentsWrite),
        "catalog:read" => Ok(IntegrationScope::CatalogRead),
        "orders:create" => Ok(IntegrationScope::OrdersCreate),
        "orders:read" => Ok(IntegrationScope::OrdersRead),
        "fulfillment:read" => Ok(IntegrationScope::FulfillmentRead),
        "fulfillment:write" => Ok(IntegrationScope::FulfillmentWrite),
        _ => Err(IntegrationAuthError::InvalidScopes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_are_required_and_unique() {
        assert!(validate_scopes(&[]).is_err());
        assert!(
            validate_scopes(&[IntegrationScope::WalletRead, IntegrationScope::WalletRead]).is_err()
        );
        assert!(
            validate_scopes(&[IntegrationScope::IdentityRead, IntegrationScope::WalletRead])
                .is_ok()
        );
    }

    #[test]
    fn fulfillment_scopes_round_trip_and_remain_independent() {
        assert_eq!(
            IntegrationScope::FulfillmentRead.as_str(),
            "fulfillment:read"
        );
        assert_eq!(
            IntegrationScope::FulfillmentWrite.as_str(),
            "fulfillment:write"
        );
        assert!(matches!(
            parse_scope("fulfillment:read"),
            Ok(IntegrationScope::FulfillmentRead)
        ));
        assert!(matches!(
            parse_scope("fulfillment:write"),
            Ok(IntegrationScope::FulfillmentWrite)
        ));
        assert!(parse_scope("fulfillment:admin").is_err());
    }

    #[tokio::test]
    async fn api_keys_authenticate_with_scopes_and_revoke_permanently() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let receipt = create_integration(
            &pool,
            CreateIntegration {
                name: "Test integration".to_owned(),
                platform: "test-platform".to_owned(),
                scopes: vec![IntegrationScope::IdentityRead, IntegrationScope::WalletRead],
                expires_at: None,
            },
        )
        .await
        .expect("create integration API key");

        let authenticated = authenticate_integration(&pool, &receipt.token)
            .await
            .expect("authenticate issued API key");
        assert_eq!(authenticated.integration_id, receipt.integration_id);
        assert_eq!(authenticated.name, "Test integration");
        assert_eq!(authenticated.platform.as_deref(), Some("test-platform"));
        configure_integration_platform(&pool, receipt.integration_id, " TEST-PLATFORM ")
            .await
            .expect("same platform assignment is idempotent");
        assert!(matches!(
            configure_integration_platform(&pool, receipt.integration_id, "other-platform").await,
            Err(IntegrationAuthError::PlatformAlreadyAssigned)
        ));
        assert!(authenticated.has_scope(IntegrationScope::WalletRead));
        assert!(!authenticated.has_scope(IntegrationScope::WalletWrite));
        assert!(
            authenticated
                .require_scope(IntegrationScope::WalletRead)
                .is_ok()
        );
        assert!(matches!(
            authenticated.require_scope(IntegrationScope::WalletWrite),
            Err(IntegrationAuthError::InsufficientScope)
        ));

        assert!(matches!(
            authenticate_integration(&pool, "mpt_invalid.invalid").await,
            Err(IntegrationAuthError::InvalidToken)
        ));

        revoke_integration_api_key(&pool, receipt.key_id)
            .await
            .expect("revoke integration API key");
        assert!(matches!(
            authenticate_integration(&pool, &receipt.token).await,
            Err(IntegrationAuthError::InvalidToken)
        ));
        assert!(matches!(
            revoke_integration_api_key(&pool, receipt.key_id).await,
            Err(IntegrationAuthError::ApiKeyNotFound)
        ));

        pool.close().await;
    }
}
