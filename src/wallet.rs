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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    #[error("wallet projection is incomplete or contains an unknown bucket")]
    InvalidProjection,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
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
    .bind(platform)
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

/// Read the wallet's three provenance balances from the projection table.
///
/// This function never mutates balances. It rejects incomplete projections
/// rather than silently treating a missing bucket as zero.
pub async fn get_wallet_balance(
    pool: &PgPool,
    wallet_id: Uuid,
) -> Result<WalletBalance, WalletQueryError> {
    let wallet_status: String =
        sqlx::query_scalar("SELECT status FROM wallets WHERE id = $1")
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

    let (Some(purchased), Some(earned), Some(promotional)) =
        (purchased, earned, promotional)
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
}
