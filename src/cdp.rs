//! Minimal Chrome DevTools Protocol client for driving the headless Music tab.
//!
//! Safe Rust all the way down: WS framing lives in tokio-tungstenite, the HTTP
//! surface in reqwest. CDP conversations are serialised behind a mutex so
//! exactly one WebSocket is active at a time.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::time::timeout as with_timeout;
use tokio_tungstenite::tungstenite::Message;

/// The tab [`CdpClient::eval_json`] evaluates in.
const MUSIC_URL: &str = "https://music.apple.com";

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Protocol-level failures of a CDP conversation.
#[derive(Debug, thiserror::Error)]
pub enum CdpError {
    #[error("no CDP tab matching {0} is available")]
    NoTab(String),
    #[error("page script threw: {0}")]
    PageScript(String),
    #[error("CDP call timed out after {0:?}")]
    Timeout(Duration),
    #[error("CDP socket closed before a response arrived")]
    Closed,
}

/// CDP over HTTP (`/json/*`) plus WebSocket (`Runtime.evaluate`).
#[derive(Clone)]
pub struct CdpClient {
    host: String,
    port: u16,
    http: reqwest::Client,
    lock: std::sync::Arc<tokio::sync::Mutex<()>>,
}

impl CdpClient {
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap_or_default(),
            lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    fn base(&self) -> String {
        format!("http://{}:{}/", self.host, self.port)
    }

    /// True when the DevTools HTTP endpoint answers within the 2 s timeout.
    pub async fn is_up(&self) -> bool {
        self.probe().await.is_some()
    }

    /// Polls [`Self::is_up`] with exponential backoff until `timeout` elapses.
    pub async fn wait_up(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut delay = Duration::from_millis(100);
        while Instant::now() < deadline {
            if self.is_up().await {
                return true;
            }
            let slack = deadline.saturating_duration_since(Instant::now());
            tokio::time::sleep(delay.min(slack)).await;
            delay = (delay * 2).min(Duration::from_secs(1));
        }
        self.is_up().await
    }

    async fn probe(&self) -> Option<()> {
        let resp = self
            .http
            .get(format!("{}json/version", self.base()))
            .send()
            .await
            .ok()?;
        resp.status().is_success().then_some(())
    }

    /// Returns the `webSocketDebuggerUrl` of a tab showing `url`.
    ///
    /// Strategy: reuse a matching tab, else navigate the first page tab,
    /// else open a new one via `/json/new`.
    pub async fn ensure_tab(&self, url: &str) -> Result<String> {
        let targets = self.list_targets().await?;
        if let Some(ws) = find_page_ws(&targets, url) {
            return Ok(ws);
        }
        if let Some(ws) = first_page_ws(&targets) {
            let nav = format!("location.assign({})", serde_json::to_string(url)?);
            let _ = self.eval_on(&ws, &nav, Duration::from_secs(10)).await;
            return self.wait_for_tab(url, Duration::from_secs(15)).await;
        }
        self.create_tab(url).await
    }

    /// Evaluates `expression` in the Music tab and returns its JSON value.
    pub async fn eval_json(&self, expression: &str, timeout: Duration) -> Result<Value> {
        let ws = self.ensure_tab(MUSIC_URL).await?;
        self.eval_on(&ws, expression, timeout).await
    }

    /// Makes sure `window.__tonearm` exists, injecting `runtime_js` when it
    /// does not. The existing runtime is only reused when its build-time hash
    /// matches `TONEARM_RUNTIME_HASH` (set by build.rs from js/musickit_runtime.js).
    pub async fn ensure_runtime(&self, runtime_js: &str) -> Result<()> {
        let hash = env!("TONEARM_RUNTIME_HASH");
        let probe = ensure_runtime_hash_probe(hash);
        let present = self
            .eval_json(&probe, Duration::from_secs(15))
            .await?
            .as_bool()
            .unwrap_or(false);
        if present {
            return Ok(());
        }
        tracing::debug!("injecting the tonearm runtime");
        let script = format!(
            "window.__tonearm_hash = '{hash}';\n{runtime_js}\nif (window.__tonearm) {{ window.__tonearm.__hash = '{hash}'; }}\n{probe}"
        );
        let present = self
            .eval_json(&script, Duration::from_secs(45))
            .await?
            .as_bool()
            .unwrap_or(false);
        if present {
            Ok(())
        } else {
            bail!("runtime injection failed: window.__tonearm is still missing")
        }
    }

