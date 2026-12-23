//! HTTP helpers. The retry loop is lifter's: retry on 403/408/425/429/5xx
//! with a growing sleep. Changes for interactive use: fewer attempts by
//! default, an exhausted GitHub/GitLab rate limit fails at once with a clear
//! message instead of sleeping for minutes, and so does a 403 that isn't about
//! request rates, since asking again can't change it.

use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use log::*;
use sha2::{Digest, Sha256};

/// lifter sends a browser user agent; some download hosts reject anything else.
pub const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
pub const API_UA: &str = concat!("Obtainit/", env!("CARGO_PKG_VERSION"), " (lifter-core)");

const MAX_TEXT_BODY: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct RequestOptions {
    pub headers: Vec<(String, String)>,
    /// Total tries including the first. lifter used 10.
    pub max_attempts: u32,
    /// Permit plain `http://` URLs.
    pub allow_insecure: bool,
    /// Longest a response body may take. `None` = [`TEXT_TIMEOUT`], or
    /// [`DOWNLOAD_TIMEOUT`] for downloads.
    pub body_timeout: Option<Duration>,
}

/// Without a limit, one stalled server would block background checks forever.
pub const TEXT_TIMEOUT: Duration = Duration::from_secs(120);
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60 * 60);

impl Default for RequestOptions {
    fn default() -> Self {
        RequestOptions {
            headers: vec![("User-Agent".into(), API_UA.into())],
            max_attempts: 4,
            allow_insecure: false,
            body_timeout: None,
        }
    }
}

impl RequestOptions {
    pub fn browser() -> Self {
        RequestOptions {
            headers: vec![("User-Agent".into(), BROWSER_UA.into())],
            ..Default::default()
        }
    }

    pub fn header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        let k = k.into();
        self.headers.retain(|(hk, _)| !hk.eq_ignore_ascii_case(&k));
        self.headers.push((k, v.into()));
        self
    }
}

/// Like lifter's `http_agent`: every status comes back as `Ok(Response)` so
/// the retry loop can look at error bodies.
pub fn agent(allow_insecure: bool, body_timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        // Also applies to redirects, so https can't be downgraded midway.
        .https_only(!allow_insecure)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_recv_body(Some(body_timeout))
        .build()
        .into()
}

pub type Response = ureq::http::Response<ureq::Body>;

/// Collapse whitespace and cap length so an error body fits on one line
/// (lifter's `one_line`).
pub fn one_line(body: &str) -> String {
    let collapsed = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 200 {
        format!("{}...", collapsed.chars().take(200).collect::<String>())
    } else {
        collapsed
    }
}

/// What an API says went wrong, or the start of the body.
fn reason(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            ["error_description", "message", "error"].iter().find_map(|k| v[k].as_str().map(one_line))
        })
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| one_line(body))
}

fn header_str<'a>(resp: &'a Response, name: &str) -> Option<&'a str> {
    resp.headers().get(name).and_then(|v| v.to_str().ok())
}

/// GET with lifter's retry/backoff. Returns the first 2xx response.
pub fn get(url: &str, opts: &RequestOptions) -> Result<Response> {
    if url.starts_with("http://") && !opts.allow_insecure {
        bail!("refusing insecure http:// URL {url} (enable \"Allow insecure HTTP\" for this app)");
    }
    let max = opts.max_attempts.max(1);
    let mut attempt = 0;
    loop {
        attempt += 1;
        let mut req = agent(opts.allow_insecure, opts.body_timeout.unwrap_or(TEXT_TIMEOUT)).get(url);
        for (k, v) in &opts.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let mut resp = req.call().map_err(|e| anyhow!("fetching {url}: {e}"))?;
        let status = resp.status().as_u16();
        match status {
            200..=299 => return Ok(resp),
            403 | 429 if header_str(&resp, "x-ratelimit-remaining") == Some("0") => {
                let reset = header_str(&resp, "x-ratelimit-reset")
                    .and_then(|s| s.parse::<u64>().ok())
                    .map(|epoch| {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(epoch);
                        format!(" (resets in {} min)", epoch.saturating_sub(now) / 60 + 1)
                    })
                    .unwrap_or_default();
                bail!("API rate limit reached for {url}{reset}. Add an access token in Settings to raise the limit.");
            }
            403 | 408 | 425 | 429 | 500 | 502 | 503 | 504 if attempt < max => {
                let retry_after = resp.headers().contains_key("retry-after");
                let body = resp.body_mut().read_to_string().unwrap_or_default();
                if status == 403 && !retry_after && !body.to_lowercase().contains("rate limit") {
                    bail!("fetching {url}: status {status}: {}", reason(&body));
                }
                let wait = (attempt as u64 * 4).min(60);
                info!("Got status {status} fetching {url}: {}. Retrying in {wait}s", one_line(&body));
                std::thread::sleep(Duration::from_secs(wait));
            }
            _ => {
                let body = resp.body_mut().read_to_string().unwrap_or_default();
                bail!("fetching {url}: status {status}: {}", reason(&body));
            }
        }
    }
}

