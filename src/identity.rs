use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use uuid::Uuid;

/// A globally unique MiPoint account provisioned from an externally verified identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProvisionedAccount {
    pub user_id: Uuid,
    pub wallet_id: Uuid,
}

/// Identity and wallet provisioning errors.
#[derive(Debug, Error)]
pub enum IdentityError {
    #[error("platform must be 2-32 lowercase ASCII letters, digits, '-' or '_'")]
    InvalidPlatform,
    #[error("external user ID must contain 1-128 non-whitespace characters")]
    InvalidExternalUserId,
    #[error("this platform identity is already linked to another MiPoint account")]
    IdentityAlreadyLinked,
    #[error("MiPoint user does not exist or is not active")]
    UserUnavailable,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Creates a MiPoint user, links an identity whose ownership was verified by the
/// calling platform adapter, and provisions the user's wallet and three
/// provenance accounts atomically.
///
/// This function does not perform Discord/Telegram verification itself. Only
/// trusted integration code may call it after validating the platform proof.
pub async fn register_verified_identity(
    pool: &PgPool,
    platform: &str,
    external_user_id: &str,
) -> Result<ProvisionedAccount, IdentityError> {
    let platform = normalize_platform(platform)?;
    validate_external_user_id(external_user_id)?;

    let mut tx = pool.begin().await?;
    let user_id: Uuid = sqlx::query_scalar("INSERT INTO users DEFAULT VALUES RETURNING id")
        .fetch_one(&mut *tx)
        .await?;

    let wallet_id: Uuid =
        sqlx::query_scalar("INSERT INTO wallets (user_id) VALUES ($1) RETURNING id")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;

    insert_verified_identity(&mut tx, user_id, &platform, external_user_id).await?;
    provision_wallet_accounts(&mut tx, wallet_id).await?;
    tx.commit().await?;

    Ok(ProvisionedAccount { user_id, wallet_id })
}

/// Links another externally verified platform identity to an existing active
/// MiPoint user. A platform identity can belong to only one MiPoint user.
pub async fn link_verified_identity(
    pool: &PgPool,
    user_id: Uuid,
    platform: &str,
    external_user_id: &str,
) -> Result<(), IdentityError> {
    let platform = normalize_platform(platform)?;
    validate_external_user_id(external_user_id)?;

    let mut tx = pool.begin().await?;
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM users WHERE id = $1 FOR UPDATE")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;

    if status.as_deref() != Some("active") {
        return Err(IdentityError::UserUnavailable);
    }

    insert_verified_identity(&mut tx, user_id, &platform, external_user_id).await?;
    tx.commit().await?;
    Ok(())
}

async fn insert_verified_identity(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    platform: &str,
    external_user_id: &str,
) -> Result<(), IdentityError> {
    let result = sqlx::query(
        "INSERT INTO platform_identities
            (user_id, platform, external_user_id, status, verified_at)
         VALUES ($1, $2, $3, 'active', now())",
    )
    .bind(user_id)
    .bind(platform)
    .bind(external_user_id)
    .execute(&mut **tx)
    .await;

    match result {
        Ok(_) => Ok(()),
        Err(error) if is_unique_violation(&error) => Err(IdentityError::IdentityAlreadyLinked),
        Err(error) => Err(IdentityError::Database(error)),
    }
}

async fn provision_wallet_accounts(
    tx: &mut Transaction<'_, Postgres>,
    wallet_id: Uuid,
) -> Result<(), IdentityError> {
    for (bucket, label) in [
        ("purchased", "Purchased"),
        ("earned", "Earned"),
        ("promotional", "Promotional"),
    ] {
        let code = format!("WALLET:{wallet_id}:{bucket}");
        let name = format!("{label} MiPoint liability for wallet {wallet_id}");
        let account_id: Uuid = sqlx::query_scalar(
            "INSERT INTO ledger_accounts
                (code, name, account_type, owner_wallet_id, bucket)
             VALUES ($1, $2, 'liability', $3, $4)
             RETURNING id",
        )
        .bind(code)
        .bind(name)
        .bind(wallet_id)
        .bind(bucket)
        .fetch_one(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO wallet_balances (wallet_id, bucket, account_id, balance)
             VALUES ($1, $2, $3, 0)",
        )
        .bind(wallet_id)
        .bind(bucket)
        .bind(account_id)
        .execute(&mut **tx)
        .await?;
    }

    Ok(())
}

fn normalize_platform(platform: &str) -> Result<String, IdentityError> {
    let normalized = platform.trim().to_ascii_lowercase();
    let valid = (2..=32).contains(&normalized.len())
        && normalized.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte)
        });

    if !valid {
        return Err(IdentityError::InvalidPlatform);
    }

    Ok(normalized)
}