    /// One serialised CDP conversation: connect, send `Runtime.evaluate`,
    /// wait for the frame whose `id` matches, honouring `timeout` end-to-end.
    async fn eval_on(&self, ws_url: &str, expression: &str, timeout: Duration) -> Result<Value> {
        let _guard = self.lock.lock().await;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let request = json!({
            "id": id,
            "method": "Runtime.evaluate",
            "params": {
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
            },
        });
        let received = with_timeout(timeout, async {
            let (mut ws, _response) = tokio_tungstenite::connect_async(ws_url)
                .await
                .with_context(|| format!("connecting to {ws_url}"))?;
            ws.send(Message::Text(request.to_string().into()))
                .await
                .context("sending Runtime.evaluate")?;
            while let Some(msg) = ws.next().await {
                match msg.context("reading CDP frame")? {
                    Message::Text(text) => {
                        let frame: Value =
                            serde_json::from_str(text.as_str()).context("parsing CDP frame")?;
                        if frame.get("id").and_then(Value::as_u64) == Some(id) {
                            return Ok::<Value, anyhow::Error>(frame);
                        }
                    }
                    Message::Ping(payload) => {
                        ws.send(Message::Pong(payload))
                            .await
                            .context("sending Pong")?;
                    }
                    Message::Close(_) => return Err(CdpError::Closed.into()),
                    _ => {}
                }
            }
            Err(CdpError::Closed.into())
        })
        .await;

        let frame = match received {
            Ok(inner) => inner?,
            Err(_) => return Err(CdpError::Timeout(timeout).into()),
        };
        if let Some(error) = frame.get("error") {
            bail!("CDP error: {error}");
        }
        let result = frame.get("result").context("CDP response without result")?;
        if let Some(details) = result.get("exceptionDetails") {
            return Err(CdpError::PageScript(details.to_string()).into());
        }
        Ok(result
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    async fn list_targets(&self) -> Result<Vec<Value>> {
        let resp = self
            .http
            .get(format!("{}json/list", self.base()))
            .send()
            .await
            .context("GET /json/list")?;
        let targets = resp
            .error_for_status()?
            .json()
            .await
            .context("parsing /json/list")?;
        Ok(targets)
    }

    async fn create_tab(&self, url: &str) -> Result<String> {
        let endpoint = format!("{}json/new?{}", self.base(), urlencode(url));
        // Chrome >= M129 requires PUT; older builds only knew GET.
        let attempt = self.http.put(&endpoint).send().await?;
        let resp = if attempt.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED
            || attempt.status() == reqwest::StatusCode::NOT_FOUND
        {
            self.http.get(&endpoint).send().await?
        } else {
            attempt
        };
        let target: Value = resp
            .error_for_status()?
            .json()
            .await
            .context("parsing /json/new reply")?;
        target
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .map(str::to_string)
            .context("chrome returned no webSocketDebuggerUrl for /json/new")
    }

    async fn wait_for_tab(&self, url: &str, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let targets = self.list_targets().await?;
            if let Some(ws) = find_page_ws(&targets, url) {
                return Ok(ws);
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        Err(CdpError::NoTab(url.to_string()).into())
    }
}

/// The `Runtime.evaluate` probe confirming the page runtime was injected from
/// the exact `js/musickit_runtime.js` this binary was built with.
fn ensure_runtime_hash_probe(hash: &str) -> String {
    format!(
        "typeof window.__tonearm === 'object' && window.__tonearm && window.__tonearm.__hash === '{hash}'"
    )
}

fn find_page_ws(targets: &[Value], url: &str) -> Option<String> {
    targets.iter().find_map(|t| {
        if t.get("type").and_then(Value::as_str) != Some("page") {
            return None;
        }
        let page_url = t.get("url").and_then(Value::as_str).unwrap_or_default();
        if !url_matches(page_url, url) {
            return None;
        }
        t.get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .map(str::to_string)
    })
}

fn first_page_ws(targets: &[Value]) -> Option<String> {
    targets.iter().find_map(|t| {
        if t.get("type").and_then(Value::as_str) != Some("page") {
            return None;
        }
        t.get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .map(str::to_string)
    })
}

fn url_matches(candidate: &str, wanted: &str) -> bool {
    // Exact match, or `wanted` extended past a path/query/fragment boundary.
    if candidate == wanted
        || candidate.strip_prefix(wanted).is_some_and(|rest| {
            rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#')
        })
    {
        return true;
    }
    // Storefront auto-detection: when the wanted URL carries no storefront
    // segment (e.g. `https://music.apple.com/search`), a candidate on any
    // regional storefront (`https://music.apple.com/<cc>/<rest>`) also
    // matches when the remainder continues the wanted path. A non-US Apple ID
    // session lands Chrome on e.g. `https://music.apple.com/de/search`, which
    // would otherwise never match the storefront-agnostic default.
    let Some(wanted_path) = wanted.strip_prefix("https://music.apple.com/") else {
        return false;
    };
    let Some(after_host) = candidate.strip_prefix("https://music.apple.com/") else {
        return false;
    };
    let Some((storefront, rest)) = after_host.split_once('/') else {
        return false;
    };
    storefront.len() == 2
        && storefront.chars().all(|c| c.is_ascii_alphabetic())
        && path_boundary_match(rest, wanted_path)
}

/// True when `rest` equals `wanted` or continues it on a `/`, `?` or `#` boundary.
fn path_boundary_match(rest: &str, wanted: &str) -> bool {
    rest == wanted
        || rest.strip_prefix(wanted).is_some_and(|tail| {
            tail.starts_with('/') || tail.starts_with('?') || tail.starts_with('#')
        })
}

/// Percent-encode everything outside the RFC 3986 unreserved set.
fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{ensure_runtime_hash_probe, url_matches};

    #[test]
    fn runtime_hash_probe_checks_build_hash() {
        assert_eq!(
            ensure_runtime_hash_probe("0123456789abcdef"),
            "typeof window.__tonearm === 'object' && window.__tonearm && window.__tonearm.__hash === '0123456789abcdef'"
        );
        // build.rs always emits 16 lowercase hex chars.
        let hash = env!("TONEARM_RUNTIME_HASH");
        assert_eq!(hash.len(), 16);
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn url_matches_exact() {
        assert!(url_matches(
            "https://music.apple.com/search",
            "https://music.apple.com/search"
        ));
        assert!(url_matches(
            "https://music.apple.com/us/search",
            "https://music.apple.com/us/search"
        ));
    }

    #[test]
    fn url_matches_prefix_boundaries() {
        assert!(url_matches(
            "https://music.apple.com/search/rock",
            "https://music.apple.com/search"
        ));
        assert!(url_matches(
            "https://music.apple.com/search?term=queen",
            "https://music.apple.com/search"
        ));
        assert!(url_matches(
            "https://music.apple.com/search#results",
            "https://music.apple.com/search"
        ));
        // A word continuing past the boundary without a delimiter is not a match.
        assert!(!url_matches(
            "https://music.apple.com/searching",
            "https://music.apple.com/search"
        ));
    }

    #[test]
    fn url_matches_storefront_auto_detection() {
        // The default wanted URL is storefront-agnostic: any 2-letter
        // storefront in the candidate matches as long as the path continues.
        assert!(url_matches(
            "https://music.apple.com/us/search",
            "https://music.apple.com/search"
        ));
        assert!(url_matches(
            "https://music.apple.com/de/search",
            "https://music.apple.com/search"
        ));
        assert!(url_matches(
            "https://music.apple.com/gb/search?term=queen",
            "https://music.apple.com/search"
        ));
        assert!(url_matches(
            "https://music.apple.com/fr/search/rock",
            "https://music.apple.com/search"
        ));
    }

    #[test]
    fn url_matches_storefront_does_not_leak() {
        // A different path under a storefront: no match.
        assert!(!url_matches(
            "https://music.apple.com/us/browse",
            "https://music.apple.com/search"
        ));
        // Storefront root without the wanted path: no match.
        assert!(!url_matches(
            "https://music.apple.com/us",
            "https://music.apple.com/search"
        ));
        // A first segment that is not 2 letters is not a storefront.
        assert!(!url_matches(
            "https://music.apple.com/album/123456",
            "https://music.apple.com/search"
        ));
        // Pinned storefronts stay pinned: another storefront does not match.
        assert!(!url_matches(
            "https://music.apple.com/de/search",
            "https://music.apple.com/us/search"
        ));
        // Other hosts never match.
        assert!(!url_matches(
            "https://example.com/search",
            "https://music.apple.com/search"
        ));
    }
}