pub fn get_string(url: &str, opts: &RequestOptions) -> Result<String> {
    let mut resp = get(url, opts)?;
    resp.body_mut()
        .with_config()
        .limit(MAX_TEXT_BODY)
        .read_to_string()
        .with_context(|| format!("reading response from {url}"))
}

pub fn get_json(url: &str, opts: &RequestOptions) -> Result<serde_json::Value> {
    let body = get_string(url, opts)?;
    serde_json::from_str(&body).with_context(|| format!("parsing JSON from {url}"))
}

/// Result of a finished download.
pub struct Downloaded {
    pub bytes: u64,
    pub sha256: String,
}

/// Stream `url` into `dest` (via `dest.part`, renamed on success), calling
/// `progress(received, total)` along the way. lifter refused to save an
/// error page over an existing binary; the 2xx check in [`get`] keeps that.
pub fn download_to(
    url: &str,
    opts: &RequestOptions,
    dest: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Downloaded> {
    let opts = RequestOptions { body_timeout: opts.body_timeout.or(Some(DOWNLOAD_TIMEOUT)), ..opts.clone() };
    let mut resp = get(url, &opts)?;
    let total = header_str(&resp, "content-length").and_then(|s| s.parse::<u64>().ok());
    let part = dest.with_extension(match dest.extension().and_then(|e| e.to_str()) {
        Some(e) => format!("{e}.part"),
        None => "part".into(),
    });
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::File::create(&part)
        .with_context(|| format!("creating {}", part.display()))?;
    let mut reader = resp.body_mut().with_config().limit(u64::MAX).reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut received = 0u64;
    let mut last_report = std::time::Instant::now();
    progress(0, total);
    loop {
        let n = reader
            .read(&mut buf)
            .with_context(|| format!("reading download from {url}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        received += n as u64;
        if last_report.elapsed() >= Duration::from_millis(150) {
            progress(received, total);
            last_report = std::time::Instant::now();
        }
    }
    file.flush()?;
    drop(file);
    if let Some(t) = total {
        if received != t {
            let _ = std::fs::remove_file(&part);
            bail!("download of {url} was cut short ({received} of {t} bytes)");
        }
    }
    std::fs::rename(&part, dest)?;
    progress(received, total.or(Some(received)));
    Ok(Downloaded {
        bytes: received,
        sha256: hex(&hasher.finalize()),
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut f, &mut hasher)?;
    Ok(hex(&hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_refuses_http_unless_allowed() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        let e = agent(false, TEXT_TIMEOUT).get(&url).call().unwrap_err();
        assert!(matches!(e, ureq::Error::RequireHttpsOnly(_)), "{e}");
    }

    #[test]
    fn a_refusal_is_not_retried() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = s.read(&mut [0; 4096]);
            let body = r#"{"error":"x","error_description":"needs [Project: Read]"}"#;
            write!(s, "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let start = std::time::Instant::now();
        let e = get(&url, &RequestOptions { allow_insecure: true, ..Default::default() }).unwrap_err().to_string();
        assert!(e.ends_with("status 403: needs [Project: Read]"), "{e}");
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn a_stalled_download_gives_up() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = s.read(&mut [0; 4096]);
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nx").unwrap();
            std::thread::sleep(Duration::from_secs(20));
        });
        let opts = RequestOptions { allow_insecure: true, body_timeout: Some(Duration::from_secs(1)), ..Default::default() };
        let d = tempfile::tempdir().unwrap();
        let start = std::time::Instant::now();
        assert!(download_to(&url, &opts, &d.path().join("f"), &mut |_, _| {}).is_err());
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    /// GitLab and Forgejo tokens go in `Authorization` because that is the
    /// header dropped when a server redirects somewhere else.
    #[test]
    fn redirects_drop_authorization() {
        let first = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let second = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", first.local_addr().unwrap());
        let next = second.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = first.accept().unwrap();
            let _ = s.read(&mut [0; 4096]);
            write!(s, "HTTP/1.1 302 Found\r\nLocation: http://{next}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let seen = std::thread::spawn(move || {
            let (mut s, _) = second.accept().unwrap();
            let mut buf = [0; 4096];
            let n = s.read(&mut buf).unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let opts = RequestOptions { allow_insecure: true, ..Default::default() }.header("Authorization", "Bearer SECRET");
        get(&url, &opts).unwrap();
        assert!(!seen.join().unwrap().contains("SECRET"));
    }
}
