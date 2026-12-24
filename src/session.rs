//! Session health and storefront persistence.
//!
//! [`ensure_session`] probes `window.__tonearm.sessionInfo()` once the runtime
//! is injected, redirects once to the Apple-ID's own storefront when the page
//! landed elsewhere (or preview-only), persists the resolved storefront under
//! `<profile_dir>/tonearm-session.json` and summarizes everything into a
//! [`SessionHealth`] that `/readyz` reports truthfully.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cdp::CdpClient;

/// File name (relative to the Chrome profile dir) of the persisted session.
const SESSION_FILE: &str = "tonearm-session.json";

/// The storefront (plus language hints) remembered between restarts.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PersistedSession {
    pub storefront: String,
    #[serde(default)]
    pub default_language_tag: Option<String>,
    #[serde(default)]
    pub supported_language_tags: Vec<String>,
}

/// Snapshot of the page's session state, serialised for `/readyz`.
#[derive(Serialize, Clone, Debug, Default)]
pub struct SessionHealth {
    pub ready: bool,
    pub authorized: bool,
    pub preview_only: bool,
    pub storefront: Option<String>,
    pub account_storefront: Option<String>,
    pub default_language_tag: Option<String>,
    pub supported_language_tags: Vec<String>,
    pub error: Option<String>,
}

/// Strictly two ASCII lowercase letters — the only storefront shape allowed
/// into a URL path (blocks path/URL injection).
pub fn is_valid_storefront(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 2 && bytes.iter().all(|b| b.is_ascii_lowercase())
}

/// Trim + lowercase + validate; `None` when not a clean storefront code.
pub fn normalize_storefront(s: &str) -> Option<String> {
    let normalized = s.trim().to_ascii_lowercase();
    is_valid_storefront(&normalized).then_some(normalized)
}

/// Rewrites a storefront-agnostic start URL to pin the persisted storefront,
/// preserving the path/query after the host. A start URL that already pins a
/// 2-letter storefront (or a non-music.apple.com host) is returned untouched.
pub fn resolve_initial_url(start_url: &str, persisted: Option<&PersistedSession>) -> String {
    const HOST: &str = "https://music.apple.com/";
    let Some(after_host) = start_url.strip_prefix(HOST) else {
        return start_url.to_string();
    };
    // The first segment ends at '/', '?' or '#', so query-anchored URLs like
    // "https://music.apple.com/us?l=en" count as already pinned.
    let (first_segment, tail) = match after_host.find(['/', '?', '#']) {
        Some(idx) => (
            &after_host[..idx],
            Some((&after_host[idx..idx + 1], &after_host[idx + 1..])),
        ),
        None => (after_host, None),
    };
    let pinned = first_segment.len() == 2 && first_segment.bytes().all(|b| b.is_ascii_alphabetic());
    if pinned {
        return start_url.to_string();
    }
    let Some(storefront) = persisted.and_then(|p| normalize_storefront(&p.storefront)) else {
        return start_url.to_string();
    };
    match tail {
        Some((delim, rest)) => format!("{HOST}{storefront}/{first_segment}{delim}{rest}"),
        None => format!("{HOST}{storefront}/{first_segment}"),
    }
}

/// Reads `<profile_dir>/tonearm-session.json`, rejecting anything whose
/// storefront does not validate.
pub fn load_persisted(profile_dir: &Path) -> Option<PersistedSession> {
    let text = std::fs::read_to_string(profile_dir.join(SESSION_FILE)).ok()?;
    let mut session: PersistedSession = serde_json::from_str(&text).ok()?;
    session.storefront = normalize_storefront(&session.storefront)?;
    Some(session)
}

