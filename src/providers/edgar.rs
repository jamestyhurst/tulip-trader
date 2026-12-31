//! Live SEC EDGAR N-PORT full ETF holdings look-through (keyless).
//!
//! Flow for one ETF ticker:
//! 1. `https://www.sec.gov/files/company_tickers_mf.json` maps the ticker to
//!    its registrant CIK, series ID, and class ID.
//! 2. The series-filtered EDGAR atom feed
//!    (`browse-edgar?action=getcompany&CIK=<seriesId>&type=NPORT-P&output=atom`)
//!    lists only that series' NPORT-P filings, newest first, so a multi-series
//!    trust (iShares, SPDR, Vanguard, ...) never yields another fund's filing.
//! 3. The filing's raw `primary_doc.xml` is downloaded and its `<seriesId>`
//!    is checked against the requested series before any holding is used.
//!
//! If the series feed is unavailable, the registrant `submissions` JSON is
//! scanned instead and each candidate NPORT-P document is accepted only when
//! its `<seriesId>` matches.
//!
//! SEC fair-access rules ask for a declared User-Agent with contact info and
//! at most 10 requests per second. Requests are spaced politely and HTTP 429,
//! 503, and SEC's 403 "Request Rate Threshold Exceeded" page trigger a short
//! backoff. All network work runs on a background thread (see
//! [`spawn_holdings_worker`]), never on the TUI render thread.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::models::Date;
use crate::providers::{HttpResponse, ProviderError, parse_iso_date};

/// Default declared User-Agent sent to SEC EDGAR.
pub const DEFAULT_SEC_USER_AGENT: &str =
    "TulipTrader/0.1 (https://github.com/jamestyhurst/tulip-trader)";

/// Minimum spacing between consecutive SEC requests (well under 10 req/s).
pub const MIN_REQUEST_SPACING: Duration = Duration::from_millis(150);

/// How many NPORT-P filings of a series to try (newest first) before giving up.
const MAX_FILINGS_PER_SERIES: usize = 3;
/// How many registrant NPORT-P filings to scan in the submissions fallback.
const MAX_FALLBACK_SCANS: usize = 30;

/// SEC EDGAR endpoints (overridable in tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgarEndpoints {
    pub www: String,
    pub data: String,
}

impl Default for EdgarEndpoints {
    fn default() -> Self {
        Self {
            www: "https://www.sec.gov/".to_string(),
            data: "https://data.sec.gov/".to_string(),
        }
    }
}

/// Why an EDGAR holdings lookup failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdgarError {
    /// The ticker is not in the SEC fund/ETF ticker map (for example grantor
    /// trusts and commodity pools such as GLD, IAU, SLV, USO, or DBC).
    NotInFundMap(String),
    /// No NPORT-P filing for the series could be found.
    NoFiling(String),
    /// The downloaded filing belongs to a different series.
    SeriesMismatch {
        expected: String,
        found: String,
    },
    Http(ProviderError),
    Parse(String),
}

impl fmt::Display for EdgarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInFundMap(t) => write!(
                f,
                "{t} is not in the SEC fund ticker map (grantor trusts and commodity pools such as GLD, SLV, or USO do not file N-PORT)"
            ),
            Self::NoFiling(s) => write!(f, "no NPORT-P filing found for series {s}"),
            Self::SeriesMismatch { expected, found } => {
                write!(
                    f,
                    "filing series {found} does not match requested series {expected}"
                )
            }
            Self::Http(e) => write!(f, "{e}"),
            Self::Parse(e) => write!(f, "parse error: {e}"),
        }
    }
}

impl std::error::Error for EdgarError {}

impl From<ProviderError> for EdgarError {
    fn from(e: ProviderError) -> Self {
        Self::Http(e)
    }
}

/// One ETF/fund share class from `company_tickers_mf.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FundClass {
    pub cik: u64,
    pub series_id: String,
    pub class_id: String,
    pub ticker: String,
}

