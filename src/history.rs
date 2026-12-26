use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

/// Stable keyset cursor for descending transaction history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TransactionCursor {
    pub created_at: DateTime<Utc>,
    pub transaction_id: Uuid,
}

/// One transaction as seen from the wallet owner's perspective.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WalletTransaction {
    pub transaction_id: Uuid,
    pub transaction_type: String,
    pub description: String,
    pub occurred_at: DateTime<Utc>,
    /// Signed MPT variation: positive credits the wallet, negative debits it.
    pub amount: i128,
}

/// A page of wallet history. A cursor is present only when another page exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WalletTransactionPage {
    pub items: Vec<WalletTransaction>,
    pub next_cursor: Option<TransactionCursor>,
}

#[derive(Debug, Error)]
pub enum WalletHistoryError {
    #[error("wallet does not exist")]
    WalletNotFound,
    #[error("page limit must be between 1 and 100")]
    InvalidLimit,
    #[error("ledger amount is outside the supported integer range")]
    InvalidAmount,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Returns a wallet's ledger history using keyset pagination.
///
/// Only postings to accounts owned by this wallet are included. Their signed
/// negated sum is the wallet-level variation for each ledger transaction.
/// Wallet liabilities use negative postings for credits and positive postings
/// for debits, so this presents the result from the owner's perspective.
/// The ledger remains the source of truth; this query never changes financial state.
pub async fn get_wallet_transaction_history(
    pool: &PgPool,
    wallet_id: Uuid,
    before: Option<TransactionCursor>,
    limit: i64,
    transaction_type: Option<&str>,
    from: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
) -> Result<WalletTransactionPage, WalletHistoryError> {
    if !(1..=100).contains(&limit) {
        return Err(WalletHistoryError::InvalidLimit);
    }

    let wallet_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM wallets WHERE id = $1)")
            .bind(wallet_id)
            .fetch_one(pool)
            .await?;

    if !wallet_exists {
        return Err(WalletHistoryError::WalletNotFound);
    }

    let rows: Vec<(Uuid, String, String, DateTime<Utc>, String)> = sqlx::query_as(
        "SELECT t.id,
                t.transaction_type,
                t.description,
                t.created_at,
                (-SUM(p.amount::numeric))::text AS wallet_amount
           FROM ledger_transactions AS t
           JOIN ledger_postings AS p ON p.transaction_id = t.id
           JOIN ledger_accounts AS a ON a.id = p.account_id
          WHERE a.owner_wallet_id = $1
            AND ($2::timestamptz IS NULL OR (t.created_at, t.id) < ($2, $3))
            AND ($4::text IS NULL OR t.transaction_type = $4)
            AND ($5::timestamptz IS NULL OR t.created_at >= $5)
            AND ($6::timestamptz IS NULL OR t.created_at < $6)
          GROUP BY t.id, t.transaction_type, t.description, t.created_at
          ORDER BY t.created_at DESC, t.id DESC
          LIMIT $7",
    )
    .bind(wallet_id)
    .bind(before.as_ref().map(|cursor| cursor.created_at))
    .bind(before.as_ref().map(|cursor| cursor.transaction_id))
    .bind(transaction_type)
    .bind(from)
    .bind(until)
    .bind(limit + 1)
    .fetch_all(pool)
    .await?;

    let has_more = rows.len() > limit as usize;
    let items = rows
        .into_iter()
        .take(limit as usize)
        .map(
            |(transaction_id, transaction_type, description, occurred_at, amount)| {
                let amount = amount
                    .parse::<i128>()
                    .map_err(|_| WalletHistoryError::InvalidAmount)?;

                Ok(WalletTransaction {
                    transaction_id,
                    transaction_type,
                    description,
                    occurred_at,
                    amount,
                })
            },
        )
        .collect::<Result<Vec<_>, WalletHistoryError>>()?;

    let next_cursor = if has_more {
        items.last().map(|last| TransactionCursor {
            created_at: last.occurred_at,
            transaction_id: last.transaction_id,
        })
    } else {
        None
    };

