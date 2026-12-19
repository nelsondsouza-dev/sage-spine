use std::net::IpAddr;
use std::time::Duration;

use crate::error::{Result, SpineError};
use crate::store::{AlertOutboxRow, SpineStore};
use crate::telemetry::scrub_text;

/// HTTP timeout applied to every delivery attempt.
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);
/// TCP/TLS connection timeout, shorter than the whole request budget.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct DeliveryTarget {
    pub endpoint_url: String,
    pub bot_token: Option<String>,
    pub chat_id: String,
}

#[derive(Debug, Clone)]
pub struct HttpAlertClient {
    pub target: DeliveryTarget,
    pub http: reqwest::Client,
    /// Set when the hardened client could not be built. Delivery then fails
    /// closed instead of silently falling back to a permissive client.
    init_error: Option<String>,
}

impl HttpAlertClient {
    pub fn new(target: DeliveryTarget) -> Self {
        match Self::try_new(target.clone()) {
            Ok(client) => client,
            Err(error) => Self {
                target,
                // Never used for delivery: `init_error` makes `deliver` fail.
                http: reqwest::Client::new(),
                init_error: Some(error.to_string()),
            },
        }
    }

    /// Build the hardened client, or fail rather than deliver with a
    /// permissive one.
    ///
    /// # Errors
    /// [`SpineError::Delivery`] if reqwest cannot build the client.
    pub fn try_new(target: DeliveryTarget) -> Result<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(DELIVERY_TIMEOUT)
            .build()
            .map_err(|error| {
                delivery_error(
                    format!("could not build the alert HTTP client: {error}"),
                    target.bot_token.as_deref(),
                )
            })?;
        Ok(Self {
            target,
            http,
            init_error: None,
        })
    }

    pub async fn deliver(&self, row: &AlertOutboxRow) -> Result<String> {
        if let Some(error) = &self.init_error {
            return Err(delivery_error(
                error.clone(),
                self.target.bot_token.as_deref(),
            ));
        }
        let endpoint = validate_endpoint(&self.target.endpoint_url)?;
        let client_msg_id = client_msg_id(row);
        let payload = serde_json::json!({
            "chat_id": self.target.chat_id.as_str(),
            "text": row.summary.as_str(),
            "outbox_id": row.id.as_str(),
            "incident_id": row.incident_id.as_str(),
            "channel_key": row.channel_key.as_str(),
            "client_msg_id": client_msg_id.as_str(),
        });

        let mut request = self
            .http
            .post(endpoint)
            .header("Idempotency-Key", client_msg_id.as_str())
            .json(&payload);
        if let Some(token) = self.target.bot_token.as_deref() {
            if !token.is_empty() {
                request = request.bearer_auth(token);
            }
        }

        let token = self.target.bot_token.as_deref();
        let response = request.send().await.map_err(|error| {
            delivery_error(
                format!("request to {} failed: {error}", self.target.endpoint_url),
                token,
            )
        })?;

        let status = response.status();
        let body = response.text().await.map_err(|error| {
            delivery_error(
                format!(
                    "reading response from {} failed: {error}",
                    self.target.endpoint_url
                ),
                token,
            )
        })?;

        if !status.is_success() {
            return Err(delivery_error(
                format!("endpoint returned HTTP {status}: {body}"),
                token,
            ));
        }

        Ok(remote_msg_id_from_body(&body))
    }
}

/// Delivery is HTTPS-only except for explicit loopback HTTP, so a bearer
/// token can never be sent in clear text off the local host.
fn validate_endpoint(endpoint: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(endpoint)
        .map_err(|error| SpineError::Validation(format!("invalid alert endpoint: {error}")))?;
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_loopback_host(url.host_str()) => Ok(url),
        "http" => Err(SpineError::Validation(format!(
            "refusing plaintext HTTP alert endpoint {}: only loopback hosts are allowed",
            url.host_str().unwrap_or("<none>")
        ))),
        scheme => Err(SpineError::Validation(format!(
            "refusing alert endpoint with unsupported scheme {scheme:?}"
        ))),
    }
}

fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    unbracketed
        .parse::<IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

