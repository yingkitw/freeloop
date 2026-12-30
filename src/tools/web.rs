//! `web_fetch` — GET a URL and return bounded plain text (HTML stripped).
//! Async because `reqwest::blocking` is not enabled; dispatched from the turn
//! loop rather than `execute_tool`'s `spawn_blocking` path.

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tokio::sync::watch;

use crate::provider::INTERRUPTED;

use super::{ToolOutcome, truncate_bytes};

#[derive(Deserialize)]
pub struct FetchArgs {
    pub url: String,
}

#[derive(Deserialize)]
pub struct SearchArgs {
    pub query: String,
    /// `web` (default), `news`, or `videos` — maps to Brave's endpoint family.
    pub kind: Option<String>,
    pub max_results: Option<usize>,
}

/// Body cap — same order of magnitude as the read_file tool cap.
pub(crate) const MAX_BYTES: usize = 64 * 1024;

/// Cloud instance-metadata endpoints — fetching them leaks credentials, and a
/// model-initiated GET bypasses the shell allowlist entirely (worst in plan
/// mode, where `web_fetch` is deliberately allowed). Redirect hops are checked
/// too — an allowed URL bouncing to a metadata host is the same leak.
/// Residual: a hostile hostname resolving to the link-local IP (DNS rebind)
/// needs resolved-IP checks — deeper machinery, documented limit.
/// Cloud metadata hostnames — exposed for formal verification (`verify` tests).
pub(crate) const DENIED_METADATA_HOSTS: &[&str] = &[
    "169.254.169.254",          // AWS / Azure / GCP / DigitalOcean link-local
    "fd00:ec2::254",            // AWS IPv6 metadata
    "metadata.google.internal", // GCP
    "100.100.100.200",          // Alibaba
];

/// Pure host check (bracketed IPv6 accepted) — shared by fetch + redirect policy.
pub(crate) fn metadata_host_denied(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    DENIED_METADATA_HOSTS.contains(&h)
}

fn denied_host(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(metadata_host_denied)
}

