use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

/// A wallet resolved from an active, verified external platform identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletReference {
    pub user_id: Uuid,
    pub wallet_id: Uuid,
    pub wallet_status: String,
}

/// Balances grouped by provenance. Values are integer MPT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletBalance {
    pub wallet_id: Uuid,
    pub wallet_status: String,
    pub purchased: i64,
    pub earned: i64,
    pub promotional: i64,
    /// Uses i128 so adding three valid BIGINT bucket balances cannot overflow.
    pub total: i128,
}

#[derive(Debug, Error)]
pub enum WalletQueryError {
    #[error("no active, verified wallet identity was found")]
    WalletNotFound,
    #[error("external user ID must contain 1-128 non-whitespace characters")]
    InvalidExternalUserId,
    #[error("wallet projection is incomplete or contains an unknown bucket")]
    InvalidProjection,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

fn validate_external_user_id(external_user_id: &str) -> Result<(), WalletQueryError> {
    if external_user_id.is_empty()
        || external_user_id.len() > 128
        || external_user_id.chars().any(char::is_whitespace)
    {
        return Err(WalletQueryError::InvalidExternalUserId);
    }
    Ok(())
}

/// Resolve a wallet without exposing database identifiers to the platform client.
///
/// Only active users and active, verified identities are eligible. Frozen wallets
/// are returned with their status so callers can explain why spending is disabled.
pub async fn get_wallet_by_identity(
    pool: &PgPool,
    platform: &str,
    external_user_id: &str,
) -> Result<WalletReference, WalletQueryError> {
    validate_external_user_id(external_user_id)?;
    // Keep lookup semantics identical to identity provisioning: trim and lowercase.
    let normalized_platform = platform.trim().to_ascii_lowercase();

    let wallet = sqlx::query_as::<_, (Uuid, Uuid, String)>(
        "SELECT u.id, w.id, w.status
           FROM platform_identities AS i
           JOIN users AS u ON u.id = i.user_id
           JOIN wallets AS w ON w.user_id = u.id
          WHERE i.platform = $1
            AND i.external_user_id = $2
            AND i.status = 'active'
            AND i.verified_at IS NOT NULL
            AND u.status = 'active'",
    )
    .bind(&normalized_platform)
    .bind(external_user_id)
    .fetch_optional(pool)
    .await?
    .ok_or(WalletQueryError::WalletNotFound)?;

    Ok(WalletReference {
        user_id: wallet.0,
        wallet_id: wallet.1,
        wallet_status: wallet.2,
    })
}

/// Resolve and read a wallet in one database snapshot using the integration's platform.
pub async fn get_wallet_balance_by_identity(
    pool: &PgPool,
    platform: &str,
    external_user_id: &str,
) -> Result<WalletBalance, WalletQueryError> {
    let normalized_platform = platform.trim().to_ascii_lowercase();
    validate_external_user_id(external_user_id)?;

    let row = sqlx::query_as::<_, (Uuid, String, Option<i64>, Option<i64>, Option<i64>)>(
        "SELECT w.id,
                w.status,
                max(wb.balance) FILTER (WHERE wb.bucket = 'purchased'),
                max(wb.balance) FILTER (WHERE wb.bucket = 'earned'),
                max(wb.balance) FILTER (WHERE wb.bucket = 'promotional')
           FROM platform_identities AS i
           JOIN users AS u ON u.id = i.user_id
           JOIN wallets AS w ON w.user_id = u.id
           LEFT JOIN wallet_balances AS wb ON wb.wallet_id = w.id
          WHERE i.platform = $1
            AND i.external_user_id = $2
            AND i.status = 'active'
            AND i.verified_at IS NOT NULL
            AND u.status = 'active'
          GROUP BY w.id, w.status",
    )
    .bind(&normalized_platform)
    .bind(external_user_id)
    .fetch_optional(pool)
    .await?
    .ok_or(WalletQueryError::WalletNotFound)?;

    let (Some(purchased), Some(earned), Some(promotional)) = (row.2, row.3, row.4) else {
        return Err(WalletQueryError::InvalidProjection);
    };
    let total = i128::from(purchased) + i128::from(earned) + i128::from(promotional);

    Ok(WalletBalance {
        wallet_id: row.0,
        wallet_status: row.1,
        purchased,
        earned,
        promotional,
        total,
    })
}

/// Read the wallet's three provenance balances from the projection table.
///
/// This function never mutates balances. It rejects incomplete projections
/// rather than silently treating a missing bucket as zero.
pub async fn get_wallet_balance(
    pool: &PgPool,
    wallet_id: Uuid,
) -> Result<WalletBalance, WalletQueryError> {
    let wallet_status: String = sqlx::query_scalar("SELECT status FROM wallets WHERE id = $1")
        .bind(wallet_id)
        .fetch_optional(pool)
        .await?
        .ok_or(WalletQueryError::WalletNotFound)?;

    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT bucket, balance
           FROM wallet_balances
          WHERE wallet_id = $1",
    )
    .bind(wallet_id)
    .fetch_all(pool)
    .await?;

