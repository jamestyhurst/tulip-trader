//! Finnhub real-time US stock/ETF quotes (BYO key in FINNHUB_API_KEY).
//!
//! GET https://finnhub.io/api/v1/quote?symbol=SYM&token=KEY
//! Free tier: 60 calls/minute. Each poll spends at most max_calls_per_poll
//! calls and rotates through the watchlist so larger lists stay in budget.

use std::collections::VecDeque;

use serde_json::Value;

use super::{
    HttpClient, MarketDataProvider, ProviderError, ProviderKind, ProviderUpdate, Quote,
    check_response, encode_query,
};

pub const FINNHUB_BASE: &str = "https://finnhub.io/api/v1";

/// Parse a Finnhub /quote response. c = current price, dp = percent change.
/// Finnhub returns all zeros for unknown symbols.
pub fn parse_quote(ticker: &str, body: &str) -> Result<Quote, ProviderError> {
    let v: Value = serde_json::from_str(body)
        .map_err(|e| ProviderError::Parse(format!("finnhub JSON: {e}")))?;
    if let Some(err) = v.get("error").and_then(Value::as_str) {
        return Err(ProviderError::Parse(format!("finnhub: {err}")));
    }
    let c = v
        .get("c")
        .and_then(Value::as_f64)
        .ok_or_else(|| ProviderError::Parse("finnhub: missing c".into()))?;
    if c == 0.0 {
        return Err(ProviderError::Parse(format!(
            "finnhub: no data for {ticker}"
        )));
    }
    let change_pct = v.get("dp").and_then(Value::as_f64).unwrap_or(0.0);
    Ok(Quote {
        ticker: ticker.to_string(),
        price: c,
        change_pct,
        as_of: None,
    })
}

#[derive(Debug, Clone)]
pub struct FinnhubProvider {
    key: String,
    pub base: String,
    pub max_calls_per_poll: usize,
    queue: VecDeque<String>,
}

impl FinnhubProvider {
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            base: FINNHUB_BASE.to_string(),
            // 25 calls per 30 s poll = 50/min, leaving headroom under 60/min.
            max_calls_per_poll: 25,
            queue: VecDeque::new(),
        }
    }

    pub fn url(&self, symbol: &str) -> String {
        format!(
            "{}/quote?symbol={}&token={}",
            self.base,
            encode_query(symbol),
            encode_query(&self.key)
        )
    }
}

impl MarketDataProvider for FinnhubProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Finnhub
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
        let mut update = ProviderUpdate::empty(ProviderKind::Finnhub);
        let calls = self.max_calls_per_poll.min(self.queue.len());
        let mut first_error = None;
        for _ in 0..calls {
            let Some(ticker) = self.queue.pop_front() else {
                break;
            };
            let result = http
                .get(&self.url(&ticker))
                .and_then(check_response)
                .and_then(|body| parse_quote(&ticker, &body));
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

    const AAPL: &str = r#"{"c":261.74,"d":1.2,"dp":0.46,"h":262.0,"l":259.0,"o":260.0,"pc":260.54,"t":1798000000}"#;

    fn tickers(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_quote() {
        let q = parse_quote("AAPL", AAPL).unwrap();
        assert_eq!(q.price, 261.74);
        assert_eq!(q.change_pct, 0.46);
        assert!(parse_quote("ZZZZ", r#"{"c":0,"d":null,"dp":null,"pc":0}"#).is_err());
        assert!(parse_quote("AAPL", "not json").is_err());
        assert!(parse_quote("AAPL", r#"{"error":"Invalid API key."}"#).is_err());
    }

    #[test]
    fn polls_each_ticker_against_mock_server() {
        let server = MockServer::start(vec![
            (200, String::new(), AAPL.into()),
            (200, String::new(), r#"{"c":92.5,"dp":-0.3}"#.into()),
        ]);
        let mut p = FinnhubProvider::new("k ey");
        p.base = server.base.clone();
        let u = p
            .poll(&UreqClient::default(), &tickers(&["AAPL", "XLE"]))
            .unwrap();
        assert_eq!(u.quotes.len(), 2);
        assert_eq!(u.quotes[1].ticker, "XLE");
        assert_eq!(u.quotes[1].price, 92.5);
        let paths = server.paths.lock().unwrap();
        assert_eq!(paths[0], "/quote?symbol=AAPL&token=k%20ey");
    }

    #[test]
    fn rotates_when_budget_is_smaller_than_watchlist() {
        let ok = || (200, String::new(), AAPL.to_string());
        let server = MockServer::start(vec![ok(), ok(), ok(), ok()]);
        let mut p = FinnhubProvider::new("k");
        p.base = server.base.clone();
        p.max_calls_per_poll = 2;
        let list = tickers(&["A", "B", "C"]);
        p.poll(&UreqClient::default(), &list).unwrap();
        p.poll(&UreqClient::default(), &list).unwrap();
        let paths = server.paths.lock().unwrap();
        let symbols: Vec<&str> = paths
            .iter()
            .map(|p| {
                p.trim_start_matches("/quote?symbol=")
                    .split('&')
                    .next()
                    .unwrap()
            })
            .collect();
        assert_eq!(symbols, ["A", "B", "C", "A"]);
    }

    #[test]
    fn rate_limit_and_unauthorized_stop_the_batch() {
        let server = MockServer::start(vec![(429, String::new(), String::new())]);
        let mut p = FinnhubProvider::new("k");
        p.base = server.base.clone();
        assert!(
            p.poll(&UreqClient::default(), &tickers(&["A", "B"]))
                .unwrap_err()
                .is_rate_limited()
        );
        let server = MockServer::start(vec![(401, String::new(), String::new())]);
        p.base = server.base.clone();
        assert_eq!(
            p.poll(&UreqClient::default(), &tickers(&["A"]))
                .unwrap_err(),
            ProviderError::Unauthorized(401)
        );
    }
}
