//! Pluggable market-data providers and a tiny blocking HTTP client.
//!
//! Providers run on the background polling thread (see the stream module), never
//! on the render thread. Each provider parses its own response format, so the
//! parsers can be unit-tested with recorded or synthetic payloads.

pub mod edgar;
pub mod finnhub;
pub mod fred;
pub mod massive;
pub mod treasury;

use std::fmt;
use std::time::Duration;

use crate::models::Date;

/// A raw HTTP response (status + body), including error statuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
    /// Retry-After header in seconds, when present.
    pub retry_after: Option<u64>,
}

/// Minimal GET interface so providers can be tested against a mock server.
pub trait HttpClient: Send + Sync {
    fn get(&self, url: &str) -> Result<HttpResponse, ProviderError>;
}

/// Blocking HTTPS client (ureq + rustls) with timeouts.
#[derive(Debug, Clone)]
pub struct UreqClient {
    agent: ureq::Agent,
}

impl Default for UreqClient {
    fn default() -> Self {
        Self::new(Duration::from_secs(10))
    }
}

impl UreqClient {
    pub fn new(timeout: Duration) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .user_agent("tulip-trader/0.1 (rust prototype)")
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl HttpClient for UreqClient {
    fn get(&self, url: &str) -> Result<HttpResponse, ProviderError> {
        let mut response = self.agent.get(url).call().map_err(|e| match e {
            ureq::Error::Timeout(_) => ProviderError::Timeout,
            other => ProviderError::Network(other.to_string()),
        })?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|e| ProviderError::Network(format!("reading body: {e}")))?;
        Ok(HttpResponse {
            status,
            body,
            retry_after,
        })
    }
}

/// Why a provider request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    /// HTTP 429 or a provider-specific rate-limit response.
    RateLimited {
        retry_after: Option<u64>,
    },
    /// HTTP 401/403: missing or invalid API key.
    Unauthorized(u16),
    /// Other non-success HTTP status.
    Http(u16),
    Timeout,
    Network(String),
    Parse(String),
}

impl ProviderError {
    pub const fn is_rate_limited(&self) -> bool {
        matches!(self, Self::RateLimited { .. })
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateLimited {
                retry_after: Some(s),
            } => write!(f, "rate limited (retry after {s}s)"),
            Self::RateLimited { retry_after: None } => f.write_str("rate limited (HTTP 429)"),
            Self::Unauthorized(code) => write!(f, "unauthorized (HTTP {code}); check API key"),
            Self::Http(code) => write!(f, "HTTP {code}"),
            Self::Timeout => f.write_str("timeout"),
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::Parse(msg) => write!(f, "parse error: {msg}"),
        }
    }
}

/// Turn an HTTP response into a body or a typed error.
pub fn check_response(resp: HttpResponse) -> Result<String, ProviderError> {
    match resp.status {
        200..=299 => Ok(resp.body),
        429 => Err(ProviderError::RateLimited {
            retry_after: resp.retry_after,
        }),
        401 | 403 => Err(ProviderError::Unauthorized(resp.status)),
        other => Err(ProviderError::Http(other)),
    }
}

/// One latest observation for a watchlist row.
#[derive(Debug, Clone, PartialEq)]
pub struct Quote {
    pub ticker: String,
    /// Price, or yield in percent for Treasury yield rows.
    pub price: f64,
    /// Percent change versus the previous close (0 when unknown).
    pub change_pct: f64,
    /// Date the observation refers to, when the provider reports one.
    pub as_of: Option<Date>,
}

/// Which data a provider serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    Treasury,
    Finnhub,
    Massive,
    Fred,
}

impl ProviderKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Treasury => "Treasury",
            Self::Finnhub => "Finnhub",
            Self::Massive => "Massive",
            Self::Fred => "FRED",
        }
    }
}

/// Result of one provider poll.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderUpdate {
    pub kind: ProviderKind,
    pub quotes: Vec<Quote>,
    /// Daily history for the US10Y row (yield %), oldest first.
    pub treasury_10y_history: Vec<(Date, f64)>,
    /// Monthly CPI index levels (CPIAUCSL), oldest first.
    pub cpi_index: Vec<(Date, f64)>,
}

impl ProviderUpdate {
    pub fn empty(kind: ProviderKind) -> Self {
        Self {
            kind,
            quotes: Vec::new(),
            treasury_10y_history: Vec::new(),
            cpi_index: Vec::new(),
        }
    }
}

/// A source of live market data.
pub trait MarketDataProvider: Send {
    fn kind(&self) -> ProviderKind;
    fn name(&self) -> &'static str {
        self.kind().label()
    }
    /// Fetch the latest data. tickers lists the watchlist rows that want quotes.
    fn poll(
        &mut self,
        http: &dyn HttpClient,
        tickers: &[String],
    ) -> Result<ProviderUpdate, ProviderError>;
}

/// Parse YYYY-MM-DD.
pub fn parse_iso_date(s: &str) -> Option<Date> {
    let mut parts = s.trim().split('-');
    let y = parts.next()?.parse().ok()?;
    let m = parts.next()?.parse().ok()?;
    let d = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(Date::new(y, m, d))
}

/// Parse M/D/YYYY (Treasury CSV dates).
pub fn parse_us_date(s: &str) -> Option<Date> {
    let mut parts = s.trim().split('/');
    let m = parts.next()?.parse().ok()?;
    let d = parts.next()?.parse().ok()?;
    let y = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(Date::new(y, m, d))
}

/// Percent-encode a query value (enough for API keys and symbols).
pub fn encode_query(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
pub mod test_support {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    /// Tiny local HTTP/1.1 mock server: serves canned responses in order and
    /// records the request paths it received.
    pub struct MockServer {
        pub base: String,
        pub paths: Arc<Mutex<Vec<String>>>,
    }

    impl MockServer {
        /// responses are (status, extra headers, body).
        pub fn start(responses: Vec<(u16, String, String)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let paths = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&paths);
            thread::spawn(move || {
                for (status, headers, body) in responses {
                    let Ok((mut socket, _)) = listener.accept() else {
                        return;
                    };
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                    recorded.lock().unwrap().push(path);
                    let reason = if status == 200 { "OK" } else { "ERR" };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes());
                }
            });
            Self { base, paths }
        }
    }
}