/// Shared timeouts + a redirect policy that refuses hops to denied hosts.
fn web_client() -> reqwest::Client {
    crate::provider::http::http_client_builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if denied_host(attempt.url()) {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .build()
        .expect("reqwest client")
}

/// Parse args then GET, honoring the turn cancel token. Always returns
/// `ToolOutcome::ok` — errors go to the model as text like other tools.
pub async fn run(
    _workdir: &Path,
    args: &str,
    cancel: Option<&watch::Receiver<bool>>,
) -> ToolOutcome {
    let fut = async {
        match parse_args(args) {
            Ok(a) => match fetch(&web_client(), a).await {
                Ok(s) => ToolOutcome::ok(s),
                Err(e) => ToolOutcome::ok(format!("error: {e:#}")),
            },
            Err(e) => ToolOutcome::ok(format!("error: {e:#}")),
        }
    };
    match cancel {
        Some(rx) => {
            let mut rx = rx.clone();
            if *rx.borrow() {
                return ToolOutcome::ok(INTERRUPTED.to_string());
            }
            tokio::select! {
                out = fut => out,
                r = rx.changed() => {
                    let _ = r;
                    ToolOutcome::ok(INTERRUPTED.to_string())
                }
            }
        }
        None => fut.await,
    }
}

/// Parse args then search Brave, honoring the turn cancel token. The key comes
/// from `BRAVE_SEARCH_API_KEY`/`BRAVE_API_KEY` or global `[web].brave_api_key`.
pub async fn run_search(args: &str, cancel: Option<&watch::Receiver<bool>>) -> ToolOutcome {
    let fut = async {
        match parse_search_args(args) {
            Ok(a) => match search_api_key() {
                Some(key) => match search(&web_client(), BRAVE_API_BASE, &key, a).await {
                    Ok(s) => ToolOutcome::ok(s),
                    Err(e) => ToolOutcome::ok(format!("error: {e:#}")),
                },
                None => ToolOutcome::ok(
                    "error: web_search needs BRAVE_SEARCH_API_KEY (or [web].brave_api_key in ~/.config/freeloop/config.toml)".to_string(),
                ),
            },
            Err(e) => ToolOutcome::ok(format!("error: {e:#}")),
        }
    };
    match cancel {
        Some(rx) => {
            let mut rx = rx.clone();
            if *rx.borrow() {
                return ToolOutcome::ok(INTERRUPTED.to_string());
            }
            tokio::select! {
                out = fut => out,
                r = rx.changed() => {
                    let _ = r;
                    ToolOutcome::ok(INTERRUPTED.to_string())
                }
            }
        }
        None => fut.await,
    }
}

const BRAVE_API_BASE: &str = "https://api.search.brave.com/res";

fn parse_search_args(args: &str) -> Result<SearchArgs> {
    serde_json::from_str(args).context("parse web_search JSON")
}

fn search_api_key() -> Option<String> {
    for name in ["BRAVE_SEARCH_API_KEY", "BRAVE_API_KEY"] {
        if let Ok(key) = std::env::var(name)
            && !key.trim().is_empty()
        {
            return Some(key);
        }
    }
    let path = crate::paths::freeloop_config_toml();
    let text = super::read_to_string_capped(&path, 64 * 1024)?;
    let value: toml::Value = toml::from_str(&text).ok()?;
    value
        .get("web")?
        .get("brave_api_key")?
        .as_str()
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
}

async fn search(
    client: &reqwest::Client,
    api_base: &str,
    api_key: &str,
    a: SearchArgs,
) -> Result<String> {
    let query = a.query.trim();
    if query.is_empty() {
        bail!("query must not be empty");
    }
    if query.chars().count() > 400 || query.split_whitespace().count() > 50 {
        bail!("query is too long (Brave allows 400 chars / 50 words)");
    }
    let kind = a.kind.as_deref().unwrap_or("web");
    if !matches!(kind, "web" | "news" | "videos") {
        bail!("kind must be web, news, or videos");
    }
    let count = a.max_results.unwrap_or(5).clamp(1, 10);
    let count_text = count.to_string();
    let mut url = reqwest::Url::parse(&format!(
        "{}/v1/{kind}/search",
        api_base.trim_end_matches('/')
    ))
    .context("parse search endpoint")?;
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("count", count_text.as_str())
        .append_pair("safesearch", "moderate");
    let mut resp = client
        .get(url)
        .header("X-Subscription-Token", api_key)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .context("search request")?;
    let status = resp.status();
    if !status.is_success() {
        let body = crate::provider::http::error_body_capped(resp).await;
        bail!("{}", search_error(status, &body));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.context("read search response")? {
        if body.len() + chunk.len() > MAX_BYTES {
            bail!("Brave search response exceeds {} bytes", MAX_BYTES);
        }
        body.extend_from_slice(&chunk);
    }
    let value: serde_json::Value =
        serde_json::from_slice(&body).context("parse search response")?;
    Ok(format_search_results(&value, kind, count))
}

/// Brave's error body: `{"type":"ErrorResponse","error":{"detail":…,"code":…}}`.
/// Their API answers **422** for an invalid subscription token — not 401 — so
/// the status alone reads like a malformed request. Surface the code and the
/// detail, and name the fix.
fn search_error(status: reqwest::StatusCode, body: &str) -> String {
    let doc: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let err = doc.as_ref().and_then(|d| d.get("error"));
    let code = err.and_then(|e| e.get("code")).and_then(|v| v.as_str());
    let detail: Option<String> = err
        .and_then(|e| e.get("detail").or_else(|| e.get("message")))
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .or_else(|| crate::provider::http::api_error_message(body));
    let mut msg = format!("Brave search HTTP {status}");
    if let Some(code) = code {
        msg.push_str(&format!(" [{code}]"));
    }
    if let Some(detail) = detail {
        msg.push_str(&format!(": {detail}"));
    } else {
        // Not a Brave JSON error — a short plain body is still a clue.
        let trimmed = body.trim();
        if !trimmed.is_empty() && trimmed.chars().count() <= 200 {
            msg.push_str(&format!(": {trimmed}"));
        }
    }
    let invalid_key = code == Some("SUBSCRIPTION_TOKEN_INVALID")
        || status == reqwest::StatusCode::UNAUTHORIZED
        || status == reqwest::StatusCode::FORBIDDEN;
    if invalid_key {
        msg.push_str(
            " — the Brave API key is invalid or expired; set BRAVE_SEARCH_API_KEY or [web].brave_api_key in ~/.config/freeloop/config.toml",
        );
    } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        msg.push_str(" — rate limited; retry later");
    } else if status == reqwest::StatusCode::PAYMENT_REQUIRED {
        msg.push_str(" — the Brave plan does not cover this request");
    }
    msg
}

fn format_search_results(value: &serde_json::Value, kind: &str, count: usize) -> String {
    let Some(results) = value
        .get(kind)
        .and_then(|section| section.get("results"))
        .and_then(|results| results.as_array())
    else {
        return "no search results".to_string();
    };
    let mut out = String::new();
    for (i, item) in results.iter().take(count).enumerate() {
        let title = item
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("(untitled)");
        let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let snippet = item
            .get("description")
            .or_else(|| item.get("snippet"))
            .or_else(|| item.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        out.push_str(&format!("{}. {}\n   {}\n", i + 1, title, url));
        if !snippet.trim().is_empty() {
            out.push_str(&format!("   {}\n", truncate_bytes(snippet.trim(), 500)));
        }
        if let Some(date) = item.get("publishedDate").and_then(|v| v.as_str()) {
            out.push_str(&format!("   published: {date}\n"));
        }
    }
    if out.is_empty() {
        "no search results".to_string()
    } else {
        out.trim_end().to_string()
    }
}

fn parse_args(args: &str) -> Result<FetchArgs> {
    serde_json::from_str(args).context("parse web_fetch JSON")
}

async fn fetch(client: &reqwest::Client, a: FetchArgs) -> Result<String> {
    let url = a.url.trim();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        bail!("only http:// and https:// URLs are supported");
    }
    if let Ok(parsed) = reqwest::Url::parse(url)
        && denied_host(&parsed)
    {
        bail!(
            "fetching instance-metadata endpoints is not allowed ({})",
            parsed.host_str().unwrap_or_default()
        );
    }
    let mut resp = client.get(url).send().await.context("request")?;
    let status = resp.status();
    if !status.is_success() {
        bail!("HTTP {status}");
    }
    let html = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.contains("html"));
    let mut buf = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = resp.chunk().await.context("read body")? {
        if buf.len() + chunk.len() > MAX_BYTES {
            buf.extend_from_slice(&chunk[..MAX_BYTES - buf.len()]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    let raw = String::from_utf8_lossy(&buf).into_owned();
    let mut text = if html { strip_html(&raw) } else { raw };
    if truncated {
        text = format!("{}…", truncate_bytes(&text, MAX_BYTES));
        text.push_str("\n[truncated — page exceeds 64 KiB]");
    }
    Ok(text)
}

/// Minimal HTML→text for fetched pages: drop script/style bodies, newline on
/// block tags, strip the rest, decode the common entities, collapse blanks.
/// Not a renderer — just keeps fetched docs readable for the model.
fn strip_html(input: &str) -> String {
    const BLOCK: &[&str] = &[
        "p",
        "div",
        "br",
        "li",
        "tr",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "section",
        "article",
        "header",
        "footer",
        "ul",
        "ol",
        "table",
        "pre",
        "blockquote",
        "nav",
        "main",
    ];
    let mut out = String::with_capacity(input.len() / 2);
    let mut rest = input;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('>') else { break };
        let tag = &after[..close];
        let closing = tag.starts_with('/');
        let name = tag
            .trim_start_matches('/')
            .split([' ', '/', '\t'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        rest = &after[close + 1..];
        if matches!(name.as_str(), "script" | "style" | "noscript") && !closing {
            let needle = format!("</{name}");
            if let Some(end) = rest.find(&needle) {
                let past = &rest[end + needle.len()..];
                rest = past.find('>').map(|i| &past[i + 1..]).unwrap_or("");
            }
        } else if BLOCK.contains(&name.as_str()) {
            out.push('\n');
        }
    }
    out.push_str(rest);
    let out = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    collapse_blank_lines(&out)
}

fn collapse_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = 0u32;
    for line in text.lines() {
        if line.trim().is_empty() {
            blank += 1;
            if blank <= 1 {
                out.push('\n');
            }
        } else {
            blank = 0;
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::http::build_http_client;

    #[test]
    fn strip_html_drops_scripts_and_keeps_text() {
        let html = "<html><head><style>body{color:red}</style><script>evil()</script></head>\
                    <body><h1>Title</h1><p>one &amp; two</p><p>three</p></body></html>";
        let text = strip_html(html);
        assert!(text.contains("Title"));
        assert!(text.contains("one & two"));
        assert!(text.contains("three"));
        assert!(!text.contains("evil"));
        assert!(!text.contains("color:red"));
    }

    #[test]
    fn collapse_blank_lines_limits_runs() {
        let text = collapse_blank_lines("a\n\n\n\n\nb\n\n\nc");
        assert_eq!(text, "a\n\nb\n\nc");
    }

    /// One-shot raw-HTTP server — same pattern as tests/support::serve_once.
    async fn serve_once(body: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = vec![0u8; 4096];
            let _ = socket.read(&mut buf).await;
            socket.write_all(body.as_bytes()).await.unwrap();
        });
        format!("http://127.0.0.1:{port}")
    }

    #[tokio::test]
    async fn fetch_strips_html_and_bounds_body() {
        let page = "<html><body><h1>Doc &amp; Guide</h1><script>x()</script></body></html>";
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\n\r\n{page}",
            page.len()
        );
        // Leak only for the test-local server body lifetime.
        let resp: &'static str = Box::leak(resp.into_boxed_str());
        let base = serve_once(resp).await;
        let out = fetch(&build_http_client(), FetchArgs { url: base })
            .await
            .unwrap();
        assert!(out.contains("Doc & Guide"));
        assert!(!out.contains("<h1>"));
        assert!(!out.contains("x()"));
    }

    #[test]
    fn denied_hosts_cover_metadata_endpoints() {
        for u in [
            "http://169.254.169.254/latest/meta-data/",
            "http://[fd00:ec2::254]/latest/meta-data/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://100.100.100.200/latest/meta-data/",
        ] {
            let url = reqwest::Url::parse(u).unwrap();
            assert!(denied_host(&url), "{u} must be denied");
        }
        // localhost dev servers stay fetchable — that's a real use case.
        for u in ["http://127.0.0.1:3000", "http://localhost:8080/docs"] {
            assert!(!denied_host(&reqwest::Url::parse(u).unwrap()), "{u}");
        }
    }

    #[tokio::test]
    async fn fetch_denies_metadata_host() {
        let err = fetch(
            &web_client(),
            FetchArgs {
                url: "http://169.254.169.254/latest/meta-data/".into(),
            },
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("instance-metadata"), "{err:#}");
    }

    /// A 302 bounce to a denied host is the same leak — the redirect policy
    /// stops the hop; the 302 surfaces as a non-success status error.
    #[tokio::test]
    async fn redirect_to_metadata_host_is_stopped() {
        let resp: &'static str =
            "HTTP/1.1 302 Found\r\nlocation: http://169.254.169.254/x\r\ncontent-length: 0\r\n\r\n";
        let base = serve_once(resp).await;
        let err = fetch(&web_client(), FetchArgs { url: base })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("302"), "{err:#}");
    }

    #[tokio::test]
    async fn fetch_rejects_non_http_scheme() {
        let client = build_http_client();
        let err = fetch(
            &client,
            FetchArgs {
                url: "file:///etc/passwd".into(),
            },
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("http"));
    }

    #[test]
    fn search_results_format_titles_urls_and_dates() {
        let value = serde_json::json!({
            "web": {"results": [
                {"title":"Rust","url":"https://rust-lang.org","description":"systems language","publishedDate":"2026-01-01"},
                {"title":"Cargo","url":"https://doc.rust-lang.org/cargo","description":"package manager"}
            ]}
        });
        let out = format_search_results(&value, "web", 5);
        assert!(out.contains("1. Rust"));
        assert!(out.contains("https://rust-lang.org"));
        assert!(out.contains("systems language"));
        assert!(out.contains("published: 2026-01-01"));
        assert!(out.contains("2. Cargo"));
    }

    #[tokio::test]
    async fn search_rejects_oversized_response_before_full_read() {
        let body = "a".repeat(MAX_BYTES + 1);
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        let resp: &'static str = Box::leak(resp.into_boxed_str());
        let base = serve_once(resp).await;
        let err = search(
            &build_http_client(),
            &base,
            "test-key",
            SearchArgs {
                query: "bounded".into(),
                kind: None,
                max_results: None,
            },
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("exceeds"), "{err:#}");
    }

    /// Brave answers **422** for an invalid subscription token — the status
    /// alone reads like a malformed request, so the code and detail must
    /// survive into the message the model sees.
    #[test]
    fn search_error_names_braves_code_and_detail() {
        let body = r#"{"type":"ErrorResponse","error":{"id":"b9bc5345","status":422,"detail":"The provided API key is invalid.","meta":{"component":"authentication"},"code":"SUBSCRIPTION_TOKEN_INVALID"},"time":1796634913}"#;
        let msg = search_error(reqwest::StatusCode::UNPROCESSABLE_ENTITY, body);
        assert!(msg.contains("422"), "{msg}");
        assert!(msg.contains("SUBSCRIPTION_TOKEN_INVALID"), "{msg}");
        assert!(msg.contains("The provided API key is invalid."), "{msg}");
        assert!(msg.contains("BRAVE_SEARCH_API_KEY"), "{msg}");
        assert!(msg.contains("[web].brave_api_key"), "{msg}");
    }

    #[test]
    fn search_error_covers_quota_rate_limit_and_plain_bodies() {
        let rate = search_error(reqwest::StatusCode::TOO_MANY_REQUESTS, "{}");
        assert!(
            rate.contains("429") && rate.contains("rate limited"),
            "{rate}"
        );
        let quota = search_error(reqwest::StatusCode::PAYMENT_REQUIRED, "{}");
        assert!(quota.contains("402") && quota.contains("plan"), "{quota}");
        let plain = search_error(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            "upstream exploded",
        );
        assert!(plain.contains("upstream exploded"), "{plain}");
        let empty = search_error(reqwest::StatusCode::BAD_GATEWAY, "");
        assert_eq!(empty, "Brave search HTTP 502 Bad Gateway");
    }

    #[tokio::test]
    async fn search_surfaces_braves_error_body_instead_of_a_bare_status() {
        let body = r#"{"type":"ErrorResponse","error":{"status":422,"detail":"The provided API key is invalid.","code":"SUBSCRIPTION_TOKEN_INVALID"}}"#;
        let resp = format!(
            "HTTP/1.1 422 Unprocessable Entity\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        let resp: &'static str = Box::leak(resp.into_boxed_str());
        let base = serve_once(resp).await;
        let err = search(
            &build_http_client(),
            &base,
            "test-key",
            SearchArgs {
                query: "antigravity".into(),
                kind: None,
                max_results: Some(4),
            },
        )
        .await
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("SUBSCRIPTION_TOKEN_INVALID"), "{msg}");
        assert!(msg.contains("The provided API key is invalid."), "{msg}");
        assert!(msg.contains("BRAVE_SEARCH_API_KEY"), "{msg}");
    }

    #[test]
    fn search_args_reject_overlong_queries() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(search(
                &build_http_client(),
                "http://127.0.0.1:9",
                "key",
                SearchArgs {
                    query: "x".repeat(401),
                    kind: None,
                    max_results: None,
                },
            ))
            .unwrap_err();
        assert!(err.to_string().contains("too long"), "{err:#}");
    }

    #[tokio::test]
    async fn search_reads_brave_response() {
        let body = serde_json::json!({
            "news": {"results": [
                {"title":"Release","url":"https://example.com/release","description":"shipped"}
            ]}
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        let resp: &'static str = Box::leak(resp.into_boxed_str());
        let base = serve_once(resp).await;
        let out = search(
            &build_http_client(),
            &base,
            "test-key",
            SearchArgs {
                query: "release".into(),
                kind: Some("news".into()),
                max_results: Some(1),
            },
        )
        .await
        .unwrap();
        assert!(out.contains("Release"));
        assert!(out.contains("https://example.com/release"));
    }
}
