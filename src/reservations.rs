use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

const RESERVATION_TTL_SECONDS: i64 = 120;

#[derive(Debug, Clone)]
pub struct ReserveWalletPurchase {
    pub wallet_id: Uuid,
    pub integration_id: Uuid,
    pub amount: i64,
    pub description: String,
    pub idempotency_scope: String,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurchaseReservationReceipt {
    pub reservation_id: Uuid,
    pub wallet_id: Uuid,
    pub amount: i64,
    pub promotional_reserved: i64,
    pub earned_reserved: i64,
    pub purchased_reserved: i64,
    pub status: String,
    pub expires_at: DateTime<Utc>,
    pub transaction_id: Option<Uuid>,
    pub replayed: bool,
}

#[derive(Debug, Error)]
pub enum PurchaseReservationError {
    #[error("amount must be greater than zero")]
    InvalidAmount,
    #[error("description, idempotency scope and key are required")]
    InvalidRequest,
    #[error("wallet does not exist")]
    WalletNotFound,
    #[error("wallet is not active")]
    WalletInactive,
    #[error("wallet owner is not active")]
    UserUnavailable,
    #[error("wallet has insufficient available funds")]
    InsufficientFunds,
    #[error("idempotency key was already used for a different request")]
    IdempotencyConflict,
    #[error("purchase reservation was not found")]
    ReservationNotFound,
    #[error("purchase reservation is no longer pending")]
    ReservationNotPending,
    #[error("purchase reservation has expired")]
    ReservationExpired,
    #[error("required ledger account was not found")]
    LedgerAccountNotFound,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

pub async fn reserve_wallet_purchase(
    pool: &PgPool,
    request: ReserveWalletPurchase,
) -> Result<PurchaseReservationReceipt, PurchaseReservationError> {
    if request.amount <= 0 {
        return Err(PurchaseReservationError::InvalidAmount);
    }
    if request.description.trim().is_empty()
        || request.idempotency_scope.trim().is_empty()
        || request.idempotency_key.trim().is_empty()
    {
        return Err(PurchaseReservationError::InvalidRequest);
    }

    let mut tx = pool.begin().await?;
    let request_hash: Vec<u8> = sqlx::query_scalar(
        "SELECT digest(convert_to(jsonb_build_array($1::text, $2, $3, $4::text)::text, 'UTF8'), 'sha256')",
    )
    .bind(request.wallet_id)
    .bind(request.integration_id)
    .bind(request.amount)
    .bind(request.description.trim())
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(jsonb_build_array($1, $2)::text, 0))",
    )
    .bind(request.idempotency_scope.trim())
    .bind(request.idempotency_key.trim())
    .execute(&mut *tx)
    .await?;