/// One NPORT-P filing listed by EDGAR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilingRef {
    pub accession: String,
    pub filing_date: Option<Date>,
    /// CIK directory in the Archives URL (the registrant).
    pub cik: u64,
}

/// One holding from an N-PORT filing.
#[derive(Debug, Clone, PartialEq)]
pub struct NportHolding {
    pub name: String,
    /// Percent of net assets (`<pctVal>`).
    pub weight_pct: f64,
    /// Value in USD (`<valUSD>`), when reported.
    pub value_usd: Option<f64>,
}

/// Parsed N-PORT filing.
#[derive(Debug, Clone, PartialEq)]
pub struct NportFiling {
    pub series_id: Option<String>,
    pub series_name: Option<String>,
    /// Reporting period date (`<repPdDate>`).
    pub report_date: Option<Date>,
    /// Every holding, sorted by weight descending.
    pub holdings: Vec<NportHolding>,
}

/// Full look-through result for one ETF.
#[derive(Debug, Clone, PartialEq)]
pub struct EtfLookthrough {
    pub ticker: String,
    pub series_id: String,
    pub series_name: Option<String>,
    pub accession: String,
    /// Date the NPORT-P was filed with the SEC.
    pub filing_date: Date,
    /// Reporting period end (portfolio as-of date).
    pub report_date: Option<Date>,
    pub holdings: Vec<NportHolding>,
}

// ---------------------------------------------------------------------------
// HTTP with declared User-Agent, spacing, and backoff
// ---------------------------------------------------------------------------

/// Blocking SEC client that declares a User-Agent and spaces requests.
pub struct EdgarClient {
    agent: ureq::Agent,
    user_agent: String,
    spacing: Duration,
    last_request: Option<Instant>,
}

impl fmt::Debug for EdgarClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EdgarClient")
            .field("user_agent", &self.user_agent)
            .finish()
    }
}

impl EdgarClient {
    pub fn new(user_agent: &str) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .user_agent(user_agent)
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
            user_agent: user_agent.to_string(),
            spacing: MIN_REQUEST_SPACING,
            last_request: None,
        }
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// Disable spacing (tests against a local mock server).
    pub fn without_spacing(mut self) -> Self {
        self.spacing = Duration::ZERO;
        self
    }

    fn pace(&mut self) {
        if let Some(last) = self.last_request {
            let elapsed = last.elapsed();
            if elapsed < self.spacing {
                thread::sleep(self.spacing - elapsed);
            }
        }
        self.last_request = Some(Instant::now());
    }

    fn get_once(&mut self, url: &str) -> Result<HttpResponse, ProviderError> {
        self.pace();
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
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| ProviderError::Network(format!("reading body: {e}")))?;
        Ok(HttpResponse {
            status,
            body,
            retry_after,
        })
    }

    /// GET with polite retries on 429, 503, and SEC's 403 throttle page.
    pub fn get(&mut self, url: &str) -> Result<String, EdgarError> {
        let mut attempt = 0;
        loop {
            let resp = self.get_once(url)?;
            let throttled = matches!(resp.status, 429 | 503)
                || (resp.status == 403 && resp.body.contains("Request Rate Threshold"));
            if (200..300).contains(&resp.status) {
                return Ok(resp.body);
            }
            if throttled && attempt < 2 {
                attempt += 1;
                let wait = resp.retry_after.unwrap_or(2 * attempt).min(30);
                thread::sleep(Duration::from_secs(wait));
                continue;
            }
            return Err(match resp.status {
                429 => ProviderError::RateLimited {
                    retry_after: resp.retry_after,
                },
                403 if throttled => ProviderError::RateLimited { retry_after: None },
                401 | 403 => ProviderError::Unauthorized(resp.status),
                other => ProviderError::Http(other),
            }
            .into());
        }
    }
}

// ---------------------------------------------------------------------------
// Parsers
// ---------------------------------------------------------------------------

