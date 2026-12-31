//! Bundled SQLite local cache for quotes, price history, macro series, and
//! ETF holdings.
//!
//! SQLite is compiled into the binary (`rusqlite` with the `bundled`
//! feature), so the cache adds no external runtime dependency. Cache failures
//! are non-fatal: callers warn and keep running.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::models::Date;
use crate::providers::{ProviderKind, ProviderUpdate, parse_iso_date};

/// Current schema version, stored in `PRAGMA user_version`.
pub const SCHEMA_VERSION: i64 = 2;

const SCHEMA_V1: &str = "
CREATE TABLE IF NOT EXISTS quotes (
    ticker TEXT PRIMARY KEY,
    price REAL NOT NULL,
    is_yield INTEGER NOT NULL DEFAULT 0,
    change_1d_pct REAL,
    provider TEXT NOT NULL,
    record_date TEXT,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS price_history (
    ticker TEXT NOT NULL,
    date TEXT NOT NULL,
    close REAL NOT NULL,
    provider TEXT NOT NULL,
    PRIMARY KEY (ticker, date)
);
CREATE TABLE IF NOT EXISTS macro_series (
    series_id TEXT NOT NULL,
    date TEXT NOT NULL,
    value REAL NOT NULL,
    provider TEXT NOT NULL,
    PRIMARY KEY (series_id, date)
);
CREATE TABLE IF NOT EXISTS etf_holdings (
    etf_ticker TEXT NOT NULL,
    filing_date TEXT NOT NULL,
    holding_name TEXT NOT NULL,
    weight_pct REAL NOT NULL,
    PRIMARY KEY (etf_ticker, filing_date, holding_name)
);
";

/// Schema v2: ETF holdings keep every N-PORT row (duplicate names allowed) in
/// filing order, plus per-filing metadata (series, accession, report date).
const SCHEMA_V2: &str = "
CREATE TABLE IF NOT EXISTS etf_holdings_v2 (
    etf_ticker TEXT NOT NULL,
    filing_date TEXT NOT NULL,
    position INTEGER NOT NULL,
    holding_name TEXT NOT NULL,
    weight_pct REAL NOT NULL,
    value_usd REAL,
    PRIMARY KEY (etf_ticker, filing_date, position)
);
INSERT INTO etf_holdings_v2 (etf_ticker, filing_date, position, holding_name, weight_pct)
    SELECT etf_ticker, filing_date,
           ROW_NUMBER() OVER (PARTITION BY etf_ticker, filing_date ORDER BY weight_pct DESC, holding_name) - 1,
           holding_name, weight_pct
    FROM etf_holdings;
DROP TABLE etf_holdings;
ALTER TABLE etf_holdings_v2 RENAME TO etf_holdings;
CREATE TABLE IF NOT EXISTS etf_filings (
    etf_ticker TEXT NOT NULL,
    filing_date TEXT NOT NULL,
    series_id TEXT,
    series_name TEXT,
    accession TEXT,
    report_date TEXT,
    source TEXT NOT NULL DEFAULT 'sec-edgar',
    fetched_at TEXT NOT NULL,
    PRIMARY KEY (etf_ticker, filing_date)
);
";

/// Series id used for cached monthly CPI index levels (CPIAUCSL).
pub const CPI_INDEX_SERIES: &str = "CPIAUCSL";

/// Tables reported by `--cache-stats`.
pub const TABLES: [&str; 4] = ["quotes", "price_history", "macro_series", "etf_holdings"];

/// A cached latest quote.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedQuote {
    pub ticker: String,
    pub price: f64,
    pub is_yield: bool,
    pub change_1d_pct: Option<f64>,
    pub provider: String,
    pub record_date: Option<Date>,
    pub updated_at: String,
}

/// One cached ETF holding.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedHolding {
    pub holding_name: String,
    pub weight_pct: f64,
}

