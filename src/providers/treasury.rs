//! U.S. Treasury daily par yield curve (keyless, public domain).
//!
//! Source: Treasury "Daily Treasury Par Yield Curve Rates" CSV, for example
//! https://home.treasury.gov/resource-center/data-chart-center/interest-rates/daily-treasury-rates.csv/2026/all?type=daily_treasury_yield_curve&field_tdr_date_value=2026&page&_format=csv
//!
//! The CSV lists newest dates first. Maturities map onto the bond rows:
//! US10Y -> "10 Yr", SHY (1-3Y Treasury ETF) -> "2 Yr", TLT (20+Y ETF) -> "20 Yr".
//! These rows then show a LIVE yield in percent, clearly labeled, instead of
//! the synthetic example price.

use super::{
    HttpClient, MarketDataProvider, ProviderError, ProviderKind, ProviderUpdate, Quote,
    check_response, parse_us_date,
};
use crate::models::Date;

pub const TREASURY_CSV_BASE: &str = "https://home.treasury.gov/resource-center/data-chart-center/interest-rates/daily-treasury-rates.csv";

/// Watchlist row -> yield-curve column.
pub const ROW_MATURITIES: [(&str, &str); 3] =
    [("US10Y", "10 Yr"), ("SHY", "2 Yr"), ("TLT", "20 Yr")];

#[derive(Debug, Clone, PartialEq)]
pub struct YieldRow {
    pub date: Date,
    /// (column name, yield percent)
    pub values: Vec<(String, f64)>,
}

impl YieldRow {
    pub fn get(&self, column: &str) -> Option<f64> {
        self.values
            .iter()
            .find(|(c, _)| c == column)
            .map(|(_, v)| *v)
    }
}

fn split_csv(line: &str) -> Vec<String> {
    line.trim_end_matches('\r')
        .split(',')
        .map(|f| f.trim().trim_matches('"').to_string())
        .collect()
}

/// Parse the yield-curve CSV into rows sorted oldest first.
pub fn parse_yield_csv(body: &str) -> Result<Vec<YieldRow>, ProviderError> {
    let mut lines = body.lines().filter(|l| !l.trim().is_empty());
    let header = lines
        .next()
        .ok_or_else(|| ProviderError::Parse("empty Treasury CSV".into()))?;
    let columns = split_csv(header);
    if columns.first().map(String::as_str) != Some("Date") {
        return Err(ProviderError::Parse(
            "unexpected Treasury CSV header".into(),
        ));
    }
    let mut rows = Vec::new();
    for line in lines {
        let fields = split_csv(line);
        let Some(date) = fields.first().and_then(|d| parse_us_date(d)) else {
            continue;
        };
        let values = columns
            .iter()
            .zip(fields.iter())
            .skip(1)
            .filter_map(|(c, v)| v.parse::<f64>().ok().map(|v| (c.clone(), v)))
            .collect();
        rows.push(YieldRow { date, values });
    }
    if rows.is_empty() {
        return Err(ProviderError::Parse("no Treasury yield rows".into()));
    }
    rows.sort_by_key(|r| r.date);
    Ok(rows)
}

#[derive(Debug, Clone)]
pub struct TreasuryProvider {
    pub year: i32,
    pub base: String,
}

impl TreasuryProvider {
    pub fn new(year: i32) -> Self {
        Self {
            year,
            base: TREASURY_CSV_BASE.to_string(),
        }
    }

    pub fn url(&self, year: i32) -> String {
        format!(
            "{}/{year}/all?type=daily_treasury_yield_curve&field_tdr_date_value={year}&page&_format=csv",
            self.base
        )
    }

    fn fetch_year(&self, http: &dyn HttpClient, year: i32) -> Result<Vec<YieldRow>, ProviderError> {
        let body = check_response(http.get(&self.url(year))?)?;
        parse_yield_csv(&body)
    }
}