/// Parse `company_tickers_mf.json` into fund share classes.
pub fn parse_fund_tickers(json: &str) -> Result<Vec<FundClass>, EdgarError> {
    let v: Value = serde_json::from_str(json).map_err(|e| EdgarError::Parse(e.to_string()))?;
    let fields: Vec<String> = v
        .get("fields")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|f| f.as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_else(|| {
            ["cik", "seriesId", "classId", "symbol"]
                .iter()
                .map(|s| s.to_string())
                .collect()
        });
    let col = |name: &str, default: usize| fields.iter().position(|f| f == name).unwrap_or(default);
    let (ci, si, cli, ti) = (
        col("cik", 0),
        col("seriesId", 1),
        col("classId", 2),
        col("symbol", 3),
    );
    let rows = v
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| EdgarError::Parse("missing data array".into()))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Some(r) = row.as_array() else { continue };
        let cik = r.get(ci).and_then(|c| {
            c.as_u64()
                .or_else(|| c.as_str().and_then(|s| s.trim().parse().ok()))
        });
        let (Some(cik), Some(series), Some(ticker)) = (
            cik,
            r.get(si).and_then(Value::as_str),
            r.get(ti).and_then(Value::as_str),
        ) else {
            continue;
        };
        let ticker = ticker.trim().to_ascii_uppercase();
        if ticker.is_empty() {
            continue;
        }
        out.push(FundClass {
            cik,
            series_id: series.trim().to_ascii_uppercase(),
            class_id: r
                .get(cli)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            ticker,
        });
    }
    Ok(out)
}

/// Find a ticker in the fund share classes.
pub fn find_fund<'a>(classes: &'a [FundClass], ticker: &str) -> Option<&'a FundClass> {
    let t = ticker.trim().to_ascii_uppercase();
    classes.iter().find(|c| c.ticker == t)
}

/// Parse the series-filtered EDGAR atom feed into filings, newest first.
pub fn parse_series_atom(xml: &str, fallback_cik: u64) -> Vec<FilingRef> {
    let mut out = Vec::new();
    for entry in split_blocks(xml, "entry") {
        let category_is_nport = tag_attr(entry, "category", "term")
            .map(|t| t.starts_with("NPORT-P"))
            .unwrap_or(true);
        if !category_is_nport {
            continue;
        }
        let accession = text_of(entry, "accession-number")
            .or_else(|| {
                entry
                    .find("accession-number=")
                    .map(|i| entry[i + "accession-number=".len()..].to_string())
                    .and_then(|s| s.get(..20).map(str::to_string))
            })
            .map(|s| s.trim().to_string());
        let Some(accession) = accession.filter(|a| a.len() == 20) else {
            continue;
        };
        let filing_date = text_of(entry, "filing-date").and_then(|d| parse_iso_date(&d));
        let cik = text_of(entry, "filing-href")
            .or_else(|| Some(entry.to_string()))
            .and_then(|href| {
                let i = href.find("/Archives/edgar/data/")? + "/Archives/edgar/data/".len();
                href[i..].split('/').next()?.parse::<u64>().ok()
            })
            .unwrap_or(fallback_cik);
        if !out.iter().any(|f: &FilingRef| f.accession == accession) {
            out.push(FilingRef {
                accession,
                filing_date,
                cik,
            });
        }
    }
    out
}

/// NPORT-P filings from a registrant `submissions` JSON, newest first.
pub fn parse_submissions_nport(json: &str, cik: u64) -> Result<Vec<FilingRef>, EdgarError> {
    let v: Value = serde_json::from_str(json).map_err(|e| EdgarError::Parse(e.to_string()))?;
    let recent = v
        .get("filings")
        .and_then(|f| f.get("recent"))
        .ok_or_else(|| EdgarError::Parse("missing filings.recent".into()))?;
    let arr = |k: &str| recent.get(k).and_then(Value::as_array);
    let forms = arr("form").ok_or_else(|| EdgarError::Parse("missing form list".into()))?;
    let accs = arr("accessionNumber")
        .ok_or_else(|| EdgarError::Parse("missing accessionNumber list".into()))?;
    let dates = arr("filingDate");
    let mut out = Vec::new();
    for (i, form) in forms.iter().enumerate() {
        let form = form.as_str().unwrap_or("");
        if !form.starts_with("NPORT-P") {
            continue;
        }
        let Some(acc) = accs.get(i).and_then(Value::as_str) else {
            continue;
        };
        let filing_date = dates
            .and_then(|d| d.get(i))
            .and_then(Value::as_str)
            .and_then(parse_iso_date);
        out.push(FilingRef {
            accession: acc.to_string(),
            filing_date,
            cik,
        });
    }
    Ok(out)
}

