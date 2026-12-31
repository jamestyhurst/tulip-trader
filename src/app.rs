//! Application state machine and key handling, testable without a terminal.

use crate::filters::filter_assets;
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::cache::{CPI_INDEX_SERIES, Cache, provider_from_name};
use crate::cash_app;
use crate::config::{Config, SortField, normalize_ticker};
use crate::models::{Asset, AssetType, CashAppFilterMode, Category, Date, MacroPoint, PricePoint};
use crate::providers::edgar::{HoldingsEvent, NportHolding};
use crate::providers::fred::index_to_yoy;
use crate::providers::{ProviderKind, ProviderUpdate};
use crate::sample_data::assets;
use crate::stream::{ProviderConfig, StreamEvent};

/// Where a row's displayed value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowSource {
    Example,
    /// Restored from the local SQLite cache; not yet refreshed this session.
    Cached(ProviderKind),
    Live(ProviderKind),
}

impl RowSource {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Example => "EX",
            Self::Cached(_) => "CACHE",
            Self::Live(_) => "LIVE",
        }
    }
}

/// A live observation merged into a watchlist row.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveQuote {
    pub value: f64,
    pub change_pct: f64,
    pub as_of: Option<Date>,
    pub source: ProviderKind,
    /// True when the value is a yield in percent (Treasury rows).
    pub is_yield: bool,
    /// Whether the quote is fresh this session or restored from the cache.
    pub origin: QuoteOrigin,
}

/// Origin of a merged quote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteOrigin {
    Live,
    Cached,
}

/// Live-stream status shown in the status bar.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamStatus {
    pub offline: bool,
    pub poll_secs: u64,
    pub stock_provider: Option<ProviderKind>,
    pub fred_enabled: bool,
    /// Last successful poll time, HH:MM:SS ET.
    pub last_update_et: Option<String>,
    /// Providers that have delivered at least one successful update.
    pub live_sources: Vec<ProviderKind>,
    /// Latest error per provider (cleared on its next success).
    pub errors: BTreeMap<&'static str, String>,
    pub refreshing: bool,
}

impl Default for StreamStatus {
    fn default() -> Self {
        Self {
            offline: true,
            poll_secs: crate::stream::DEFAULT_POLL_SECS,
            stock_provider: None,
            fred_enabled: false,
            last_update_et: None,
            live_sources: Vec::new(),
            errors: BTreeMap::new(),
            refreshing: false,
        }
    }
}

/// Where an ETF's look-through holdings come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldingsSource {
    /// Freshly downloaded from SEC EDGAR this session.
    Live,
    /// Restored from the local SQLite cache.
    Cached,
}

impl HoldingsSource {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Live => "LIVE",
            Self::Cached => "CACHE",
        }
    }
}

/// Real SEC N-PORT holdings for one ETF.
#[derive(Debug, Clone, PartialEq)]
pub struct EtfHoldings {
    pub filing_date: Date,
    pub report_date: Option<Date>,
    pub series_id: Option<String>,
    pub holdings: Vec<NportHolding>,
    pub source: HoldingsSource,
}

/// Rows scrolled per [ or ] press.
pub const HOLDINGS_SCROLL_STEP: usize = 5;

/// Keys the app understands, independent of any terminal backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Enter,
    Esc,
    Backspace,
}