/// Stable per-attempt idempotency key.
///
/// `sends` is incremented by `begin_send` before delivery, so each HTTP
/// attempt gets a distinct key while a retry of the same attempt would reuse
/// it. The key is also recorded verbatim in `delivery_receipts`.
pub fn client_msg_id(row: &AlertOutboxRow) -> String {
    format!("{}:attempt:{}", row.id, row.sends)
}

fn delivery_error(message: String, bot_token: Option<&str>) -> SpineError {
    let scrubbed = match bot_token {
        Some(token) if !token.is_empty() => scrub_text(&message, &[token]),
        _ => message,
    };
    SpineError::Delivery(scrubbed)
}

fn remote_msg_id_from_body(body: &str) -> String {
    let value: serde_json::Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => return "ok".to_owned(),
    };

    for pointer in ["/message_id", "/result/message_id"] {
        if let Some(id) = value.pointer(pointer) {
            if let Some(text) = id.as_str() {
                if !text.is_empty() {
                    return text.to_owned();
                }
            }
            if let Some(number) = id.as_i64() {
                return number.to_string();
            }
            if let Some(number) = id.as_u64() {
                return number.to_string();
            }
        }
    }

    "ok".to_owned()
}

pub async fn flush_pending(
    store: &SpineStore,
    client: &HttpAlertClient,
    now: i64,
) -> Result<usize> {
    const MAX_CONCURRENT_DELIVERIES: usize = 8;

    let mut ready = Vec::new();
    for row in store.list_pending()? {
        if row.sends >= row.max_sends {
            store.abandon_pending(&row.id, now)?;
            continue;
        }
        ready.push(store.begin_send(&row.id, now)?);
    }

    if ready.is_empty() {
        return Ok(0);
    }

    let mut delivered = 0usize;
    let mut join_set = tokio::task::JoinSet::new();
    let mut first_db_error: Option<SpineError> = None;

    for sent in ready {
        if join_set.len() >= MAX_CONCURRENT_DELIVERIES {
            if let Some(joined) = join_set.join_next().await {
                collect_completion(store, joined, now, &mut delivered, &mut first_db_error);
            }
        }
        let task_client = client.clone();
        join_set.spawn(async move {
            let outcome = task_client.deliver(&sent).await;
            (sent, outcome)
        });
    }

    while let Some(joined) = join_set.join_next().await {
        collect_completion(store, joined, now, &mut delivered, &mut first_db_error);
    }

    if let Some(err) = first_db_error {
        return Err(err);
    }

    Ok(delivered)
}

fn collect_completion(
    store: &SpineStore,
    joined: std::result::Result<(AlertOutboxRow, Result<String>), tokio::task::JoinError>,
    now: i64,
    delivered: &mut usize,
    first_db_error: &mut Option<SpineError>,
) {
    if let Err(err) = handle_delivery_completion(store, joined, now, delivered) {
        if first_db_error.is_none() {
            *first_db_error = Some(err);
        }
    }
}