/// Metadata for one cached ETF N-PORT filing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CachedFiling {
    pub filing_date: Option<Date>,
    pub series_id: Option<String>,
    pub series_name: Option<String>,
    pub accession: Option<String>,
    pub report_date: Option<Date>,
}

/// The latest cached holdings snapshot for one ETF.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedLookthrough {
    pub filing: CachedFiling,
    /// Every holding, largest weight first.
    pub holdings: Vec<CachedHolding>,
}

/// Row counts and file info for `--cache-stats`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheStats {
    pub path: PathBuf,
    pub exists: bool,
    pub size_bytes: u64,
    pub schema_version: i64,
    pub rows: Vec<(&'static str, i64)>,
}

/// Cache errors.
#[derive(Debug)]
pub enum CacheError {
    Sqlite(rusqlite::Error),
    Io(PathBuf, std::io::Error),
    NewerSchema(i64),
}

impl fmt::Display for CacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(e) => write!(f, "sqlite error: {e}"),
            Self::Io(p, e) => write!(f, "{}: {e}", p.display()),
            Self::NewerSchema(v) => write!(
                f,
                "cache schema version {v} is newer than this build supports ({SCHEMA_VERSION})"
            ),
        }
    }
}

impl std::error::Error for CacheError {}

impl From<rusqlite::Error> for CacheError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

/// Open SQLite cache.
pub struct Cache {
    conn: Connection,
    path: PathBuf,
}

impl fmt::Debug for Cache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cache").field("path", &self.path).finish()
    }
}

/// Stable provider name stored in the cache.
pub fn provider_name(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Treasury => "treasury",
        ProviderKind::Finnhub => "finnhub",
        ProviderKind::Massive => "massive",
        ProviderKind::Fred => "fred",
    }
}

/// Parse a stored provider name.
pub fn provider_from_name(name: &str) -> Option<ProviderKind> {
    match name.trim().to_ascii_lowercase().as_str() {
        "treasury" => Some(ProviderKind::Treasury),
        "finnhub" => Some(ProviderKind::Finnhub),
        "massive" => Some(ProviderKind::Massive),
        "fred" => Some(ProviderKind::Fred),
        _ => None,
    }
}

fn now_utc_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    // civil_from_days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!(
        "{year:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

