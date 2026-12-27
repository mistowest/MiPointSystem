use std::{env, time::Duration};

use hmac::{Hmac, Mac};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use sha2::Sha256;
use sqlx::{FromRow, PgPool};
use thiserror::Error;
use uuid::Uuid;

use crate::payments::{
    PaymentError, RecordVerifiedPaymentEvent, VerifiedPaymentEventKind,
    record_verified_payment_event,
};

type HmacSha256 = Hmac<Sha256>;

/// Server-side Z.PAY API client. Credentials are never exposed through
/// response types or Debug output.
#[derive(Clone)]
pub struct ZPayClient {
    client: Client,
    base_url: String,
    client_id: reqwest::header::HeaderValue,
    client_secret: reqwest::header::HeaderValue,
    webhook_url: Option<String>,
    sandbox: bool,
    provider_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZPayPayment {
    pub payment_id: String,
    pub status: String,
    pub copy_paste: Option<String>,
    pub qr_code_base64: Option<String>,
    pub qr_code_url: Option<String>,
    pub amount_cents: Option<i64>,
}

#[derive(Debug, Error)]
pub enum ZPayReconciliationError {
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Payment(#[from] PaymentError),
}

#[derive(FromRow)]
struct ZPayReconciliationCandidate {
    attempt_id: Uuid,
    provider_reference: String,
    amount: i64,
}

#[derive(Debug, Error)]
pub enum ZPayError {
    #[error("Z.PAY client credentials are not configured")]
    MissingCredentials,
    #[error("Z.PAY base URL must use HTTPS")]
    InvalidBaseUrl,
    #[error("Z.PAY sandbox requires a webhook URL")]
    MissingWebhookUrl,
    #[error("Z.PAY webhook URL must be HTTPS")]
    InvalidWebhookUrl,
    #[error("Z.PAY credentials contain invalid HTTP header values")]
    InvalidCredentials,
    #[error("Pix payment request is invalid")]
    InvalidRequest,
    #[error("Z.PAY request outcome is unknown; retry with the same persisted idempotency key")]
    OutcomeUnknown,
    #[error("Z.PAY returned HTTP {0}")]
    HttpStatus(StatusCode),
    #[error("Z.PAY response is invalid")]
    InvalidResponse,
    #[error(transparent)]
    Transport(#[from] reqwest::Error),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum WebhookVerificationError {
    #[error("webhook timestamp is invalid")]
    InvalidTimestamp,
    #[error("webhook timestamp is outside the allowed tolerance")]
    StaleTimestamp,
    #[error("webhook signature is malformed")]
    InvalidSignature,
    #[error("webhook signature does not match")]
    SignatureMismatch,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PaymentResponse {
    payment_id: String,
    status: String,
    copy_paste: Option<String>,
    qr_code_base64: Option<String>,
    #[serde(rename = "qrcodeUrl")]
    qr_code_url: Option<String>,
    amount: Option<serde_json::Number>,
}

impl ZPayClient {
    /// Returns None when no Z.PAY credentials are configured. A partial
    /// credential pair is an error rather than silently disabling payments.
    pub fn from_env() -> Result<Option<Self>, ZPayError> {
        let client_id = env::var("ZPAY_CLIENT_ID")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let client_secret = env::var("ZPAY_CLIENT_SECRET")
            .ok()
            .filter(|value| !value.trim().is_empty());
        match (client_id, client_secret) {
            (None, None) => Ok(None),
            (Some(client_id), Some(client_secret)) => {
                let base_url = env::var("ZPAY_BASE_URL")
                    .unwrap_or_else(|_| "https://zpaysolution.com/api/v1".to_owned());
                let webhook_url = env::var("ZPAY_WEBHOOK_URL")
                    .ok()
                    .filter(|value| !value.trim().is_empty());
                Self::new(client_id, client_secret, base_url, webhook_url).map(Some)
            }
            _ => Err(ZPayError::MissingCredentials),
        }
    }

    pub fn new(
        client_id: String,
        client_secret: String,
        base_url: String,
        webhook_url: Option<String>,
    ) -> Result<Self, ZPayError> {
        let parsed = Url::parse(&base_url).map_err(|_| ZPayError::InvalidBaseUrl)?;
        let local_http = parsed.scheme() == "http"
            && matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "::1"));
        let official_host = matches!(parsed.host_str(), Some("zpaysolution.com" | "zpayapi.app"));
        let api_path = matches!(
            parsed.path().trim_end_matches('/'),
            "/api/v1" | "/api/v1/sandbox" | "/api/v2" | "/api/v2/sandbox"
        );
        if (parsed.scheme() != "https" && !local_http)
            || (parsed.scheme() == "https" && !official_host)
            || (official_host && parsed.port().is_some())
            || (local_http && !api_path)
            || (official_host && !api_path)
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(ZPayError::InvalidBaseUrl);
        }
        let sandbox = parsed.path().trim_end_matches('/').ends_with("/sandbox");
        if sandbox && webhook_url.as_deref().is_none_or(str::is_empty) {
            return Err(ZPayError::MissingWebhookUrl);
        }
        if let Some(webhook_url) = webhook_url.as_deref() {
            let webhook = Url::parse(webhook_url).map_err(|_| ZPayError::InvalidWebhookUrl)?;
            if webhook.scheme() != "https"
                || webhook.host_str().is_none()
                || !webhook.username().is_empty()
                || webhook.password().is_some()
                || webhook.query().is_some()
                || webhook.fragment().is_some()
            {
                return Err(ZPayError::InvalidWebhookUrl);
            }
        }
        let webhook_url = if sandbox { webhook_url } else { None };
        if client_id.trim().is_empty() || client_secret.trim().is_empty() {
            return Err(ZPayError::MissingCredentials);
        }
        let client_id = reqwest::header::HeaderValue::try_from(client_id.as_str())
            .map_err(|_| ZPayError::InvalidCredentials)?;
        let client_secret = reqwest::header::HeaderValue::try_from(client_secret.as_str())
            .map_err(|_| ZPayError::InvalidCredentials)?;

        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            client,
            base_url: base_url.trim_end_matches('/').to_owned(),
            client_id,
            client_secret,
            webhook_url,
            sandbox,
            provider_key: if sandbox { "zpay_sandbox" } else { "zpay" }.to_owned(),
        })
    }

    /// Creates a Pix charge. BRL is represented as integer cents internally
    /// and formatted as an exact decimal JSON number without floating point.
    /// The caller must persist provider_idempotency_key before invoking this.
    pub async fn create_pix(
        &self,
        amount_cents: i64,
        payer_name: &str,
        description: &str,
        provider_idempotency_key: &str,
    ) -> Result<ZPayPayment, ZPayError> {
        if !(200..=200_000).contains(&amount_cents)
            || payer_name.trim().is_empty()
            || payer_name.len() > 120
            || description.trim().is_empty()
            || description.len() > 200
            || provider_idempotency_key.trim().is_empty()
            || provider_idempotency_key.len() > 128
        {
            return Err(ZPayError::InvalidRequest);
        }

        let amount = format!("{}.{:02}", amount_cents / 100, amount_cents % 100);
        let payer_name =
            serde_json::to_string(payer_name).map_err(|_| ZPayError::InvalidRequest)?;
        let description =
            serde_json::to_string(description).map_err(|_| ZPayError::InvalidRequest)?;
        let idempotency_key = serde_json::to_string(provider_idempotency_key)
            .map_err(|_| ZPayError::InvalidRequest)?;
        let body = if let Some(webhook_url) = self.webhook_url.as_deref() {
            let webhook_url =
                serde_json::to_string(webhook_url).map_err(|_| ZPayError::InvalidRequest)?;
            format!(
                "{{\"amount\":{amount},\"payerName\":{payer_name},\"description\":{description},\"idempotencyKey\":{idempotency_key},\"webhookUrl\":{webhook_url}}}"
            )
        } else {
            format!(
                "{{\"amount\":{amount},\"payerName\":{payer_name},\"description\":{description},\"idempotencyKey\":{idempotency_key}}}"
            )
        };

        let response = self
            .client
            .post(format!("{}/payments", self.base_url))
            .headers(self.auth_headers())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| ZPayError::OutcomeUnknown)?;
        self.parse_payment_response(response, true).await
    }

    /// Retrieves an existing payment after a retry or an uncertain create
    /// outcome. This is a read and never creates another charge.
    pub async fn get_payment(&self, payment_id: &str) -> Result<ZPayPayment, ZPayError> {
        if payment_id.trim().is_empty()
            || payment_id.len() > 200
            || payment_id.chars().any(char::is_whitespace)
        {
            return Err(ZPayError::InvalidRequest);
        }
        let mut url = Url::parse(&format!("{}/payments/", self.base_url))
            .map_err(|_| ZPayError::InvalidBaseUrl)?;
        url.path_segments_mut()
            .map_err(|_| ZPayError::InvalidBaseUrl)?
            .pop_if_empty()
            .push(payment_id);

        let response = self
            .client
            .get(url)
            .headers(self.auth_headers())
            .send()
            .await?;
        self.parse_payment_response(response, false).await
    }

    pub fn provider_key(&self) -> &str {
        &self.provider_key
    }

    pub fn is_sandbox(&self) -> bool {
        self.sandbox
    }

    fn auth_headers(&self) -> reqwest::header::HeaderMap {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("client-id", self.client_id.clone());
        headers.insert("client-secret", self.client_secret.clone());
        headers
    }

    async fn parse_payment_response(
        &self,
        response: reqwest::Response,
        require_qr: bool,
    ) -> Result<ZPayPayment, ZPayError> {
        let status = response.status();
        if !status.is_success() {
            return Err(ZPayError::HttpStatus(status));
        }
        let body = response
            .bytes()
            .await
            .map_err(|_| ZPayError::OutcomeUnknown)?;
        let parsed: PaymentResponse =
            serde_json::from_slice(&body).map_err(|_| ZPayError::InvalidResponse)?;
        if parsed.payment_id.trim().is_empty() || parsed.status.trim().is_empty() {
            return Err(ZPayError::InvalidResponse);
        }
        if require_qr
            && parsed.status == "pending"
            && parsed.copy_paste.is_none()
            && parsed.qr_code_base64.is_none()
            && parsed.qr_code_url.is_none()
        {
            return Err(ZPayError::InvalidResponse);
        }
        let amount_cents = parsed
            .amount
            .as_ref()
            .map(parse_brl_amount_cents)
            .transpose()?;
        Ok(ZPayPayment {
            payment_id: parsed.payment_id,
            status: parsed.status,
            copy_paste: parsed.copy_paste,
            qr_code_base64: parsed.qr_code_base64,
            qr_code_url: parsed.qr_code_url,
            amount_cents,
        })
    }
}