#[derive(Debug, Clone)]
pub struct App {
    pub assets: Vec<Asset>,
    pub category: Option<Category>,
    pub cash_app: CashAppFilterMode,
    pub query: String,
    pub searching: bool,
    pub macro_overlay: bool,
    pub should_quit: bool,
    /// Row within the currently visible (filtered) list.
    selected: usize,
    /// Index into the selected asset's history for the inspection cursor.
    cursor: Option<usize>,
    /// Remembered ticker so selection survives filter changes when possible.
    selected_ticker: Option<String>,
    pub stream: StreamStatus,
    live_quotes: BTreeMap<String, LiveQuote>,
    /// Live daily 10Y yield history (owned, unlike the static example data).
    treasury_10y: Vec<PricePoint>,
    /// Live monthly CPI YoY from FRED, when available.
    cpi_live: Vec<MacroPoint>,
    /// Cached or live daily closes per ticker (used for rows without example history).
    cached_history: BTreeMap<String, Vec<PricePoint>>,
    /// Set by the r key; the main loop asks the worker to poll immediately.
    refresh_requested: bool,
    /// True when the CPI series came from the cache rather than a fresh poll.
    cpi_cached: bool,
    /// Non-fatal cache warning (shown in the status bar).
    pub cache_warning: Option<String>,
    /// Whether a cache is attached.
    cache_enabled: bool,
    /// Real SEC N-PORT holdings per ETF ticker.
    etf_holdings: BTreeMap<String, EtfHoldings>,
    /// Why an ETF has no real holdings (for example not an N-PORT filer).
    holdings_errors: BTreeMap<String, String>,
    /// First visible holding row in the look-through panel.
    holdings_scroll: usize,
    /// Selected ticker the scroll offset belongs to (reset on change).
    holdings_scroll_ticker: Option<String>,
    /// ETF tickers whose holdings are being fetched in the background.
    holdings_pending: Vec<String>,
    /// Set by r; the main loop asks the holdings worker to refetch.
    holdings_refresh_requested: bool,
    /// Local configuration (watchlist, ignored tickers, view preferences).
    config: Config,
    /// Where customization is saved. `None` keeps changes in memory only
    /// (unit tests and screenshot dumps).
    config_path: Option<PathBuf>,
    /// Whether ignored tickers are shown (dimmed, marked `[HIDDEN]`).
    show_hidden: bool,
    /// True while the inline add-ticker prompt is open.
    pub adding: bool,
    /// Text typed into the add-ticker prompt.
    pub add_input: String,
    /// Short confirmation or error shown in the prompt row.
    pub notice: Option<String>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            assets: assets(),
            category: None,
            cash_app: CashAppFilterMode::All,
            query: String::new(),
            searching: false,
            macro_overlay: false,
            should_quit: false,
            selected: 0,
            cursor: None,
            selected_ticker: Some("XLE".to_string()),
            stream: StreamStatus::default(),
            live_quotes: BTreeMap::new(),
            treasury_10y: Vec::new(),
            cpi_live: Vec::new(),
            cached_history: BTreeMap::new(),
            refresh_requested: false,
            cpi_cached: false,
            cache_warning: None,
            cache_enabled: false,
            etf_holdings: BTreeMap::new(),
            holdings_errors: BTreeMap::new(),
            holdings_scroll: 0,
            holdings_scroll_ticker: Some("XLE".to_string()),
            holdings_pending: Vec::new(),
            holdings_refresh_requested: false,
            config: Config::default(),
            config_path: None,
            show_hidden: false,
            adding: false,
            add_input: String::new(),
            notice: None,
        }
    }

    /// Attach the loaded configuration. Changes are saved to `path` when it is
    /// `Some`; pass `None` to keep changes in memory only.
    pub fn attach_config(&mut self, config: Config, path: Option<PathBuf>) {
        self.config = config;
        self.config_path = path;
        self.assets = self.config.build_assets();
        self.reconcile_selection();
    }

    /// The local configuration as currently held in memory.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Whether customization is written to disk.
    pub fn persistence_enabled(&self) -> bool {
        self.config_path.is_some()
    }

    /// Apply saved view defaults (category and Cash App filter) unless the
    /// command line already chose them.
    pub fn apply_view_defaults(&mut self, category_from_cli: bool, cash_app_from_cli: bool) {
        if !category_from_cli
            && let Some(name) = self
                .config
                .view
                .default_category
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("all"))
        {
            self.category = Some(crate::config::category_from_name(name));
        }
        if !cash_app_from_cli
            && let Some(mode) = self.config.view.default_cash_app_filter.as_deref()
        {
            self.cash_app = parse_cash_app_filter(mode).unwrap_or(self.cash_app);
        }
        self.reconcile_selection();
    }

    /// Save the configuration locally when persistence is enabled.
    fn persist_config(&mut self) {
        let Some(path) = self.config_path.clone() else {
            return;
        };
        if let Err(e) = self.config.save(&path) {
            self.notice = Some(format!("Could not save {}: {e}", path.display()));
        }
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn is_ignored(&self, ticker: &str) -> bool {
        self.config.is_ignored(ticker)
    }

    pub fn ignored_count(&self) -> usize {
        self.config.ignored.len()
    }

    pub fn sort_field(&self) -> SortField {
        self.config.view.sort_by
    }

    pub fn sort_desc(&self) -> bool {
        self.config.view.sort_desc
    }

    /// Short sort indicator for the watchlist title, empty for default order.
    pub fn sort_indicator(&self) -> String {
        match self.config.view.sort_by {
            SortField::Default if !self.config.view.sort_desc => String::new(),
            field => format!(
                " · sort: {} {}",
                field.label(),
                if self.config.view.sort_desc {
                    "↓"
                } else {
                    "↑"
                }
            ),
        }
    }

    pub fn show_lookthrough(&self) -> bool {
        self.config.view.show_lookthrough
    }

    /// True when the prompt/notice row should be drawn.
    pub fn prompt_row_visible(&self) -> bool {
        self.adding || self.notice.is_some()
    }

    fn sort_visible(&self, rows: &mut [&Asset]) {
        use std::cmp::Ordering;
        let field = self.config.view.sort_by;
        match field {
            SortField::Default => {}
            SortField::Ticker => rows.sort_by(|a, b| a.ticker.cmp(b.ticker)),
            SortField::Price => rows.sort_by(|a, b| {
                self.display_value(a)
                    .0
                    .partial_cmp(&self.display_value(b).0)
                    .unwrap_or(Ordering::Equal)
            }),
            SortField::Change1d => rows.sort_by(|a, b| {
                self.display_value(a)
                    .1
                    .partial_cmp(&self.display_value(b).1)
                    .unwrap_or(Ordering::Equal)
            }),
        }
        if self.config.view.sort_desc {
            rows.reverse();
        }
    }

    /// Open the inline add-ticker prompt (`a`).
    pub fn start_add(&mut self) {
        self.adding = true;
        self.add_input.clear();
        self.notice = None;
    }

    /// Add the ticker typed into the prompt. Accepts `TICKER` or
    /// `TICKER,Category`. Returns the normalized ticker when added or updated.
    pub fn submit_add(&mut self) -> Option<String> {
        let raw = self.add_input.trim().to_string();
        self.adding = false;
        self.add_input.clear();
        if raw.is_empty() {
            self.notice = Some("No ticker entered".to_string());
            return None;
        }
        let (ticker, category) = match raw.split_once(',') {
            Some((t, c)) => (t.trim(), Some(c.trim()).filter(|c| !c.is_empty())),
            None => (raw.as_str(), None),
        };
        let ticker = normalize_ticker(ticker);
        let added = match self.config.add_ticker(&ticker, None, None, category) {
            Ok(added) => added,
            Err(e) => {
                self.notice = Some(format!("Could not add ticker: {e}"));
                return None;
            }
        };
        let restored = self.config.unignore_ticker(&ticker);
        self.assets = self.config.build_assets();
        self.selected_ticker = Some(ticker.clone());
        if !self.visible().iter().any(|a| a.ticker == ticker) {
            // Clear filters that would hide the ticker the user just added.
            self.category = None;
            self.cash_app = CashAppFilterMode::All;
            self.query.clear();
        }
        self.reconcile_selection();
        self.persist_config();
        if self
            .notice
            .as_deref()
            .is_none_or(|n| !n.starts_with("Could not save"))
        {
            let verb = if added { "Added" } else { "Updated" };
            let cash = if cash_app::lookup(&ticker).is_some() {
                " · Cash App: Buyable (verified)"
            } else {
                ""
            };
            let hidden = if restored { " · unhidden" } else { "" };
            let saved = if self.persistence_enabled() {
                " · saved locally"
            } else {
                ""
            };
            self.notice = Some(format!("{verb} {ticker}{cash}{hidden}{saved}"));
        }
        Some(ticker)
    }

    /// Hide the selected ticker, or restore it when it is shown as hidden (`x`).
    pub fn toggle_ignore_selected(&mut self) {
        let Some(ticker) = self.selected_asset().map(|a| a.ticker.to_string()) else {
            self.notice = Some("No ticker selected".to_string());
            return;
        };
        if self.config.is_ignored(&ticker) {
            self.config.unignore_ticker(&ticker);
            self.notice = Some(format!("Restored {ticker}"));
        } else {
            if self.config.ignore_ticker(&ticker).is_err() {
                self.notice = Some(format!("Could not hide {ticker}"));
                return;
            }
            self.notice = Some(format!("Hidden {ticker} (press H to view ignored)"));
        }
        self.persist_config();
        self.reconcile_selection();
    }

    /// Show or hide ignored tickers (`H`).
    pub fn toggle_show_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        let n = self.config.ignored.len();
        self.notice = Some(if self.show_hidden {
            format!("Showing hidden tickers ({n} ignored; x restores the selected one)")
        } else {
            format!("Hidden tickers concealed ({n} ignored)")
        });
        self.reconcile_selection();
    }

    /// Cycle the sort field (`s`).
    pub fn cycle_sort(&mut self) {
        self.config.view.sort_by = self.config.view.sort_by.next();
        self.notice = Some(format!(
            "Sort: {} {}",
            self.config.view.sort_by.label(),
            if self.config.view.sort_desc {
                "descending"
            } else {
                "ascending"
            }
        ));
        self.reconcile_selection();
        self.persist_config();
    }

    /// Flip ascending/descending (`S`).
    pub fn flip_sort_direction(&mut self) {
        self.config.view.sort_desc = !self.config.view.sort_desc;
        self.notice = Some(format!(
            "Sort: {} {}",
            self.config.view.sort_by.label(),
            if self.config.view.sort_desc {
                "descending"
            } else {
                "ascending"
            }
        ));
        self.reconcile_selection();
        self.persist_config();
    }

    /// Show or hide the right-hand look-through pane (`L`).
    pub fn toggle_lookthrough(&mut self) {
        self.config.view.show_lookthrough = !self.config.view.show_lookthrough;
        self.notice = Some(
            if self.config.view.show_lookthrough {
                "Look-through pane shown"
            } else {
                "Look-through pane hidden (chart uses full width)"
            }
            .to_string(),
        );
        self.persist_config();
    }

    fn handle_add_key(&mut self, key: Key) {
        match key {
            Key::Enter => {
                self.submit_add();
            }
            Key::Esc => {
                self.adding = false;
                self.add_input.clear();
                self.notice = Some("Add cancelled".to_string());
            }
            Key::Backspace => {
                self.add_input.pop();
            }
            Key::Char(c) if !c.is_control() => self.add_input.push(c),
            _ => {}
        }
    }

    /// Replace the watchlist (for example with entries from config.toml).
    pub fn set_assets(&mut self, assets: Vec<Asset>) {
        self.assets = assets;
        self.reconcile_selection();
    }

    /// Categories shown in the filter bar: the four built-ins plus any custom
    /// categories used by the watchlist, in order of first appearance.
    pub fn categories(&self) -> Vec<Category> {
        let mut out = Category::ALL.to_vec();
        for asset in &self.assets {
            if matches!(asset.category, Category::Custom(_)) && !out.contains(&asset.category) {
                out.push(asset.category);
            }
        }
        out
    }

    pub fn visible(&self) -> Vec<&Asset> {
        let mut rows = filter_assets(&self.assets, self.category, self.cash_app, &self.query);
        if !self.show_hidden {
            rows.retain(|a| !self.config.is_ignored(a.ticker));
        }
        self.sort_visible(&mut rows);
        rows
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn selected_asset(&self) -> Option<&Asset> {
        self.visible().get(self.selected).copied()
    }

    fn history_len(&self) -> usize {
        self.selected_asset().map_or(0, |a| a.history.len())
    }

    /// Cursor position within the selected asset's history (defaults to latest).
    pub fn cursor_index(&self) -> usize {
        let len = self.history_len();
        if len == 0 {
            return 0;
        }
        self.cursor.unwrap_or(len - 1).min(len - 1)
    }

    pub fn select_next(&mut self) {
        let len = self.visible().len();
        if len > 0 {
            self.selected = (self.selected + 1) % len;
            self.remember_selection();
        }
    }

    pub fn select_prev(&mut self) {
        let len = self.visible().len();
        if len > 0 {
            self.selected = (self.selected + len - 1) % len;
            self.remember_selection();
        }
    }

    fn remember_selection(&mut self) {
        self.selected_ticker = self.selected_asset().map(|a| a.ticker.to_string());
        if self.holdings_scroll_ticker != self.selected_ticker {
            self.holdings_scroll = 0;
            self.holdings_scroll_ticker = self.selected_ticker.clone();
        }
    }

    /// Keep the previously selected ticker if it is still visible, else first row.
    fn reconcile_selection(&mut self) {
        let visible = self.visible();
        self.selected = self
            .selected_ticker
            .as_deref()
            .and_then(|t| visible.iter().position(|a| a.ticker == t))
            .unwrap_or(0);
        self.remember_selection();
    }

    pub fn cursor_left(&mut self, steps: usize) {
        let current = self.cursor_index();
        self.cursor = Some(current.saturating_sub(steps));
    }

    pub fn cursor_right(&mut self, steps: usize) {
        let len = self.history_len();
        if len > 0 {
            self.cursor = Some((self.cursor_index() + steps).min(len - 1));
        }
    }

    pub fn cycle_cash_app(&mut self) {
        self.cash_app = self.cash_app.next();
        self.reconcile_selection();
    }

    pub fn cycle_category(&mut self) {
        let cats = self.categories();
        self.category = match self.category {
            None => cats.first().copied(),
            Some(current) => cats
                .iter()
                .position(|c| *c == current)
                .and_then(|i| cats.get(i + 1).copied()),
        };
        self.reconcile_selection();
    }

    pub fn toggle_macro(&mut self) {
        self.macro_overlay = !self.macro_overlay;
    }

    /// Configure the stream (called once at startup).
    pub fn configure_stream(&mut self, offline: bool, poll_secs: u64, config: &ProviderConfig) {
        self.stream.offline = offline;
        self.stream.poll_secs = poll_secs;
        self.stream.stock_provider = config.stock_kind();
        self.stream.fred_enabled = config.fred_key.is_some();
    }

    pub fn take_refresh_request(&mut self) -> bool {
        std::mem::take(&mut self.refresh_requested)
    }

    /// Merge one background stream event into app state.
    pub fn apply_stream_event(&mut self, event: StreamEvent) {
        self.stream.refreshing = false;
        match event {
            StreamEvent::Updated { update, at_et } => {
                self.merge_update(update);
                self.stream.last_update_et = Some(at_et);
            }
            StreamEvent::Failed {
                kind,
                error,
                backoff_secs,
            } => {
                self.stream
                    .errors
                    .insert(kind.label(), format!("{error}; retry in {backoff_secs}s"));
            }
        }
    }

    fn merge_update(&mut self, update: ProviderUpdate) {
        let kind = update.kind;
        self.stream.errors.remove(kind.label());
        if !self.stream.live_sources.contains(&kind) {
            self.stream.live_sources.push(kind);
        }
        for q in update.quotes {
            let Some(asset) = self.assets.iter().find(|a| a.ticker == q.ticker) else {
                continue;
            };
            let is_yield = kind == ProviderKind::Treasury;
            // Treasury yields only replace the US10Y row; SHY and TLT are ETF
            // prices, so a yield would not be comparable.
            if is_yield && q.ticker != "US10Y" {
                continue;
            }
            self.live_quotes.insert(
                asset.ticker.to_string(),
                LiveQuote {
                    value: q.price,
                    change_pct: q.change_pct,
                    as_of: q.as_of,
                    source: kind,
                    is_yield,
                    origin: QuoteOrigin::Live,
                },
            );
        }
        if !update.treasury_10y_history.is_empty() {
            self.treasury_10y = update
                .treasury_10y_history
                .into_iter()
                .map(|(date, close)| PricePoint { date, close })
                .collect();
        }
        if !update.cpi_index.is_empty() {
            let yoy = index_to_yoy(&update.cpi_index);
            if !yoy.is_empty() {
                self.cpi_live = yoy;
                self.cpi_cached = false;
            }
        }
    }

    pub fn live_quote(&self, ticker: &str) -> Option<&LiveQuote> {
        self.live_quotes.get(ticker)
    }

    pub fn row_source(&self, ticker: &str) -> RowSource {
        self.live_quotes
            .get(ticker)
            .map_or(RowSource::Example, |q| match q.origin {
                QuoteOrigin::Live => RowSource::Live(q.source),
                QuoteOrigin::Cached => RowSource::Cached(q.source),
            })
    }

    /// True when any row or the CPI series is showing cached data.
    pub fn has_cached_rows(&self) -> bool {
        self.live_quotes
            .values()
            .any(|q| q.origin == QuoteOrigin::Cached)
            || self.cpi_cached
    }

    pub fn cache_enabled(&self) -> bool {
        self.cache_enabled
    }

    /// Restore previously fetched live data from the SQLite cache so rows show
    /// values with a CACHE badge before the first fresh poll completes.
    /// Returns the number of watchlist rows hydrated.
    pub fn hydrate_from_cache(&mut self, cache: &Cache) -> usize {
        self.cache_enabled = true;
        let mut hydrated = 0;
        let mut warnings = Vec::new();
        for asset in &self.assets {
            match cache.quote(asset.ticker) {
                Ok(Some(q)) => {
                    let Some(source) = provider_from_name(&q.provider) else {
                        continue;
                    };
                    if q.is_yield && asset.ticker != "US10Y" {
                        continue;
                    }
                    if self.live_quotes.contains_key(asset.ticker) {
                        continue;
                    }
                    self.live_quotes.insert(
                        asset.ticker.to_string(),
                        LiveQuote {
                            value: q.price,
                            change_pct: q.change_1d_pct.unwrap_or(0.0),
                            as_of: q.record_date,
                            source,
                            is_yield: q.is_yield,
                            origin: QuoteOrigin::Cached,
                        },
                    );
                    hydrated += 1;
                }
                Ok(None) => {}
                Err(e) => warnings.push(e.to_string()),
            }
        }
        for asset in &self.assets {
            if asset.history.is_empty()
                && let Ok(hist) = cache.history(asset.ticker)
                && !hist.is_empty()
            {
                self.cached_history.insert(
                    asset.ticker.to_string(),
                    hist.into_iter()
                        .map(|(date, close)| PricePoint { date, close })
                        .collect(),
                );
            }
        }
        if self.assets.iter().any(|a| a.ticker == "US10Y") && self.treasury_10y.is_empty() {
            match cache.history("US10Y") {
                Ok(hist) => {
                    self.treasury_10y = hist
                        .into_iter()
                        .map(|(date, close)| PricePoint { date, close })
                        .collect();
                }
                Err(e) => warnings.push(e.to_string()),
            }
        }
        if self.cpi_live.is_empty() {
            match cache.macro_series(CPI_INDEX_SERIES) {
                Ok(index) if !index.is_empty() => {
                    let yoy = index_to_yoy(&index);
                    if !yoy.is_empty() {
                        self.cpi_live = yoy;
                        self.cpi_cached = true;
                    }
                }
                Ok(_) => {}
                Err(e) => warnings.push(e.to_string()),
            }
        }
        if let Some(w) = warnings.first() {
            self.cache_warning = Some(w.clone());
        }
        hydrated
    }

    /// Persist a fresh provider update to the cache (non-fatal on failure).
    pub fn persist_update(&mut self, cache: &mut Cache, update: &ProviderUpdate) {
        self.cache_enabled = true;
        match cache.store_update(update) {
            Ok(_) => self.cache_warning = None,
            Err(e) => self.cache_warning = Some(format!("cache write failed: {e}")),
        }
    }

    /// CPI YoY series is cached (not freshly fetched this session).
    pub fn cpi_is_cached(&self) -> bool {
        self.cpi_cached
    }

    /// Displayed value and day change for a row (live if available).
    pub fn display_value(&self, asset: &Asset) -> (f64, f64) {
        self.live_quotes
            .get(asset.ticker)
            .map_or((asset.price(), asset.daily_change), |q| {
                (q.value, q.change_pct)
            })
    }

    /// True when the row shows a live Treasury yield instead of a price.
    pub fn shows_yield(&self, ticker: &str) -> bool {
        self.live_quotes.get(ticker).is_some_and(|q| q.is_yield)
    }

    /// Chart history for an asset: live Treasury 10Y yields for US10Y when
    /// available, otherwise the example history with its last close replaced
    /// by a live stock/ETF quote when one exists.
    pub fn chart_history(&self, asset: &Asset) -> (Vec<Date>, Vec<f64>, bool) {
        if asset.ticker == "US10Y" && self.treasury_10y.len() >= 2 {
            let hist = &self.treasury_10y[self.treasury_10y.len().saturating_sub(260)..];
            return (
                hist.iter().map(|p| p.date).collect(),
                hist.iter().map(|p| p.close).collect(),
                true,
            );
        }
        if asset.history.is_empty()
            && let Some(hist) = self.cached_history.get(asset.ticker)
            && !hist.is_empty()
        {
            return (
                hist.iter().map(|p| p.date).collect(),
                hist.iter().map(|p| p.close).collect(),
                false,
            );
        }
        let mut closes = asset.closes();
        if closes.is_empty()
            && let Some(q) = self.live_quotes.get(asset.ticker)
        {
            // Custom ticker with only a latest quote: show that single point.
            let date = q.as_of.unwrap_or(Date::new(1970, 1, 1));
            return (vec![date], vec![q.value], q.is_yield);
        }
        if let Some(q) = self.live_quotes.get(asset.ticker)
            && !q.is_yield
            && let Some(last) = closes.last_mut()
        {
            *last = q.value;
        }
        (asset.dates(), closes, false)
    }

    /// CPI YoY series used by the macro overlay and cursor readout.
    pub fn cpi_series(&self) -> &[MacroPoint] {
        if self.cpi_live.is_empty() {
            crate::sample_data::CPI_YOY
        } else {
            &self.cpi_live
        }
    }

    pub fn cpi_is_live(&self) -> bool {
        !self.cpi_live.is_empty()
    }

    /// One-line stream status for the status bar.
    pub fn stream_status_text(&self) -> String {
        let s = &self.stream;
        if s.offline {
            if self.has_cached_rows() {
                return "[STREAM: OFFLINE • showing CACHE (previously fetched data) • restart without --offline for live polling]".into();
            }
            return "[STREAM: OFFLINE • example data only • restart without --offline for live polling]".into();
        }
        let mut live: Vec<&str> = Vec::new();
        for k in [
            ProviderKind::Finnhub,
            ProviderKind::Massive,
            ProviderKind::Treasury,
            ProviderKind::Fred,
        ] {
            if s.live_sources.contains(&k) {
                live.push(k.label());
            }
        }
        let state = if live.is_empty() {
            if s.errors.is_empty() {
                "CONNECTING".to_string()
            } else {
                "NO LIVE DATA".to_string()
            }
        } else {
            format!("LIVE ({})", live.join(" + "))
        };
        let last = s.last_update_et.as_deref().unwrap_or("--:--:--");
        let cached = if self.has_cached_rows() {
            " • showing CACHE"
        } else {
            ""
        };
        let mut text = format!(
            "[STREAM: {state}{cached} • {}s poll • Last: {last} ET",
            s.poll_secs
        );
        if s.stock_provider.is_none() {
            text.push_str(" | Stocks: EXAMPLE (set FINNHUB_API_KEY or MASSIVE_API_KEY)");
        }
        if s.refreshing {
            text.push_str(" | refreshing…");
        }
        for (name, err) in &s.errors {
            text.push_str(&format!(" | {name}: {err}"));
        }
        if let Some(w) = &self.cache_warning {
            text.push_str(&format!(" | cache: {w}"));
        }
        text.push(']');
        text
    }

    /// Copy selection and cursor position from another app state (used to apply
    /// a demo screen's view on top of live stream data).
    pub fn restore_view_from(&mut self, other: &App) {
        self.selected_ticker = other.selected_ticker.clone();
        self.reconcile_selection();
        self.cursor = other.cursor;
    }

    /// ETF tickers in the watchlist (candidates for N-PORT look-through).
    pub fn etf_tickers(&self) -> Vec<String> {
        self.assets
            .iter()
            .filter(|a| a.kind == AssetType::Etf || !a.holdings.is_empty())
            .map(|a| a.ticker.to_string())
            .collect()
    }

    /// Real holdings for an ETF, if loaded.
    pub fn etf_holdings(&self, ticker: &str) -> Option<&EtfHoldings> {
        self.etf_holdings.get(ticker)
    }

    /// Why real holdings are unavailable for an ETF, if known.
    pub fn holdings_error(&self, ticker: &str) -> Option<&str> {
        self.holdings_errors.get(ticker).map(String::as_str)
    }

    pub fn holdings_pending(&self, ticker: &str) -> bool {
        self.holdings_pending.iter().any(|t| t == ticker)
    }

    pub fn mark_holdings_pending(&mut self, tickers: &[String]) {
        for t in tickers {
            if !self.holdings_pending.contains(t) {
                self.holdings_pending.push(t.clone());
            }
        }
    }

    /// ETF tickers without cached or live holdings (to fetch on startup).
    pub fn etfs_missing_holdings(&self) -> Vec<String> {
        self.etf_tickers()
            .into_iter()
            .filter(|t| !self.etf_holdings.contains_key(t))
            .collect()
    }

    pub fn take_holdings_refresh_request(&mut self) -> bool {
        std::mem::take(&mut self.holdings_refresh_requested)
    }

    /// Current look-through scroll offset.
    pub fn holdings_scroll(&self) -> usize {
        self.holdings_scroll
    }

    fn selected_holdings_len(&self) -> usize {
        self.selected_asset()
            .and_then(|a| self.etf_holdings.get(a.ticker))
            .map_or(0, |h| h.holdings.len())
    }

    /// Scroll the look-through panel down (] ).
    pub fn scroll_holdings_down(&mut self, rows: usize) {
        let len = self.selected_holdings_len();
        self.holdings_scroll = (self.holdings_scroll + rows).min(len.saturating_sub(1));
    }

    /// Scroll the look-through panel up ([ ).
    pub fn scroll_holdings_up(&mut self, rows: usize) {
        self.holdings_scroll = self.holdings_scroll.saturating_sub(rows);
    }

    /// Merge one background holdings result.
    pub fn apply_holdings_event(&mut self, event: HoldingsEvent) {
        match event {
            HoldingsEvent::Loaded(l) => {
                self.holdings_pending.retain(|t| *t != l.ticker);
                self.holdings_errors.remove(&l.ticker);
                self.etf_holdings.insert(
                    l.ticker.clone(),
                    EtfHoldings {
                        filing_date: l.filing_date,
                        report_date: l.report_date,
                        series_id: Some(l.series_id.clone()),
                        holdings: l.holdings.clone(),
                        source: HoldingsSource::Live,
                    },
                );
            }
            HoldingsEvent::Failed { ticker, error } => {
                self.holdings_pending.retain(|t| *t != ticker);
                self.holdings_errors.insert(ticker, error);
            }
            HoldingsEvent::MapFailed(error) => {
                for t in std::mem::take(&mut self.holdings_pending) {
                    self.holdings_errors
                        .insert(t, format!("SEC fund list unavailable: {error}"));
                }
            }
        }
    }

    /// Persist a freshly downloaded look-through (non-fatal on failure).
    pub fn persist_lookthrough(
        &mut self,
        cache: &mut Cache,
        l: &crate::providers::edgar::EtfLookthrough,
    ) {
        self.cache_enabled = true;
        let filing = crate::cache::CachedFiling {
            filing_date: Some(l.filing_date),
            series_id: Some(l.series_id.clone()),
            series_name: l.series_name.clone(),
            accession: Some(l.accession.clone()),
            report_date: l.report_date,
        };
        let rows: Vec<(String, f64, Option<f64>)> = l
            .holdings
            .iter()
            .map(|h| (h.name.clone(), h.weight_pct, h.value_usd))
            .collect();
        if let Err(e) = cache.store_lookthrough(&l.ticker, &filing, &rows) {
            self.cache_warning = Some(format!("cache write failed: {e}"));
        }
    }

    /// Restore cached N-PORT holdings for watchlist ETFs. Returns ETFs hydrated.
    pub fn hydrate_holdings_from_cache(&mut self, cache: &Cache) -> usize {
        self.cache_enabled = true;
        let mut n = 0;
        for ticker in self.etf_tickers() {
            if self.etf_holdings.contains_key(&ticker) {
                continue;
            }
            match cache.latest_lookthrough(&ticker) {
                Ok(Some(c)) if !c.holdings.is_empty() => {
                    let Some(filing_date) = c.filing.filing_date else {
                        continue;
                    };
                    self.etf_holdings.insert(
                        ticker,
                        EtfHoldings {
                            filing_date,
                            report_date: c.filing.report_date,
                            series_id: c.filing.series_id,
                            holdings: c
                                .holdings
                                .into_iter()
                                .map(|h| NportHolding {
                                    name: h.holding_name,
                                    weight_pct: h.weight_pct,
                                    value_usd: None,
                                })
                                .collect(),
                            source: HoldingsSource::Cached,
                        },
                    );
                    n += 1;
                }
                Ok(_) => {}
                Err(e) => self.cache_warning = Some(e.to_string()),
            }
        }
        n
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: Key) {
        if self.adding {
            self.handle_add_key(key);
            return;
        }
        if self.searching {
            self.handle_search_key(key);
            return;
        }
        match key {
            Key::Char('q') => self.should_quit = true,
            Key::Char('c') => self.cycle_cash_app(),
            Key::Char('g') => self.cycle_category(),
            Key::Char('m') => self.toggle_macro(),
            Key::Char('r') => {
                if !self.stream.offline {
                    self.refresh_requested = true;
                    self.stream.refreshing = true;
                    self.holdings_refresh_requested = true;
                }
            }
            Key::Char(']') => self.scroll_holdings_down(HOLDINGS_SCROLL_STEP),
            Key::Char('[') => self.scroll_holdings_up(HOLDINGS_SCROLL_STEP),
            Key::Char('/') => self.searching = true,
            Key::Char('j') | Key::Down => self.select_next(),
            Key::Char('k') | Key::Up => self.select_prev(),
            Key::Char('l') | Key::Right => self.cursor_right(1),
            Key::Char('h') | Key::Left => self.cursor_left(1),
            Key::Char('L') => self.toggle_lookthrough(),
            Key::Char('H') => self.toggle_show_hidden(),
            Key::Char('a') => self.start_add(),
            Key::Char('x') => self.toggle_ignore_selected(),
            Key::Char('s') => self.cycle_sort(),
            Key::Char('S') => self.flip_sort_direction(),
            Key::Home => self.cursor = Some(0),
            Key::End => self.cursor = None,
            Key::Esc if !self.query.is_empty() => {
                self.query.clear();
                self.reconcile_selection();
            }
            _ => {}
        }
    }

    fn handle_search_key(&mut self, key: Key) {
        match key {
            Key::Enter => self.searching = false,
            Key::Esc => {
                self.searching = false;
                self.query.clear();
            }
            Key::Backspace => {
                self.query.pop();
            }
            Key::Char(c) => self.query.push(c),
            _ => {}
        }
        self.reconcile_selection();
    }
}