fn handle_delivery_completion(
    store: &SpineStore,
    joined: std::result::Result<(AlertOutboxRow, Result<String>), tokio::task::JoinError>,
    now: i64,
    delivered: &mut usize,
) -> Result<()> {
    let (sent, outcome) =
        joined.map_err(|err| SpineError::Delivery(format!("delivery task failed: {err}")))?;
    match outcome {
        Ok(remote_msg_id) => {
            store.record_arrived_receipt(&sent.id, &client_msg_id(&sent), &remote_msg_id, now)?;
            *delivered = delivered.saturating_add(1);
        }
        Err(error) => {
            // The error is already scrubbed by `delivery_error`; log only
            // that form, never the raw request or bearer token.
            tracing::debug!(error = %error, "alert delivery attempt failed");
            // A failed transport attempt returns the row to `pending` so a
            // later flush can retry it until `max_sends` is exhausted.
            store.mark_send_failed(&sent.id, now)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alert_machine::{IncidentState, OutboxState};

    fn sample_row(id: &str, sends: u32) -> AlertOutboxRow {
        AlertOutboxRow {
            id: id.to_owned(),
            channel_key: "chan".to_owned(),
            incident_id: "incident".to_owned(),
            summary: "degraded".to_owned(),
            outbox_state: OutboxState::Sent,
            incident_state: IncidentState::Open,
            sends,
            max_sends: 3,
            owed: true,
            ambiguous: 0,
            created_at: 1,
            updated_at: 2,
        }
    }

    fn target(url: &str, token: Option<&str>) -> DeliveryTarget {
        DeliveryTarget {
            endpoint_url: url.to_owned(),
            bot_token: token.map(str::to_owned),
            chat_id: "chat".to_owned(),
        }
    }

    #[test]
    fn client_msg_id_is_unique_per_attempt() {
        assert_eq!(
            client_msg_id(&sample_row("outbox-1", 1)),
            "outbox-1:attempt:1"
        );
        assert_eq!(
            client_msg_id(&sample_row("outbox-1", 2)),
            "outbox-1:attempt:2"
        );
        assert_ne!(
            client_msg_id(&sample_row("outbox-1", 1)),
            client_msg_id(&sample_row("outbox-1", 2))
        );
    }

    #[test]
    fn remote_msg_id_prefers_flat_then_nested_then_fallback() {
        assert_eq!(
            remote_msg_id_from_body(r#"{"message_id":42,"result":{"message_id":7}}"#),
            "42"
        );
        assert_eq!(
            remote_msg_id_from_body(r#"{"result":{"message_id":"nested-id"}}"#),
            "nested-id"
        );
        assert_eq!(remote_msg_id_from_body(r#"{"ok":true}"#), "ok");
        assert_eq!(remote_msg_id_from_body("not json"), "ok");
        assert_eq!(remote_msg_id_from_body(r#"{"message_id":null}"#), "ok");
    }

    #[test]
    fn delivery_error_redacts_bot_token() {
        let error = delivery_error(
            "request to https://api.telegram.org/botsecret-token/sendMessage failed".to_owned(),
            Some("secret-token"),
        );
        let text = error.to_string();
        assert!(!text.contains("secret-token"));
        assert!(text.contains("[REDACTED]"));
    }

    #[test]
    fn endpoint_policy_allows_https_and_loopback_http_only() {
        for allowed in [
            "https://api.telegram.org/bot123/sendMessage",
            "http://127.0.0.1:8080/sendMessage",
            "http://localhost:8080/sendMessage",
            "http://[::1]:8080/sendMessage",
        ] {
            assert!(validate_endpoint(allowed).is_ok(), "{allowed}");
        }
        for refused in [
            "http://api.telegram.org/bot123/sendMessage",
            "http://192.168.1.10/sendMessage",
            "http://example.com/sendMessage",
            "ftp://127.0.0.1/sendMessage",
            "not a url",
        ] {
            assert!(validate_endpoint(refused).is_err(), "{refused}");
        }
    }

    #[tokio::test]
    async fn non_loopback_http_fails_closed_without_contacting_the_network() {
        let client = HttpAlertClient::new(target(
            "http://example.com/bot-secret-token/sendMessage",
            Some("bot-secret-token"),
        ));
        let error = client
            .deliver(&sample_row("outbox-1", 1))
            .await
            .expect_err("plaintext off-host delivery must fail");
        let text = error.to_string();
        assert!(!text.contains("bot-secret-token"), "{text}");
        assert!(
            text.contains("loopback") || text.contains("refusing"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn delivery_errors_never_echo_the_bearer_token() {
        // Port 1 on loopback is refused immediately; the endpoint path also
        // embeds the token so either source would leak it without scrubbing.
        let client = HttpAlertClient::new(target(
            "http://127.0.0.1:1/bot-secret-token/sendMessage",
            Some("bot-secret-token"),
        ));
        let error = client
            .deliver(&sample_row("outbox-1", 1))
            .await
            .expect_err("refused connection must be an error");
        let text = error.to_string();
        assert!(!text.contains("bot-secret-token"), "{text}");
    }
}

#[cfg(test)]
#[path = "perf_tests.rs"]
mod perf_tests;
