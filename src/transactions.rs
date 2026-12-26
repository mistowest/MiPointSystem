use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

/// Provenance bucket of a wallet balance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalletBucket {
    Purchased,
    Earned,
    Promotional,
}

impl WalletBucket {
    fn as_str(self) -> &'static str {
        match self {
            Self::Purchased => "purchased",
            Self::Earned => "earned",
            Self::Promotional => "promotional",
        }
    }

    fn credit_account_code(self) -> &'static str {
        match self {
            Self::Purchased => "SYS_MPT_ISSUANCE",
            Self::Earned => "SYS_REWARD_EXPENSE",
            Self::Promotional => "SYS_PROMO_EXPENSE",
        }
    }
}

/// Direction of a single wallet movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalletTransactionDirection {
    Credit,
    Debit,
}

impl WalletTransactionDirection {
    fn as_str(self) -> &'static str {
        match self {
            Self::Credit => "credit",
            Self::Debit => "debit",
        }
    }
}

/// A single-bucket movement request. Amount is always a positive integer MPT.
#[derive(Debug, Clone)]
pub struct ApplyWalletTransaction {
    pub wallet_id: Uuid,
    pub bucket: WalletBucket,
    pub direction: WalletTransactionDirection,
    pub amount: i64,
    pub transaction_type: String,
    pub description: String,
    pub idempotency_scope: String,
    pub idempotency_key: String,
}

/// Receipt for a committed movement or an identical idempotent replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletTransactionReceipt {
    pub transaction_id: Uuid,
    pub wallet_id: Uuid,
    pub bucket: WalletBucket,
    pub direction: WalletTransactionDirection,
    pub amount: i64,
    pub replayed: bool,
}