/// Verify Z.PAY HMAC-SHA256 over timestamp + dot + the exact raw body.
/// Timestamp tolerance is five minutes; comparison is constant-time.
pub fn verify_webhook_signature(
    secret: &str,
    timestamp: &str,
    signature: &str,
    raw_body: &[u8],
    now_unix_seconds: i64,
) -> Result<(), WebhookVerificationError> {
    if timestamp.is_empty() || !timestamp.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(WebhookVerificationError::InvalidTimestamp);
    }
    let timestamp_value = timestamp
        .parse::<i64>()
        .map_err(|_| WebhookVerificationError::InvalidTimestamp)?;
    if now_unix_seconds.abs_diff(timestamp_value) > 300 {
        return Err(WebhookVerificationError::StaleTimestamp);
    }
    let signature_bytes = decode_hex(signature)?;
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|_| WebhookVerificationError::InvalidSignature)?;
    mac.update(timestamp.as_bytes());
    mac.update(b".");
    mac.update(raw_body);
    mac.verify_slice(&signature_bytes)
        .map_err(|_| WebhookVerificationError::SignatureMismatch)
}

pub async fn reconcile_zpay_payment_attempts(
    pool: &PgPool,
    client: &ZPayClient,
    batch_size: i64,
) -> Result<u64, ZPayReconciliationError> {
    let candidates: Vec<ZPayReconciliationCandidate> = sqlx::query_as(
        "WITH candidates AS (
             SELECT id
               FROM commerce_payment_attempts
              WHERE provider = $1
                AND currency = 'BRL'
                AND provider_reference IS NOT NULL
                AND (
                    status IN ('pending', 'processing')
                    OR (
                        status IN ('failed', 'cancelled')
                        AND updated_at >= now() - interval '24 hours'
                    )
                )
                AND (
                    provider_last_checked_at IS NULL
                    OR provider_last_checked_at <= now() - CASE
                        WHEN status IN ('pending', 'processing') THEN interval '30 seconds'
                        ELSE interval '5 minutes'
                    END
                )
              ORDER BY COALESCE(provider_last_checked_at, created_at), created_at, id
              LIMIT $2
              FOR UPDATE SKIP LOCKED
         )
         UPDATE commerce_payment_attempts AS attempt
            SET provider_last_checked_at = now()
           FROM candidates
          WHERE attempt.id = candidates.id
         RETURNING attempt.id AS attempt_id, attempt.provider_reference, attempt.amount",
    )
    .bind(client.provider_key())
    .bind(batch_size.clamp(1, 500))
    .fetch_all(pool)
    .await?;

    let mut reconciled = 0_u64;
    for candidate in candidates {
        let payment = match client.get_payment(&candidate.provider_reference).await {
            Ok(payment) => payment,
            Err(error) => {
                tracing::warn!(
                    attempt_id = %candidate.attempt_id,
                    error = %error,
                    "Z.PAY payment status lookup failed"
                );
                continue;
            }
        };

        if payment.payment_id != candidate.provider_reference
            || payment.amount_cents != Some(candidate.amount)
        {
            tracing::warn!(
                attempt_id = %candidate.attempt_id,
                "Z.PAY payment status did not match the stored payment snapshot"
            );
            continue;
        }

        let (kind, status) = match payment.status.as_str() {
            "paid" | "succeeded" => (VerifiedPaymentEventKind::Succeeded, "paid"),
            "failed" => (VerifiedPaymentEventKind::Failed, "failed"),
            "expired" | "cancelled" => (VerifiedPaymentEventKind::Cancelled, "expired"),
            _ => continue,
        };
        let payload = format!(
            "zpay-status-sync:{}:{}:BRL:{}",
            payment.payment_id, status, candidate.amount
        )
        .into_bytes();
        let event = record_verified_payment_event(
            pool,
            RecordVerifiedPaymentEvent {
                attempt_id: candidate.attempt_id,
                provider: client.provider_key().to_owned(),
                provider_event_id: format!("sync:{}:{status}", payment.payment_id),
                kind,
                currency: "BRL".to_owned(),
                amount: candidate.amount,
                payload,
            },
        )
        .await?;
        if !event.replayed {
            reconciled += 1;
        }
    }

    Ok(reconciled)
}

