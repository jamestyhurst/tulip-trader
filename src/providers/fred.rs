//! FRED macro series (BYO key in FRED_API_KEY): CPIAUCSL monthly CPI index.
//!
//! GET https://api.stlouisfed.org/fred/series/observations?series_id=CPIAUCSL&api_key=KEY&file_type=json
//! The index levels are converted to year-over-year percent for the overlay.

use serde_json::Value;

use super::{
    HttpClient, MarketDataProvider, ProviderError, ProviderKind, ProviderUpdate, check_response,
    encode_query, parse_iso_date,
};
use crate::models::{Date, MacroPoint};

pub const FRED_BASE: &str = "https://api.stlouisfed.org/fred";

/// Parse FRED observations JSON into (date, value), skipping missing "." values.
pub fn parse_observations(body: &str) -> Result<Vec<(Date, f64)>, ProviderError> {
    let v: Value =
        serde_json::from_str(body).map_err(|e| ProviderError::Parse(format!("fred JSON: {e}")))?;
    if let Some(msg) = v.get("error_message").and_then(Value::as_str) {
        return Err(ProviderError::Parse(format!("fred: {msg}")));
    }
    let obs = v
        .get("observations")
        .and_then(Value::as_array)
        .ok_or_else(|| ProviderError::Parse("fred: missing observations".into()))?;
    let mut out: Vec<(Date, f64)> = obs
        .iter()
        .filter_map(|o| {
            let date = parse_iso_date(o.get("date")?.as_str()?)?;
            let raw = o.get("value")?;
            let value = match raw {
                Value::String(s) => s.parse::<f64>().ok()?,
                other => other.as_f64()?,
            };
            Some((date, value))
        })
        .collect();
    if out.is_empty() {
        return Err(ProviderError::Parse("fred: no observations".into()));
    }
    out.sort_by_key(|(d, _)| *d);
    Ok(out)
}

/// Year-over-year percent change from monthly index levels (needs 12 months of lead-in).
pub fn index_to_yoy(index: &[(Date, f64)]) -> Vec<MacroPoint> {
    index
        .iter()
        .filter_map(|(date, value)| {
            let (_, prev) = index
                .iter()
                .find(|(d, _)| d.year == date.year - 1 && d.month == date.month)?;
            (*prev != 0.0).then_some(MacroPoint {
                date: *date,
                value: (value / prev - 1.0) * 100.0,
            })
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct FredProvider {
    key: String,
    pub base: String,
    pub series: String,
}

impl FredProvider {
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            base: FRED_BASE.to_string(),
            series: "CPIAUCSL".to_string(),
        }
    }

    pub fn url(&self) -> String {
        format!(
            "{}/series/observations?series_id={}&api_key={}&file_type=json&sort_order=desc&limit=36",
            self.base,
            encode_query(&self.series),
            encode_query(&self.key)
        )
    }
}

impl MarketDataProvider for FredProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Fred
    }

    fn poll(
        &mut self,
        http: &dyn HttpClient,
        _tickers: &[String],
    ) -> Result<ProviderUpdate, ProviderError> {
        let body = check_response(http.get(&self.url())?)?;
        let mut update = ProviderUpdate::empty(ProviderKind::Fred);
        update.cpi_index = parse_observations(&body)?;
        Ok(update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::UreqClient;
    use crate::providers::test_support::MockServer;

    const OBS: &str = r#"{"observations":[{"date":"2026-01-01","value":326.0},{"date":"2025-01-01","value":317.6},{"date":"2025-02-01","value":"."}]}"#;

    #[test]
    fn parses_observations_and_skips_missing() {
        let obs = parse_observations(OBS).unwrap();
        assert_eq!(obs.len(), 2);
        assert_eq!(obs[0], (Date::new(2025, 1, 1), 317.6));
        let yoy = index_to_yoy(&obs);
        assert_eq!(yoy.len(), 1);
        assert!((yoy[0].value - 2.6448).abs() < 1e-3);
    }

    #[test]
    fn fred_error_message_is_parse_error() {
        assert!(
            parse_observations(r#"{"error_code":400,"error_message":"Bad Request."}"#).is_err()
        );
        assert!(parse_observations("nope").is_err());
    }

    #[test]
    fn polls_mock_server() {
        let server = MockServer::start(vec![(200, String::new(), OBS.into())]);
        let mut p = FredProvider::new("abc");
        p.base = server.base.clone();
        let u = p.poll(&UreqClient::default(), &[]).unwrap();
        assert_eq!(u.cpi_index.len(), 2);
        assert!(server.paths.lock().unwrap()[0].contains("series_id=CPIAUCSL&api_key=abc"));
    }

    #[test]
    fn bad_key_is_unauthorized() {
        let server = MockServer::start(vec![(400, String::new(), String::new())]);
        let mut p = FredProvider::new("bad");
        p.base = server.base.clone();
        assert_eq!(
            p.poll(&UreqClient::default(), &[]).unwrap_err(),
            ProviderError::Http(400)
        );
    }
}