#[derive(Debug, Error)]
pub enum WalletTransactionError {
    #[error("amount must be greater than zero")]
    InvalidAmount,
    #[error("transaction type, description, idempotency scope and key are required")]
    InvalidRequest,
    #[error("wallet does not exist")]
    WalletNotFound,
    #[error("wallet is not active")]
    WalletInactive,
    #[error("wallet owner is not active")]
    UserUnavailable,
    #[error("earned credits must use the funded reward grant service")]
    EarnedCreditRequiresRewardAllocation,
    #[error("wallet has insufficient funds in the selected bucket")]
    InsufficientFunds,
    #[error("idempotency key was already used for a different request")]
    IdempotencyConflict,
    #[error("required ledger account was not found")]
    LedgerAccountNotFound,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Applies one atomic credit or debit to a specific wallet bucket.
///
/// The wallet projection and immutable double-entry ledger are updated in the
/// same PostgreSQL transaction. Callers must choose the bucket explicitly;
/// spending-allocation policy belongs in a higher-level service.
pub async fn apply_wallet_transaction(
    pool: &PgPool,
    request: ApplyWalletTransaction,
) -> Result<WalletTransactionReceipt, WalletTransactionError> {
    validate_request(&request)?;
    if request.bucket == WalletBucket::Earned
        && request.direction == WalletTransactionDirection::Credit
    {
        return Err(WalletTransactionError::EarnedCreditRequiresRewardAllocation);
    }

    let mut tx = pool.begin().await?;
    let request_hash = request_hash(&mut tx, &request).await?;

    // Serialize a scope/key pair even when two callers target different wallets.
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(jsonb_build_array($1, $2)::text, 0))",
    )
    .bind(request.idempotency_scope.trim())
    .bind(request.idempotency_key.trim())
    .execute(&mut *tx)
    .await?;

    if let Some((transaction_id, stored_hash)) = sqlx::query_as::<_, (Uuid, Vec<u8>)>(
        "SELECT id, request_hash
           FROM ledger_transactions
          WHERE idempotency_scope = $1 AND idempotency_key = $2",
    )
    .bind(request.idempotency_scope.trim())
    .bind(request.idempotency_key.trim())
    .fetch_optional(&mut *tx)
    .await?
    {
        if stored_hash != request_hash {
            return Err(WalletTransactionError::IdempotencyConflict);
        }

        tx.commit().await?;
        return Ok(receipt(&request, transaction_id, true));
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

    let (wallet_status, user_status) =
        wallet_status.ok_or(WalletTransactionError::WalletNotFound)?;

    if wallet_status != "active" {
        return Err(WalletTransactionError::WalletInactive);
    }
    if user_status != "active" {
        return Err(WalletTransactionError::UserUnavailable);
    }

    let (wallet_account_id, current_balance): (Uuid, i64) = sqlx::query_as(
        "SELECT account_id, balance
           FROM wallet_balances
          WHERE wallet_id = $1 AND bucket = $2
          FOR UPDATE",
    )
    .bind(request.wallet_id)
    .bind(request.bucket.as_str())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(WalletTransactionError::LedgerAccountNotFound)?;

    if request.direction == WalletTransactionDirection::Debit {
        let reserved: i64 = sqlx::query_scalar(
            "SELECT COALESCE(sum(allocation.amount), 0)::bigint
               FROM wallet_purchase_reservation_buckets AS allocation
               JOIN wallet_purchase_reservations AS reservation
                 ON reservation.id = allocation.reservation_id
              WHERE reservation.wallet_id = $1
                AND allocation.bucket = $2
                AND reservation.status = 'pending'
                AND reservation.expires_at > now()",
        )
        .bind(request.wallet_id)
        .bind(request.bucket.as_str())
        .fetch_one(&mut *tx)
        .await?;
        if current_balance.saturating_sub(reserved) < request.amount {
            return Err(WalletTransactionError::InsufficientFunds);
        }
    }

    let system_account_code = match request.direction {
        WalletTransactionDirection::Credit => request.bucket.credit_account_code(),
        WalletTransactionDirection::Debit => "SYS_MPT_REDEMPTION",
    };

    let system_account_id: Uuid =
        sqlx::query_scalar("SELECT id FROM ledger_accounts WHERE code = $1")
            .bind(system_account_code)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(WalletTransactionError::LedgerAccountNotFound)?;

    // Ledger convention: positive = debit, negative = credit. Wallet
    // liabilities increase with credits (negative postings), while the
    // user-facing projection stores the positive available MPT balance.
    let wallet_posting_amount = match request.direction {
        WalletTransactionDirection::Credit => -request.amount,
        WalletTransactionDirection::Debit => request.amount,
    };
    let projection_delta = match request.direction {
        WalletTransactionDirection::Credit => request.amount,
        WalletTransactionDirection::Debit => -request.amount,
    };

    let transaction_id: Uuid = sqlx::query_scalar(
        "INSERT INTO ledger_transactions
            (idempotency_key, idempotency_scope, request_hash, transaction_type, description)
         VALUES ($1, $2, $3, $4, $5)
         RETURNING id",
    )
    .bind(request.idempotency_key.trim())
    .bind(request.idempotency_scope.trim())
    .bind(&request_hash)
    .bind(&request.transaction_type)
    .bind(&request.description)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO ledger_postings (transaction_id, account_id, amount)
         VALUES ($1, $2, $3), ($1, $4, $5)",
    )
    .bind(transaction_id)
    .bind(wallet_account_id)
    .bind(wallet_posting_amount)
    .bind(system_account_id)
    .bind(-wallet_posting_amount)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE wallet_balances
            SET balance = balance + $3,
                updated_at = now()
          WHERE wallet_id = $1 AND bucket = $2",
    )
    .bind(request.wallet_id)
    .bind(request.bucket.as_str())
    .bind(projection_delta)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(receipt(&request, transaction_id, false))
}

/// A purchase debit that consumes promotional, earned, then purchased MPT.
#[derive(Debug, Clone)]
pub struct ApplyWalletPurchase {
    pub wallet_id: Uuid,
    pub amount: i64,
    pub description: String,
    pub idempotency_scope: String,
    pub idempotency_key: String,
}

/// Immutable breakdown of the buckets consumed by a wallet purchase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletPurchaseReceipt {
    pub transaction_id: Uuid,
    pub wallet_id: Uuid,
    pub amount: i64,
    pub promotional_spent: i64,
    pub earned_spent: i64,
    pub purchased_spent: i64,
    pub replayed: bool,
}

