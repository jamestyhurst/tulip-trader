//! Application state machine and key handling, testable without a terminal.

use crate::filters::{filter_assets, next_category};
use std::collections::BTreeMap;

use crate::models::{Asset, CashAppFilterMode, Category, Date, MacroPoint, PricePoint};
use crate::providers::fred::index_to_yoy;
use crate::providers::{ProviderKind, ProviderUpdate};
use crate::sample_data::assets;
use crate::stream::{ProviderConfig, StreamEvent};

/// Where a row's displayed value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowSource {
    Example,
    Live(ProviderKind),
}

impl RowSource {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Example => "EX",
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
    selected_ticker: Option<&'static str>,
    pub stream: StreamStatus,
    live_quotes: BTreeMap<&'static str, LiveQuote>,
    /// Live daily 10Y yield history (owned, unlike the static example data).
    treasury_10y: Vec<PricePoint>,
    /// Live monthly CPI YoY from FRED, when available.
    cpi_live: Vec<MacroPoint>,
    /// Set by the r key; the main loop asks the worker to poll immediately.
    refresh_requested: bool,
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
            selected_ticker: Some("XLE"),
            stream: StreamStatus::default(),
            live_quotes: BTreeMap::new(),
            treasury_10y: Vec::new(),
            cpi_live: Vec::new(),
            refresh_requested: false,
        }
    }

    pub fn visible(&self) -> Vec<&Asset> {
        filter_assets(&self.assets, self.category, self.cash_app, &self.query)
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
        self.selected_ticker = self.selected_asset().map(|a| a.ticker);
    }

    /// Keep the previously selected ticker if it is still visible, else first row.
    fn reconcile_selection(&mut self) {
        let visible = self.visible();
        self.selected = self
            .selected_ticker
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
        self.category = next_category(self.category);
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
                asset.ticker,
                LiveQuote {
                    value: q.price,
                    change_pct: q.change_pct,
                    as_of: q.as_of,
                    source: kind,
                    is_yield,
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
            }
        }
    }

    pub fn live_quote(&self, ticker: &str) -> Option<&LiveQuote> {
        self.live_quotes.get(ticker)
    }

    pub fn row_source(&self, ticker: &str) -> RowSource {
        self.live_quotes
            .get(ticker)
            .map_or(RowSource::Example, |q| RowSource::Live(q.source))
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
        let mut closes = asset.closes();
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
        let mut text = format!("[STREAM: {state} • {}s poll • Last: {last} ET", s.poll_secs);
        if s.stock_provider.is_none() {
            text.push_str(" | Stocks: EXAMPLE (set FINNHUB_API_KEY or MASSIVE_API_KEY)");
        }
        if s.refreshing {
            text.push_str(" | refreshing…");
        }
        for (name, err) in &s.errors {
            text.push_str(&format!(" | {name}: {err}"));
        }
        text.push(']');
        text
    }

    /// Copy selection and cursor position from another app state (used to apply
    /// a demo screen's view on top of live stream data).
    pub fn restore_view_from(&mut self, other: &App) {
        self.selected_ticker = other.selected_ticker;
        self.reconcile_selection();
        self.cursor = other.cursor;
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: Key) {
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
                }
            }
            Key::Char('/') => self.searching = true,
            Key::Char('j') | Key::Down => self.select_next(),
            Key::Char('k') | Key::Up => self.select_prev(),
            Key::Char('l') | Key::Right => self.cursor_right(1),
            Key::Char('h') | Key::Left => self.cursor_left(1),
            Key::Char('L') => self.cursor_right(4),
            Key::Char('H') => self.cursor_left(4),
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
        press(&mut app, "L");
        assert_eq!(app.cursor_index(), 4);
        press(&mut app, "H");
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