impl Cache {
    /// Open (creating parent directories) and migrate the schema.
    pub fn open(path: &Path) -> Result<Self, CacheError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|e| CacheError::Io(parent.to_path_buf(), e))?;
        }
        let conn = Connection::open(path)?;
        let mut cache = Self {
            conn,
            path: path.to_path_buf(),
        };
        cache.migrate()?;
        Ok(cache)
    }

    /// In-memory cache (tests).
    pub fn open_in_memory() -> Result<Self, CacheError> {
        let mut cache = Self {
            conn: Connection::open_in_memory()?,
            path: PathBuf::from(":memory:"),
        };
        cache.migrate()?;
        Ok(cache)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Apply migrations based on `PRAGMA user_version`.
    pub fn migrate(&mut self) -> Result<(), CacheError> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(CacheError::NewerSchema(version));
        }
        if version < 1 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(SCHEMA_V1)?;
            tx.pragma_update(None, "user_version", 1)?;
            tx.commit()?;
        }
        if version < 2 {
            let tx = self.conn.transaction()?;
            tx.execute_batch(SCHEMA_V2)?;
            tx.pragma_update(None, "user_version", 2)?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn schema_version(&self) -> Result<i64, CacheError> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    /// Insert or replace a latest quote.
    pub fn upsert_quote(
        &self,
        ticker: &str,
        price: f64,
        is_yield: bool,
        change_1d_pct: Option<f64>,
        provider: &str,
        record_date: Option<Date>,
    ) -> Result<(), CacheError> {
        self.conn.execute(
            "INSERT INTO quotes (ticker, price, is_yield, change_1d_pct, provider, record_date, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(ticker) DO UPDATE SET
               price = excluded.price,
               is_yield = excluded.is_yield,
               change_1d_pct = excluded.change_1d_pct,
               provider = excluded.provider,
               record_date = excluded.record_date,
               updated_at = excluded.updated_at",
            params![
                ticker,
                price,
                i64::from(is_yield),
                change_1d_pct,
                provider,
                record_date.map(Date::iso),
                now_utc_iso()
            ],
        )?;
        Ok(())
    }

    pub fn quote(&self, ticker: &str) -> Result<Option<CachedQuote>, CacheError> {
        Ok(self
            .conn
            .query_row(
                "SELECT ticker, price, is_yield, change_1d_pct, provider, record_date, updated_at
                 FROM quotes WHERE ticker = ?1",
                [ticker],
                |row| {
                    let record: Option<String> = row.get(5)?;
                    Ok(CachedQuote {
                        ticker: row.get(0)?,
                        price: row.get(1)?,
                        is_yield: row.get::<_, i64>(2)? != 0,
                        change_1d_pct: row.get(3)?,
                        provider: row.get(4)?,
                        record_date: record.as_deref().and_then(parse_iso_date),
                        updated_at: row.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    /// Insert or replace daily closes.
    pub fn upsert_history(
        &mut self,
        ticker: &str,
        points: &[(Date, f64)],
        provider: &str,
    ) -> Result<usize, CacheError> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO price_history (ticker, date, close, provider) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(ticker, date) DO UPDATE SET close = excluded.close, provider = excluded.provider",
            )?;
            for (date, close) in points {
                stmt.execute(params![ticker, date.iso(), close, provider])?;
            }
        }
        tx.commit()?;
        Ok(points.len())
    }

    /// Daily closes for a ticker, oldest first.
    pub fn history(&self, ticker: &str) -> Result<Vec<(Date, f64)>, CacheError> {
        let mut stmt = self
            .conn
            .prepare("SELECT date, close FROM price_history WHERE ticker = ?1 ORDER BY date")?;
        let rows = stmt.query_map([ticker], |row| {
            let date: String = row.get(0)?;
            Ok((date, row.get::<_, f64>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (date, close) = row?;
            if let Some(d) = parse_iso_date(&date) {
                out.push((d, close));
            }
        }
        Ok(out)
    }

    /// Insert or replace macro observations.
    pub fn upsert_macro(
        &mut self,
        series_id: &str,
        points: &[(Date, f64)],
        provider: &str,
    ) -> Result<usize, CacheError> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO macro_series (series_id, date, value, provider) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(series_id, date) DO UPDATE SET value = excluded.value, provider = excluded.provider",
            )?;
            for (date, value) in points {
                stmt.execute(params![series_id, date.iso(), value, provider])?;
            }
        }
        tx.commit()?;
        Ok(points.len())
    }

    /// Macro observations, oldest first.
    pub fn macro_series(&self, series_id: &str) -> Result<Vec<(Date, f64)>, CacheError> {
        let mut stmt = self
            .conn
            .prepare("SELECT date, value FROM macro_series WHERE series_id = ?1 ORDER BY date")?;
        let rows = stmt.query_map([series_id], |row| {
            let date: String = row.get(0)?;
            Ok((date, row.get::<_, f64>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (date, value) = row?;
            if let Some(d) = parse_iso_date(&date) {
                out.push((d, value));
            }
        }
        Ok(out)
    }

    /// Insert or replace ETF holdings for one filing, keeping every row in
    /// the given order (duplicate holding names are allowed).
    pub fn upsert_holdings(
        &mut self,
        etf_ticker: &str,
        filing_date: Date,
        holdings: &[CachedHolding],
    ) -> Result<usize, CacheError> {
        let tx = self.conn.transaction()?;
        {
            // Merge semantics: update an existing row with the same name,
            // otherwise append (keeps other holdings of the filing).
            let mut next: i64 = tx.query_row(
                "SELECT COALESCE(MAX(position) + 1, 0) FROM etf_holdings
                 WHERE etf_ticker = ?1 AND filing_date = ?2",
                params![etf_ticker, filing_date.iso()],
                |row| row.get(0),
            )?;
            for h in holdings {
                let updated = tx.execute(
                    "UPDATE etf_holdings SET weight_pct = ?4
                     WHERE etf_ticker = ?1 AND filing_date = ?2 AND holding_name = ?3",
                    params![etf_ticker, filing_date.iso(), h.holding_name, h.weight_pct],
                )?;
                if updated == 0 {
                    tx.execute(
                        "INSERT INTO etf_holdings (etf_ticker, filing_date, position, holding_name, weight_pct)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            etf_ticker,
                            filing_date.iso(),
                            next,
                            h.holding_name,
                            h.weight_pct
                        ],
                    )?;
                    next += 1;
                }
            }
        }
        tx.commit()?;
        Ok(holdings.len())
    }

    /// Store a full SEC N-PORT look-through (metadata plus every holding).
    pub fn store_lookthrough(
        &mut self,
        etf_ticker: &str,
        filing: &CachedFiling,
        holdings: &[(String, f64, Option<f64>)],
    ) -> Result<usize, CacheError> {
        let filing_date = filing.filing_date.unwrap_or(Date::new(1970, 1, 1));
        let tx = self.conn.transaction()?;
        {
            tx.execute(
                "DELETE FROM etf_holdings WHERE etf_ticker = ?1 AND filing_date = ?2",
                params![etf_ticker, filing_date.iso()],
            )?;
            let mut stmt = tx.prepare(
                "INSERT INTO etf_holdings (etf_ticker, filing_date, position, holding_name, weight_pct, value_usd)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for (i, (name, weight, value)) in holdings.iter().enumerate() {
                stmt.execute(params![
                    etf_ticker,
                    filing_date.iso(),
                    i as i64,
                    name,
                    weight,
                    value
                ])?;
            }
            tx.execute(
                "INSERT INTO etf_filings (etf_ticker, filing_date, series_id, series_name, accession, report_date, source, fetched_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'sec-edgar', ?7)
                 ON CONFLICT(etf_ticker, filing_date) DO UPDATE SET
                   series_id = excluded.series_id,
                   series_name = excluded.series_name,
                   accession = excluded.accession,
                   report_date = excluded.report_date,
                   fetched_at = excluded.fetched_at",
                params![
                    etf_ticker,
                    filing_date.iso(),
                    filing.series_id,
                    filing.series_name,
                    filing.accession,
                    filing.report_date.map(Date::iso),
                    now_utc_iso()
                ],
            )?;
        }
        tx.commit()?;
        Ok(holdings.len())
    }

    /// Latest cached holdings snapshot for an ETF (most recent filing date).
    pub fn latest_lookthrough(
        &self,
        etf_ticker: &str,
    ) -> Result<Option<CachedLookthrough>, CacheError> {
        let latest: Option<String> = self
            .conn
            .query_row(
                "SELECT MAX(filing_date) FROM etf_holdings WHERE etf_ticker = ?1",
                params![etf_ticker],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let Some(latest) = latest else {
            return Ok(None);
        };
        let mut stmt = self.conn.prepare(
            "SELECT holding_name, weight_pct FROM etf_holdings
             WHERE etf_ticker = ?1 AND filing_date = ?2 ORDER BY weight_pct DESC, position",
        )?;
        let rows = stmt.query_map(params![etf_ticker, latest], |row| {
            Ok(CachedHolding {
                holding_name: row.get(0)?,
                weight_pct: row.get(1)?,
            })
        })?;
        let holdings = rows.collect::<Result<Vec<_>, _>>()?;
        let meta = self
            .conn
            .query_row(
                "SELECT series_id, series_name, accession, report_date FROM etf_filings
                 WHERE etf_ticker = ?1 AND filing_date = ?2",
                params![etf_ticker, latest],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()?;
        let (series_id, series_name, accession, report_date) = meta.unwrap_or_default();
        Ok(Some(CachedLookthrough {
            filing: CachedFiling {
                filing_date: parse_iso_date(&latest),
                series_id,
                series_name,
                accession,
                report_date: report_date.as_deref().and_then(parse_iso_date),
            },
            holdings,
        }))
    }

    /// Holdings for an ETF filing, largest weight first.
    pub fn holdings(
        &self,
        etf_ticker: &str,
        filing_date: Date,
    ) -> Result<Vec<CachedHolding>, CacheError> {
        let mut stmt = self.conn.prepare(
            "SELECT holding_name, weight_pct FROM etf_holdings
             WHERE etf_ticker = ?1 AND filing_date = ?2 ORDER BY weight_pct DESC, position",
        )?;
        let rows = stmt.query_map(params![etf_ticker, filing_date.iso()], |row| {
            Ok(CachedHolding {
                holding_name: row.get(0)?,
                weight_pct: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Persist everything in one live provider update. Returns rows written.
    pub fn store_update(&mut self, update: &ProviderUpdate) -> Result<usize, CacheError> {
        let provider = provider_name(update.kind);
        let mut written = 0;
        for q in &update.quotes {
            let is_yield = update.kind == ProviderKind::Treasury;
            // Mirror the app: Treasury yields only feed the US10Y row.
            if is_yield && q.ticker != "US10Y" {
                continue;
            }
            self.upsert_quote(
                &q.ticker,
                q.price,
                is_yield,
                Some(q.change_pct),
                provider,
                q.as_of,
            )?;
            written += 1;
        }
        if !update.treasury_10y_history.is_empty() {
            written += self.upsert_history("US10Y", &update.treasury_10y_history, provider)?;
        }
        if !update.cpi_index.is_empty() {
            written += self.upsert_macro(CPI_INDEX_SERIES, &update.cpi_index, provider)?;
        }
        Ok(written)
    }

    pub fn count(&self, table: &str) -> Result<i64, CacheError> {
        if !TABLES.contains(&table) {
            return Err(CacheError::Sqlite(rusqlite::Error::InvalidParameterName(
                table.to_string(),
            )));
        }
        Ok(self
            .conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?)
    }

    /// Stats for an open cache.
    pub fn stats(&self) -> Result<CacheStats, CacheError> {
        let mut rows = Vec::new();
        for table in TABLES {
            rows.push((table, self.count(table)?));
        }
        Ok(CacheStats {
            path: self.path.clone(),
            exists: true,
            size_bytes: fs::metadata(&self.path).map_or(0, |m| m.len()),
            schema_version: self.schema_version()?,
            rows,
        })
    }
}

/// Stats for a cache path without creating it when missing.
pub fn stats_for_path(path: &Path) -> Result<CacheStats, CacheError> {
    if !path.exists() {
        return Ok(CacheStats {
            path: path.to_path_buf(),
            exists: false,
            size_bytes: 0,
            schema_version: 0,
            rows: TABLES.iter().map(|t| (*t, 0)).collect(),
        });
    }
    Cache::open(path)?.stats()
}

impl fmt::Display for CacheStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Cache: {}", self.path.display())?;
        if !self.exists {
            writeln!(f, "Status: not created yet")?;
        }
        writeln!(
            f,
            "Size: {} bytes | schema version {}",
            self.size_bytes, self.schema_version
        )?;
        for (table, count) in &self.rows {
            writeln!(f, "  {table:<14} {count:>8} rows")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::temp_dir;
    use crate::providers::Quote;

    #[test]
    fn migration_sets_schema_version_and_is_idempotent() {
        let dir = temp_dir("migrate");
        let path = dir.join("sub").join("cache.db");
        let cache = Cache::open(&path).unwrap();
        assert_eq!(cache.schema_version().unwrap(), SCHEMA_VERSION);
        for t in TABLES {
            assert_eq!(cache.count(t).unwrap(), 0);
        }
        cache.migrate_again_for_test();
        drop(cache);
        let cache = Cache::open(&path).unwrap();
        assert_eq!(cache.schema_version().unwrap(), SCHEMA_VERSION);
    }

    impl Cache {
        fn migrate_again_for_test(&self) {
            // Re-running the migration SQL must not fail.
            self.conn.execute_batch(SCHEMA_V1).unwrap();
        }
    }

    #[test]
    fn newer_schema_is_rejected() {
        let dir = temp_dir("newer");
        let path = dir.join("cache.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
        drop(conn);
        assert!(matches!(
            Cache::open(&path),
            Err(CacheError::NewerSchema(99))
        ));
    }

    #[test]
    fn quote_upsert_replaces_and_reads() {
        let cache = Cache::open_in_memory().unwrap();
        cache
            .upsert_quote(
                "XLE",
                90.0,
                false,
                Some(1.5),
                "finnhub",
                Some(Date::new(2026, 12, 30)),
            )
            .unwrap();
        cache
            .upsert_quote("XLE", 91.25, false, Some(-0.2), "massive", None)
            .unwrap();
        let q = cache.quote("XLE").unwrap().unwrap();
        assert_eq!(q.price, 91.25);
        assert_eq!(q.provider, "massive");
        assert_eq!(q.change_1d_pct, Some(-0.2));
        assert!(!q.is_yield);
        assert!(q.updated_at.ends_with('Z'));
        assert!(cache.quote("NONE").unwrap().is_none());
        assert_eq!(cache.count("quotes").unwrap(), 1);
    }

    #[test]
    fn history_macro_and_holdings_upsert_and_read() {
        let mut cache = Cache::open_in_memory().unwrap();
        let d = |day| Date::new(2026, 12, day);
        cache
            .upsert_history("US10Y", &[(d(30), 4.2), (d(29), 4.1)], "treasury")
            .unwrap();
        cache
            .upsert_history("US10Y", &[(d(30), 4.25)], "treasury")
            .unwrap();
        assert_eq!(
            cache.history("US10Y").unwrap(),
            vec![(d(29), 4.1), (d(30), 4.25)]
        );

        cache
            .upsert_macro(CPI_INDEX_SERIES, &[(d(1), 320.0), (d(1), 321.0)], "fred")
            .unwrap();
        assert_eq!(
            cache.macro_series(CPI_INDEX_SERIES).unwrap(),
            vec![(d(1), 321.0)]
        );

        let filing = Date::new(2026, 9, 30);
        cache
            .upsert_holdings(
                "XLE",
                filing,
                &[
                    CachedHolding {
                        holding_name: "Exxon".into(),
                        weight_pct: 20.0,
                    },
                    CachedHolding {
                        holding_name: "Chevron".into(),
                        weight_pct: 15.0,
                    },
                ],
            )
            .unwrap();
        cache
            .upsert_holdings(
                "XLE",
                filing,
                &[CachedHolding {
                    holding_name: "Chevron".into(),
                    weight_pct: 16.0,
                }],
            )
            .unwrap();
        let h = cache.holdings("XLE", filing).unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].holding_name, "Exxon");
        assert_eq!(h[1].weight_pct, 16.0);
    }

    #[test]
    fn store_update_persists_quotes_history_and_cpi() {
        let mut cache = Cache::open_in_memory().unwrap();
        let mut update = ProviderUpdate::empty(ProviderKind::Treasury);
        update.quotes.push(Quote {
            ticker: "US10Y".into(),
            price: 4.5,
            change_pct: 0.1,
            as_of: Some(Date::new(2026, 12, 30)),
        });
        update.quotes.push(Quote {
            ticker: "SHY".into(),
            price: 4.0,
            change_pct: 0.0,
            as_of: None,
        });
        update.treasury_10y_history = vec![
            (Date::new(2026, 12, 29), 4.4),
            (Date::new(2026, 12, 30), 4.5),
        ];
        assert_eq!(cache.store_update(&update).unwrap(), 3);
        let q = cache.quote("US10Y").unwrap().unwrap();
        assert!(q.is_yield);
        assert_eq!(q.provider, "treasury");
        assert!(cache.quote("SHY").unwrap().is_none());
        assert_eq!(cache.history("US10Y").unwrap().len(), 2);

        let mut fred = ProviderUpdate::empty(ProviderKind::Fred);
        fred.cpi_index = vec![(Date::new(2026, 10, 1), 320.0)];
        cache.store_update(&fred).unwrap();
        assert_eq!(cache.macro_series(CPI_INDEX_SERIES).unwrap().len(), 1);
    }

    #[test]
    fn stats_for_missing_path_does_not_create_file() {
        let dir = temp_dir("stats");
        let path = dir.join("missing.db");
        let stats = stats_for_path(&path).unwrap();
        assert!(!stats.exists);
        assert!(!path.exists());
        assert!(stats.to_string().contains("not created yet"));
    }

    #[test]
    fn lookthrough_keeps_duplicate_names_and_hydrates_latest_filing() {
        let mut cache = Cache::open_in_memory().unwrap();
        let old = CachedFiling {
            filing_date: Some(Date::new(2026, 8, 28)),
            series_id: Some("S000006410".into()),
            ..Default::default()
        };
        cache
            .store_lookthrough("XLE", &old, &[("Old Holding".into(), 100.0, None)])
            .unwrap();
        let new = CachedFiling {
            filing_date: Some(Date::new(2026, 11, 25)),
            series_id: Some("S000006410".into()),
            series_name: Some("Energy".into()),
            accession: Some("0001410368-26-123542".into()),
            report_date: Some(Date::new(2026, 9, 30)),
        };
        let rows = vec![
            ("ExxonMobil".to_string(), 24.08, Some(9.4e9)),
            ("Chevron".to_string(), 18.09, Some(7.0e9)),
            ("Money Market".to_string(), 0.02, None),
            ("Money Market".to_string(), 0.14, None),
        ];
        assert_eq!(cache.store_lookthrough("XLE", &new, &rows).unwrap(), 4);
        let l = cache.latest_lookthrough("XLE").unwrap().unwrap();
        assert_eq!(l.filing.filing_date, Some(Date::new(2026, 11, 25)));
        assert_eq!(l.filing.report_date, Some(Date::new(2026, 9, 30)));
        assert_eq!(l.filing.accession.as_deref(), Some("0001410368-26-123542"));
        assert_eq!(l.holdings.len(), 4);
        assert_eq!(l.holdings[0].holding_name, "ExxonMobil");
        assert_eq!(
            l.holdings
                .iter()
                .filter(|h| h.holding_name == "Money Market")
                .count(),
            2
        );
        assert!(cache.latest_lookthrough("TLT").unwrap().is_none());
    }

    #[test]
    fn schema_v1_cache_migrates_holdings_to_v2() {
        let dir = crate::config::tests::temp_dir("migrate-v2");
        let path = dir.join("cache.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.execute_batch(
                "INSERT INTO etf_holdings VALUES ('XLE', '2026-09-30', 'Chevron', 16.0);
                 INSERT INTO etf_holdings VALUES ('XLE', '2026-09-30', 'Exxon', 22.0);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let cache = Cache::open(&path).unwrap();
        assert_eq!(cache.schema_version().unwrap(), 2);
        let l = cache.latest_lookthrough("XLE").unwrap().unwrap();
        assert_eq!(l.holdings.len(), 2);
        assert_eq!(l.holdings[0].holding_name, "Exxon");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