/// Atomically writes the session (temp file in the same dir + rename),
/// owner-only on unix. Invalid storefronts are rejected up front.
pub fn save_persisted(profile_dir: &Path, session: &PersistedSession) -> anyhow::Result<()> {
    let session = PersistedSession {
        storefront: normalize_storefront(&session.storefront)
            .ok_or_else(|| anyhow::anyhow!("invalid storefront: {:?}", session.storefront))?,
        default_language_tag: session.default_language_tag.clone(),
        supported_language_tags: session.supported_language_tags.clone(),
    };
    std::fs::create_dir_all(profile_dir)?;
    let body = serde_json::to_string_pretty(&session)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = profile_dir.join(format!(
        ".{SESSION_FILE}.{nanos}.{}.tmp",
        std::process::id()
    ));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        // create_new + mode(0o600) at open time: there is never a window in
        // which the temp file is world-readable before a chmod.
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
        {
            Ok(f) => f,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        };
        if let Err(e) = file.write_all(body.as_bytes()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
    }
    #[cfg(not(unix))]
    {
        if let Err(e) = std::fs::write(&tmp, body.as_bytes()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
    }
    if let Err(e) = std::fs::rename(&tmp, profile_dir.join(SESSION_FILE)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// Full session check: inject the runtime, read `sessionInfo`, redirect once
/// onto the account's own storefront when needed, persist the storefront
/// best-effort and fold everything into a [`SessionHealth`].
pub async fn ensure_session(
    cdp: &CdpClient,
    _start_url: &str,
    runtime_js: &str,
    profile_dir: &Path,
) -> SessionHealth {
    if let Err(err) = cdp.ensure_runtime(runtime_js).await {
        return SessionHealth {
            error: Some(format!("cdp runtime: {err}")),
            ..SessionHealth::default()
        };
    }

    let info = poll_session_info(cdp, false).await;

    let mut health = match info {
        Ok(info) => parse_health(&info),
        Err(err) => {
            return SessionHealth {
                error: Some(format!("sessionInfo: {err}")),
                ..SessionHealth::default()
            };
        }
    };

    // Storefront mismatch or preview-only: land ONCE on the account's own
    // storefront and re-check with a polled forced sessionInfo.
    let redirect = health.authorized
        && health
            .account_storefront
            .as_deref()
            .is_some_and(|acct| health.storefront.as_deref() != Some(acct) || health.preview_only);
    if redirect {
        let acct = health.account_storefront.clone().unwrap_or_default();
        let target = format!("https://music.apple.com/{acct}/search");
        match cdp.ensure_tab(&target).await {
            Ok(_) => match cdp.ensure_runtime(runtime_js).await {
                Ok(_) => match poll_session_info(cdp, true).await {
                    Ok(info) => health = parse_health(&info),
                    Err(err) => {
                        tracing::warn!(error = %err, "sessionInfo after storefront redirect failed")
                    }
                },
                Err(err) => {
                    tracing::warn!(error = %err, "runtime re-injection after redirect failed")
                }
            },
            Err(err) => {
                tracing::warn!(error = %err, target, "storefront redirect navigation failed")
            }
        }
    }

    // Best-effort persistence of the resolved account storefront.
    if let Some(acct) = health.account_storefront.clone() {
        let session = PersistedSession {
            storefront: acct,
            default_language_tag: health.default_language_tag.clone(),
            supported_language_tags: health.supported_language_tags.clone(),
        };
        if let Err(err) = save_persisted(profile_dir, &session) {
            tracing::warn!(error = %err, "persisting session storefront failed");
        }
    }

    finalize(&mut health);
    health
}

/// Cold-boot / post-redirect grace: MusicKit JS may still initialize after
/// the runtime is injected. Poll up to ~6s (12 x 500ms) until the player
/// reports authorized (or preview-only), so a fresh page cannot latch a false
/// `not_authorized` / `storefront_unknown` into session health.
async fn poll_session_info(cdp: &CdpClient, initial_force: bool) -> anyhow::Result<Value> {
    let mut info = query_session_info(cdp, initial_force).await;
    for _ in 1..12 {
        let ready = match &info {
            Ok(v) => {
                v.get("isAuthorized")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || v.get("previewOnly")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
            }
            Err(_) => false,
        };
        if ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        info = query_session_info(cdp, true).await;
    }
    info
}

async fn query_session_info(cdp: &CdpClient, force: bool) -> anyhow::Result<Value> {
    let expr = if force {
        "window.__tonearm.sessionInfo(true)"
    } else {
        "window.__tonearm.sessionInfo()"
    };
    cdp.eval_json(expr, Duration::from_secs(15)).await
}

fn parse_health(info: &Value) -> SessionHealth {
    let mut health = SessionHealth {
        authorized: info
            .get("isAuthorized")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        preview_only: info
            .get("previewOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        storefront: info
            .get("mkStorefront")
            .and_then(Value::as_str)
            .and_then(normalize_storefront),
        account_storefront: info
            .get("accountStorefront")
            .and_then(Value::as_str)
            .and_then(normalize_storefront),
        default_language_tag: info
            .get("defaultLanguageTag")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        supported_language_tags: info
            .get("supportedLanguageTags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        ..SessionHealth::default()
    };
    finalize(&mut health);
    health
}

fn finalize(health: &mut SessionHealth) {
    health.ready = health.authorized
        && !health.preview_only
        && match &health.account_storefront {
            Some(acct) => health.storefront.as_deref() == Some(acct.as_str()),
            // Fail closed: authorized but the account storefront is unknown.
            None => false,
        };
    health.error = if health.ready {
        None
    } else if !health.authorized {
        Some("not_authorized".to_string())
    } else if health.preview_only {
        Some("preview_only".to_string())
    } else if health.account_storefront.is_none() {
        Some("storefront_unknown".to_string())
    } else {
        let expected = health.account_storefront.as_deref().unwrap_or("none");
        let got = health.storefront.as_deref().unwrap_or("none");
        Some(format!(
            "storefront_mismatch: expected {expected}, got {got}"
        ))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!(
                "tonearm-session-{tag}-{}-{nanos}",
                std::process::id()
            ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn storefront_validation() {
        assert!(is_valid_storefront("tr"));
        assert!(is_valid_storefront("us"));
        for bad in ["../us", "usa", "", "tr/x", "12", "US", " US", "tr\u{fc}"] {
            assert!(!is_valid_storefront(bad), "{bad:?} should be invalid");
        }
        assert_eq!(normalize_storefront("  TR  ").as_deref(), Some("tr"));
        assert_eq!(normalize_storefront("us").as_deref(), Some("us"));
        assert_eq!(normalize_storefront("usa"), None);
        assert_eq!(normalize_storefront(""), None);
        assert_eq!(normalize_storefront("../us"), None);
    }

    #[test]
    fn resolve_initial_url_cases() {
        let persisted = PersistedSession {
            storefront: "tr".to_string(),
            default_language_tag: None,
            supported_language_tags: vec![],
        };
        // Storefront-agnostic URL gets pinned, path/query preserved.
        assert_eq!(
            resolve_initial_url("https://music.apple.com/search", Some(&persisted)),
            "https://music.apple.com/tr/search"
        );
        assert_eq!(
            resolve_initial_url(
                "https://music.apple.com/search?term=queen",
                Some(&persisted)
            ),
            "https://music.apple.com/tr/search?term=queen"
        );
        assert_eq!(
            resolve_initial_url("https://music.apple.com/search", None),
            "https://music.apple.com/search"
        );
        // Already pinned: untouched even with a different persisted storefront.
        assert_eq!(
            resolve_initial_url("https://music.apple.com/de/search", Some(&persisted)),
            "https://music.apple.com/de/search"
        );
        // Already pinned with a query-string storefront: untouched.
        assert_eq!(
            resolve_initial_url("https://music.apple.com/us?l=en", Some(&persisted)),
            "https://music.apple.com/us?l=en"
        );
        // Invalid persisted storefront: untouched.
        let bad = PersistedSession {
            storefront: "../us".to_string(),
            default_language_tag: None,
            supported_language_tags: vec![],
        };
        assert_eq!(
            resolve_initial_url("https://music.apple.com/search", Some(&bad)),
            "https://music.apple.com/search"
        );
        // Non-music.apple.com host: untouched.
        assert_eq!(
            resolve_initial_url("https://example.com/search", Some(&persisted)),
            "https://example.com/search"
        );
    }

    #[test]
    fn save_load_round_trip() {
        let dir = unique_temp_dir("roundtrip");
        let session = PersistedSession {
            storefront: "tr".to_string(),
            default_language_tag: Some("tr-TR".to_string()),
            supported_language_tags: vec!["tr".to_string(), "en".to_string()],
        };
        save_persisted(&dir, &session).expect("save");
        assert_eq!(load_persisted(&dir), Some(session));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("tonearm-session.json"))
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_rejects_invalid_storefront() {
        let dir = unique_temp_dir("bad-load");
        std::fs::write(
            dir.join("tonearm-session.json"),
            r#"{"storefront":"../us","default_language_tag":null,"supported_language_tags":[]}"#,
        )
        .unwrap();
        assert_eq!(load_persisted(&dir), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn save_rejects_invalid_storefront() {
        let dir = unique_temp_dir("bad-save");
        let bad = PersistedSession {
            storefront: "usa".to_string(),
            default_language_tag: None,
            supported_language_tags: vec![],
        };
        assert!(save_persisted(&dir, &bad).is_err());
        assert_eq!(load_persisted(&dir), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn finalize_fail_closed_when_account_unknown() {
        let mut h = SessionHealth {
            authorized: true,
            preview_only: false,
            storefront: Some("us".to_string()),
            account_storefront: None,
            ..SessionHealth::default()
        };
        finalize(&mut h);
        assert!(!h.ready);
        assert_eq!(h.error.as_deref(), Some("storefront_unknown"));
    }

    #[test]
    fn finalize_numeric_or_missing_mk_storefront_not_ready() {
        // A numeric page storefront never normalizes, so it lands as None and
        // mismatches the account storefront.
        let mut h = SessionHealth {
            authorized: true,
            preview_only: false,
            storefront: None,
            account_storefront: Some("tr".to_string()),
            ..SessionHealth::default()
        };
        finalize(&mut h);
        assert!(!h.ready);
        assert_eq!(
            h.error.as_deref(),
            Some("storefront_mismatch: expected tr, got none")
        );

        // Missing mk storefront AND unknown account: fail closed.
        let mut h2 = SessionHealth {
            authorized: true,
            preview_only: false,
            storefront: None,
            account_storefront: None,
            ..SessionHealth::default()
        };
        finalize(&mut h2);
        assert!(!h2.ready);
        assert_eq!(h2.error.as_deref(), Some("storefront_unknown"));
    }

    #[test]
    fn finalize_preview_only_and_happy_path() {
        let mut h = SessionHealth {
            authorized: true,
            preview_only: true,
            storefront: Some("tr".to_string()),
            account_storefront: Some("tr".to_string()),
            ..SessionHealth::default()
        };
        finalize(&mut h);
        assert!(!h.ready);
        assert_eq!(h.error.as_deref(), Some("preview_only"));

        let mut ok = SessionHealth {
            authorized: true,
            preview_only: false,
            storefront: Some("tr".to_string()),
            account_storefront: Some("tr".to_string()),
            ..SessionHealth::default()
        };
        finalize(&mut ok);
        assert!(ok.ready);
        assert_eq!(ok.error, None);
    }
}
