use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

/// Immutable economic origin of a funded reward allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewardFundingSource {
    SalesShare,
    Extraordinary,
}

impl RewardFundingSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::SalesShare => "sales_share",
            Self::Extraordinary => "extraordinary",
        }
    }
}

/// Request to add a finite amount of MPT to the funded Rewards treasury.
#[derive(Debug, Clone)]
pub struct FundRewardAllocation {
    pub source: RewardFundingSource,
    pub source_reference: String,
    pub amount: i64,
    pub description: String,
    pub idempotency_scope: String,
    pub idempotency_key: String,
}

/// Request to grant MPT from an existing funded allocation to a user's earned bucket.
#[derive(Debug, Clone)]
pub struct GrantReward {
    pub allocation_id: Uuid,
    pub wallet_id: Uuid,
    pub amount: i64,
    pub description: String,
    pub idempotency_scope: String,
    pub idempotency_key: String,
}

/// Receipt returned by either a new operation or an identical replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewardMovementReceipt {
    pub allocation_id: Uuid,
    pub transaction_id: Uuid,
    pub amount: i64,
    pub replayed: bool,
}

#[derive(Debug, Error)]
pub enum RewardError {
    #[error("amount must be greater than zero")]
    InvalidAmount,
    #[error("source reference, description, idempotency scope and key are required")]
    InvalidRequest,
    #[error("reward allocation does not exist")]
    AllocationNotFound,
    #[error("reward allocation has insufficient remaining funds")]
    InsufficientAllocation,
    #[error("wallet does not exist")]
    WalletNotFound,
    #[error("wallet is not active")]
    WalletInactive,
    #[error("wallet owner is not active")]
    UserUnavailable,
    #[error("wallet earned liability account was not found")]
    EarnedAccountNotFound,
    #[error("idempotency key was already used for a different request")]
    IdempotencyConflict,
    #[error("funding source reference was already allocated")]
    FundingSourceConflict,
    #[error("extraordinary funding requires an approved administrative authorization")]
    ExtraordinaryFundingRequiresAuthorization,
    #[error("required treasury ledger account was not found")]
    TreasuryAccountNotFound,
    #[error("MPT reconciliation is unhealthy or has not completed successfully")]
    ReconciliationRequired,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Creates an immutable funded allocation and its matching treasury ledger movement.
pub async fn fund_reward_allocation(
    pool: &PgPool,
    request: FundRewardAllocation,
) -> Result<RewardMovementReceipt, RewardError> {
    validate_common(
        request.amount,
        &request.description,
        &request.idempotency_scope,
        &request.idempotency_key,
    )?;
    if request.source_reference.trim().is_empty() {
        return Err(RewardError::InvalidRequest);
    }
    if request.source == RewardFundingSource::Extraordinary {
        return Err(RewardError::ExtraordinaryFundingRequiresAuthorization);
    }

    let mut tx = pool.begin().await?;
    let scope = request.idempotency_scope.trim();
    let key = request.idempotency_key.trim();
    let source_reference = request.source_reference.trim();

    let request_hash: Vec<u8> = sqlx::query_scalar(
        "SELECT digest(convert_to(jsonb_build_array($1, $2, $3, $4, $5, $6)::text, 'UTF8'), 'sha256')",
    )
    .bind(request.source.as_str())
    .bind(source_reference)
    .bind(request.amount)
    .bind(request.description.trim())
    .bind(scope)
    .bind(key)
    .fetch_one(&mut *tx)
    .await?;

    lock_idempotency(&mut tx, scope, key).await?;

    if let Some((allocation_id, transaction_id, stored_hash)) =
        sqlx::query_as::<_, (Uuid, Uuid, Vec<u8>)>(
            "SELECT a.id, m.ledger_transaction_id, t.request_hash
               FROM reward_mpt_allocations AS a
               JOIN reward_mpt_allocation_movements AS m
                 ON m.allocation_id = a.id AND m.movement_type = 'funding'
               JOIN ledger_transactions AS t ON t.id = m.ledger_transaction_id
              WHERE a.idempotency_scope = $1 AND a.idempotency_key = $2",
        )
        .bind(scope)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?
    {
        if stored_hash != request_hash {
            return Err(RewardError::IdempotencyConflict);
        }
        tx.commit().await?;
        return Ok(RewardMovementReceipt {
            allocation_id,
            transaction_id,
            amount: request.amount,
            replayed: true,
        });
    }

    let existing_hash: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT request_hash FROM ledger_transactions
          WHERE idempotency_scope = $1 AND idempotency_key = $2",
    )
    .bind(scope)
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?;
    if existing_hash.is_some() {
        return Err(RewardError::IdempotencyConflict);
    }