#[cfg(test)]
pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}

fn decode_hex(value: &str) -> Result<Vec<u8>, WebhookVerificationError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(WebhookVerificationError::InvalidSignature);
    }
    let mut decoded = Vec::with_capacity(32);
    for pair in value.as_bytes().chunks_exact(2) {
        let high = hex_nibble(pair[0]).ok_or(WebhookVerificationError::InvalidSignature)?;
        let low = hex_nibble(pair[1]).ok_or(WebhookVerificationError::InvalidSignature)?;
        decoded.push((high << 4) | low);
    }
    Ok(decoded)
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

pub fn parse_brl_amount_cents(value: &serde_json::Number) -> Result<i64, ZPayError> {
    let decimal = value.to_string();
    let (whole, fraction) = decimal.split_once('.').unwrap_or((&decimal, "0"));
    if whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.is_empty()
        || fraction.len() > 2
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(ZPayError::InvalidResponse);
    }
    let whole = whole
        .parse::<i64>()
        .map_err(|_| ZPayError::InvalidResponse)?;
    let fraction = if fraction.len() == 1 {
        format!("{fraction}0")
    } else {
        fraction.to_owned()
    }
    .parse::<i64>()
    .map_err(|_| ZPayError::InvalidResponse)?;
    whole
        .checked_mul(100)
        .and_then(|amount| amount.checked_add(fraction))
        .ok_or(ZPayError::InvalidResponse)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_brl_as_exact_integer_cents() {
        let amount = serde_json::json!(24.5);
        assert_eq!(
            parse_brl_amount_cents(amount.as_number().unwrap()).unwrap(),
            2450
        );
        let minimum = serde_json::json!(2);
        assert_eq!(
            parse_brl_amount_cents(minimum.as_number().unwrap()).unwrap(),
            200
        );
    }

    #[test]
    fn rejects_insecure_remote_base_urls_and_accepts_https() {
        assert!(matches!(
            ZPayClient::new(
                "client-id".to_owned(),
                "client-secret".to_owned(),
                "https://payments.example.test/api/v1".to_owned(),
                None,
            ),
            Err(ZPayError::InvalidBaseUrl)
        ));
        assert!(matches!(
            ZPayClient::new(
                "client-id".to_owned(),
                "client-secret".to_owned(),
                "http://payments.example.test/api/v1".to_owned(),
                None,
            ),
            Err(ZPayError::InvalidBaseUrl)
        ));
        let production = ZPayClient::new(
            "client-id".to_owned(),
            "client-secret".to_owned(),
            "https://zpaysolution.com/api/v1".to_owned(),
            None,
        )
        .expect("build production Z.PAY client");
        assert!(!production.is_sandbox());
        assert_eq!(production.provider_key(), "zpay");
    }

    #[test]
    fn sandbox_requires_https_webhook_and_uses_separate_provider_key() {
        assert!(matches!(
            ZPayClient::new(
                "client-id".to_owned(),
                "client-secret".to_owned(),
                "https://zpaysolution.com/api/v1/sandbox".to_owned(),
                None,
            ),
            Err(ZPayError::MissingWebhookUrl)
        ));
        let client = ZPayClient::new(
            "client-id".to_owned(),
            "client-secret".to_owned(),
            "https://zpaysolution.com/api/v1/sandbox".to_owned(),
            Some("https://shop.example.test/v1/webhooks/zpay".to_owned()),
        )
        .expect("build sandbox Z.PAY client");
        assert!(client.is_sandbox());
        assert_eq!(client.provider_key(), "zpay_sandbox");
    }

    #[test]
    fn rejects_amounts_with_sub_cent_precision_and_overflow() {
        let fractional_cent = serde_json::json!(1.234);
        assert!(matches!(
            parse_brl_amount_cents(fractional_cent.as_number().unwrap()),
            Err(ZPayError::InvalidResponse)
        ));
        let negative = serde_json::json!(-1.0);
        assert!(matches!(
            parse_brl_amount_cents(negative.as_number().unwrap()),
            Err(ZPayError::InvalidResponse)
        ));
    }

    #[test]
    fn verifies_timestamped_webhook_hmac() {
        let secret = "zwhsec-test-secret";
        let timestamp = "1800000000";
        let body = br#"{"event":"payment.paid"}"#;
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(timestamp.as_bytes());
        mac.update(b".");
        mac.update(body);
        let signature = encode_hex(&mac.finalize().into_bytes());

        assert_eq!(
            verify_webhook_signature(secret, timestamp, &signature, body, 1_800_000_000),
            Ok(())
        );
        assert_eq!(
            verify_webhook_signature(secret, timestamp, &signature, body, 1_800_000_301),
            Err(WebhookVerificationError::StaleTimestamp)
        );
        assert_eq!(
            verify_webhook_signature(secret, timestamp, "00", body, 1_800_000_000),
            Err(WebhookVerificationError::InvalidSignature)
        );
    }

    #[tokio::test]
    async fn retrieves_pending_payment_without_qr_fields() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock provider");
        let address = listener.local_addr().expect("read mock provider address");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept provider request");
            let mut request = Vec::new();
            let mut chunk = [0_u8; 1024];
            loop {
                let read = stream
                    .read(&mut chunk)
                    .await
                    .expect("read provider request");
                assert!(read > 0);
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
            assert!(request.starts_with("get /api/v1/sandbox/payments/mock-payment "));
            assert!(request.contains("client-id: client-id"));
            assert!(request.contains("client-secret: client-secret"));
            let body = r#"{"paymentId":"mock-payment","status":"pending","amount":24.50}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write provider response");
        });

        let client = ZPayClient::new(
            "client-id".to_owned(),
            "client-secret".to_owned(),
            format!("http://{address}/api/v1/sandbox"),
            Some("https://shop.example.test/v1/webhooks/zpay".to_owned()),
        )
        .expect("build mock sandbox client");
        let payment = client
            .get_payment("mock-payment")
            .await
            .expect("retrieve provider payment");
        assert_eq!(payment.payment_id, "mock-payment");
        assert_eq!(payment.status, "pending");
        assert_eq!(payment.amount_cents, Some(2450));
        server.await.expect("mock provider server completed");
    }

    #[tokio::test]
    async fn creates_pix_with_exact_amount_and_persisted_idempotency_key() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock provider");
        let address = listener.local_addr().expect("read mock provider address");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept provider request");
            let mut request = Vec::new();
            let mut chunk = [0_u8; 1024];
            let expected_length = loop {
                let read = stream
                    .read(&mut chunk)
                    .await
                    .expect("read provider request");
                assert!(read > 0);
                request.extend_from_slice(&chunk[..read]);
                if let Some(header_end) =
                    request.windows(4).position(|window| window == b"\r\n\r\n")
                {
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().expect("content length"))
                        })
                        .expect("content-length header");
                    if request.len() >= header_end + 4 + content_length {
                        break content_length;
                    }
                }
            };
            let header_end = request
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .expect("request headers");
            let headers = String::from_utf8_lossy(&request[..header_end]);
            let body =
                String::from_utf8_lossy(&request[header_end + 4..header_end + 4 + expected_length]);
            assert!(headers.starts_with("POST /api/v1/sandbox/payments HTTP/1.1"));
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("client-id: client-id")
            );
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("client-secret: client-secret")
            );
            assert!(body.contains(r#""amount":24.50"#));
            assert!(body.contains(r#""idempotencyKey":"mpt-stable-attempt""#));
            assert!(body.contains(r#""webhookUrl":"https://shop.example.test/v1/webhooks/zpay""#));

            let response_body = r#"{"paymentId":"pay-123","status":"pending","copyPaste":"pix-copy-paste","qrCodeBase64":"YWJj","qrcodeUrl":"https://pay.example.test/qr","amount":24.5}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write provider response");
        });

        let client = ZPayClient::new(
            "client-id".to_owned(),
            "client-secret".to_owned(),
            format!("http://{address}/api/v1/sandbox"),
            Some("https://shop.example.test/v1/webhooks/zpay".to_owned()),
        )
        .expect("build mock Z.PAY client");
        let payment = client
            .create_pix(2450, "Test Customer", "Test order", "mpt-stable-attempt")
            .await
            .expect("create Pix payment against mock provider");
        assert_eq!(payment.payment_id, "pay-123");
        assert_eq!(payment.amount_cents, Some(2450));
        assert_eq!(payment.copy_paste.as_deref(), Some("pix-copy-paste"));
        assert_eq!(
            payment.qr_code_url.as_deref(),
            Some("https://pay.example.test/qr")
        );
        server.await.expect("mock provider task");
    }
}
