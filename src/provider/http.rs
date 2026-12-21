use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::StatusCode;

#[derive(Clone, Copy, Debug)]
pub struct HttpRetryOptions {
    pub max_attempts: u32,
    pub initial_delay_ms: u64,
}

impl Default for HttpRetryOptions {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_delay_ms: 400,
        }
    }
}

pub fn build_http_client() -> reqwest::Client {
    http_client_builder().build().expect("reqwest client")
}

/// Install the ring provider as the process-wide rustls default.
///
/// reqwest's `rustls-no-provider` feature deliberately leaves provider
/// selection to the app: `CryptoProvider::get_default()` is `None` until
/// someone calls `install_default()`, and reqwest panics at client-build time
/// otherwise. `Once` + ignored error = idempotent, race-safe.
pub(crate) fn ensure_tls_provider() {
    use std::sync::Once;
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        // `ring::default_provider` is deprecated only because ring lacks
        // post-quantum key exchange (X25519MLKEM768 — aws-lc-rs only).
        // Classical X25519 is standard on every provider endpoint we target,
        // and ring keeps the binary ~450 KB smaller with no C toolchain.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let _ = provider.install_default();
    });
}

/// Shared base (timeouts) — callers needing custom policies (`web_fetch`'s
/// redirect deny-list) add them on top.
pub(crate) fn http_client_builder() -> reqwest::ClientBuilder {
    ensure_tls_provider();
    reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .connect_timeout(Duration::from_secs(30))
}

pub fn auth_headers(api_key: &str) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {api_key}")).context("invalid api key header")?,
    );
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Ok(headers)
}

pub fn retriable_status(status: StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504)
}

/// A billing exhaustion is not congestion — every retry would get the same
/// answer, so don't spend the backoff (codex #6340 parity). Wording differs
/// per provider: OpenAI sends the `insufficient_quota` error code, Z.AI/GLM
/// 429s with `Invoking LLM failed due to insufficient balance` (code 1302),
/// MiniMax bodies say `insufficient balance`, Chinese deployments use
/// 余额不足. Matched case-insensitively; `insufficient` alone would also
/// catch `insufficient permissions`-style auth errors, so the balance/quota
/// co-word is required.
pub(crate) fn billing_exhausted(body: &str) -> bool {
    let b = body.to_lowercase();
    b.contains("insufficient_quota")
        || (b.contains("insufficient") && b.contains("balance"))
        || b.contains("余额不足")
}

pub fn retriable_error(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_request() || err.is_body()
}

/// POST JSON with bounded retries on transport errors and retriable HTTP statuses.
/// Provider-stated wait on a retried response (`Retry-After: <secs>`;
/// HTTP-date form is rare on these APIs — only seconds are honored), capped
/// so a huge hint can't park a turn for minutes.
const MAX_RETRY_AFTER_SECS: u64 = 30;

fn retry_after_delay(resp: &reqwest::Response) -> Option<Duration> {
    let raw = resp.headers().get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let secs = raw.trim().parse::<u64>().ok()?.min(MAX_RETRY_AFTER_SECS);
    Some(Duration::from_secs(secs))
}

