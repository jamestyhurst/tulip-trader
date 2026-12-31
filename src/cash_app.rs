//! Verified Cash App availability, loaded from `data/cash_app_verified.json`.
//!
//! The dataset was manually verified in Cash App Investing (verified 2026-12-31).
//! It is embedded at compile time so the binary stays self-contained. Entries whose truncated name matched more than
//! one fund carry a null ticker and are ignored by ticker lookups.

use std::sync::OnceLock;

use serde_json::Value;

use crate::models::{CashAppStatus, Date};

/// The verified dataset, embedded from `data/cash_app_verified.json`.
pub const VERIFIED_JSON: &str = include_str!("../data/cash_app_verified.json");

/// One resolved, confirmed-buyable entry from the verified dataset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedEntry {
    pub ticker: String,
    pub verified_date: Date,
    pub source_section: String,
}

fn parse_date(s: &str) -> Option<Date> {
    let mut parts = s.split('-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse().ok()?;
    let day = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Date::new(year, month, day))
}

fn load() -> Vec<VerifiedEntry> {
    let doc: Value =
        serde_json::from_str(VERIFIED_JSON).expect("embedded Cash App dataset is valid JSON");
    doc["entries"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter(|e| e["status"].as_str() == Some("confirmed_buyable"))
                .filter_map(|e| {
                    Some(VerifiedEntry {
                        ticker: e["ticker"].as_str()?.to_string(),
                        verified_date: parse_date(e["verified_date"].as_str()?)?,
                        source_section: e["source_section"].as_str().unwrap_or("").to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// All confirmed-buyable entries with a resolved ticker.
pub fn verified_entries() -> &'static [VerifiedEntry] {
    static ENTRIES: OnceLock<Vec<VerifiedEntry>> = OnceLock::new();
    ENTRIES.get_or_init(load)
}

/// Look up a ticker in the verified dataset.
pub fn lookup(ticker: &str) -> Option<&'static VerifiedEntry> {
    verified_entries().iter().find(|e| e.ticker == ticker)
}

/// Apply the verified dataset to an asset's Cash App status.
///
/// A ticker in the dataset becomes `ConfirmedBuyable` with its verification
/// date. Anything else keeps its existing status and date.
pub fn apply_verified(
    ticker: &str,
    status: CashAppStatus,
    verified: Option<Date>,
) -> (CashAppStatus, Option<Date>) {
    match lookup(ticker) {
        Some(entry) => (CashAppStatus::ConfirmedBuyable, Some(entry.verified_date)),
        None => (status, verified),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dataset_has_128_resolved_confirmed_tickers() {
        assert_eq!(verified_entries().len(), 128);
        let doc: Value = serde_json::from_str(VERIFIED_JSON).unwrap();
        assert_eq!(doc["entries"].as_array().unwrap().len(), 130);
        assert_eq!(doc["updated_at"].as_str(), Some("2026-12-31"));
    }

    #[test]
    fn ambiguous_entries_have_no_ticker() {
        let doc: Value = serde_json::from_str(VERIFIED_JSON).unwrap();
        let ambiguous: Vec<_> = doc["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["status"].as_str() == Some("needs_ticker_confirmation"))
            .collect();
        assert_eq!(ambiguous.len(), 2);
        assert!(ambiguous.iter().all(|e| e["ticker"].is_null()));
    }

    #[test]
    fn watchlist_tickers_in_verified_dataset_are_verified() {
        for t in [
            "XLE", "XOM", "CVX", "USO", "GLD", "EWZ", "ILF", "SHY", "TLT",
        ] {
            let e = lookup(t).unwrap_or_else(|| panic!("{t} missing"));
            assert_eq!(e.verified_date, Date::new(2026, 12, 31));
        }
        for t in ["US10Y", "EWW", "INDA", "INDY"] {
            assert!(lookup(t).is_none(), "{t} should not be in the dataset");
        }
    }
}