    if let Some((reservation_id, stored_hash)) = sqlx::query_as::<_, (Uuid, Vec<u8>)>(
        "SELECT id, request_hash FROM wallet_purchase_reservations
          WHERE idempotency_scope = $1 AND idempotency_key = $2",
    )
    .bind(request.idempotency_scope.trim())
    .bind(request.idempotency_key.trim())
    .fetch_optional(&mut *tx)
    .await?
    {
        if stored_hash != request_hash {
            return Err(PurchaseReservationError::IdempotencyConflict);
        }
        let receipt = load_reservation_receipt(&mut tx, reservation_id, true).await?;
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
        wallet_status.ok_or(PurchaseReservationError::WalletNotFound)?;
    if wallet_status != "active" {
        return Err(PurchaseReservationError::WalletInactive);
    }
    if user_status != "active" {
        return Err(PurchaseReservationError::UserUnavailable);
    }

    sqlx::query(
        "UPDATE wallet_purchase_reservations
            SET status = 'expired', terminal_at = now(), updated_at = now()
          WHERE wallet_id = $1 AND status = 'pending' AND expires_at <= now()",
    )
    .bind(request.wallet_id)
    .execute(&mut *tx)
    .await?;

    let balances: Vec<(String, Uuid, i64)> = sqlx::query_as(
        "SELECT bucket, account_id, balance
           FROM wallet_balances
          WHERE wallet_id = $1
          ORDER BY CASE bucket WHEN 'promotional' THEN 1 WHEN 'earned' THEN 2 WHEN 'purchased' THEN 3 ELSE 4 END
          FOR UPDATE",
    )
    .bind(request.wallet_id)
    .fetch_all(&mut *tx)
    .await?;
    if balances.len() != 3 {
        return Err(PurchaseReservationError::LedgerAccountNotFound);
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
    let mut available = balances;
    for (bucket, amount) in held {
        let Some((_, _, balance)) = available
            .iter_mut()
            .find(|(candidate, _, _)| candidate == &bucket)
        else {
            return Err(PurchaseReservationError::LedgerAccountNotFound);
        };
        *balance = balance
            .checked_sub(amount)
            .ok_or(PurchaseReservationError::InsufficientFunds)?;
        if *balance < 0 {
            return Err(PurchaseReservationError::InsufficientFunds);
        }
    }

    let allocation = allocate(request.amount, &available)?;
    let expires_at = Utc::now() + Duration::seconds(RESERVATION_TTL_SECONDS);
    let reservation_id: Uuid = sqlx::query_scalar(
        "INSERT INTO wallet_purchase_reservations
            (wallet_id, integration_id, idempotency_scope, idempotency_key,
             request_hash, amount, description, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         RETURNING id",
    )
    .bind(request.wallet_id)
    .bind(request.integration_id)
    .bind(request.idempotency_scope.trim())
    .bind(request.idempotency_key.trim())
    .bind(request_hash)
    .bind(request.amount)
    .bind(request.description.trim())
    .bind(expires_at)
    .fetch_one(&mut *tx)
    .await?;

    for (bucket, account_id, amount) in allocation {
        sqlx::query(
            "INSERT INTO wallet_purchase_reservation_buckets
                (reservation_id, wallet_id, bucket, account_id, amount)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(reservation_id)
        .bind(request.wallet_id)
        .bind(bucket)
        .bind(account_id)
        .bind(amount)
        .execute(&mut *tx)
        .await?;
    }

    let receipt = load_reservation_receipt(&mut tx, reservation_id, false).await?;
    tx.commit().await?;
    Ok(receipt)
}

pub async fn complete_wallet_purchase_reservation(
    pool: &PgPool,
    integration_id: Uuid,
    reservation_id: Uuid,
) -> Result<PurchaseReservationReceipt, PurchaseReservationError> {
    let mut tx = pool.begin().await?;
    let wallet_id: Uuid = sqlx::query_scalar(
        "SELECT wallet_id FROM wallet_purchase_reservations
          WHERE id = $1 AND integration_id = $2",
    )
    .bind(reservation_id)
    .bind(integration_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PurchaseReservationError::ReservationNotFound)?;

    sqlx::query("SELECT id FROM wallets WHERE id = $1 FOR UPDATE")
        .bind(wallet_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(PurchaseReservationError::WalletNotFound)?;

    let (amount, description, status, expires_at, existing_transaction): (
        i64,
        String,
        String,
        DateTime<Utc>,
        Option<Uuid>,
    ) = sqlx::query_as(
        "SELECT amount, description, status, expires_at, ledger_transaction_id
           FROM wallet_purchase_reservations
          WHERE id = $1 AND integration_id = $2
          FOR UPDATE",
    )
    .bind(reservation_id)
    .bind(integration_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PurchaseReservationError::ReservationNotFound)?;

    if status == "committed" {
        let receipt = load_reservation_receipt(&mut tx, reservation_id, true).await?;
        tx.commit().await?;
        return Ok(receipt);
    }
    if status != "pending" {
        return Err(PurchaseReservationError::ReservationNotPending);
    }
    if expires_at <= Utc::now() {
        sqlx::query(
            "UPDATE wallet_purchase_reservations
                SET status = 'expired', terminal_at = now(), updated_at = now()
              WHERE id = $1",
        )
        .bind(reservation_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Err(PurchaseReservationError::ReservationExpired);
    }
    if existing_transaction.is_some() {
        return Err(PurchaseReservationError::ReservationNotPending);
    }

    let wallet_status: Option<(String, String)> = sqlx::query_as(
        "SELECT wallet.status, owner.status
           FROM wallets AS wallet
           JOIN users AS owner ON owner.id = wallet.user_id
          WHERE wallet.id = $1
          FOR UPDATE OF wallet, owner",
    )
    .bind(wallet_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (wallet_status, user_status) =
        wallet_status.ok_or(PurchaseReservationError::WalletNotFound)?;
    if wallet_status != "active" {
        return Err(PurchaseReservationError::WalletInactive);
    }
    if user_status != "active" {
        return Err(PurchaseReservationError::UserUnavailable);
    }

    let allocations: Vec<(String, Uuid, i64)> = sqlx::query_as(
        "SELECT bucket, account_id, amount
           FROM wallet_purchase_reservation_buckets
          WHERE reservation_id = $1
          ORDER BY CASE bucket WHEN 'promotional' THEN 1 WHEN 'earned' THEN 2 WHEN 'purchased' THEN 3 ELSE 4 END",
    )
    .bind(reservation_id)
    .fetch_all(&mut *tx)
    .await?;
    let allocation_total: i128 = allocations
        .iter()
        .map(|(_, _, amount)| i128::from(*amount))
        .sum();
    if allocation_total != i128::from(amount) {
        return Err(PurchaseReservationError::LedgerAccountNotFound);
    }

    let request_hash: Vec<u8> = sqlx::query_scalar(
        "SELECT digest(convert_to(jsonb_build_array($1::text, $2, $3, $4)::text, 'UTF8'), 'sha256')",
    )
    .bind(reservation_id)
    .bind(amount)
    .bind(&description)
    .bind(integration_id)
    .fetch_one(&mut *tx)
    .await?;
    let idempotency_scope = format!("purchase-reservation:{reservation_id}");
    let idempotency_key = "complete";

    let redemption_account_id: Uuid =
        sqlx::query_scalar("SELECT id FROM ledger_accounts WHERE code = 'SYS_MPT_REDEMPTION'")
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(PurchaseReservationError::LedgerAccountNotFound)?;

    let transaction_id: Uuid = sqlx::query_scalar(
        "INSERT INTO ledger_transactions
            (idempotency_key, idempotency_scope, request_hash, transaction_type, description)
         VALUES ($1, $2, $3, 'purchase', $4)
         RETURNING id",
    )
    .bind(idempotency_key)
    .bind(&idempotency_scope)
    .bind(&request_hash)
    .bind(&description)
    .fetch_one(&mut *tx)
    .await?;

    for (_, account_id, spent) in &allocations {
        sqlx::query(
            "INSERT INTO ledger_postings (transaction_id, account_id, amount)
             VALUES ($1, $2, $3)",
        )
        .bind(transaction_id)
        .bind(account_id)
        .bind(spent)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO ledger_postings (transaction_id, account_id, amount)
         VALUES ($1, $2, $3)",
    )
    .bind(transaction_id)
    .bind(redemption_account_id)
    .bind(-amount)
    .execute(&mut *tx)
    .await?;

    for (bucket, _, spent) in &allocations {
        sqlx::query(
            "UPDATE wallet_balances
                SET balance = balance - $3, updated_at = now()
              WHERE wallet_id = $1 AND bucket = $2",
        )
        .bind(wallet_id)
        .bind(bucket)
        .bind(spent)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query(
        "UPDATE wallet_purchase_reservations
            SET status = 'committed', ledger_transaction_id = $2,
                terminal_at = now(), updated_at = now()
          WHERE id = $1",
    )
    .bind(reservation_id)
    .bind(transaction_id)
    .execute(&mut *tx)
    .await?;

    let receipt = load_reservation_receipt(&mut tx, reservation_id, false).await?;
    tx.commit().await?;
    Ok(receipt)
}

pub async fn release_wallet_purchase_reservation(
    pool: &PgPool,
    integration_id: Uuid,
    reservation_id: Uuid,
) -> Result<PurchaseReservationReceipt, PurchaseReservationError> {
    let mut tx = pool.begin().await?;
    let wallet_id: Uuid = sqlx::query_scalar(
        "SELECT wallet_id FROM wallet_purchase_reservations
          WHERE id = $1 AND integration_id = $2",
    )
    .bind(reservation_id)
    .bind(integration_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PurchaseReservationError::ReservationNotFound)?;

    sqlx::query("SELECT id FROM wallets WHERE id = $1 FOR UPDATE")
        .bind(wallet_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(PurchaseReservationError::WalletNotFound)?;

    let (status, expires_at): (String, DateTime<Utc>) = sqlx::query_as(
        "SELECT status, expires_at FROM wallet_purchase_reservations
          WHERE id = $1 AND integration_id = $2 FOR UPDATE",
    )
    .bind(reservation_id)
    .bind(integration_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PurchaseReservationError::ReservationNotFound)?;

    if status == "pending" {
        let terminal_status = if expires_at <= Utc::now() {
            "expired"
        } else {
            "released"
        };
        sqlx::query(
            "UPDATE wallet_purchase_reservations
                SET status = $2, terminal_at = now(), updated_at = now()
              WHERE id = $1",
        )
        .bind(reservation_id)
        .bind(terminal_status)
        .execute(&mut *tx)
        .await?;
    }

    let receipt = load_reservation_receipt(&mut tx, reservation_id, status != "pending").await?;
    tx.commit().await?;
    Ok(receipt)
}

pub async fn expire_wallet_purchase_reservations(
    pool: &PgPool,
    batch_size: i64,
) -> Result<u64, PurchaseReservationError> {
    let result = sqlx::query(
        "WITH expired AS (
            SELECT id
              FROM wallet_purchase_reservations
             WHERE status = 'pending' AND expires_at <= now()
             ORDER BY expires_at, id
             LIMIT $1
             FOR UPDATE SKIP LOCKED
         )
         UPDATE wallet_purchase_reservations AS reservation
            SET status = 'expired', terminal_at = now(), updated_at = now()
           FROM expired
          WHERE reservation.id = expired.id",
    )
    .bind(batch_size.clamp(1, 1000))
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

async fn load_reservation_receipt(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    reservation_id: Uuid,
    replayed: bool,
) -> Result<PurchaseReservationReceipt, PurchaseReservationError> {
    let (wallet_id, amount, status, expires_at, transaction_id): (
        Uuid,
        i64,
        String,
        DateTime<Utc>,
        Option<Uuid>,
    ) = sqlx::query_as(
        "SELECT wallet_id, amount, status, expires_at, ledger_transaction_id
           FROM wallet_purchase_reservations WHERE id = $1",
    )
    .bind(reservation_id)
    .fetch_one(&mut **tx)
    .await?;
    let allocations: Vec<(String, i64)> = sqlx::query_as(
        "SELECT bucket, amount FROM wallet_purchase_reservation_buckets
          WHERE reservation_id = $1",
    )
    .bind(reservation_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut receipt = PurchaseReservationReceipt {
        reservation_id,
        wallet_id,
        amount,
        promotional_reserved: 0,
        earned_reserved: 0,
        purchased_reserved: 0,
        status,
        expires_at,
        transaction_id,
        replayed,
    };
    for (bucket, amount) in allocations {
        match bucket.as_str() {
            "promotional" => receipt.promotional_reserved = amount,
            "earned" => receipt.earned_reserved = amount,
            "purchased" => receipt.purchased_reserved = amount,
            _ => return Err(PurchaseReservationError::LedgerAccountNotFound),
        }
    }
    Ok(receipt)
}

fn allocate(
    amount: i64,
    balances: &[(String, Uuid, i64)],
) -> Result<Vec<(&'static str, Uuid, i64)>, PurchaseReservationError> {
    let available = balances
        .iter()
        .try_fold(0_i128, |total, (_, _, balance)| {
            total.checked_add(i128::from(*balance))
        })
        .ok_or(PurchaseReservationError::InsufficientFunds)?;
    if available < i128::from(amount) {
        return Err(PurchaseReservationError::InsufficientFunds);
    }
    let mut remaining = amount;
    let mut allocation = Vec::with_capacity(3);
    for bucket in ["promotional", "earned", "purchased"] {
        let (_, account_id, balance) = balances
            .iter()
            .find(|(candidate, _, _)| candidate.as_str() == bucket)
            .ok_or(PurchaseReservationError::LedgerAccountNotFound)?;
        let reserved = remaining.min(*balance);
        if reserved > 0 {
            allocation.push((bucket, *account_id, reserved));
            remaining -= reserved;
        }
    }
    if remaining != 0 {
        return Err(PurchaseReservationError::InsufficientFunds);
    }
    Ok(allocation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::register_verified_identity;
    use crate::integrations::{CreateIntegration, IntegrationScope, create_integration};
    use crate::transactions::{
        ApplyWalletTransaction, WalletBucket, WalletTransactionDirection, WalletTransactionError,
        apply_wallet_transaction,
    };

    #[tokio::test]
    async fn reservation_holds_funds_until_commit_or_release_and_replays_safely() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("reserve-{}", &suffix[..8]);
        let external_user_id = format!("reserve-user-{suffix}");
        let wallet = register_verified_identity(&pool, &platform, &external_user_id)
            .await
            .expect("register reservation wallet");
        let integration = create_integration(
            &pool,
            CreateIntegration {
                name: "Reservation test integration".to_owned(),
                platform,
                scopes: vec![IntegrationScope::WalletWrite],
                expires_at: None,
            },
        )
        .await
        .expect("create reservation integration");

        apply_wallet_transaction(
            &pool,
            ApplyWalletTransaction {
                wallet_id: wallet.wallet_id,
                bucket: WalletBucket::Purchased,
                direction: WalletTransactionDirection::Credit,
                amount: 100,
                transaction_type: "test_credit".to_owned(),
                description: "Fund reservation test".to_owned(),
                idempotency_scope: format!("reservation-test-{suffix}"),
                idempotency_key: format!("credit-{suffix}"),
            },
        )
        .await
        .expect("fund reservation wallet");

        let request = ReserveWalletPurchase {
            wallet_id: wallet.wallet_id,
            integration_id: integration.integration_id,
            amount: 80,
            description: "Reserve game purchase".to_owned(),
            idempotency_scope: format!("integration:{}", integration.integration_id),
            idempotency_key: format!("reserve-{suffix}"),
        };
        let reservation = reserve_wallet_purchase(&pool, request.clone())
            .await
            .expect("reserve purchase balance");
        assert_eq!(reservation.status, "pending");
        assert_eq!(reservation.purchased_reserved, 80);
        let ttl = reservation.expires_at - Utc::now();
        assert!(ttl <= Duration::seconds(120));
        assert!(ttl > Duration::seconds(119));

        let replay = reserve_wallet_purchase(&pool, request.clone())
            .await
            .expect("replay reservation");
        assert!(replay.replayed);
        assert_eq!(replay.reservation_id, reservation.reservation_id);

        let blocked_debit = apply_wallet_transaction(
            &pool,
            ApplyWalletTransaction {
                wallet_id: wallet.wallet_id,
                bucket: WalletBucket::Purchased,
                direction: WalletTransactionDirection::Debit,
                amount: 21,
                transaction_type: "test_debit".to_owned(),
                description: "Must not consume held funds".to_owned(),
                idempotency_scope: format!("reservation-test-{suffix}"),
                idempotency_key: format!("blocked-debit-{suffix}"),
            },
        )
        .await;
        assert!(matches!(
            blocked_debit,
            Err(WalletTransactionError::InsufficientFunds)
        ));

        let completed = complete_wallet_purchase_reservation(
            &pool,
            integration.integration_id,
            reservation.reservation_id,
        )
        .await
        .expect("complete reserved purchase");
        assert_eq!(completed.status, "committed");
        assert!(completed.transaction_id.is_some());
        let completed_replay = complete_wallet_purchase_reservation(
            &pool,
            integration.integration_id,
            reservation.reservation_id,
        )
        .await
        .expect("replay completed purchase");
        assert!(completed_replay.replayed);
        assert_eq!(completed_replay.transaction_id, completed.transaction_id);

        let remaining: i64 = sqlx::query_scalar(
            "SELECT balance FROM wallet_balances WHERE wallet_id = $1 AND bucket = 'purchased'",
        )
        .bind(wallet.wallet_id)
        .fetch_one(&pool)
        .await
        .expect("read balance after reservation commit");
        assert_eq!(remaining, 20);

        let cancel_request = ReserveWalletPurchase {
            amount: 20,
            idempotency_key: format!("cancel-{suffix}"),
            ..request
        };
        let cancelled = reserve_wallet_purchase(&pool, cancel_request)
            .await
            .expect("reserve balance for cancellation");
        let released = release_wallet_purchase_reservation(
            &pool,
            integration.integration_id,
            cancelled.reservation_id,
        )
        .await
        .expect("release purchase reservation");
        assert_eq!(released.status, "released");

        let final_debit = apply_wallet_transaction(
            &pool,
            ApplyWalletTransaction {
                wallet_id: wallet.wallet_id,
                bucket: WalletBucket::Purchased,
                direction: WalletTransactionDirection::Debit,
                amount: 20,
                transaction_type: "test_debit".to_owned(),
                description: "Spend released reservation".to_owned(),
                idempotency_scope: format!("reservation-test-{suffix}"),
                idempotency_key: format!("final-debit-{suffix}"),
            },
        )
        .await
        .expect("spend released balance");
        assert!(!final_debit.replayed);

        pool.close().await;
    }
}
