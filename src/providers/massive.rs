//! Massive (formerly Polygon.io) previous-day aggregates (BYO key in MASSIVE_API_KEY).
//!
//! GET https://api.massive.com/v2/aggs/ticker/SYM/prev?apiKey=KEY
//! Free tier: 5 calls/minute, end-of-day data. Each poll spends at most
//! max_calls_per_poll calls (default 2 per 30 s poll) and rotates tickers.

use std::collections::VecDeque;

use serde_json::Value;

use super::{
    HttpClient, MarketDataProvider, ProviderError, ProviderKind, ProviderUpdate, Quote,
    check_response, encode_query,
};

pub const MASSIVE_BASE: &str = "https://api.massive.com";

/// Parse a /v2/aggs/ticker/SYM/prev response. Uses close c and open o of the
/// previous session to estimate the session change.
pub fn parse_prev(ticker: &str, body: &str) -> Result<Quote, ProviderError> {
    let v: Value = serde_json::from_str(body)
        .map_err(|e| ProviderError::Parse(format!("massive JSON: {e}")))?;
    let status = v.get("status").and_then(Value::as_str).unwrap_or("");
    if status == "ERROR" || v.get("error").is_some() {
        let msg = v
            .get("error")
            .or_else(|| v.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("error");
        return Err(ProviderError::Parse(format!("massive: {msg}")));
    }
    let bar = v
        .get("results")
        .and_then(Value::as_array)
        .and_then(|r| r.first())
        .ok_or_else(|| ProviderError::Parse(format!("massive: no results for {ticker}")))?;
    let c = bar
        .get("c")
        .and_then(Value::as_f64)
        .ok_or_else(|| ProviderError::Parse("massive: missing close".into()))?;
    let change_pct = match bar.get("o").and_then(Value::as_f64) {
        Some(o) if o != 0.0 => (c / o - 1.0) * 100.0,
        _ => 0.0,
    };
    Ok(Quote {
        ticker: ticker.to_string(),
        price: c,
        change_pct,
        as_of: None,
    })
}

#[derive(Debug, Clone)]
pub struct MassiveProvider {
    key: String,
    pub base: String,
    pub max_calls_per_poll: usize,
    queue: VecDeque<String>,
}

impl MassiveProvider {
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            base: MASSIVE_BASE.to_string(),
            max_calls_per_poll: 2,
            queue: VecDeque::new(),
        }
    }

    pub fn url(&self, symbol: &str) -> String {
        format!(
            "{}/v2/aggs/ticker/{}/prev?adjusted=true&apiKey={}",
            self.base,
            encode_query(symbol),
            encode_query(&self.key)
        )
    }
}

impl MarketDataProvider for MassiveProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Massive
    }

    fn poll(
        &mut self,
        http: &dyn HttpClient,
        tickers: &[String],
    ) -> Result<ProviderUpdate, ProviderError> {
        self.queue.retain(|t| tickers.contains(t));
        for t in tickers {
            if !self.queue.contains(t) {
                self.queue.push_back(t.clone());
            }
        }
        let mut update = ProviderUpdate::empty(ProviderKind::Massive);
        let calls = self.max_calls_per_poll.min(self.queue.len());
        let mut first_error = None;
        for _ in 0..calls {
            let Some(ticker) = self.queue.pop_front() else {
                break;
            };
            let result = http
                .get(&self.url(&ticker))
                .and_then(check_response)
                .and_then(|body| parse_prev(&ticker, &body));
            self.queue.push_back(ticker);
            match result {
                Ok(q) => update.quotes.push(q),
                Err(e) if e.is_rate_limited() || matches!(e, ProviderError::Unauthorized(_)) => {
                    return Err(e);
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        if update.quotes.is_empty()
            && let Some(e) = first_error
        {
            return Err(e);
        }
        Ok(update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::UreqClient;
    use crate::providers::test_support::MockServer;

    const PREV: &str = r#"{"ticker":"XLE","queryCount":1,"resultsCount":1,"adjusted":true,"results":[{"T":"XLE","v":12345,"o":90.0,"c":91.8,"h":92.0,"l":89.5,"t":1798000000000}],"status":"OK"}"#;

    fn tickers(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_previous_close() {
        let q = parse_prev("XLE", PREV).unwrap();
        assert_eq!(q.price, 91.8);
        assert!((q.change_pct - 2.0).abs() < 1e-9);
        assert!(parse_prev("XLE", r#"{"results":[],"status":"OK"}"#).is_err());
        assert!(parse_prev("XLE", r#"{"status":"ERROR","error":"Unknown API Key"}"#).is_err());
        assert!(parse_prev("XLE", "<html>").is_err());
    }

    #[test]
    fn respects_per_poll_budget_and_rotates() {
        let ok = || (200, String::new(), PREV.to_string());
        let server = MockServer::start(vec![ok(), ok(), ok()]);
        let mut p = MassiveProvider::new("abc");
        p.base = server.base.clone();
        let list = tickers(&["XLE", "XOM", "CVX"]);
        let u = p.poll(&UreqClient::default(), &list).unwrap();
        assert_eq!(u.quotes.len(), 2);
        p.poll(&UreqClient::default(), &list).unwrap();
        let paths = server.paths.lock().unwrap();
        assert_eq!(
            paths[0],
            "/v2/aggs/ticker/XLE/prev?adjusted=true&apiKey=abc"
        );
        assert!(paths[2].contains("/CVX/"));
    }

    #[test]
    fn http_429_is_rate_limited() {
        let server = MockServer::start(vec![(429, String::new(), String::new())]);
        let mut p = MassiveProvider::new("abc");
        p.base = server.base.clone();
        assert!(
            p.poll(&UreqClient::default(), &tickers(&["XLE"]))
                .unwrap_err()
                .is_rate_limited()
        );
    }
}