    let mut purchased = None;
    let mut earned = None;
    let mut promotional = None;

    for (bucket, balance) in rows {
        let target = match bucket.as_str() {
            "purchased" => &mut purchased,
            "earned" => &mut earned,
            "promotional" => &mut promotional,
            _ => return Err(WalletQueryError::InvalidProjection),
        };

        if target.replace(balance).is_some() {
            return Err(WalletQueryError::InvalidProjection);
        }
    }

    let (Some(purchased), Some(earned), Some(promotional)) = (purchased, earned, promotional)
    else {
        return Err(WalletQueryError::InvalidProjection);
    };

    let total = i128::from(purchased) + i128::from(earned) + i128::from(promotional);

    Ok(WalletBalance {
        wallet_id,
        wallet_status,
        purchased,
        earned,
        promotional,
        total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_uses_wide_integer_arithmetic() {
        let total = i128::from(i64::MAX) + i128::from(i64::MAX) + i128::from(i64::MAX);
        assert_eq!(total, i128::from(i64::MAX) * 3);
    }

    #[tokio::test]
    async fn wallet_queries_resolve_verified_identity_and_all_buckets() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };

        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect to integration database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("wallet-test-{}", &suffix[..8]);
        let external_id = format!("wallet-user-{suffix}");

        let provisioned =
            crate::identity::register_verified_identity(&pool, &platform, &external_id)
                .await
                .expect("provision test wallet");

        let non_canonical_platform = format!(" {} ", platform.to_ascii_uppercase());
        let reference = get_wallet_by_identity(&pool, &non_canonical_platform, &external_id)
            .await
            .expect("resolve identity using normalized platform");
        assert_eq!(reference.user_id, provisioned.user_id);
        assert_eq!(reference.wallet_id, provisioned.wallet_id);
        assert_eq!(reference.wallet_status, "active");

        let balance = get_wallet_balance(&pool, reference.wallet_id)
            .await
            .expect("read complete wallet projection");

        let scoped_balance = get_wallet_balance_by_identity(&pool, &platform, &external_id)
            .await
            .expect("read wallet through platform-bound identity");
        assert_eq!(scoped_balance, balance);
        assert!(matches!(
            get_wallet_balance_by_identity(&pool, &platform, "invalid user id").await,
            Err(WalletQueryError::InvalidExternalUserId)
        ));
        assert_eq!(balance.purchased, 0);
        assert_eq!(balance.earned, 0);
        assert_eq!(balance.promotional, 0);
        assert_eq!(balance.total, 0);
        assert_eq!(balance.wallet_status, "active");

        let missing = get_wallet_by_identity(&pool, &platform, "unknown-external-user").await;
        assert!(matches!(missing, Err(WalletQueryError::WalletNotFound)));

        pool.close().await;
    }
}