/// Resolves when the watch flag flips to true; parks forever if the sender
/// drops without cancelling (nothing left to interrupt).
pub(crate) async fn cancel_wakeup(rx: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Sleep that aborts on cancel — retry backoff must not outlive an interrupt.
async fn interruptible_sleep(
    delay: Duration,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> Result<()> {
    match cancel {
        Some(rx) => {
            let mut rx = rx.clone();
            tokio::select! {
                _ = tokio::time::sleep(delay) => Ok(()),
                _ = async {
                    loop {
                        if *rx.borrow() { break; }
                        if rx.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                } => anyhow::bail!(super::INTERRUPTED),
            }
        }
        None => {
            tokio::time::sleep(delay).await;
            Ok(())
        }
    }
}

pub async fn post_json_with_retry<T: serde::Serialize + ?Sized>(
    client: &reqwest::Client,
    url: &str,
    headers: HeaderMap,
    body: &T,
    opts: HttpRetryOptions,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> Result<reqwest::Response> {
    let max_attempts = opts.max_attempts.max(1);
    let mut delay = Duration::from_millis(opts.initial_delay_ms);
    let mut last_err: Option<anyhow::Error> = None;

    for attempt in 0..max_attempts {
        // `send()` waits on connect + response headers — the one phase with no
        // other cancel check (the stream loop only polls per-chunk). A hung
        // endpoint would park the turn for the full 120s client timeout.
        let sent = match cancel {
            Some(rx) => {
                let mut rx = rx.clone();
                tokio::select! {
                    res = client.post(url).headers(headers.clone()).json(body).send() => res,
                    _ = cancel_wakeup(&mut rx) => {
                        anyhow::bail!(crate::provider::INTERRUPTED)
                    }
                }
            }
            None => client.post(url).headers(headers.clone()).json(body).send().await,
        };
        match sent {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() || !retriable_status(status) || attempt + 1 >= max_attempts
                {
                    return Ok(resp);
                }
                // Provider hint wins over our exponential guess.
                let wait = retry_after_delay(&resp).map_or(delay, |hint| delay.max(hint));
                let body = error_body_capped(resp).await;
                if billing_exhausted(&body) {
                    // Name the cause and keep the provider's own message —
                    // a new billing wording still lands in the transcript
                    // where the user can act on it (top up / switch model).
                    let msg = api_error_message(&body).unwrap_or_else(|| body.trim().to_string());
                    let msg: String = msg.chars().take(200).collect();
                    return Err(anyhow::anyhow!(
                        "provider quota/billing exhausted (insufficient balance) — {msg}"
                    ));
                }
                interruptible_sleep(wait, cancel).await?;
                delay = delay.saturating_mul(2);
            }
            Err(e) => {
                if retriable_error(&e) && attempt + 1 < max_attempts {
                    interruptible_sleep(delay, cancel).await?;
                    delay = delay.saturating_mul(2);
                    last_err = Some(e.into());
                    continue;
                }
                return Err(e.into());
            }
        }
    }

    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("http post failed after retries")))
}

/// Read at most `MAX_ERROR_BODY` bytes of an error response body. Error pages
/// (HTML dumps, proxies) can be arbitrarily large and the text lands in the
/// transcript/error history — bound the read, not just the display.
const MAX_ERROR_BODY: usize = 4 * 1024;

pub(crate) async fn error_body_capped(mut resp: reqwest::Response) -> String {
    let mut buf = Vec::new();
    while buf.len() < MAX_ERROR_BODY {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                let take = (MAX_ERROR_BODY - buf.len()).min(chunk.len());
                buf.extend_from_slice(&chunk[..take]);
            }
            _ => break,
        }
    }
    String::from_utf8_lossy(&buf[..buf.len().min(MAX_ERROR_BODY)]).into_owned()
}

/// Success bodies need the whole payload but still a bound — a misbehaving
/// endpoint/proxy can stream GBs inside the HTTP timeout.
const MAX_RESPONSE_BODY: usize = 16 * 1024 * 1024;

pub(crate) async fn response_body(resp: reqwest::Response) -> Result<String> {
    body_capped(resp, MAX_RESPONSE_BODY).await
}