/// Parse a saved Cash App filter name (`all`, `buyable`, `likely`).
pub fn parse_cash_app_filter(value: &str) -> Option<CashAppFilterMode> {
    match value
        .trim()
        .to_ascii_lowercase()
        .replace(['_', ' '], "-")
        .as_str()
    {
        "all" => Some(CashAppFilterMode::All),
        "buyable" | "buyable-only" => Some(CashAppFilterMode::BuyableOnly),
        "likely" | "buyable-likely" | "buyable-+-likely" | "buyable+likely" => {
            Some(CashAppFilterMode::BuyableAndLikely)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(app: &mut App, keys: &str) {
        for c in keys.chars() {
            app.handle_key(Key::Char(c));
        }
    }

    #[test]
    fn starts_on_xle_with_cursor_at_latest_point() {
        let app = App::new();
        assert_eq!(app.selected_asset().unwrap().ticker, "XLE");
        assert_eq!(app.cursor_index(), 52);
        assert_eq!(app.visible().len(), 13);
    }

    #[test]
    fn j_and_k_move_selection_and_wrap() {
        let mut app = App::new();
        press(&mut app, "j");
        assert_eq!(app.selected_asset().unwrap().ticker, "XOM");
        app.handle_key(Key::Down);
        assert_eq!(app.selected_asset().unwrap().ticker, "CVX");
        press(&mut app, "kk");
        app.handle_key(Key::Up);
        assert_eq!(app.selected_asset().unwrap().ticker, "US10Y");
        press(&mut app, "j");
        assert_eq!(app.selected_asset().unwrap().ticker, "XLE");
    }

    #[test]
    fn cursor_moves_with_arrows_and_hl_and_clamps() {
        let mut app = App::new();
        app.handle_key(Key::Left);
        assert_eq!(app.cursor_index(), 51);
        press(&mut app, "h");
        assert_eq!(app.cursor_index(), 50);
        app.handle_key(Key::Right);
        assert_eq!(app.cursor_index(), 51);
        press(&mut app, "l");
        assert_eq!(app.cursor_index(), 52);
        // Cannot move past the latest point.
        press(&mut app, "l");
        assert_eq!(app.cursor_index(), 52);
        app.handle_key(Key::Home);
        assert_eq!(app.cursor_index(), 0);
        app.handle_key(Key::Left);
        assert_eq!(app.cursor_index(), 0);
        // H and L now toggle hidden tickers and the look-through pane.
        press(&mut app, "llll");
        assert_eq!(app.cursor_index(), 4);
        press(&mut app, "hhhh");
        assert_eq!(app.cursor_index(), 0);
        app.handle_key(Key::End);
        assert_eq!(app.cursor_index(), 52);
    }

    #[test]
    fn c_cycles_cash_app_filter() {
        let mut app = App::new();
        press(&mut app, "c");
        assert_eq!(app.cash_app, CashAppFilterMode::BuyableOnly);
        assert_eq!(app.visible().len(), 9);
        assert_eq!(app.selected_asset().unwrap().ticker, "XLE");
        press(&mut app, "c");
        assert_eq!(app.cash_app, CashAppFilterMode::BuyableAndLikely);
        assert_eq!(app.visible().len(), 12);
        press(&mut app, "c");
        assert_eq!(app.cash_app, CashAppFilterMode::All);
        assert_eq!(app.visible().len(), 13);
    }

    #[test]
    fn selection_falls_back_when_filtered_out() {
        let mut app = App::new();
        // Move to EWW (likely, not verified), then filter to buyable only.
        press(&mut app, "jjjjjjj");
        assert_eq!(app.selected_asset().unwrap().ticker, "EWW");
        press(&mut app, "c");
        assert_eq!(app.selected_index(), 0);
        assert_eq!(app.selected_asset().unwrap().ticker, "XLE");
    }

    #[test]
    fn g_cycles_categories() {
        let mut app = App::new();
        press(&mut app, "g");
        assert_eq!(app.category, Some(Category::Oil));
        assert_eq!(app.visible().len(), 5);
        press(&mut app, "g");
        assert_eq!(app.category, Some(Category::LatinAmerica));
        assert_eq!(app.visible().len(), 3);
        press(&mut app, "gg");
        assert_eq!(app.category, Some(Category::Bonds));
        press(&mut app, "g");
        assert_eq!(app.category, None);
        assert_eq!(app.visible().len(), 13);
    }

    #[test]
    fn m_toggles_macro_overlay() {
        let mut app = App::new();
        assert!(!app.macro_overlay);
        press(&mut app, "m");
        assert!(app.macro_overlay);
        press(&mut app, "m");
        assert!(!app.macro_overlay);
    }

    #[test]
    fn search_mode_captures_letters() {
        let mut app = App::new();
        press(&mut app, "/");
        press(&mut app, "treasury");
        assert_eq!(app.cash_app, CashAppFilterMode::All);
        assert!(!app.macro_overlay);
        assert_eq!(app.visible().len(), 3);
        app.handle_key(Key::Enter);
        assert!(!app.searching);
        assert_eq!(app.query, "treasury");
        app.handle_key(Key::Esc);
        assert!(app.query.is_empty());
        assert_eq!(app.visible().len(), 13);
    }

    #[test]
    fn q_quits() {
        let mut app = App::new();
        press(&mut app, "q");
        assert!(app.should_quit);
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use crate::providers::Quote;

    fn quote(ticker: &str, price: f64) -> Quote {
        Quote {
            ticker: ticker.into(),
            price,
            change_pct: 0.5,
            as_of: Some(Date::new(2026, 12, 30)),
        }
    }

    #[test]
    fn treasury_update_marks_us10y_live_and_sets_timestamp() {
        let mut app = App::new();
        app.configure_stream(false, 30, &ProviderConfig::default());
        assert!(app.stream_status_text().contains("CONNECTING"));
        app.apply_stream_event(StreamEvent::Updated {
            update: ProviderUpdate {
                kind: ProviderKind::Treasury,
                quotes: vec![quote("US10Y", 5.06), quote("SHY", 4.83)],
                treasury_10y_history: vec![
                    (Date::new(2026, 12, 29), 5.07),
                    (Date::new(2026, 12, 30), 5.06),
                ],
                cpi_index: vec![],
            },
            at_et: "00:05:12".into(),
        });
        assert_eq!(
            app.row_source("US10Y"),
            RowSource::Live(ProviderKind::Treasury)
        );
        assert_eq!(app.row_source("SHY"), RowSource::Example);
        assert_eq!(app.row_source("XLE"), RowSource::Example);
        assert!(app.shows_yield("US10Y"));
        let text = app.stream_status_text();
        assert!(text.contains("LIVE (Treasury)"), "{text}");
        assert!(text.contains("Last: 00:05:12 ET"), "{text}");
        assert!(text.contains("Stocks: EXAMPLE"), "{text}");
        let us10y = app.assets.iter().find(|a| a.ticker == "US10Y").unwrap();
        let (_, closes, is_yield) = app.chart_history(us10y);
        assert!(is_yield);
        assert_eq!(closes, vec![5.07, 5.06]);
    }

    #[test]
    fn stock_quote_updates_row_and_last_chart_point() {
        let mut app = App::new();
        let config = ProviderConfig {
            finnhub_key: Some("k".into()),
            ..Default::default()
        };
        app.configure_stream(false, 30, &config);
        app.apply_stream_event(StreamEvent::Updated {
            update: ProviderUpdate {
                kind: ProviderKind::Finnhub,
                quotes: vec![quote("XLE", 93.10)],
                treasury_10y_history: vec![],
                cpi_index: vec![],
            },
            at_et: "10:00:00".into(),
        });
        let xle = app.assets.iter().find(|a| a.ticker == "XLE").unwrap();
        assert_eq!(app.display_value(xle), (93.10, 0.5));
        let (_, closes, _) = app.chart_history(xle);
        assert_eq!(*closes.last().unwrap(), 93.10);
        assert!(app.stream_status_text().contains("LIVE (Finnhub)"));
        assert!(!app.stream_status_text().contains("Stocks: EXAMPLE"));
    }

    #[test]
    fn failures_show_in_status_and_clear_on_success() {
        let mut app = App::new();
        app.configure_stream(false, 30, &ProviderConfig::default());
        app.apply_stream_event(StreamEvent::Failed {
            kind: ProviderKind::Treasury,
            error: crate::providers::ProviderError::RateLimited { retry_after: None },
            backoff_secs: 60,
        });
        let text = app.stream_status_text();
        assert!(text.contains("Treasury: rate limited"), "{text}");
        assert!(text.contains("retry in 60s"), "{text}");
        app.apply_stream_event(StreamEvent::Updated {
            update: ProviderUpdate::empty(ProviderKind::Treasury),
            at_et: "00:06:00".into(),
        });
        assert!(app.stream.errors.is_empty());
    }

    #[test]
    fn r_requests_refresh_only_when_online() {
        let mut app = App::new();
        app.handle_key(Key::Char('r'));
        assert!(!app.take_refresh_request());
        app.configure_stream(false, 30, &ProviderConfig::default());
        app.handle_key(Key::Char('r'));
        assert!(app.take_refresh_request());
        assert!(!app.take_refresh_request());
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use crate::cache::Cache;
    use crate::providers::Quote;

    fn treasury_update() -> ProviderUpdate {
        let mut u = ProviderUpdate::empty(ProviderKind::Treasury);
        u.quotes.push(Quote {
            ticker: "US10Y".into(),
            price: 4.56,
            change_pct: 0.22,
            as_of: Some(Date::new(2026, 12, 30)),
        });
        u.treasury_10y_history = vec![
            (Date::new(2026, 12, 29), 4.55),
            (Date::new(2026, 12, 30), 4.56),
        ];
        u
    }

    #[test]
    fn live_update_persists_and_next_startup_hydrates_with_cache_badge() {
        let mut cache = Cache::open_in_memory().unwrap();
        let mut first = App::new();
        let update = treasury_update();
        first.persist_update(&mut cache, &update);
        first.apply_stream_event(StreamEvent::Updated {
            update,
            at_et: "10:00:00".into(),
        });
        assert_eq!(
            first.row_source("US10Y"),
            RowSource::Live(ProviderKind::Treasury)
        );
        assert!(first.cache_warning.is_none());

        // Simulated restart: hydrate from the same cache before any poll.
        let mut second = App::new();
        assert_eq!(second.row_source("US10Y"), RowSource::Example);
        assert_eq!(second.hydrate_from_cache(&cache), 1);
        assert_eq!(
            second.row_source("US10Y"),
            RowSource::Cached(ProviderKind::Treasury)
        );
        assert_eq!(second.row_source("US10Y").badge(), "CACHE");
        let us10y = second.assets.iter().find(|a| a.ticker == "US10Y").unwrap();
        assert_eq!(second.display_value(us10y), (4.56, 0.22));
        assert!(second.shows_yield("US10Y"));
        assert_eq!(second.chart_history(us10y).1, vec![4.55, 4.56]);
        assert!(second.stream_status_text().contains("showing CACHE") || second.stream.offline);

        // A fresh poll upgrades CACHE to LIVE.
        second.apply_stream_event(StreamEvent::Updated {
            update: treasury_update(),
            at_et: "10:00:30".into(),
        });
        assert_eq!(
            second.row_source("US10Y"),
            RowSource::Live(ProviderKind::Treasury)
        );
    }

    #[test]
    fn cached_cpi_is_marked_cached_until_refreshed() {
        let mut cache = Cache::open_in_memory().unwrap();
        let mut fred = ProviderUpdate::empty(ProviderKind::Fred);
        fred.cpi_index = (0..30)
            .map(|i| {
                (
                    Date::new(2024 + i / 12, (i % 12 + 1) as u8, 1),
                    300.0 + f64::from(i),
                )
            })
            .collect();
        cache.store_update(&fred).unwrap();
        let mut app = App::new();
        app.hydrate_from_cache(&cache);
        assert!(app.cpi_is_live());
        assert!(app.cpi_is_cached());
        app.apply_stream_event(StreamEvent::Updated {
            update: fred,
            at_et: "10:00:00".into(),
        });
        assert!(!app.cpi_is_cached());
    }

    #[test]
    fn custom_ticker_uses_cached_history_and_quote() {
        let mut cache = Cache::open_in_memory().unwrap();
        let mut finnhub = ProviderUpdate::empty(ProviderKind::Finnhub);
        finnhub.quotes.push(Quote {
            ticker: "AAPL".into(),
            price: 250.0,
            change_pct: 1.0,
            as_of: Some(Date::new(2026, 12, 30)),
        });
        cache.store_update(&finnhub).unwrap();
        let cfg: crate::config::Config = toml::from_str(
            r#"[[watchlist]]
ticker = "AAPL"
"#,
        )
        .unwrap();
        let mut app = App::new();
        app.set_assets(cfg.build_assets());
        assert_eq!(app.hydrate_from_cache(&cache), 1);
        assert_eq!(
            app.row_source("AAPL"),
            RowSource::Cached(ProviderKind::Finnhub)
        );
        let aapl = &app.assets[0];
        assert_eq!(app.chart_history(aapl).1, vec![250.0]);
    }

    #[test]
    fn custom_categories_join_the_category_cycle() {
        let cfg: crate::config::Config = toml::from_str(
            r#"[[watchlist]]
ticker = "XLE"

[[watchlist]]
ticker = "AAPL"
category = "Tech"
"#,
        )
        .unwrap();
        let mut app = App::new();
        app.set_assets(cfg.build_assets());
        assert_eq!(app.categories().len(), 5);
        for _ in 0..5 {
            app.cycle_category();
        }
        assert_eq!(app.category, Some(Category::Custom("Tech")));
        assert_eq!(app.visible().len(), 1);
        app.cycle_category();
        assert_eq!(app.category, None);
    }

    fn press_keys(app: &mut App, keys: &str) {
        for c in keys.chars() {
            app.handle_key(Key::Char(c));
        }
    }

    fn loaded(ticker: &str, n: usize) -> crate::providers::edgar::HoldingsEvent {
        use crate::providers::edgar::{EtfLookthrough, HoldingsEvent, NportHolding};
        HoldingsEvent::Loaded(Box::new(EtfLookthrough {
            ticker: ticker.into(),
            series_id: "S000006410".into(),
            series_name: None,
            accession: "0001410368-26-123542".into(),
            filing_date: Date::new(2026, 11, 25),
            report_date: Some(Date::new(2026, 9, 30)),
            holdings: (0..n)
                .map(|i| NportHolding {
                    name: format!("Holding {i}"),
                    weight_pct: 100.0 - i as f64,
                    value_usd: None,
                })
                .collect(),
        }))
    }

    #[test]
    fn brackets_scroll_holdings_and_selection_change_resets_scroll() {
        let mut app = App::new();
        app.apply_holdings_event(loaded("XLE", 24));
        app.apply_holdings_event(loaded("EWZ", 12));
        assert_eq!(app.selected_asset().unwrap().ticker, "XLE");
        let h = app.etf_holdings("XLE").unwrap();
        assert_eq!(h.holdings.len(), 24);
        assert_eq!(h.source, HoldingsSource::Live);
        assert_eq!(h.filing_date, Date::new(2026, 11, 25));
        assert_eq!(app.holdings_scroll(), 0);
        press_keys(&mut app, "]");
        assert_eq!(app.holdings_scroll(), HOLDINGS_SCROLL_STEP);
        press_keys(&mut app, "]]");
        assert_eq!(app.holdings_scroll(), 3 * HOLDINGS_SCROLL_STEP);
        // Cannot scroll past the last holding.
        press_keys(&mut app, "]]]");
        assert_eq!(app.holdings_scroll(), 23);
        press_keys(&mut app, "[");
        assert_eq!(app.holdings_scroll(), 23 - HOLDINGS_SCROLL_STEP);
        press_keys(&mut app, "[[[[[[[");
        assert_eq!(app.holdings_scroll(), 0);
        press_keys(&mut app, "]]");
        assert_eq!(app.holdings_scroll(), 10);
        // Moving to another asset resets the offset.
        press_keys(&mut app, "j");
        assert_ne!(app.selected_asset().unwrap().ticker, "XLE");
        assert_eq!(app.holdings_scroll(), 0);
    }

    #[test]
    fn cached_holdings_hydrate_and_missing_etfs_are_listed() {
        let dir = crate::config::tests::temp_dir("hydrate-holdings");
        let mut cache = Cache::open(&dir.join("cache.db")).unwrap();
        let filing = crate::cache::CachedFiling {
            filing_date: Some(Date::new(2026, 11, 25)),
            series_id: Some("S000006410".into()),
            report_date: Some(Date::new(2026, 9, 30)),
            ..Default::default()
        };
        cache
            .store_lookthrough(
                "XLE",
                &filing,
                &[
                    ("ExxonMobil".into(), 24.08, None),
                    ("Chevron".into(), 18.09, None),
                ],
            )
            .unwrap();
        let mut app = App::new();
        assert_eq!(app.hydrate_holdings_from_cache(&cache), 1);
        let h = app.etf_holdings("XLE").unwrap();
        assert_eq!(h.source, HoldingsSource::Cached);
        assert_eq!(h.source.badge(), "CACHE");
        assert_eq!(h.holdings.len(), 2);
        let missing = app.etfs_missing_holdings();
        assert!(!missing.contains(&"XLE".to_string()));
        assert!(missing.contains(&"TLT".to_string()));
        assert!(!missing.contains(&"XOM".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    use crate::models::CashAppStatus;

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.handle_key(Key::Char(c));
        }
    }

    fn visible_tickers(app: &App) -> Vec<&'static str> {
        app.visible().iter().map(|a| a.ticker).collect()
    }

    #[test]
    fn a_adds_ticker_with_cash_app_lookup_and_persists_locally() {
        let dir = crate::config::tests::temp_dir("tui-add");
        let path = dir.join("tulip-trader").join("config.toml");
        let mut app = App::new();
        app.attach_config(Config::default(), Some(path.clone()));
        press_keys(&mut app, "a");
        assert!(app.adding);
        type_text(&mut app, "nvda,Tech");
        // Letters typed into the prompt do not trigger other commands.
        assert!(!app.should_quit);
        app.handle_key(Key::Enter);
        assert!(!app.adding);
        assert_eq!(app.selected_asset().map(|a| a.ticker), Some("NVDA"));
        let nvda = app.assets.iter().find(|a| a.ticker == "NVDA").unwrap();
        assert_eq!(nvda.category, Category::Custom("Tech"));
        assert_eq!(nvda.cash_app, CashAppStatus::ConfirmedBuyable);
        assert!(
            app.notice
                .as_deref()
                .unwrap()
                .contains("Cash App: Buyable (verified)")
        );
        let (cfg, found) = Config::load(&path).unwrap();
        assert!(found);
        assert!(cfg.watchlist.iter().any(|e| e.ticker == "NVDA"));
        // Built-ins were kept alongside the new ticker.
        assert_eq!(cfg.watchlist.len(), 14);

        // Esc cancels without adding.
        press_keys(&mut app, "a");
        type_text(&mut app, "ZZZQ");
        app.handle_key(Key::Esc);
        assert!(!app.adding);
        assert!(!app.assets.iter().any(|a| a.ticker == "ZZZQ"));
    }

    #[test]
    fn add_without_persistence_does_not_write_files() {
        let mut app = App::new();
        assert!(!app.persistence_enabled());
        press_keys(&mut app, "a");
        type_text(&mut app, "msft");
        app.handle_key(Key::Enter);
        assert!(app.assets.iter().any(|a| a.ticker == "MSFT"));
        assert_eq!(app.selected_asset().map(|a| a.ticker), Some("MSFT"));
    }

    #[test]
    fn x_hides_and_restores_and_h_shows_hidden_tickers() {
        let dir = crate::config::tests::temp_dir("tui-hide");
        let path = dir.join("config.toml");
        let mut app = App::new();
        app.attach_config(Config::default(), Some(path.clone()));
        // Select USO (4th row).
        press_keys(&mut app, "jjj");
        assert_eq!(app.selected_asset().map(|a| a.ticker), Some("USO"));
        press_keys(&mut app, "x");
        assert!(!visible_tickers(&app).contains(&"USO"));
        assert_eq!(visible_tickers(&app).len(), 12);
        assert_eq!(
            app.notice.as_deref(),
            Some("Hidden USO (press H to view ignored)")
        );
        let (cfg, _) = Config::load(&path).unwrap();
        assert_eq!(cfg.ignored, vec!["USO".to_string()]);

        press_keys(&mut app, "H");
        assert!(app.show_hidden());
        assert!(visible_tickers(&app).contains(&"USO"));
        assert_eq!(visible_tickers(&app).len(), 13);
        // Move selection to the hidden USO and restore it with x.
        while app.selected_asset().map(|a| a.ticker) != Some("USO") {
            app.select_next();
        }
        press_keys(&mut app, "x");
        assert!(!app.is_ignored("USO"));
        let (cfg, _) = Config::load(&path).unwrap();
        assert!(cfg.ignored.is_empty());
    }

    #[test]
    fn s_cycles_sort_and_shift_s_flips_direction_and_persists() {
        let dir = crate::config::tests::temp_dir("tui-sort");
        let path = dir.join("config.toml");
        let mut app = App::new();
        app.attach_config(Config::default(), Some(path.clone()));
        let original = visible_tickers(&app);
        press_keys(&mut app, "s");
        assert_eq!(app.sort_field(), SortField::Ticker);
        let mut sorted = original.clone();
        sorted.sort();
        assert_eq!(visible_tickers(&app), sorted);
        press_keys(&mut app, "S");
        assert!(app.sort_desc());
        sorted.reverse();
        assert_eq!(visible_tickers(&app), sorted);
        press_keys(&mut app, "s");
        assert_eq!(app.sort_field(), SortField::Price);
        let prices: Vec<f64> = app
            .visible()
            .iter()
            .map(|a| app.display_value(a).0)
            .collect();
        assert!(prices.windows(2).all(|w| w[0] >= w[1]), "{prices:?}");
        press_keys(&mut app, "s");
        assert_eq!(app.sort_field(), SortField::Change1d);
        press_keys(&mut app, "s");
        assert_eq!(app.sort_field(), SortField::Default);
        let (cfg, _) = Config::load(&path).unwrap();
        assert_eq!(cfg.view.sort_by, SortField::Default);
        assert!(cfg.view.sort_desc);
    }

    #[test]
    fn shift_l_toggles_lookthrough_pane_and_persists() {
        let dir = crate::config::tests::temp_dir("tui-pane");
        let path = dir.join("config.toml");
        let mut app = App::new();
        app.attach_config(Config::default(), Some(path.clone()));
        assert!(app.show_lookthrough());
        press_keys(&mut app, "L");
        assert!(!app.show_lookthrough());
        let (cfg, _) = Config::load(&path).unwrap();
        assert!(!cfg.view.show_lookthrough);
        press_keys(&mut app, "L");
        assert!(app.show_lookthrough());
    }

    #[test]
    fn saved_view_defaults_apply_unless_cli_overrides() {
        let mut cfg = Config::default();
        cfg.view.default_category = Some("india".into());
        cfg.view.default_cash_app_filter = Some("likely".into());
        let mut app = App::new();
        app.attach_config(cfg.clone(), None);
        app.apply_view_defaults(false, false);
        assert_eq!(app.category, Some(Category::India));
        assert_eq!(app.cash_app, CashAppFilterMode::BuyableAndLikely);
        let mut app = App::new();
        app.attach_config(cfg, None);
        app.apply_view_defaults(true, true);
        assert_eq!(app.category, None);
        assert_eq!(app.cash_app, CashAppFilterMode::All);
    }

    #[test]
    fn custom_only_config_starts_with_empty_watchlist_and_a_adds_to_it() {
        let mut cfg = Config::default();
        cfg.set_custom_only();
        let mut app = App::new();
        app.attach_config(cfg, None);
        assert!(app.assets.is_empty());
        assert!(app.visible().is_empty());
        press_keys(&mut app, "a");
        type_text(&mut app, "AAPL");
        app.handle_key(Key::Enter);
        assert_eq!(visible_tickers(&app), vec!["AAPL"]);
    }
}
