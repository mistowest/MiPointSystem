use sqlx::PgPool;
use thiserror::Error;
use uuid::Uuid;

/// Immutable result of one MPT ledger reconciliation run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MptReconciliationReport {
    pub run_id: Uuid,
    pub wallet_projection_mismatches: i64,
    pub treasury_ledger_balance: i64,
    pub allocation_remaining_total: i64,
    pub treasury_matches: bool,
    pub healthy: bool,
}

#[derive(Debug, Error)]
pub enum ReconciliationError {
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Reconcile every wallet liability projection and the funded MPT treasury.
///
/// The ledger remains authoritative. This operation never repairs or rewrites
/// balances; it records the result and fails closed for new reward grants when
/// any divergence is found.
pub async fn reconcile_mpt_ledger(
    pool: &PgPool,
) -> Result<MptReconciliationReport, ReconciliationError> {
    // Fail closed before inspecting data. If any query below fails, the
    // committed unhealthy state remains in place and new grants stay blocked.
    let mut state_tx = pool.begin().await?;
    sqlx::query("SELECT id FROM mpt_reconciliation_state WHERE id = 1 FOR UPDATE")
        .fetch_one(&mut *state_tx)
        .await?;
    sqlx::query(
        "UPDATE mpt_reconciliation_state
            SET healthy = false, updated_at = now()
          WHERE id = 1",
    )
    .execute(&mut *state_tx)
    .await?;
    state_tx.commit().await?;

    let mut tx = pool.begin().await?;

    // Serialize reconciliation runs and coordinate with reward grants, which
    // hold a shared lock on this row until their financial transaction commits.
    sqlx::query("SELECT id FROM mpt_reconciliation_state WHERE id = 1 FOR UPDATE")
        .fetch_one(&mut *tx)
        .await?;

    let wallet_projection_mismatches: i64 = sqlx::query_scalar(
        "SELECT
            (
                SELECT count(*)::bigint
                  FROM (
                       SELECT COALESCE(la.id, wb.account_id) AS account_id
                         FROM ledger_accounts AS la
                         FULL OUTER JOIN wallet_balances AS wb
                           ON wb.account_id = la.id
                         LEFT JOIN LATERAL (
                             SELECT COALESCE(sum(lp.amount::numeric), 0) AS ledger_total
                               FROM ledger_postings AS lp
                              WHERE lp.account_id = COALESCE(la.id, wb.account_id)
                         ) AS ledger ON true
                        WHERE (la.owner_wallet_id IS NOT NULL OR wb.account_id IS NOT NULL)
                          AND (
                              la.id IS NULL
                              OR wb.account_id IS NULL
                              OR wb.wallet_id IS DISTINCT FROM la.owner_wallet_id
                              OR wb.bucket IS DISTINCT FROM la.bucket
                              OR wb.balance::numeric <> -ledger.ledger_total
                          )
                  ) AS projection_mismatches
            ) + (
                SELECT count(*)::bigint
                  FROM wallets AS w
                  CROSS JOIN unnest(ARRAY['purchased', 'earned', 'promotional']::text[])
                       AS expected(bucket)
                 WHERE NOT EXISTS (
                           SELECT 1 FROM ledger_accounts AS la
                            WHERE la.owner_wallet_id = w.id
                              AND la.bucket = expected.bucket
                       )
            )",
    )
    .fetch_one(&mut *tx)
    .await?;

    let (treasury_balance, allocation_remaining_total): (Option<i64>, i64) = sqlx::query_as(
        "SELECT
                (
                    SELECT (-COALESCE(sum(lp.amount::numeric), 0))::bigint
                      FROM ledger_accounts AS la
                      LEFT JOIN ledger_postings AS lp ON lp.account_id = la.id
                     WHERE la.code = 'SYS_REWARD_TREASURY'
                     GROUP BY la.id
                ),
                (
                    SELECT COALESCE(sum(remaining_amount::numeric), 0)::bigint
                      FROM reward_mpt_allocations
                )",
    )
    .fetch_one(&mut *tx)
    .await?;
    let treasury_ledger_balance = treasury_balance.unwrap_or(0);

    let treasury_matches =
        treasury_balance.is_some() && treasury_ledger_balance == allocation_remaining_total;
    let healthy = wallet_projection_mismatches == 0 && treasury_matches;

    let report = sqlx::query_as::<_, (Uuid,)>(
        "INSERT INTO mpt_reconciliation_runs
            (wallet_projection_mismatches, treasury_ledger_balance,
             allocation_remaining_total, treasury_matches, healthy)
         VALUES ($1, $2, $3, $4, $5)
         RETURNING id",
    )
    .bind(wallet_projection_mismatches)
    .bind(treasury_ledger_balance)
    .bind(allocation_remaining_total)
    .bind(treasury_matches)
    .bind(healthy)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE mpt_reconciliation_state
            SET healthy = $1, last_run_id = $2, updated_at = now()
          WHERE id = 1",
    )
    .bind(healthy)
    .bind(report.0)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(MptReconciliationReport {
        run_id: report.0,
        wallet_projection_mismatches,
        treasury_ledger_balance,
        allocation_remaining_total,
        treasury_matches,
        healthy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::register_verified_identity;
    use crate::rewards::{
        FundRewardAllocation, GrantReward, RewardFundingSource, fund_reward_allocation,
        grant_reward,
    };

    #[tokio::test]
    async fn reconciliation_blocks_grants_until_projections_are_repaired() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect database");
        let suffix = Uuid::new_v4().simple().to_string();
        let identity = register_verified_identity(
            &pool,
            &format!("reconcile-{}", &suffix[..8]),
            &format!("user-{suffix}"),
        )
        .await
        .expect("provision wallet");

        let allocation = fund_reward_allocation(
            &pool,
            FundRewardAllocation {
                source: RewardFundingSource::SalesShare,
                source_reference: format!("reconcile-sale-{suffix}"),
                amount: 25,
                description: "Fund reconciliation test".to_owned(),
                idempotency_scope: format!("reconcile-{suffix}"),
                idempotency_key: format!("fund-{suffix}"),
            },
        )
        .await
        .expect("fund allocation");

        let healthy = reconcile_mpt_ledger(&pool)
            .await
            .expect("reconcile healthy ledger");
        assert!(healthy.healthy, "reconciliation report: {healthy:?}");
        assert_eq!(healthy.wallet_projection_mismatches, 0);
        assert!(healthy.treasury_matches);

        sqlx::query(
            "UPDATE wallet_balances SET balance = balance + 1
              WHERE wallet_id = $1 AND bucket = 'earned'",
        )
        .bind(identity.wallet_id)
        .execute(&pool)
        .await
        .expect("inject projection mismatch");

        let unhealthy = reconcile_mpt_ledger(&pool)
            .await
            .expect("record projection mismatch");
        assert!(!unhealthy.healthy);
        assert_eq!(unhealthy.wallet_projection_mismatches, 1);

        let blocked = grant_reward(
            &pool,
            GrantReward {
                allocation_id: allocation.allocation_id,
                wallet_id: identity.wallet_id,
                amount: 1,
                description: "Must be blocked during reconciliation".to_owned(),
                idempotency_scope: format!("reconcile-{suffix}"),
                idempotency_key: format!("blocked-grant-{suffix}"),
            },
        )
        .await;
        assert!(matches!(
            blocked,
            Err(crate::rewards::RewardError::ReconciliationRequired)
        ));

        sqlx::query(
            "UPDATE wallet_balances SET balance = balance - 1
              WHERE wallet_id = $1 AND bucket = 'earned'",
        )
        .bind(identity.wallet_id)
        .execute(&pool)
        .await
        .expect("restore projection");

        let recovered = reconcile_mpt_ledger(&pool)
            .await
            .expect("reconcile repaired ledger");
        assert!(recovered.healthy);

        let grant = grant_reward(
            &pool,
            GrantReward {
                allocation_id: allocation.allocation_id,
                wallet_id: identity.wallet_id,
                amount: 1,
                description: "Grant after healthy reconciliation".to_owned(),
                idempotency_scope: format!("reconcile-{suffix}"),
                idempotency_key: format!("recovered-grant-{suffix}"),
            },
        )
        .await
        .expect("grant after reconciliation recovery");
        assert!(!grant.replayed);

        pool.close().await;
    }
}
