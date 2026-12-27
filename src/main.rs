pub mod catalog;
mod config;
mod db;
pub mod fulfillment;
pub mod fulfillment_http;
pub mod history;
mod http;
pub mod identity;
pub mod integrations;
pub mod mpt_checkout;
pub mod orders;
pub mod payments;
pub mod reconciliation;
pub mod reservations;
pub mod rewards;
pub mod transactions;
pub mod wallet;
pub mod zpay;

use std::{net::SocketAddr, time::Duration};

use tokio::net::TcpListener;
use tracing::{error, info};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "mipoint_system=info,tower_http=info".into()),
        )
        .init();

    let settings = config::Settings::from_env()?;
    let pool = db::connect(&settings.database_url).await?;
    db::migrate(&pool).await?;

    let reservation_expiry_pool = pool.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            match reservations::expire_wallet_purchase_reservations(&reservation_expiry_pool, 250)
                .await
            {
                Ok(expired) if expired > 0 => {
                    info!(expired, "expired wallet purchase reservations")
                }
                Ok(_) => {}
                Err(expiry_error) => {
                    error!(error = %expiry_error, "wallet purchase reservation expiry failed")
                }
            }
        }
    });

    let mpt_checkout_pool = pool.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        loop {
            interval.tick().await;
            match mpt_checkout::reconcile_mpt_payment_attempts(&mpt_checkout_pool, 250).await {
                Ok(reconciled) if reconciled > 0 => {
                    info!(reconciled, "reconciled MPT commerce payment attempts")
                }
                Ok(_) => {}
                Err(reconciliation_error) => {
                    error!(
                        error = %reconciliation_error,
                        "MPT commerce payment reconciliation failed"
                    )
                }
            }
        }
    });

    match zpay::ZPayClient::from_env() {
        Ok(Some(client)) => {
            let zpay_pool = pool.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(30));
                loop {
                    interval.tick().await;
                    match zpay::reconcile_zpay_payment_attempts(&zpay_pool, &client, 100).await {
                        Ok(reconciled) if reconciled > 0 => {
                            info!(reconciled, "reconciled Z.PAY payment attempts")
                        }
                        Ok(_) => {}
                        Err(reconciliation_error) => {
                            error!(
                                error = %reconciliation_error,
                                "Z.PAY payment reconciliation failed"
                            )
                        }
                    }
                }
            });
        }
        Ok(None) => {}
        Err(configuration_error) => {
            error!(
                error = %configuration_error,
                "Z.PAY reconciliation worker is disabled by invalid configuration"
            );
        }
    }

    let reconciliation_pool = pool.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            match reconciliation::reconcile_mpt_ledger(&reconciliation_pool).await {
                Ok(report) if report.healthy => {
                    info!(
                        run_id = %report.run_id,
                        wallet_projection_mismatches = report.wallet_projection_mismatches,
                        treasury_ledger_balance = report.treasury_ledger_balance,
                        allocation_remaining_total = report.allocation_remaining_total,
                        "MPT ledger reconciliation completed"
                    );
                }
                Ok(report) => {
                    error!(
                        run_id = %report.run_id,
                        wallet_projection_mismatches = report.wallet_projection_mismatches,
                        treasury_ledger_balance = report.treasury_ledger_balance,
                        allocation_remaining_total = report.allocation_remaining_total,
                        treasury_matches = report.treasury_matches,
                        "MPT reconciliation found divergence; new reward grants are blocked"
                    );
                }
                Err(reconciliation_error) => {
                    error!(
                        error = %reconciliation_error,
                        "MPT reconciliation failed; new reward grants remain blocked"
                    );
                }
            }
        }
    });

    let fulfillment_api = fulfillment_http::router(pool.clone());
    let app = http::router(pool).merge(fulfillment_api);
    let address = SocketAddr::new(settings.host, settings.port);
    let listener = TcpListener::bind(address).await?;

    info!(%address, app = %settings.app_name, "MiPointSystem API listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    info!("shutdown signal received");
}