    let source_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM reward_mpt_allocations
             WHERE source_type = $1 AND source_reference = $2
        )",
    )
    .bind(request.source.as_str())
    .bind(source_reference)
    .fetch_one(&mut *tx)
    .await?;
    if source_exists {
        return Err(RewardError::FundingSourceConflict);
    }

    let (funding_account, treasury_account): (Option<Uuid>, Option<Uuid>) = sqlx::query_as(
        "SELECT
            (SELECT id FROM ledger_accounts WHERE code = 'SYS_REWARD_FUNDING'),
            (SELECT id FROM ledger_accounts WHERE code = 'SYS_REWARD_TREASURY')",
    )
    .fetch_one(&mut *tx)
    .await?;
    let funding_account = funding_account.ok_or(RewardError::TreasuryAccountNotFound)?;
    let treasury_account = treasury_account.ok_or(RewardError::TreasuryAccountNotFound)?;

    let transaction_id: Uuid = sqlx::query_scalar(
        "INSERT INTO ledger_transactions
            (idempotency_key, idempotency_scope, request_hash, transaction_type, description)
         VALUES ($1, $2, $3, 'reward_funding', $4)
         RETURNING id",
    )
    .bind(key)
    .bind(scope)
    .bind(&request_hash)
    .bind(request.description.trim())
    .fetch_one(&mut *tx)
    .await?;

    let allocation_id: Uuid = sqlx::query_scalar(
        "INSERT INTO reward_mpt_allocations
            (source_type, source_reference, allocated_amount, remaining_amount,
             consumed_amount, idempotency_scope, idempotency_key)
         VALUES ($1, $2, $3, $3, 0, $4, $5)
         RETURNING id",
    )
    .bind(request.source.as_str())
    .bind(source_reference)
    .bind(request.amount)
    .bind(scope)
    .bind(key)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO ledger_postings (transaction_id, account_id, amount)
         VALUES ($1, $2, $3), ($1, $4, $5)",
    )
    .bind(transaction_id)
    .bind(funding_account)
    .bind(request.amount)
    .bind(treasury_account)
    .bind(-request.amount)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO reward_mpt_allocation_movements
            (allocation_id, ledger_transaction_id, movement_type, amount)
         VALUES ($1, $2, 'funding', $3)",
    )
    .bind(allocation_id)
    .bind(transaction_id)
    .bind(request.amount)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(RewardMovementReceipt {
        allocation_id,
        transaction_id,
        amount: request.amount,
        replayed: false,
    })
}

