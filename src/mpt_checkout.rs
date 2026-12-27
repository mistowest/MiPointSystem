use sqlx::{FromRow, PgPool};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    payments::{
        CreatePaymentAttempt, PaymentAttemptReceipt, PaymentError, PaymentEventReceipt,
        RecordVerifiedPaymentEvent, VerifiedPaymentEventKind, create_payment_attempt,
        record_verified_payment_event,
    },
    reservations::{
        PurchaseReservationError, PurchaseReservationReceipt, ReserveWalletPurchase,
        complete_wallet_purchase_reservation, release_wallet_purchase_reservation,
        reserve_wallet_purchase,
    },
};

const MPT_PROVIDER: &str = "mipoint";
const MPT_CURRENCY: &str = "MPT";
const ORPHAN_ATTEMPT_GRACE_MINUTES: i64 = 5;

#[derive(Debug, Clone)]
pub struct MptCheckoutReceipt {
    pub order_reference: String,
    pub amount: i64,
    pub status: String,
    pub promotional_debited: i64,
    pub earned_debited: i64,
    pub purchased_debited: i64,
    pub replayed: bool,
}

#[derive(Debug, Error)]
pub enum MptCheckoutError {
    #[error("order does not exist for this integration")]
    OrderNotFound,
    #[error("order does not use MPT")]
    UnsupportedCurrency,
    #[error("wallet does not exist")]
    WalletNotFound,
    #[error("wallet has insufficient available MiPoints")]
    InsufficientFunds,
    #[error("wallet is not active")]
    WalletInactive,
    #[error("wallet owner is not active")]
    UserUnavailable,
    #[error("payment attempt is no longer payable; use a new idempotency key")]
    AttemptNotPayable,
    #[error("wallet reservation has expired; use a new idempotency key")]
    ReservationExpired,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Payment(#[from] PaymentError),
    #[error(transparent)]
    Reservation(#[from] PurchaseReservationError),
}

#[derive(FromRow)]
struct ReconciliationCandidate {
    attempt_id: Uuid,
    amount: i64,
    reservation_id: Option<Uuid>,
    reservation_status: Option<String>,
}

pub async fn pay_order_with_mpt(
    pool: &PgPool,
    integration_id: Uuid,
    platform: &str,
    order_reference: &str,
    idempotency_key: &str,
) -> Result<MptCheckoutReceipt, MptCheckoutError> {
    let order: Option<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT id, user_id, currency
           FROM commerce_orders
          WHERE order_reference = $1
            AND integration_id = $2
            AND platform = $3",
    )
    .bind(order_reference)
    .bind(integration_id)
    .bind(platform)
    .fetch_optional(pool)
    .await?;
    let Some((order_id, user_id, currency)) = order else {
        return Err(MptCheckoutError::OrderNotFound);
    };
    if currency != MPT_CURRENCY {
        return Err(MptCheckoutError::UnsupportedCurrency);
    }

    let wallet_id: Uuid = sqlx::query_scalar("SELECT id FROM wallets WHERE user_id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await?
        .ok_or(MptCheckoutError::WalletNotFound)?;

    let attempt = create_payment_attempt(
        pool,
        CreatePaymentAttempt {
            order_reference: order_reference.to_owned(),
            provider: MPT_PROVIDER.to_owned(),
            idempotency_key: idempotency_key.to_owned(),
            request_context: format!("wallet:{wallet_id}"),
        },
    )
    .await?;

    if !matches!(
        attempt.status.as_str(),
        "pending" | "processing" | "succeeded"
    ) {
        return Err(MptCheckoutError::AttemptNotPayable);
    }

    let reservation_scope = format!("commerce-order:{order_id}");
    let reservation_key = format!("payment:{}", attempt.attempt_id);
    let description = format!("Commerce order {order_reference}");
    let reservation = match reserve_wallet_purchase(
        pool,
        ReserveWalletPurchase {
            wallet_id,
            integration_id,
            amount: attempt.amount,
            description,
            idempotency_scope: reservation_scope,
            idempotency_key: reservation_key,
        },
    )
    .await
    {
        Ok(reservation) => reservation,
        Err(PurchaseReservationError::InsufficientFunds) => {
            record_terminal_event(
                pool,
                &attempt,
                format!("wallet-insufficient:{}", attempt.attempt_id),
                VerifiedPaymentEventKind::Failed,
                format!("mpt-payment:{}:insufficient-funds", attempt.attempt_id),
            )
            .await?;
            return Err(MptCheckoutError::InsufficientFunds);
        }
        Err(PurchaseReservationError::WalletNotFound) => {
            record_terminal_event(
                pool,
                &attempt,
                format!("wallet-unavailable:{}", attempt.attempt_id),
                VerifiedPaymentEventKind::Failed,
                format!("mpt-payment:{}:wallet-not-found", attempt.attempt_id),
            )
            .await?;
            return Err(MptCheckoutError::WalletNotFound);
        }
        Err(PurchaseReservationError::WalletInactive) => {
            record_terminal_event(
                pool,
                &attempt,
                format!("wallet-inactive:{}", attempt.attempt_id),
                VerifiedPaymentEventKind::Failed,
                format!("mpt-payment:{}:wallet-inactive", attempt.attempt_id),
            )
            .await?;
            return Err(MptCheckoutError::WalletInactive);
        }
        Err(PurchaseReservationError::UserUnavailable) => {
            record_terminal_event(
                pool,
                &attempt,
                format!("wallet-owner-inactive:{}", attempt.attempt_id),
                VerifiedPaymentEventKind::Failed,
                format!("mpt-payment:{}:wallet-owner-inactive", attempt.attempt_id),
            )
            .await?;
            return Err(MptCheckoutError::UserUnavailable);
        }
        Err(error) => return Err(MptCheckoutError::Reservation(error)),
    };

    if matches!(reservation.status.as_str(), "expired" | "released") {
        record_reservation_failure(pool, &attempt, &reservation, &reservation.status).await?;
        return Err(MptCheckoutError::ReservationExpired);
    }

    let completed = match complete_wallet_purchase_reservation(
        pool,
        integration_id,
        reservation.reservation_id,
    )
    .await
    {
        Ok(receipt) => receipt,
        Err(PurchaseReservationError::ReservationExpired)
        | Err(PurchaseReservationError::ReservationNotPending) => {
            record_reservation_failure(pool, &attempt, &reservation, "expired").await?;
            return Err(MptCheckoutError::ReservationExpired);
        }
        Err(PurchaseReservationError::WalletInactive) => {
            release_and_fail_reservation(pool, integration_id, &attempt, &reservation).await?;
            return Err(MptCheckoutError::WalletInactive);
        }
        Err(PurchaseReservationError::UserUnavailable) => {
            release_and_fail_reservation(pool, integration_id, &attempt, &reservation).await?;
            return Err(MptCheckoutError::UserUnavailable);
        }
        Err(PurchaseReservationError::WalletNotFound) => {
            release_and_fail_reservation(pool, integration_id, &attempt, &reservation).await?;
            return Err(MptCheckoutError::WalletNotFound);
        }
        Err(PurchaseReservationError::InsufficientFunds) => {
            release_and_fail_reservation(pool, integration_id, &attempt, &reservation).await?;
            return Err(MptCheckoutError::InsufficientFunds);
        }
        Err(error @ PurchaseReservationError::LedgerAccountNotFound) => {
            release_and_fail_reservation(pool, integration_id, &attempt, &reservation).await?;
            return Err(MptCheckoutError::Reservation(error));
        }
        Err(error) => return Err(MptCheckoutError::Reservation(error)),
    };

    let event = record_terminal_event(
        pool,
        &attempt,
        format!("wallet-reservation:{}:committed", completed.reservation_id),
        VerifiedPaymentEventKind::Succeeded,
        format!(
            "mpt-reservation:{}:{}:committed",
            attempt.attempt_id, completed.reservation_id
        ),
    )
    .await?;

    Ok(receipt_from_reservation(&attempt, &completed, event))
}

pub async fn reconcile_mpt_payment_attempts(
    pool: &PgPool,
    batch_size: i64,
) -> Result<u64, MptCheckoutError> {
    let candidates: Vec<ReconciliationCandidate> = sqlx::query_as(
        "SELECT attempt.id AS attempt_id, attempt.amount,
                reservation.id AS reservation_id,
                reservation.status AS reservation_status
           FROM commerce_payment_attempts AS attempt
           JOIN commerce_orders AS order_row ON order_row.id = attempt.order_id
           LEFT JOIN wallet_purchase_reservations AS reservation
             ON reservation.integration_id = order_row.integration_id
            AND reservation.idempotency_scope = 'commerce-order:' || order_row.id::text
            AND reservation.idempotency_key = 'payment:' || attempt.id::text
          WHERE attempt.provider = 'mipoint'
            AND attempt.currency = 'MPT'
            AND attempt.status IN ('pending', 'processing')
            AND (
                reservation.status IN ('committed', 'expired', 'released')
                OR (
                    reservation.id IS NULL
                    AND attempt.created_at <= now() - make_interval(mins => $2::int)
                )
            )
          ORDER BY attempt.created_at, attempt.id
          LIMIT $1",
    )
    .bind(batch_size.clamp(1, 1000))
    .bind(ORPHAN_ATTEMPT_GRACE_MINUTES)
    .fetch_all(pool)
    .await?;

    let mut reconciled = 0_u64;
    for candidate in candidates {
        let (event_id, kind, payload) = match (
            candidate.reservation_id,
            candidate.reservation_status.as_deref(),
        ) {
            (Some(reservation_id), Some("committed")) => (
                format!("wallet-reservation:{reservation_id}:committed"),
                VerifiedPaymentEventKind::Succeeded,
                format!(
                    "mpt-reservation:{}:{reservation_id}:committed",
                    candidate.attempt_id
                ),
            ),
            (Some(reservation_id), Some(status @ ("expired" | "released"))) => (
                format!("wallet-reservation:{reservation_id}:{status}"),
                VerifiedPaymentEventKind::Failed,
                format!(
                    "mpt-reservation:{}:{reservation_id}:{status}",
                    candidate.attempt_id
                ),
            ),
            (None, None) => (
                format!("wallet-reservation-missing:{}", candidate.attempt_id),
                VerifiedPaymentEventKind::Failed,
                format!("mpt-reservation-missing:{}", candidate.attempt_id),
            ),
            _ => continue,
        };

        record_verified_payment_event(
            pool,
            RecordVerifiedPaymentEvent {
                attempt_id: candidate.attempt_id,
                provider: MPT_PROVIDER.to_owned(),
                provider_event_id: event_id,
                kind,
                currency: MPT_CURRENCY.to_owned(),
                amount: candidate.amount,
                payload: payload.into_bytes(),
            },
        )
        .await?;
        reconciled += 1;
    }

    Ok(reconciled)
}

async fn release_and_fail_reservation(
    pool: &PgPool,
    integration_id: Uuid,
    attempt: &PaymentAttemptReceipt,
    reservation: &PurchaseReservationReceipt,
) -> Result<(), MptCheckoutError> {
    match release_wallet_purchase_reservation(pool, integration_id, reservation.reservation_id)
        .await
    {
        Ok(_)
        | Err(PurchaseReservationError::ReservationNotPending)
        | Err(PurchaseReservationError::ReservationExpired) => {}
        Err(error) => return Err(MptCheckoutError::Reservation(error)),
    }
    record_reservation_failure(pool, attempt, reservation, "released").await?;
    Ok(())
}

async fn record_reservation_failure(
    pool: &PgPool,
    attempt: &PaymentAttemptReceipt,
    reservation: &PurchaseReservationReceipt,
    terminal_status: &str,
) -> Result<PaymentEventReceipt, MptCheckoutError> {
    record_terminal_event(
        pool,
        attempt,
        format!(
            "wallet-reservation:{}:{terminal_status}",
            reservation.reservation_id
        ),
        VerifiedPaymentEventKind::Failed,
        format!(
            "mpt-reservation:{}:{}:{terminal_status}",
            attempt.attempt_id, reservation.reservation_id
        ),
    )
    .await
}

async fn record_terminal_event(
    pool: &PgPool,
    attempt: &PaymentAttemptReceipt,
    provider_event_id: String,
    kind: VerifiedPaymentEventKind,
    payload: String,
) -> Result<PaymentEventReceipt, MptCheckoutError> {
    Ok(record_verified_payment_event(
        pool,
        RecordVerifiedPaymentEvent {
            attempt_id: attempt.attempt_id,
            provider: MPT_PROVIDER.to_owned(),
            provider_event_id,
            kind,
            currency: MPT_CURRENCY.to_owned(),
            amount: attempt.amount,
            payload: payload.into_bytes(),
        },
    )
    .await?)
}

fn receipt_from_reservation(
    attempt: &PaymentAttemptReceipt,
    reservation: &PurchaseReservationReceipt,
    event: PaymentEventReceipt,
) -> MptCheckoutReceipt {
    MptCheckoutReceipt {
        order_reference: attempt.order_reference.clone(),
        amount: attempt.amount,
        status: if event.status == "succeeded" {
            "paid".to_owned()
        } else {
            "manual_review".to_owned()
        },
        promotional_debited: reservation.promotional_reserved,
        earned_debited: reservation.earned_reserved,
        purchased_debited: reservation.purchased_reserved,
        replayed: attempt.replayed || reservation.replayed || event.replayed,
    }
}