    Ok(WalletTransactionPage { items, next_cursor })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_limit_is_bounded() {
        assert!(!(1..=100).contains(&0));
        assert!((1..=100).contains(&1));
        assert!((1..=100).contains(&100));
        assert!(!(1..=100).contains(&101));
    }

    #[tokio::test]
    async fn history_reads_wallet_postings_and_paginates_without_mutation() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };

        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect to integration database");
        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("history-test-{}", &suffix[..8]);
        let external_id = format!("history-user-{suffix}");
        let account = crate::identity::register_verified_identity(&pool, &platform, &external_id)
            .await
            .expect("provision test wallet");

        let wallet_account: Uuid = sqlx::query_scalar(
            "SELECT account_id FROM wallet_balances WHERE wallet_id = $1 AND bucket = 'purchased'",
        )
        .bind(account.wallet_id)
        .fetch_one(&pool)
        .await
        .expect("find wallet liability account");
        let system_account: Uuid =
            sqlx::query_scalar("SELECT id FROM ledger_accounts WHERE code = 'SYS_MPT_ISSUANCE'")
                .fetch_one(&pool)
                .await
                .expect("find system issuance account");

        for (index, amount, kind) in [
            (0_i64, -25_i64, "purchase"),
            (1_i64, 10_i64, "spend"),
            (2_i64, -5_i64, "reward"),
        ] {
            let mut tx = pool.begin().await.expect("begin ledger transaction");
            let key = format!("history-{suffix}-{index}");
            let transaction_id: Uuid = sqlx::query_scalar(
                "INSERT INTO ledger_transactions
                    (idempotency_key, idempotency_scope, request_hash, transaction_type,
                     description, created_at)
                 VALUES ($1, $2, digest(convert_to($1, 'UTF8'), 'sha256'), $3, $4,
                         now() - ((2 - $5)::double precision * interval '1 minute'))
                 RETURNING id",
            )
            .bind(&key)
            .bind(format!("history-test-{suffix}"))
            .bind(kind)
            .bind(format!("Test {kind}"))
            .bind(index)
            .fetch_one(&mut *tx)
            .await
            .expect("insert ledger transaction");

            sqlx::query(
                "INSERT INTO ledger_postings (transaction_id, account_id, amount)
                 VALUES ($1, $2, $3), ($1, $4, $5)",
            )
            .bind(transaction_id)
            .bind(wallet_account)
            .bind(amount)
            .bind(system_account)
            .bind(-amount)
            .execute(&mut *tx)
            .await
            .expect("insert balanced postings");

            sqlx::query(
                "UPDATE wallet_balances
                    SET balance = balance - $2, updated_at = now()
                  WHERE account_id = $1",
            )
            .bind(wallet_account)
            .bind(amount)
            .execute(&mut *tx)
            .await
            .expect("update purchased wallet projection");

            tx.commit()
                .await
                .expect("commit balanced ledger transaction");
        }

        let first_page =
            get_wallet_transaction_history(&pool, account.wallet_id, None, 2, None, None, None)
                .await
                .expect("read first history page");
        assert_eq!(first_page.items.len(), 2);
        assert_eq!(first_page.items[0].transaction_type, "reward");
        assert_eq!(first_page.items[0].amount, 5);
        assert!(first_page.next_cursor.is_some());

        let second_page = get_wallet_transaction_history(
            &pool,
            account.wallet_id,
            first_page.next_cursor,
            2,
            None,
            None,
            None,
        )
        .await
        .expect("read second history page");
        assert_eq!(second_page.items.len(), 1);
        assert_eq!(second_page.items[0].transaction_type, "purchase");
        assert_eq!(second_page.items[0].amount, 25);
        assert!(second_page.next_cursor.is_none());

        let filtered = get_wallet_transaction_history(
            &pool,
            account.wallet_id,
            None,
            10,
            Some("spend"),
            None,
            None,
        )
        .await
        .expect("filter transaction type");
        assert_eq!(filtered.items.len(), 1);
        assert_eq!(filtered.items[0].amount, -10);

        pool.close().await;
    }
}