fn validate_external_user_id(external_user_id: &str) -> Result<(), IdentityError> {
    if external_user_id.is_empty()
        || external_user_id.len() > 128
        || external_user_id.chars().any(char::is_whitespace)
    {
        return Err(IdentityError::InvalidExternalUserId);
    }

    Ok(())
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|database_error| database_error.code())
        .is_some_and(|code| code == "23505")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_is_normalized() {
        assert_eq!(normalize_platform(" Discord ").unwrap(), "discord");
    }

    #[test]
    fn platform_rejects_invalid_characters_and_lengths() {
        assert!(matches!(
            normalize_platform("discord.com"),
            Err(IdentityError::InvalidPlatform)
        ));
        assert!(matches!(
            normalize_platform("x"),
            Err(IdentityError::InvalidPlatform)
        ));
    }

    #[test]
    fn external_identity_rejects_empty_or_whitespace_values() {
        assert!(validate_external_user_id("123456").is_ok());
        assert!(matches!(
            validate_external_user_id(""),
            Err(IdentityError::InvalidExternalUserId)
        ));
        assert!(matches!(
            validate_external_user_id("user id"),
            Err(IdentityError::InvalidExternalUserId)
        ));
    }

    #[tokio::test]
    async fn identity_and_wallet_provisioning_are_atomic_and_unique() {
        let Ok(database_url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };

        let pool = PgPool::connect(&database_url)
            .await
            .expect("connect to integration database");
        // CI applies the SQL migrations with scripts/test-ledger-schema.sh
        // before running this test. Keep this test on that same migrated DB.
        sqlx::query("SELECT 1 FROM wallet_balances LIMIT 0")
            .execute(&pool)
            .await
            .expect("integration database must be migrated");

        let suffix = Uuid::new_v4().simple().to_string();
        let platform = format!("test-{}", &suffix[..12]);
        let external_id = format!("user-{}", &suffix);

        let account = register_verified_identity(&pool, &platform, &external_id)
            .await
            .expect("register verified identity");

        let identity_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM platform_identities
             WHERE user_id = $1 AND platform = $2 AND external_user_id = $3
               AND status = 'active' AND verified_at IS NOT NULL",
        )
        .bind(account.user_id)
        .bind(&platform)
        .bind(&external_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(identity_count, 1);

        let wallet_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM wallets WHERE user_id = $1")
                .bind(account.user_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(wallet_count, 1);

        let buckets: Vec<String> = sqlx::query_scalar(
            "SELECT bucket FROM wallet_balances WHERE wallet_id = $1 ORDER BY bucket",
        )
        .bind(account.wallet_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(buckets, vec!["earned", "promotional", "purchased"]);

        let nonzero_balances: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM wallet_balances
             WHERE wallet_id = $1 AND balance <> 0",
        )
        .bind(account.wallet_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(nonzero_balances, 0);

        link_verified_identity(&pool, account.user_id, "telegram", &format!("tg-{suffix}"))
            .await
            .expect("link a second platform identity");

        let duplicate =
            link_verified_identity(&pool, account.user_id, "telegram", &format!("tg-{suffix}"))
                .await;
        assert!(matches!(
            duplicate,
            Err(IdentityError::IdentityAlreadyLinked)
        ));

        let suspended_user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, status) VALUES ($1, 'suspended')")
            .bind(suspended_user)
            .execute(&pool)
            .await
            .unwrap();
        let suspended_link = link_verified_identity(
            &pool,
            suspended_user,
            "discord",
            &format!("suspended-{suffix}"),
        )
        .await;
        assert!(matches!(
            suspended_link,
            Err(IdentityError::UserUnavailable)
        ));

        // Force a failure during the final provisioning step and prove the
        // user, wallet, identity, and earlier bucket inserts all roll back.
        // Scope the failure trigger to this test's unique external identity.
        // Other integration tests share the database and may provision wallets
        // concurrently, so a bucket-only trigger would make them flaky.
        let rollback_external_id = format!("rollback-{suffix}");
        let trigger_name = format!("test_reject_promotional_balance_{}", &suffix[..12]);
        let function_name = format!("test_reject_promotional_balance_{}", &suffix[..12]);
        let create_function = format!(
            "CREATE FUNCTION {function_name}() RETURNS trigger
             LANGUAGE plpgsql AS $function$
             BEGIN
                 IF NEW.bucket = 'promotional' AND EXISTS (
                     SELECT 1
                       FROM wallets AS w
                       JOIN platform_identities AS pi ON pi.user_id = w.user_id
                      WHERE w.id = NEW.wallet_id
                        AND pi.external_user_id = TG_ARGV[0]
                 ) THEN
                     RAISE EXCEPTION 'injected provisioning failure';
                 END IF;
                 RETURN NEW;
             END;
             $function$"
        );
        sqlx::query(&create_function)
            .execute(&pool)
            .await
            .unwrap();
        let create_trigger = format!(
            "CREATE TRIGGER {trigger_name}
             BEFORE INSERT ON wallet_balances
             FOR EACH ROW EXECUTE FUNCTION {function_name}('{}')",
            rollback_external_id
        );
        sqlx::query(&create_trigger)
            .execute(&pool)
            .await
            .unwrap();

        let users_before: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(&pool)
            .await
            .unwrap();
        let failed = register_verified_identity(
            &pool,
            &format!("fail-{}", &suffix[..10]),
            &rollback_external_id,
        )
        .await;
        assert!(matches!(failed, Err(IdentityError::Database(_))));

        let users_after: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(users_after, users_before);

        let rolled_back_identity_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM platform_identities WHERE external_user_id = $1",
        )
        .bind(format!("rollback-{suffix}"))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(rolled_back_identity_count, 0);

        let drop_trigger = format!("DROP TRIGGER {trigger_name} ON wallet_balances");
        sqlx::query(&drop_trigger)
            .execute(&pool)
            .await
            .unwrap();
        let drop_function = format!("DROP FUNCTION {function_name}()");
        sqlx::query(&drop_function)
            .execute(&pool)
            .await
            .unwrap();

        pool.close().await;
    }
}