/// Atomically consumes promotional, earned, and purchased balances in that order.
pub async fn apply_wallet_purchase(
    pool: &PgPool,
    request: ApplyWalletPurchase,
) -> Result<WalletPurchaseReceipt, WalletTransactionError> {
    if request.amount <= 0 {
        return Err(WalletTransactionError::InvalidAmount);
    }
    if request.description.trim().is_empty()
        || request.idempotency_scope.trim().is_empty()
        || request.idempotency_key.trim().is_empty()
    {
        return Err(WalletTransactionError::InvalidRequest);
    }

    let mut tx = pool.begin().await?;
    let request_hash: Vec<u8> = sqlx::query_scalar(
        "SELECT digest(convert_to(jsonb_build_array($1::text, $2, $3, $4)::text, 'UTF8'), 'sha256')",
    )
    .bind(request.wallet_id)
    .bind(request.amount)
    .bind(request.description.trim())
    .bind(request.idempotency_scope.trim())
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(jsonb_build_array($1, $2)::text, 0))",
    )
    .bind(request.idempotency_scope.trim())
    .bind(request.idempotency_key.trim())
    .execute(&mut *tx)
    .await?;

    if let Some((transaction_id, stored_hash)) = sqlx::query_as::<_, (Uuid, Vec<u8>)>(
        "SELECT id, request_hash
           FROM ledger_transactions
          WHERE idempotency_scope = $1 AND idempotency_key = $2",
    )
    .bind(request.idempotency_scope.trim())
    .bind(request.idempotency_key.trim())
    .fetch_optional(&mut *tx)
    .await?
    {
        if stored_hash != request_hash {
            return Err(WalletTransactionError::IdempotencyConflict);
        }

        let spent_rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT account.bucket, COALESCE(sum(posting.amount), 0)::bigint
               FROM ledger_postings AS posting
               JOIN ledger_accounts AS account ON account.id = posting.account_id
              WHERE posting.transaction_id = $1
                AND account.owner_wallet_id = $2
              GROUP BY account.bucket",
        )
        .bind(transaction_id)
        .bind(request.wallet_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut receipt = WalletPurchaseReceipt {
            transaction_id,
            wallet_id: request.wallet_id,
            amount: request.amount,
            promotional_spent: 0,
            earned_spent: 0,
            purchased_spent: 0,
            replayed: true,
        };
        for (bucket, amount) in spent_rows {
            match bucket.as_str() {
                "promotional" => receipt.promotional_spent = amount,
                "earned" => receipt.earned_spent = amount,
                "purchased" => receipt.purchased_spent = amount,
                _ => return Err(WalletTransactionError::LedgerAccountNotFound),
            }
        }
        tx.commit().await?;
        return Ok(receipt);
    }

    let wallet_status: Option<(String, String)> = sqlx::query_as(
        "SELECT wallet.status, owner.status
           FROM wallets AS wallet
           JOIN users AS owner ON owner.id = wallet.user_id
          WHERE wallet.id = $1
          FOR UPDATE OF wallet, owner",
    )
    .bind(request.wallet_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (wallet_status, user_status) =
        wallet_status.ok_or(WalletTransactionError::WalletNotFound)?;
    if wallet_status != "active" {
        return Err(WalletTransactionError::WalletInactive);
    }
    if user_status != "active" {
        return Err(WalletTransactionError::UserUnavailable);
    }

    let balances: Vec<(String, Uuid, i64)> = sqlx::query_as(
        "SELECT bucket, account_id, balance
           FROM wallet_balances
          WHERE wallet_id = $1
          ORDER BY CASE bucket
              WHEN 'promotional' THEN 1
              WHEN 'earned' THEN 2
              WHEN 'purchased' THEN 3
              ELSE 4
          END
          FOR UPDATE",
    )
    .bind(request.wallet_id)
    .fetch_all(&mut *tx)
    .await?;
    if balances.len() != 3 {
        return Err(WalletTransactionError::LedgerAccountNotFound);
    }

    let held: Vec<(String, i64)> = sqlx::query_as(
        "SELECT allocation.bucket, COALESCE(sum(allocation.amount), 0)::bigint
           FROM wallet_purchase_reservation_buckets AS allocation
           JOIN wallet_purchase_reservations AS reservation
             ON reservation.id = allocation.reservation_id
          WHERE reservation.wallet_id = $1
            AND reservation.status = 'pending'
            AND reservation.expires_at > now()
          GROUP BY allocation.bucket",
    )
    .bind(request.wallet_id)
    .fetch_all(&mut *tx)
    .await?;
    let mut available_balances = balances;
    for (bucket, reserved) in held {
        let Some((_, _, balance)) = available_balances
            .iter_mut()
            .find(|(candidate, _, _)| candidate == &bucket)
        else {
            return Err(WalletTransactionError::LedgerAccountNotFound);
        };
        *balance = balance
            .checked_sub(reserved)
            .ok_or(WalletTransactionError::InsufficientFunds)?;
        if *balance < 0 {
            return Err(WalletTransactionError::InsufficientFunds);
        }
    }
    let consumed = allocate_purchase_amount(request.amount, &available_balances)?;

    let redemption_account_id: Uuid =
        sqlx::query_scalar("SELECT id FROM ledger_accounts WHERE code = 'SYS_MPT_REDEMPTION'")
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(WalletTransactionError::LedgerAccountNotFound)?;

    let transaction_id: Uuid = sqlx::query_scalar(
        "INSERT INTO ledger_transactions
            (idempotency_key, idempotency_scope, request_hash, transaction_type, description)
         VALUES ($1, $2, $3, 'purchase', $4)
         RETURNING id",
    )
    .bind(request.idempotency_key.trim())
    .bind(request.idempotency_scope.trim())
    .bind(&request_hash)
    .bind(request.description.trim())
    .fetch_one(&mut *tx)
    .await?;

    for (_, account_id, amount) in &consumed {
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, account_id, amount)
             VALUES ($1, $2, $3)",
        )
        .bind(transaction_id)
        .bind(account_id)
        .bind(amount)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO ledger_postings (transaction_id, account_id, amount)
         VALUES ($1, $2, $3)",
    )
    .bind(transaction_id)
    .bind(redemption_account_id)
    .bind(-request.amount)
    .execute(&mut *tx)
    .await?;

    for (bucket, _, amount) in &consumed {
        sqlx::query(
            "UPDATE wallet_balances
                SET balance = balance - $3, updated_at = now()
              WHERE wallet_id = $1 AND bucket = $2",
        )
        .bind(request.wallet_id)
        .bind(*bucket)
        .bind(amount)
        .execute(&mut *tx)
        .await?;
    }

    let mut receipt = WalletPurchaseReceipt {
        transaction_id,
        wallet_id: request.wallet_id,
        amount: request.amount,
        promotional_spent: 0,
        earned_spent: 0,
        purchased_spent: 0,
        replayed: false,
    };
    for (bucket, _, amount) in consumed {
        match bucket {
            "promotional" => receipt.promotional_spent = amount,
            "earned" => receipt.earned_spent = amount,
            "purchased" => receipt.purchased_spent = amount,
            _ => return Err(WalletTransactionError::LedgerAccountNotFound),
        }
    }

    tx.commit().await?;
    Ok(receipt)
}