/// Raw URL of a filing's `primary_doc.xml`.
pub fn primary_doc_url(endpoints: &EdgarEndpoints, filing: &FilingRef) -> String {
    format!(
        "{}Archives/edgar/data/{}/{}/primary_doc.xml",
        endpoints.www,
        filing.cik,
        filing.accession.replace('-', "")
    )
}

fn local_name(tag: &str) -> &str {
    let t = tag.trim_start_matches('/');
    t.split(':').next_back().unwrap_or(t)
}

/// Return the inner XML of every `<name>...</name>` block (namespace-agnostic).
fn split_blocks<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = find_open(rest, name) {
        let after_open = &rest[start.1..];
        if start.2 {
            rest = after_open;
            continue;
        }
        let Some(end) = find_close(after_open, name) else {
            break;
        };
        out.push(&after_open[..end]);
        rest = &after_open[end..];
    }
    out
}

/// Find the next opening tag with local name `name`. Returns
/// (start index, index after the tag, self-closing).
fn find_open(xml: &str, name: &str) -> Option<(usize, usize, bool)> {
    let mut from = 0;
    while let Some(rel) = xml[from..].find('<') {
        let start = from + rel;
        let end = xml[start..].find('>')? + start;
        let inner = &xml[start + 1..end];
        if !inner.starts_with('/') && !inner.starts_with('!') && !inner.starts_with('?') {
            let tag_name = inner
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            if local_name(tag_name) == name {
                return Some((start, end + 1, inner.trim_end().ends_with('/')));
            }
        }
        from = end + 1;
    }
    None
}

fn find_close(xml: &str, name: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(rel) = xml[from..].find("</") {
        let start = from + rel;
        let end = xml[start..].find('>')? + start;
        if local_name(xml[start + 2..end].trim()) == name {
            return Some(start);
        }
        from = end + 1;
    }
    None
}

/// Text content of the first element with local name `name`.
fn text_of(xml: &str, name: &str) -> Option<String> {
    let (_, after, self_closing) = find_open(xml, name)?;
    if self_closing {
        return Some(String::new());
    }
    let end = find_close(&xml[after..], name)?;
    Some(unescape(xml[after..after + end].trim()))
}

fn tag_attr(xml: &str, name: &str, attr: &str) -> Option<String> {
    let (start, after, _) = find_open(xml, name)?;
    let tag = &xml[start..after];
    let key = format!("{attr}=\"");
    let i = tag.find(&key)? + key.len();
    let j = tag[i..].find('"')? + i;
    Some(unescape(&tag[i..j]))
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(j) = tail.find(';').filter(|j| *j <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let ent = &tail[1..j];
        match ent {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => {
                let code = ent
                    .strip_prefix("#x")
                    .or_else(|| ent.strip_prefix("#X"))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()));
                match code.and_then(char::from_u32) {
                    Some(c) => out.push(c),
                    None => out.push_str(&tail[..=j]),
                }
            }
        }
        rest = &tail[j + 1..];
    }
    out.push_str(rest);
    out
}