/// Atomically consumes a funded allocation and credits a wallet's earned bucket.
pub async fn grant_reward(
    pool: &PgPool,
    request: GrantReward,
) -> Result<RewardMovementReceipt, RewardError> {
    validate_common(
        request.amount,
        &request.description,
        &request.idempotency_scope,
        &request.idempotency_key,
    )?;

    let mut tx = pool.begin().await?;
    let scope = request.idempotency_scope.trim();
    let key = request.idempotency_key.trim();
    let request_hash: Vec<u8> = sqlx::query_scalar(
        "SELECT digest(convert_to(jsonb_build_array($1::text, $2::text, $3, $4, $5, $6)::text, 'UTF8'), 'sha256')",
    )
    .bind(request.allocation_id)
    .bind(request.wallet_id)
    .bind(request.amount)
    .bind(request.description.trim())
    .bind(scope)
    .bind(key)
    .fetch_one(&mut *tx)
    .await?;

    lock_idempotency(&mut tx, scope, key).await?;

    if let Some((transaction_id, allocation_id, movement_amount)) =
        sqlx::query_as::<_, (Uuid, Uuid, i64)>(
            "SELECT t.id, m.allocation_id, m.amount
               FROM ledger_transactions AS t
               JOIN reward_mpt_allocation_movements AS m
                 ON m.ledger_transaction_id = t.id AND m.movement_type = 'grant'
              WHERE t.idempotency_scope = $1 AND t.idempotency_key = $2
                AND t.request_hash = $3",
        )
        .bind(scope)
        .bind(key)
        .bind(&request_hash)
        .fetch_optional(&mut *tx)
        .await?
    {
        tx.commit().await?;
        return Ok(RewardMovementReceipt {
            allocation_id,
            transaction_id,
            amount: movement_amount,
            replayed: true,
        });
    }

    let existing_hash: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT request_hash FROM ledger_transactions
          WHERE idempotency_scope = $1 AND idempotency_key = $2",
    )
    .bind(scope)
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?;
    if existing_hash.is_some() {
        return Err(RewardError::IdempotencyConflict);
    }

    let reconciliation_healthy: bool =
        sqlx::query_scalar("SELECT healthy FROM mpt_reconciliation_state WHERE id = 1 FOR SHARE")
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(false);
    if !reconciliation_healthy {
        return Err(RewardError::ReconciliationRequired);
    }

    let remaining: i64 = sqlx::query_scalar(
        "SELECT remaining_amount FROM reward_mpt_allocations
          WHERE id = $1 FOR UPDATE",
    )
    .bind(request.allocation_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(RewardError::AllocationNotFound)?;
    if remaining < request.amount {
        return Err(RewardError::InsufficientAllocation);
    }

    let wallet_status: Option<(String, String)> = sqlx::query_as(
        "SELECT w.status, u.status
           FROM wallets AS w
           JOIN users AS u ON u.id = w.user_id
          WHERE w.id = $1
          FOR UPDATE OF w, u",
    )
    .bind(request.wallet_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (wallet_status, user_status) = wallet_status.ok_or(RewardError::WalletNotFound)?;
    if wallet_status != "active" {
        return Err(RewardError::WalletInactive);
    }
    if user_status != "active" {
        return Err(RewardError::UserUnavailable);
    }

    let (earned_account, _balance): (Uuid, i64) = sqlx::query_as(
        "SELECT account_id, balance FROM wallet_balances
          WHERE wallet_id = $1 AND bucket = 'earned'
          FOR UPDATE",
    )
    .bind(request.wallet_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(RewardError::EarnedAccountNotFound)?;

    let treasury_account: Uuid =
        sqlx::query_scalar("SELECT id FROM ledger_accounts WHERE code = 'SYS_REWARD_TREASURY'")
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(RewardError::TreasuryAccountNotFound)?;

    let transaction_id: Uuid = sqlx::query_scalar(
        "INSERT INTO ledger_transactions
            (idempotency_key, idempotency_scope, request_hash, transaction_type, description)
         VALUES ($1, $2, $3, 'reward_grant', $4)
         RETURNING id",
    )
    .bind(key)
    .bind(scope)
    .bind(&request_hash)
    .bind(request.description.trim())
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO ledger_postings (transaction_id, account_id, amount)
         VALUES ($1, $2, $3), ($1, $4, $5)",
    )
    .bind(transaction_id)
    .bind(treasury_account)
    .bind(request.amount)
    .bind(earned_account)
    .bind(-request.amount)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE wallet_balances
            SET balance = balance + $2, updated_at = now()
          WHERE wallet_id = $1 AND bucket = 'earned'",
    )
    .bind(request.wallet_id)
    .bind(request.amount)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE reward_mpt_allocations
            SET remaining_amount = remaining_amount - $2,
                consumed_amount = consumed_amount + $2
          WHERE id = $1",
    )
    .bind(request.allocation_id)
    .bind(request.amount)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO reward_mpt_allocation_movements
            (allocation_id, ledger_transaction_id, movement_type, amount)
         VALUES ($1, $2, 'grant', $3)",
    )
    .bind(request.allocation_id)
    .bind(transaction_id)
    .bind(request.amount)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(RewardMovementReceipt {
        allocation_id: request.allocation_id,
        transaction_id,
        amount: request.amount,
        replayed: false,
    })
}