fn allocate_purchase_amount(
    amount: i64,
    balances: &[(String, Uuid, i64)],
) -> Result<Vec<(&'static str, Uuid, i64)>, WalletTransactionError> {
    let available = balances
        .iter()
        .try_fold(0_i128, |total, (_, _, balance)| {
            total.checked_add(i128::from(*balance))
        })
        .ok_or(WalletTransactionError::InsufficientFunds)?;
    if available < i128::from(amount) {
        return Err(WalletTransactionError::InsufficientFunds);
    }

    let mut remaining = amount;
    let mut consumed = Vec::with_capacity(3);
    for bucket in ["promotional", "earned", "purchased"] {
        let (_, account_id, balance) = balances
            .iter()
            .find(|(candidate, _, _)| candidate.as_str() == bucket)
            .ok_or(WalletTransactionError::LedgerAccountNotFound)?;
        let spent = remaining.min(*balance);
        if spent > 0 {
            consumed.push((bucket, *account_id, spent));
            remaining -= spent;
        }
    }
    if remaining != 0 {
        return Err(WalletTransactionError::InsufficientFunds);
    }
    Ok(consumed)
}

fn validate_request(request: &ApplyWalletTransaction) -> Result<(), WalletTransactionError> {
    if request.amount <= 0 {
        return Err(WalletTransactionError::InvalidAmount);
    }

    if request.transaction_type.trim().is_empty()
        || request.description.trim().is_empty()
        || request.idempotency_scope.trim().is_empty()
        || request.idempotency_key.trim().is_empty()
    {
        return Err(WalletTransactionError::InvalidRequest);
    }

    Ok(())
}