impl MarketDataProvider for TreasuryProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Treasury
    }

    fn poll(
        &mut self,
        http: &dyn HttpClient,
        _tickers: &[String],
    ) -> Result<ProviderUpdate, ProviderError> {
        let mut rows = self.fetch_year(http, self.year)?;
        // Early in a year, pull the previous year too so ~52 weeks are covered.
        if rows.len() < 200
            && let Ok(mut prev) = self.fetch_year(http, self.year - 1)
        {
            prev.append(&mut rows);
            rows = prev;
        }
        let latest = rows.last().expect("parse rejects empty input");
        let previous = rows.iter().rev().nth(1);
        let mut update = ProviderUpdate::empty(ProviderKind::Treasury);
        for (ticker, column) in ROW_MATURITIES {
            let Some(value) = latest.get(column) else {
                continue;
            };
            let prev = previous.and_then(|p| p.get(column));
            let change_pct = match prev {
                Some(p) if p != 0.0 => (value / p - 1.0) * 100.0,
                _ => 0.0,
            };
            update.quotes.push(Quote {
                ticker: ticker.to_string(),
                price: value,
                change_pct,
                as_of: Some(latest.date),
            });
        }
        update.treasury_10y_history = rows
            .iter()
            .filter_map(|r| r.get("10 Yr").map(|v| (r.date, v)))
            .collect();
        Ok(update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::UreqClient;
    use crate::providers::test_support::MockServer;

    const CSV: &str = "Date,\"1 Mo\",\"2 Yr\",\"10 Yr\",\"20 Yr\"\n12/30/2026,4.33,4.83,5.06,5.50\n12/29/2026,4.34,4.85,5.07,5.49\n12/28/2026,4.36,4.85,5.04,5.47\n";

    #[test]
    fn parses_csv_oldest_first() {
        let rows = parse_yield_csv(CSV).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].date, Date::new(2026, 12, 28));
        assert_eq!(rows[2].date, Date::new(2026, 12, 30));
        assert_eq!(rows[2].get("10 Yr"), Some(5.06));
    }

    #[test]
    fn rejects_bad_csv() {
        assert!(parse_yield_csv("").is_err());
        assert!(parse_yield_csv("<html>oops</html>").is_err());
        assert!(parse_yield_csv("Date,10 Yr\n").is_err());
    }

    #[test]
    fn polls_mock_server_and_maps_rows() {
        let server = MockServer::start(vec![
            (200, String::new(), CSV.to_string()),
            (200, String::new(), CSV.to_string()),
        ]);
        let mut p = TreasuryProvider {
            year: 2026,
            base: server.base.clone(),
        };
        let u = p.poll(&UreqClient::default(), &[]).unwrap();
        let ten = u.quotes.iter().find(|q| q.ticker == "US10Y").unwrap();
        assert_eq!(ten.price, 5.06);
        assert_eq!(ten.as_of, Some(Date::new(2026, 12, 30)));
        assert!(
            u.quotes
                .iter()
                .any(|q| q.ticker == "SHY" && q.price == 4.83)
        );
        assert!(
            u.quotes
                .iter()
                .any(|q| q.ticker == "TLT" && q.price == 5.50)
        );
        // Only 3 rows in 2026, so the provider also fetches 2025 (same mock CSV).
        assert_eq!(u.treasury_10y_history.len(), 6);
        let paths = server.paths.lock().unwrap();
        assert!(paths[0].starts_with("/2026/all?type=daily_treasury_yield_curve"));
        // Fewer than 200 rows, so the previous year is requested too.
        assert!(paths[1].starts_with("/2025/all?"));
    }

    #[test]
    fn http_429_is_rate_limited() {
        let server = MockServer::start(vec![(429, "Retry-After: 7\r\n".into(), String::new())]);
        let mut p = TreasuryProvider {
            year: 2026,
            base: server.base.clone(),
        };
        let err = p.poll(&UreqClient::default(), &[]).unwrap_err();
        assert_eq!(
            err,
            ProviderError::RateLimited {
                retry_after: Some(7)
            }
        );
    }

    #[test]
    fn server_error_is_http_error() {
        let server = MockServer::start(vec![(503, String::new(), "down".into())]);
        let mut p = TreasuryProvider {
            year: 2026,
            base: server.base.clone(),
        };
        assert_eq!(
            p.poll(&UreqClient::default(), &[]).unwrap_err(),
            ProviderError::Http(503)
        );
    }
}