fn validate_common(
    amount: i64,
    description: &str,
    idempotency_scope: &str,
    idempotency_key: &str,
) -> Result<(), RewardError> {
    if amount <= 0 {
        return Err(RewardError::InvalidAmount);
    }
    if description.trim().is_empty()
        || idempotency_scope.trim().is_empty()
        || idempotency_key.trim().is_empty()
    {
        return Err(RewardError::InvalidRequest);
    }
    Ok(())
}

async fn lock_idempotency(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    scope: &str,
    key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(jsonb_build_array($1, $2)::text, 0))",
    )
    .bind(scope)
    .bind(key)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::register_verified_identity;

    #[tokio::test]
    async fn funded_allocation_grant_is_atomic_idempotent_and_bounded() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("reward-test-{}", &suffix[..8]);
        let identity = register_verified_identity(&pool, &platform, &format!("user-{suffix}"))
            .await
            .expect("provision wallet");

        let funding = fund_reward_allocation(
            &pool,
            FundRewardAllocation {
                source: RewardFundingSource::SalesShare,
                source_reference: format!("sale-{suffix}"),
                amount: 100,
                description: "Fund test reward allocation".to_owned(),
                idempotency_scope: format!("reward-test-{suffix}"),
                idempotency_key: format!("fund-{suffix}"),
            },
        )
        .await
        .expect("fund reward allocation");
        assert!(!funding.replayed);

        let funding_replay = fund_reward_allocation(
            &pool,
            FundRewardAllocation {
                source: RewardFundingSource::SalesShare,
                source_reference: format!("sale-{suffix}"),
                amount: 100,
                description: "Fund test reward allocation".to_owned(),
                idempotency_scope: format!("reward-test-{suffix}"),
                idempotency_key: format!("fund-{suffix}"),
            },
        )
        .await
        .expect("replay funding");
        assert!(funding_replay.replayed);
        assert_eq!(funding_replay.allocation_id, funding.allocation_id);

        crate::reconciliation::reconcile_mpt_ledger(&pool)
            .await
            .expect("reconcile before reward grant");

        let grant_request = GrantReward {
            allocation_id: funding.allocation_id,
            wallet_id: identity.wallet_id,
            amount: 40,
            description: "Test funded reward grant".to_owned(),
            idempotency_scope: format!("reward-test-{suffix}"),
            idempotency_key: format!("grant-{suffix}"),
        };
        let grant = grant_reward(&pool, grant_request.clone())
            .await
            .expect("grant funded reward");
        assert!(!grant.replayed);

        let replay = grant_reward(&pool, grant_request)
            .await
            .expect("replay reward grant");
        assert!(replay.replayed);
        assert_eq!(replay.transaction_id, grant.transaction_id);

        let balance: i64 = sqlx::query_scalar(
            "SELECT balance FROM wallet_balances WHERE wallet_id = $1 AND bucket = 'earned'",
        )
        .bind(identity.wallet_id)
        .fetch_one(&pool)
        .await
        .expect("read earned balance");
        assert_eq!(balance, 40);

        let remaining: i64 =
            sqlx::query_scalar("SELECT remaining_amount FROM reward_mpt_allocations WHERE id = $1")
                .bind(funding.allocation_id)
                .fetch_one(&pool)
                .await
                .expect("read allocation");
        assert_eq!(remaining, 60);

        let concurrent_request = GrantReward {
            allocation_id: funding.allocation_id,
            wallet_id: identity.wallet_id,
            amount: 40,
            description: "Concurrent funded reward grant".to_owned(),
            idempotency_scope: format!("reward-test-{suffix}"),
            idempotency_key: format!("concurrent-grant-a-{suffix}"),
        };
        let pool_a = pool.clone();
        let request_a = concurrent_request.clone();
        let first = tokio::spawn(async move { grant_reward(&pool_a, request_a).await });
        let pool_b = pool.clone();
        let request_b = GrantReward {
            idempotency_key: format!("concurrent-grant-b-{suffix}"),
            ..concurrent_request
        };
        let second = tokio::spawn(async move { grant_reward(&pool_b, request_b).await });
        let first = first.await.expect("first grant task must not panic");
        let second = second.await.expect("second grant task must not panic");
        let successful = [first.is_ok(), second.is_ok()]
            .into_iter()
            .filter(|succeeded| *succeeded)
            .count();
        assert_eq!(
            successful, 1,
            "only one concurrent grant may consume the remaining 60 MPT"
        );
        let rejected = if first.is_err() { first } else { second };
        assert!(matches!(rejected, Err(RewardError::InsufficientAllocation)));

        let original_grant_replay = grant_reward(
            &pool,
            GrantReward {
                allocation_id: funding.allocation_id,
                wallet_id: identity.wallet_id,
                amount: 40,
                description: "Test funded reward grant".to_owned(),
                idempotency_scope: format!("reward-test-{suffix}"),
                idempotency_key: format!("grant-{suffix}"),
            },
        )
        .await
        .expect("replay original grant after later consumption");
        assert!(original_grant_replay.replayed);

        let original_funding_replay = fund_reward_allocation(
            &pool,
            FundRewardAllocation {
                source: RewardFundingSource::SalesShare,
                source_reference: format!("sale-{suffix}"),
                amount: 100,
                description: "Fund test reward allocation".to_owned(),
                idempotency_scope: format!("reward-test-{suffix}"),
                idempotency_key: format!("fund-{suffix}"),
            },
        )
        .await
        .expect("replay original funding after grants");
        assert!(original_funding_replay.replayed);

        let final_balance: i64 = sqlx::query_scalar(
            "SELECT balance FROM wallet_balances WHERE wallet_id = $1 AND bucket = 'earned'",
        )
        .bind(identity.wallet_id)
        .fetch_one(&pool)
        .await
        .expect("read final earned balance");
        assert_eq!(final_balance, 80);

        let final_remaining: i64 =
            sqlx::query_scalar("SELECT remaining_amount FROM reward_mpt_allocations WHERE id = $1")
                .bind(funding.allocation_id)
                .fetch_one(&pool)
                .await
                .expect("read final allocation");
        assert_eq!(final_remaining, 20);

        let too_much = grant_reward(
            &pool,
            GrantReward {
                allocation_id: funding.allocation_id,
                wallet_id: identity.wallet_id,
                amount: 21,
                description: "Exceed allocation".to_owned(),
                idempotency_scope: format!("reward-test-{suffix}"),
                idempotency_key: format!("grant-too-much-{suffix}"),
            },
        )
        .await;
        assert!(matches!(too_much, Err(RewardError::InsufficientAllocation)));

        pool.close().await;
    }

    #[test]
    fn rejects_invalid_amount_and_blank_idempotency_fields() {
        assert!(matches!(
            validate_common(0, "description", "scope", "key"),
            Err(RewardError::InvalidAmount)
        ));
        assert!(matches!(
            validate_common(1, " ", "scope", "key"),
            Err(RewardError::InvalidRequest)
        ));
    }
}