async fn request_hash(
    tx: &mut Transaction<'_, Postgres>,
    request: &ApplyWalletTransaction,
) -> Result<Vec<u8>, WalletTransactionError> {
    let hash: Vec<u8> = sqlx::query_scalar(
        "SELECT digest(
            convert_to(
                jsonb_build_array($1::text, $2, $3, $4, $5, $6, $7)::text,
                'UTF8'
            ),
            'sha256'
        )",
    )
    .bind(request.wallet_id)
    .bind(request.bucket.as_str())
    .bind(request.direction.as_str())
    .bind(request.amount)
    .bind(&request.transaction_type)
    .bind(&request.description)
    .bind(request.idempotency_scope.trim())
    .fetch_one(&mut **tx)
    .await?;

    Ok(hash)
}

fn receipt(
    request: &ApplyWalletTransaction,
    transaction_id: Uuid,
    replayed: bool,
) -> WalletTransactionReceipt {
    WalletTransactionReceipt {
        transaction_id,
        wallet_id: request.wallet_id,
        bucket: request.bucket,
        direction: request.direction,
        amount: request.amount,
        replayed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purchase_consumes_promotional_then_earned_then_purchased() {
        let promotional = Uuid::new_v4();
        let earned = Uuid::new_v4();
        let purchased = Uuid::new_v4();
        let balances = vec![
            ("purchased".to_owned(), purchased, 300),
            ("earned".to_owned(), earned, 80),
            ("promotional".to_owned(), promotional, 70),
        ];

        let consumed = allocate_purchase_amount(250, &balances)
            .expect("combined wallet balance covers purchase");

        assert_eq!(
            consumed,
            vec![
                ("promotional", promotional, 70),
                ("earned", earned, 80),
                ("purchased", purchased, 100),
            ]
        );
        assert!(matches!(
            allocate_purchase_amount(451, &balances),
            Err(WalletTransactionError::InsufficientFunds)
        ));
    }

    #[tokio::test]
    async fn movements_are_atomic_idempotent_and_cannot_overdraw_a_bucket() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };

        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect to integration database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("transaction-test-{}", &suffix[..8]);
        let external_id = format!("transaction-user-{suffix}");
        let provisioned =
            crate::identity::register_verified_identity(&pool, &platform, &external_id)
                .await
                .expect("provision test wallet");

        let unfunded_earned_credit = ApplyWalletTransaction {
            wallet_id: provisioned.wallet_id,
            bucket: WalletBucket::Earned,
            direction: WalletTransactionDirection::Credit,
            amount: 1,
            transaction_type: "test_reward".to_owned(),
            description: "Must use funded Rewards service".to_owned(),
            idempotency_scope: format!("transaction-test-{suffix}"),
            idempotency_key: format!("unfunded-earned-{suffix}"),
        };
        assert!(matches!(
            apply_wallet_transaction(&pool, unfunded_earned_credit).await,
            Err(WalletTransactionError::EarnedCreditRequiresRewardAllocation)
        ));

        let make_request = |direction, amount, key: String| ApplyWalletTransaction {
            wallet_id: provisioned.wallet_id,
            bucket: WalletBucket::Purchased,
            direction,
            amount,
            transaction_type: "test_adjustment".to_owned(),
            description: "Transaction service integration test".to_owned(),
            idempotency_scope: format!("transaction-test-{suffix}"),
            idempotency_key: key,
        };

        let credit = make_request(
            WalletTransactionDirection::Credit,
            100,
            format!("credit-{suffix}"),
        );
        let first = apply_wallet_transaction(&pool, credit.clone())
            .await
            .expect("credit wallet");
        assert!(!first.replayed);

        let replay = apply_wallet_transaction(&pool, credit)
            .await
            .expect("replay identical credit");
        assert!(replay.replayed);
        assert_eq!(replay.transaction_id, first.transaction_id);

        let changed_request = make_request(
            WalletTransactionDirection::Credit,
            101,
            format!("credit-{suffix}"),
        );
        let conflict = apply_wallet_transaction(&pool, changed_request).await;
        assert!(matches!(
            conflict,
            Err(WalletTransactionError::IdempotencyConflict)
        ));

        let debit = make_request(
            WalletTransactionDirection::Debit,
            40,
            format!("debit-{suffix}"),
        );
        apply_wallet_transaction(&pool, debit)
            .await
            .expect("debit wallet");

        let overdraft = make_request(
            WalletTransactionDirection::Debit,
            61,
            format!("overdraft-{suffix}"),
        );
        let insufficient = apply_wallet_transaction(&pool, overdraft).await;
        assert!(matches!(
            insufficient,
            Err(WalletTransactionError::InsufficientFunds)
        ));

        // Two concurrent submissions with the same scoped key must commit
        // exactly one movement and return the same transaction receipt.
        let concurrent_request = make_request(
            WalletTransactionDirection::Credit,
            25,
            format!("concurrent-credit-{suffix}"),
        );
        let pool_a = pool.clone();
        let request_a = concurrent_request.clone();
        let first_attempt =
            tokio::spawn(async move { apply_wallet_transaction(&pool_a, request_a).await });
        let pool_b = pool.clone();
        let request_b = concurrent_request;
        let second_attempt =
            tokio::spawn(async move { apply_wallet_transaction(&pool_b, request_b).await });

        let first_attempt = first_attempt
            .await
            .expect("first concurrent task must not panic")
            .expect("first concurrent movement");
        let second_attempt = second_attempt
            .await
            .expect("second concurrent task must not panic")
            .expect("second concurrent movement");
        assert_ne!(first_attempt.replayed, second_attempt.replayed);
        assert_eq!(first_attempt.transaction_id, second_attempt.transaction_id);

        // Reconcile the wallet's projection against its authoritative ledger
        // postings for the exact liability account.
        let (account_id, projected_balance): (Uuid, i64) = sqlx::query_as(
            "SELECT account_id, balance
               FROM wallet_balances
              WHERE wallet_id = $1 AND bucket = 'purchased'",
        )
        .bind(provisioned.wallet_id)
        .fetch_one(&pool)
        .await
        .expect("read purchased projection");

        let ledger_balance: i64 = sqlx::query_scalar(
            "SELECT -COALESCE(sum(amount), 0)::bigint
               FROM ledger_postings
              WHERE account_id = $1",
        )
        .bind(account_id)
        .fetch_one(&pool)
        .await
        .expect("sum purchased ledger postings");
        assert_eq!(ledger_balance, projected_balance);
        assert_eq!(projected_balance, 85);

        let concurrent_transaction_postings: (i64, i64) = sqlx::query_as(
            "SELECT count(*)::bigint, COALESCE(sum(amount), 0)::bigint
               FROM ledger_postings
              WHERE transaction_id = $1",
        )
        .bind(first_attempt.transaction_id)
        .fetch_one(&pool)
        .await
        .expect("inspect concurrent ledger transaction");
        assert_eq!(concurrent_transaction_postings, (2, 0));

        // A frozen wallet must reject both credits and debits without changing
        // its projection or appending ledger entries.
        sqlx::query("UPDATE wallets SET status = 'frozen' WHERE id = $1")
            .bind(provisioned.wallet_id)
            .execute(&pool)
            .await
            .expect("freeze wallet");

        for (direction, key) in [
            (
                WalletTransactionDirection::Credit,
                format!("frozen-credit-{suffix}"),
            ),
            (
                WalletTransactionDirection::Debit,
                format!("frozen-debit-{suffix}"),
            ),
        ] {
            let frozen_result =
                apply_wallet_transaction(&pool, make_request(direction, 1, key)).await;
            assert!(matches!(
                frozen_result,
                Err(WalletTransactionError::WalletInactive)
            ));
        }

        let frozen_balance: i64 = sqlx::query_scalar(
            "SELECT balance FROM wallet_balances WHERE wallet_id = $1 AND bucket = 'purchased'",
        )
        .bind(provisioned.wallet_id)
        .fetch_one(&pool)
        .await
        .expect("read frozen wallet balance");
        assert_eq!(frozen_balance, 85);

        sqlx::query("UPDATE wallets SET status = 'active' WHERE id = $1")
            .bind(provisioned.wallet_id)
            .execute(&pool)
            .await
            .expect("reactivate wallet for owner-status test");

        // BIGINT overflow must roll back the transaction and leave both the
        // projection and immutable ledger unchanged.
        let overflow_platform = format!("overflow-{}", &suffix[..8]);
        let overflow_external_id = format!("overflow-user-{suffix}");
        let overflow_wallet = crate::identity::register_verified_identity(
            &pool,
            &overflow_platform,
            &overflow_external_id,
        )
        .await
        .expect("provision overflow test wallet");
        let overflow_scope = format!("overflow-test-{suffix}");
        let max_credit = ApplyWalletTransaction {
            wallet_id: overflow_wallet.wallet_id,
            bucket: WalletBucket::Purchased,
            direction: WalletTransactionDirection::Credit,
            amount: i64::MAX,
            transaction_type: "test_adjustment".to_owned(),
            description: "Maximum supported BIGINT balance".to_owned(),
            idempotency_scope: overflow_scope.clone(),
            idempotency_key: format!("max-credit-{suffix}"),
        };
        apply_wallet_transaction(&pool, max_credit)
            .await
            .expect("credit maximum BIGINT amount");

        let overflow_attempt = ApplyWalletTransaction {
            wallet_id: overflow_wallet.wallet_id,
            bucket: WalletBucket::Purchased,
            direction: WalletTransactionDirection::Credit,
            amount: 1,
            transaction_type: "test_adjustment".to_owned(),
            description: "Must overflow BIGINT".to_owned(),
            idempotency_scope: overflow_scope.clone(),
            idempotency_key: format!("overflow-credit-{suffix}"),
        };
        let overflow_result = apply_wallet_transaction(&pool, overflow_attempt).await;
        assert!(matches!(
            overflow_result,
            Err(WalletTransactionError::Database(ref error))
                if error.as_database_error()
                    .and_then(|database_error| database_error.code())
                    .as_deref() == Some("22003")
        ));

        let overflow_balance: i64 = sqlx::query_scalar(
            "SELECT balance FROM wallet_balances WHERE wallet_id = $1 AND bucket = 'purchased'",
        )
        .bind(overflow_wallet.wallet_id)
        .fetch_one(&pool)
        .await
        .expect("read balance after rejected overflow");
        assert_eq!(overflow_balance, i64::MAX);

        let overflow_transaction_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM ledger_transactions
              WHERE idempotency_scope = $1 AND idempotency_key = $2",
        )
        .bind(&overflow_scope)
        .bind(format!("overflow-credit-{suffix}"))
        .fetch_one(&pool)
        .await
        .expect("verify overflow transaction was rolled back");
        assert_eq!(overflow_transaction_count, 0);

        sqlx::query("UPDATE users SET status = 'suspended' WHERE id = $1")
            .bind(provisioned.user_id)
            .execute(&pool)
            .await
            .expect("suspend wallet owner");

        let suspended_credit = make_request(
            WalletTransactionDirection::Credit,
            10,
            format!("suspended-{suffix}"),
        );
        let unavailable = apply_wallet_transaction(&pool, suspended_credit).await;
        assert!(matches!(
            unavailable,
            Err(WalletTransactionError::UserUnavailable)
        ));

        let balance: i64 = sqlx::query_scalar(
            "SELECT balance FROM wallet_balances WHERE wallet_id = $1 AND bucket = 'purchased'",
        )
        .bind(provisioned.wallet_id)
        .fetch_one(&pool)
        .await
        .expect("read final purchased balance");
        assert_eq!(balance, 85);

        pool.close().await;
    }
}