async fn body_capped(mut resp: reqwest::Response, max: usize) -> Result<String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if buf.len() + chunk.len() > max {
            anyhow::bail!("response body exceeds {max} bytes");
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Short message from common API error shapes: `{"error":{"message":…}}`,
/// `{"error":{"msg"/"detail":…}}`, `{"error":"…"}`, or `{"message":"…"}`.
/// Falls back to `None` so callers show the (capped) raw body.
pub(crate) fn api_error_message(body: &str) -> Option<String> {
    let doc: serde_json::Value = serde_json::from_str(body).ok()?;
    let str_at = |v: &serde_json::Value| {
        v.as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    if let Some(err) = doc.get("error") {
        if let Some(s) = str_at(err) {
            return Some(s);
        }
        for key in ["message", "msg", "detail"] {
            if let Some(s) = err.get(key).and_then(&str_at) {
                return Some(s);
            }
        }
    }
    doc.get("message").and_then(str_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Manual TLS-provider smoke check (network required — never runs in CI):
    /// `cargo test --release -- --ignored live_tls_handshake`
    /// Pins that the rustls provider swap (ring via `rustls-no-provider`) still
    /// completes a real HTTPS handshake through `build_http_client()`.
    #[tokio::test]
    #[ignore = "live network"]
    async fn live_tls_handshake() {
        let client = build_http_client();
        let resp = client
            .get("https://example.com")
            .header("user-agent", "freeloop-tls-check")
            .send()
            .await
            .expect("HTTPS request through provider TLS stack");
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.text().await.unwrap();
        assert!(body.contains("Example Domain"), "unexpected body");
    }

    #[test]
    fn retriable_codes() {
        assert!(retriable_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(retriable_status(StatusCode::BAD_GATEWAY));
        assert!(!retriable_status(StatusCode::BAD_REQUEST));
    }

    #[test]
    fn billing_exhausted_covers_provider_wordings() {
        // OpenAI error code (original marker).
        assert!(billing_exhausted(
            r#"{"error":{"type":"insufficient_quota","message":"quota exceeded"}}"#
        ));
        // Z.AI/GLM: 429 code 1302 wording — the wording that used to miss the
        // check entirely and burn the whole retry ladder every turn.
        assert!(billing_exhausted(
            r#"{"error":{"code":"1302","message":"Invoking LLM failed due to insufficient balance"}}"#
        ));
        // MiniMax-style plain phrase (any word order of the co-words).
        assert!(billing_exhausted("balance insufficient for this request"));
        // Chinese deployments.
        assert!(billing_exhausted("{\"error\":{\"message\":\"余额不足\"}}"));
        // NOT billing: auth phrasing that shares "insufficient".
        assert!(!billing_exhausted("insufficient permissions for this key"));
        assert!(!billing_exhausted("rate limit exceeded, retry later"));
        assert!(!billing_exhausted(""));
    }

    #[test]
    fn api_error_message_covers_common_shapes() {
        assert_eq!(
            api_error_message(r#"{"error":{"message":"bad key"}}"#).as_deref(),
            Some("bad key")
        );
        assert_eq!(
            api_error_message(r#"{"error":"rate limited"}"#).as_deref(),
            Some("rate limited")
        );
        assert_eq!(
            api_error_message(r#"{"error":{"msg":"nope"}}"#).as_deref(),
            Some("nope")
        );
        assert_eq!(
            api_error_message(r#"{"message":"quota"}"#).as_deref(),
            Some("quota")
        );
        assert!(api_error_message("<html>500</html>").is_none());
        assert!(api_error_message(r#"{"error":{}}"#).is_none());
    }

    /// Serve one raw response on a local listener. `reqwest::Response::from`
    /// needs the `http` crate, so tests exercise real responses instead of
    /// adding a dependency.
    fn serve_once(status: &str, body: &[u8]) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = body.to_vec();
        let head = format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            use std::io::{Read, Write};
            // Drain the request before responding — replying first trips
            // hyper's UnexpectedMessage.
            let mut req = Vec::new();
            let mut chunk = [0u8; 2048];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&chunk[..n]);
            }
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        });
        format!("http://127.0.0.1:{port}")
    }

    #[tokio::test]
    async fn error_body_is_capped() {
        let big = "x".repeat(MAX_ERROR_BODY * 3);
        let url = serve_once("500 Internal Server Error", big.as_bytes());
        let resp = reqwest::get(format!("{url}/err")).await.unwrap();
        let body = error_body_capped(resp).await;
        assert_eq!(body.len(), MAX_ERROR_BODY);
    }

    #[tokio::test]
    async fn response_body_bails_past_cap() {
        let body = "x".repeat(1024);
        let url = serve_once("200 OK", body.as_bytes());
        let resp = reqwest::get(format!("{url}/big")).await.unwrap();
        let err = body_capped(resp, 512).await.unwrap_err();
        assert!(err.to_string().contains("exceeds"), "got {err}");

        let url = serve_once("200 OK", body.as_bytes());
        let resp = reqwest::get(format!("{url}/ok")).await.unwrap();
        assert_eq!(body_capped(resp, 2048).await.unwrap().len(), 1024);
    }

    /// Accept and hold the request open without ever responding.
    fn serve_hang() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            std::thread::sleep(std::time::Duration::from_secs(300));
        });
        format!("http://127.0.0.1:{port}")
    }

    #[tokio::test]
    async fn cancel_interrupts_response_head_wait() {
        let url = serve_hang();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let client = build_http_client();
        let body = serde_json::json!({});
        let url = format!("{url}/x");
        let mut post = Box::pin(post_json_with_retry(
            &client,
            &url,
            HeaderMap::new(),
            &body,
            HttpRetryOptions::default(),
            Some(&rx),
        ));
        // Let the request reach the listener, then cancel — pre-fix this
        // hung for the full 120s client timeout.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        tx.send(true).unwrap();
        let err = tokio::time::timeout(std::time::Duration::from_secs(5), &mut post)
            .await
            .expect("post did not return after cancel")
            .unwrap_err();
        assert!(crate::provider::is_interrupted(&err), "got {err:#}");
    }
}