/// Parse an NPORT-P `primary_doc.xml`, keeping every holding.
pub fn parse_nport(xml: &str) -> Result<NportFiling, EdgarError> {
    if !xml.contains("invstOrSec") && !xml.contains("genInfo") {
        return Err(EdgarError::Parse(
            "not an N-PORT XML document (no genInfo or invstOrSec)".into(),
        ));
    }
    let gen_info = split_blocks(xml, "genInfo").into_iter().next();
    let series_id = gen_info
        .and_then(|g| text_of(g, "seriesId"))
        .or_else(|| {
            split_blocks(xml, "seriesClassInfo")
                .into_iter()
                .find_map(|s| text_of(s, "seriesId"))
        })
        .filter(|s| !s.is_empty() && s != "N/A");
    let series_name = gen_info
        .and_then(|g| text_of(g, "seriesName"))
        .filter(|s| !s.is_empty());
    let report_date = gen_info
        .and_then(|g| text_of(g, "repPdDate"))
        .and_then(|d| parse_iso_date(&d));

    let mut holdings = Vec::new();
    for block in split_blocks(xml, "invstOrSec") {
        // Only the holding's own direct children: nested derivative blocks can
        // repeat <name>, so read from the part before any nested section.
        let own = own_fields(block);
        let name = text_of(own, "name")
            .filter(|n| !n.is_empty())
            .or_else(|| text_of(own, "title").filter(|t| !t.is_empty()))
            .unwrap_or_else(|| "(unnamed holding)".to_string());
        let Some(weight) =
            text_of(own, "pctVal").and_then(|p| p.replace(',', "").parse::<f64>().ok())
        else {
            continue;
        };
        let value_usd = text_of(own, "valUSD").and_then(|v| v.replace(',', "").parse::<f64>().ok());
        holdings.push(NportHolding {
            name,
            weight_pct: weight,
            value_usd,
        });
    }
    holdings.sort_by(|a, b| {
        b.weight_pct
            .partial_cmp(&a.weight_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(NportFiling {
        series_id,
        series_name,
        report_date,
        holdings,
    })
}

/// The direct-child portion of a holding block: everything before the first
/// nested container that may itself contain name/title elements.
fn own_fields(block: &str) -> &str {
    let mut cut = block.len();
    for nested in [
        "derivativeInfo",
        "securityLending",
        "debtSec",
        "identifiers",
        "fundCats",
    ] {
        if let Some((start, _, _)) = find_open(block, nested) {
            cut = cut.min(start);
        }
    }
    &block[..cut]
}

// ---------------------------------------------------------------------------
// Lookup
// ---------------------------------------------------------------------------

/// Fetch and parse the SEC fund ticker map.
pub fn fetch_fund_map(
    client: &mut EdgarClient,
    endpoints: &EdgarEndpoints,
) -> Result<Vec<FundClass>, EdgarError> {
    let body = client.get(&format!("{}files/company_tickers_mf.json", endpoints.www))?;
    parse_fund_tickers(&body)
}

/// Fetch the full N-PORT holdings for one ETF, verifying the series ID.
pub fn fetch_lookthrough(
    client: &mut EdgarClient,
    endpoints: &EdgarEndpoints,
    fund_map: &[FundClass],
    ticker: &str,
) -> Result<EtfLookthrough, EdgarError> {
    let ticker_uc = ticker.trim().to_ascii_uppercase();
    let fund = find_fund(fund_map, &ticker_uc)
        .ok_or_else(|| EdgarError::NotInFundMap(ticker_uc.clone()))?
        .clone();

    let atom_url = format!(
        "{}cgi-bin/browse-edgar?action=getcompany&CIK={}&type=NPORT-P&dateb=&owner=include&count=10&output=atom",
        endpoints.www, fund.series_id
    );
    let mut candidates = match client.get(&atom_url) {
        Ok(atom) => parse_series_atom(&atom, fund.cik),
        Err(_) => Vec::new(),
    };
    let series_specific = !candidates.is_empty();
    if !series_specific {
        let sub_url = format!("{}submissions/CIK{:010}.json", endpoints.data, fund.cik);
        candidates = parse_submissions_nport(&client.get(&sub_url)?, fund.cik)?;
    }
    let limit = if series_specific {
        MAX_FILINGS_PER_SERIES
    } else {
        MAX_FALLBACK_SCANS
    };

    let mut last_mismatch = None;
    for filing in candidates.iter().take(limit) {
        let xml = match client.get(&primary_doc_url(endpoints, filing)) {
            Ok(x) => x,
            Err(EdgarError::Http(ProviderError::Http(404))) => continue,
            Err(e) => return Err(e),
        };
        let parsed = parse_nport(&xml)?;
        match &parsed.series_id {
            Some(found) if *found != fund.series_id => {
                last_mismatch = Some(found.clone());
                continue;
            }
            None if !series_specific => continue,
            _ => {}
        }
        if parsed.holdings.is_empty() {
            continue;
        }
        let filing_date = filing
            .filing_date
            .or(parsed.report_date)
            .ok_or_else(|| EdgarError::Parse("filing has no date".into()))?;
        return Ok(EtfLookthrough {
            ticker: ticker_uc,
            series_id: fund.series_id,
            series_name: parsed.series_name,
            accession: filing.accession.clone(),
            filing_date,
            report_date: parsed.report_date,
            holdings: parsed.holdings,
        });
    }
    if let Some(found) = last_mismatch
        && series_specific
    {
        return Err(EdgarError::SeriesMismatch {
            expected: fund.series_id,
            found,
        });
    }
    Err(EdgarError::NoFiling(fund.series_id))
}

// ---------------------------------------------------------------------------
// Background worker for the TUI
// ---------------------------------------------------------------------------

/// Commands to the holdings worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldingsCommand {
    /// Fetch these ETF tickers (skipping none).
    Fetch(Vec<String>),
    Stop,
}

/// Results from the holdings worker.
#[derive(Debug, Clone, PartialEq)]
pub enum HoldingsEvent {
    Loaded(Box<EtfLookthrough>),
    Failed {
        ticker: String,
        error: String,
    },
    /// The SEC fund ticker map itself could not be loaded.
    MapFailed(String),
}

/// Handle for the background holdings worker.
pub struct HoldingsHandle {
    tx: Sender<HoldingsCommand>,
    pub rx: Receiver<HoldingsEvent>,
    stop: Arc<AtomicBool>,
}

impl HoldingsHandle {
    pub fn fetch(&self, tickers: Vec<String>) {
        if !tickers.is_empty() {
            let _ = self.tx.send(HoldingsCommand::Fetch(tickers));
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.tx.send(HoldingsCommand::Stop);
    }
}

/// Start the background holdings worker.
pub fn spawn_holdings_worker(user_agent: String, endpoints: EdgarEndpoints) -> HoldingsHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    thread::spawn(move || {
        let mut client = EdgarClient::new(&user_agent);
        let mut fund_map: Option<Vec<FundClass>> = None;
        while let Ok(cmd) = cmd_rx.recv() {
            let HoldingsCommand::Fetch(tickers) = cmd else {
                break;
            };
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            if fund_map.is_none() {
                match fetch_fund_map(&mut client, &endpoints) {
                    Ok(m) => fund_map = Some(m),
                    Err(e) => {
                        let _ = ev_tx.send(HoldingsEvent::MapFailed(e.to_string()));
                        continue;
                    }
                }
            }
            let Some(map) = fund_map.as_deref() else {
                continue;
            };
            for ticker in tickers {
                if stop_flag.load(Ordering::SeqCst) {
                    return;
                }
                let event = match fetch_lookthrough(&mut client, &endpoints, map, &ticker) {
                    Ok(l) => HoldingsEvent::Loaded(Box::new(l)),
                    Err(e) => HoldingsEvent::Failed {
                        ticker: ticker.clone(),
                        error: e.to_string(),
                    },
                };
                if ev_tx.send(event).is_err() {
                    return;
                }
            }
        }
    });
    HoldingsHandle {
        tx: cmd_tx,
        rx: ev_rx,
        stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<edgarSubmission xmlns="http://www.sec.gov/edgar/nport">
  <headerData>
    <submissionType>NPORT-P</submissionType>
    <filerInfo>
      <filer><issuerCredentials><cik>0001064641</cik></issuerCredentials></filer>
      <seriesClassInfo>
        <seriesId>S000006410</seriesId>
        <classId>C000017596</classId>
      </seriesClassInfo>
    </filerInfo>
  </headerData>
  <formData>
    <genInfo>
      <regName>SELECT SECTOR SPDR TRUST</regName>
      <seriesName>State Street Energy Select Sector SPDR ETF</seriesName>
      <seriesId>S000006410</seriesId>
      <repPdEnd>2026-09-30</repPdEnd>
      <repPdDate>2026-09-30</repPdDate>
    </genInfo>
    <invstOrSecs>
      <invstOrSec>
        <name>Chevron Corp</name>
        <title>Chevron Corp</title>
        <valUSD>7077304132.11</valUSD>
        <pctVal>18.08657287196</pctVal>
        <derivativeInfo><futrDeriv><descRefInstrmnt><otherRefInst><issuerName>Nested Name</issuerName></otherRefInst></descRefInstrmnt></futrDeriv></derivativeInfo>
      </invstOrSec>
      <invstOrSec>
        <name>ExxonMobil Holdings Corp</name>
        <title>ExxonMobil</title>
        <valUSD>9421179883.50</valUSD>
        <pctVal>24.07652028542</pctVal>
      </invstOrSec>
      <invstOrSec>
        <name>State Street Global Advisors</name>
        <title>Money Market Fund</title>
        <valUSD>8120592.59</valUSD>
        <pctVal>0.020752773499</pctVal>
      </invstOrSec>
      <invstOrSec>
        <name>State Street Global Advisors</name>
        <title>Money Market Fund</title>
        <valUSD>53076113.48</valUSD>
        <pctVal>0.135639923945</pctVal>
      </invstOrSec>
      <invstOrSec>
        <name>Energy Future &amp; Co</name>
        <valUSD>-3847025.00</valUSD>
        <pctVal>-0.00983135622</pctVal>
      </invstOrSec>
    </invstOrSecs>
  </formData>
</edgarSubmission>"#;

    #[test]
    fn parses_series_report_date_and_all_holdings_sorted() {
        let f = parse_nport(FIXTURE).unwrap();
        assert_eq!(f.series_id.as_deref(), Some("S000006410"));
        assert_eq!(f.report_date, Some(Date::new(2026, 9, 30)));
        // Every holding is kept, including duplicate names.
        assert_eq!(f.holdings.len(), 5);
        let names: Vec<&str> = f.holdings.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names[0], "ExxonMobil Holdings Corp");
        assert_eq!(names[1], "Chevron Corp");
        assert_eq!(names[4], "Energy Future & Co");
        assert!(
            f.holdings
                .windows(2)
                .all(|w| w[0].weight_pct >= w[1].weight_pct)
        );
        assert_eq!(f.holdings[0].value_usd, Some(9421179883.50));
        // Nested derivative names never replace the holding name.
        assert!(!names.contains(&"Nested Name"));
    }

    #[test]
    fn rejects_non_nport_documents() {
        assert!(parse_nport("<html>Request Rate Threshold Exceeded</html>").is_err());
    }

    #[test]
    fn parses_fund_ticker_map_with_and_without_fields() {
        let json = r#"{"fields":["cik","seriesId","classId","symbol"],"data":[[1064641,"S000006410","C000017596","XLE"],[36405,"S000002848","C000007808","vti"]]}"#;
        let m = parse_fund_tickers(json).unwrap();
        let xle = find_fund(&m, "xle").unwrap();
        assert_eq!(xle.cik, 1064641);
        assert_eq!(xle.series_id, "S000006410");
        assert!(find_fund(&m, "VTI").is_some());
        assert!(find_fund(&m, "GLD").is_none());
        let no_fields = r#"{"data":[[1064641,"S000006410","C000017596","XLE"]]}"#;
        assert_eq!(parse_fund_tickers(no_fields).unwrap()[0].ticker, "XLE");
    }

    #[test]
    fn parses_series_atom_feed_newest_first() {
        let atom = r#"<feed xmlns="http://www.w3.org/2005/Atom">
<entry><category scheme="x" label="form type" term="NPORT-P"/>
<content type="text/xml"><accession-number>0001410368-26-123542</accession-number>
<filing-date>2026-11-25</filing-date>
<filing-href>https://www.sec.gov/Archives/edgar/data/1064641/000141036826123542/0001410368-26-123542-index.htm</filing-href></content>
<id>urn:tag:sec.gov,2008:accession-number=0001410368-26-123542</id></entry>
<entry><category term="NPORT-P"/>
<content><accession-number>0001410368-26-089509</accession-number><filing-date>2026-08-28</filing-date>
<filing-href>https://www.sec.gov/Archives/edgar/data/1064641/000141036826089509/0001410368-26-089509-index.htm</filing-href></content></entry>
</feed>"#;
        let f = parse_series_atom(atom, 1);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].accession, "0001410368-26-123542");
        assert_eq!(f[0].filing_date, Some(Date::new(2026, 11, 25)));
        assert_eq!(f[0].cik, 1064641);
        let ep = EdgarEndpoints::default();
        assert_eq!(
            primary_doc_url(&ep, &f[0]),
            "https://www.sec.gov/Archives/edgar/data/1064641/000141036826123542/primary_doc.xml"
        );
    }

    #[test]
    fn parses_submissions_nport_only() {
        let json = r#"{"filings":{"recent":{"accessionNumber":["0001-26-000001","0001-26-000002"],"filingDate":["2026-11-25","2026-10-01"],"form":["NPORT-P","10-K"],"primaryDocument":["xslFormNPORT-P_X01/primary_doc.xml","a.htm"]}}}"#;
        let f = parse_submissions_nport(json, 1064641).unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].accession, "0001-26-000001");
    }

    fn atom_for(acc: &str, date: &str) -> String {
        format!(
            "<feed><entry><category term=\"NPORT-P\"/><content><accession-number>{acc}</accession-number><filing-date>{date}</filing-date><filing-href>https://www.sec.gov/Archives/edgar/data/1064641/{}/x-index.htm</filing-href></content></entry></feed>",
            acc.replace('-', "")
        )
    }

    #[test]
    fn fetch_skips_filing_for_a_different_series() {
        use crate::providers::test_support::MockServer;
        let other = FIXTURE.replace("S000006410", "S000999999");
        let map = r#"{"fields":["cik","seriesId","classId","symbol"],"data":[[1064641,"S000006410","C000017596","XLE"]]}"#;
        let both = atom_for("0001410368-26-123542", "2026-11-25").replace(
            "</feed>",
            &atom_for("0001410368-26-089509", "2026-08-28")
                .replace("<feed>", "")
                .replace("</feed>", ""),
        ) + "</feed>";
        let server = MockServer::start(vec![
            (200, String::new(), both),
            (200, String::new(), other),
            (200, String::new(), FIXTURE.to_string()),
        ]);
        let endpoints = EdgarEndpoints {
            www: format!("{}/", server.base),
            data: format!("{}/", server.base),
        };
        let funds = parse_fund_tickers(map).unwrap();
        let mut client = EdgarClient::new(DEFAULT_SEC_USER_AGENT).without_spacing();
        let l = fetch_lookthrough(&mut client, &endpoints, &funds, "XLE").unwrap();
        assert_eq!(l.series_id, "S000006410");
        assert_eq!(l.accession, "0001410368-26-089509");
        assert_eq!(l.filing_date, Date::new(2026, 8, 28));
        assert_eq!(l.holdings.len(), 5);
        let paths = server.paths.lock().unwrap().clone();
        assert!(paths[0].contains("CIK=S000006410"));
    }

    #[test]
    fn unknown_ticker_reports_not_in_fund_map() {
        let funds =
            parse_fund_tickers(r#"{"data":[[1,"S000000001","C000000001","XLE"]]}"#).unwrap();
        let mut client = EdgarClient::new(DEFAULT_SEC_USER_AGENT).without_spacing();
        let err =
            fetch_lookthrough(&mut client, &EdgarEndpoints::default(), &funds, "GLD").unwrap_err();
        assert_eq!(err, EdgarError::NotInFundMap("GLD".into()));
    }
}
