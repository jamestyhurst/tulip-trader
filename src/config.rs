//! Persistent user configuration (`config.toml`).
//!
//! Location: `--config <PATH>`, else `$TULIP_CONFIG`, else
//! `$XDG_CONFIG_HOME/tulip-trader/config.toml`, else
//! `~/.config/tulip-trader/config.toml`. The cache defaults to
//! `$XDG_CACHE_HOME/tulip-trader/cache.db` (or `~/.cache/...`) unless
//! `cache_path` is set in the config.
//!
//! API keys may live in the config, but `FINNHUB_API_KEY`,
//! `MASSIVE_API_KEY`, and `FRED_API_KEY` always take precedence.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cash_app;
use crate::models::{Asset, AssetType, CashAppStatus, Category};
use crate::sample_data::assets as example_assets;
use crate::stream::ProviderConfig;

/// Environment snapshot used for path and key resolution (injectable in tests).
#[derive(Debug, Clone, Default)]
pub struct EnvVars {
    vars: BTreeMap<String, OsString>,
}

impl EnvVars {
    /// Read the real process environment.
    pub fn from_process() -> Self {
        Self {
            vars: std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v)))
                .collect(),
        }
    }

    /// Build from explicit pairs (tests).
    pub fn from_pairs<K: Into<String>, V: Into<OsString>>(
        pairs: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        Self {
            vars: pairs
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        }
    }

    fn get(&self, key: &str) -> Option<&OsString> {
        self.vars.get(key).filter(|v| !v.is_empty())
    }

    fn get_str(&self, key: &str) -> Option<String> {
        self.get(key)
            .and_then(|v| v.to_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    }

    fn home(&self) -> Option<PathBuf> {
        self.get("HOME").map(PathBuf::from)
    }
}

/// Where the config path came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathSource {
    Flag,
    Env,
    Default,
}

impl fmt::Display for PathSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Flag => "--config",
            Self::Env => "TULIP_CONFIG",
            Self::Default => "default",
        })
    }
}

/// Resolve the config file path.
pub fn resolve_config_path(flag: Option<&Path>, env: &EnvVars) -> (PathBuf, PathSource) {
    if let Some(p) = flag {
        return (p.to_path_buf(), PathSource::Flag);
    }
    if let Some(p) = env.get("TULIP_CONFIG") {
        return (PathBuf::from(p), PathSource::Env);
    }
    let base = env
        .get("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env.home().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"));
    (
        base.join("tulip-trader").join("config.toml"),
        PathSource::Default,
    )
}

/// Default cache database path (before any `cache_path` override).
pub fn default_cache_path(env: &EnvVars) -> PathBuf {
    let base = env
        .get("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env.home().map(|h| h.join(".cache")))
        .unwrap_or_else(|| PathBuf::from(".cache"));
    base.join("tulip-trader").join("cache.db")
}

/// Optional BYO API keys stored in the config file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ApiKeys {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finnhub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub massive: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fred: Option<String>,
}

/// One watchlist row from the config file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchlistEntry {
    pub ticker: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `stock`, `etf`, or `bond`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_type: Option<String>,
    /// `oil`, `latam`, `india`, `bonds`, or any custom category name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// `buyable`, `likely`, `sell-only`, `unavailable`, or `unknown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cash_app_override: Option<String>,
}

impl WatchlistEntry {
    pub fn new(ticker: &str) -> Self {
        Self {
            ticker: normalize_ticker(ticker),
            name: None,
            asset_type: None,
            category: None,
            cash_app_override: None,
        }
    }
}

/// Uppercase and trim a ticker symbol.
pub fn normalize_ticker(ticker: &str) -> String {
    ticker.trim().to_ascii_uppercase()
}

/// Field used to sort the watchlist.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortField {
    /// Watchlist order as configured.
    #[default]
    Default,
    Ticker,
    Price,
    /// One-day percent change.
    Change1d,
}

impl SortField {
    /// Next field in the `s` cycle: Default -> Ticker -> Price -> Change1d -> Default.
    pub const fn next(self) -> Self {
        match self {
            Self::Default => Self::Ticker,
            Self::Ticker => Self::Price,
            Self::Price => Self::Change1d,
            Self::Change1d => Self::Default,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Ticker => "Ticker",
            Self::Price => "Price",
            Self::Change1d => "1D %",
        }
    }
}

fn default_true() -> bool {
    true
}

/// Saved view preferences (`[view]` in config.toml).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewConfig {
    pub sort_by: SortField,
    pub sort_desc: bool,
    /// Show the right-hand ETF look-through / details pane.
    #[serde(default = "default_true")]
    pub show_lookthrough: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_cash_app_filter: Option<String>,
}

impl Default for ViewConfig {
    fn default() -> Self {
        Self {
            sort_by: SortField::Default,
            sort_desc: false,
            show_lookthrough: true,
            default_category: None,
            default_cash_app_filter: None,
        }
    }
}

impl ViewConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The full user configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_path: Option<PathBuf>,
    pub api_keys: ApiKeys,
    /// Declared User-Agent for SEC EDGAR requests (TULIP_SEC_USER_AGENT wins).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sec_user_agent: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub watchlist: Vec<WatchlistEntry>,
    /// Tickers the user hid from the watchlist (uppercase, deduplicated).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
    /// When `Some(false)`, an empty watchlist stays empty instead of showing
    /// the 13 built-in example assets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_default_watchlist: Option<bool>,
    /// Saved view preferences.
    #[serde(skip_serializing_if = "ViewConfig::is_default")]
    pub view: ViewConfig,
}

/// True when `ticker` is a syntactically valid symbol.
pub fn valid_ticker(ticker: &str) -> bool {
    let t = normalize_ticker(ticker);
    !t.is_empty()
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '^'))
}

/// Errors while reading or writing configuration.
#[derive(Debug)]
pub enum ConfigError {
    Io(PathBuf, io::Error),
    Parse(PathBuf, String),
    Exists(PathBuf),
    Invalid(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(p, e) => write!(f, "{}: {e}", p.display()),
            Self::Parse(p, e) => write!(f, "invalid config {}: {e}", p.display()),
            Self::Exists(p) => write!(
                f,
                "{} already exists (pass --force to overwrite)",
                p.display()
            ),
            Self::Invalid(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Commented starter config written by `--init-config`.
pub const STARTER_CONFIG: &str = r#"# Tulip Trader configuration.
#
# Location: $XDG_CONFIG_HOME/tulip-trader/config.toml (or ~/.config/tulip-trader/config.toml).
# Override with --config <PATH> or the TULIP_CONFIG environment variable.

# Live polling interval in seconds (minimum 5). --poll-secs overrides this.
# poll_secs = 30

# SQLite cache location. Default: $XDG_CACHE_HOME/tulip-trader/cache.db
# (or ~/.cache/tulip-trader/cache.db).
# cache_path = "/path/to/cache.db"

# Declared User-Agent sent to SEC EDGAR for N-PORT ETF holdings (fair-access
# policy asks for an identifying User-Agent). TULIP_SEC_USER_AGENT overrides it.
# sec_user_agent = "TulipTrader/0.1 (https://github.com/jamestyhurst/tulip-trader)"

# Bring-your-own API keys. Environment variables FINNHUB_API_KEY,
# MASSIVE_API_KEY, and FRED_API_KEY always take precedence over these values.
# This file stays on your device only. Tulip Trader writes it with 0600
# permissions (owner read/write) and its directory with 0700.
[api_keys]
# finnhub = ""
# massive = ""
# fred = ""

# Ignored tickers are hidden from the watchlist (press x in the TUI to hide or
# unhide the selected ticker, H to show hidden tickers).
# ignored = ["USO"]

# Set to false to keep an empty watchlist empty instead of showing the
# built-in 13 example assets (--custom-only sets this).
# use_default_watchlist = true

# Saved view preferences (changed in the TUI with s / S and L).
# [view]
# sort_by = "Default"        # Default | Ticker | Price | Change1d
# sort_desc = false
# show_lookthrough = true   # false gives the chart the full width
# default_category = "oil"
# default_cash_app_filter = "buyable"

# Watchlist. With no [[watchlist]] entries, the built-in 13 example assets are
# shown (unless use_default_watchlist = false). Add entries with: tulip-trader --add AAPL --name "Apple" --type stock
#
# ticker            required
# name              optional display name
# asset_type        optional: stock | etf | bond
# category          optional: oil | latam | india | bonds | any custom name
# cash_app_override optional: buyable | likely | sell-only | unavailable | unknown
#                   (tickers in the verified Cash App dataset always show Buyable)
#
# [[watchlist]]
# ticker = "XLE"
# name = "Energy Select Sector"
# asset_type = "etf"
# category = "oil"
"#;

impl Config {
    /// Load a config file. A missing file yields the default config.
    pub fn load(path: &Path) -> Result<(Self, bool), ConfigError> {
        match fs::read_to_string(path) {
            Ok(text) => {
                let mut cfg: Config = toml::from_str(&text)
                    .map_err(|e| ConfigError::Parse(path.to_path_buf(), e.to_string()))?;
                for entry in &mut cfg.watchlist {
                    entry.ticker = normalize_ticker(&entry.ticker);
                }
                cfg.watchlist.retain(|e| !e.ticker.is_empty());
                cfg.normalize_ignored();
                Ok((cfg, true))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((Self::default(), false)),
            Err(e) => Err(ConfigError::Io(path.to_path_buf(), e)),
        }
    }

    /// Serialize to TOML.
    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).unwrap_or_default()
    }

    /// Write the config, creating parent directories. On Unix the file is
    /// always private (0600) and a `tulip-trader` config directory is 0700.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|e| ConfigError::Io(parent.to_path_buf(), e))?;
            restrict_dir_permissions(parent);
        }
        write_private(path, &self.to_toml())
    }

    /// Whether the built-in example watchlist is used when `watchlist` is empty.
    pub fn uses_default_watchlist(&self) -> bool {
        self.watchlist.is_empty() && self.use_default_watchlist != Some(false)
    }

    /// Uppercase, drop blanks, and deduplicate the ignored list.
    pub fn normalize_ignored(&mut self) {
        let mut seen = Vec::new();
        for t in &self.ignored {
            let t = normalize_ticker(t);
            if !t.is_empty() && !seen.contains(&t) {
                seen.push(t);
            }
        }
        self.ignored = seen;
    }

    pub fn is_ignored(&self, ticker: &str) -> bool {
        let t = normalize_ticker(ticker);
        self.ignored.contains(&t)
    }

    /// Hide a ticker. Returns true when it was newly ignored.
    pub fn ignore_ticker(&mut self, ticker: &str) -> Result<bool, ConfigError> {
        let t = normalize_ticker(ticker);
        if !valid_ticker(&t) {
            return Err(ConfigError::Invalid(format!("invalid ticker: {t:?}")));
        }
        self.normalize_ignored();
        if self.ignored.contains(&t) {
            return Ok(false);
        }
        self.ignored.push(t);
        Ok(true)
    }

    /// Unhide a ticker. Returns true when it was ignored before.
    pub fn unignore_ticker(&mut self, ticker: &str) -> bool {
        let t = normalize_ticker(ticker);
        let before = self.ignored.len();
        self.ignored.retain(|x| normalize_ticker(x) != t);
        self.ignored.len() != before
    }

    /// Stop falling back to the built-in example watchlist.
    pub fn set_custom_only(&mut self) {
        self.use_default_watchlist = Some(false);
    }

    /// Cache path: `cache_path` from the config, else the XDG default.
    pub fn cache_path(&self, env: &EnvVars) -> PathBuf {
        self.cache_path
            .clone()
            .unwrap_or_else(|| default_cache_path(env))
    }

    /// Provider keys: environment variables win over config values.
    pub fn provider_config(&self, env: &EnvVars) -> ProviderConfig {
        let pick = |var: &str, file: &Option<String>| {
            env.get_str(var).or_else(|| {
                file.as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
            })
        };
        ProviderConfig {
            finnhub_key: pick("FINNHUB_API_KEY", &self.api_keys.finnhub),
            massive_key: pick("MASSIVE_API_KEY", &self.api_keys.massive),
            fred_key: pick("FRED_API_KEY", &self.api_keys.fred),
        }
    }

    /// SEC EDGAR User-Agent: TULIP_SEC_USER_AGENT, else config, else default.
    pub fn sec_user_agent(&self, env: &EnvVars) -> String {
        env.get_str("TULIP_SEC_USER_AGENT")
            .or_else(|| {
                self.sec_user_agent
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| crate::providers::edgar::DEFAULT_SEC_USER_AGENT.to_string())
    }

    /// Watchlist entries as currently configured, or the built-in 13 assets
    /// expressed as entries when the watchlist is empty.
    pub fn effective_entries(&self) -> Vec<WatchlistEntry> {
        if self.uses_default_watchlist() {
            builtin_entries()
        } else {
            self.watchlist.clone()
        }
    }

    /// Add or update a ticker. When the watchlist is empty, the built-in 13
    /// assets are written first so adding one ticker does not hide them.
    /// Returns true when the ticker was newly added.
    pub fn add_ticker(
        &mut self,
        ticker: &str,
        name: Option<&str>,
        asset_type: Option<&str>,
        category: Option<&str>,
    ) -> Result<bool, ConfigError> {
        let ticker = normalize_ticker(ticker);
        if !valid_ticker(&ticker) {
            return Err(ConfigError::Invalid(format!("invalid ticker: {ticker:?}")));
        }
        if let Some(t) = asset_type {
            parse_asset_type(t)?;
        }
        if self.uses_default_watchlist() {
            self.watchlist = builtin_entries();
        }
        let added;
        if let Some(existing) = self.watchlist.iter_mut().find(|e| e.ticker == ticker) {
            added = false;
            if name.is_some() {
                existing.name = name.map(str::to_string);
            }
            if asset_type.is_some() {
                existing.asset_type = asset_type.map(|t| t.trim().to_ascii_lowercase());
            }
            if category.is_some() {
                existing.category = category.map(str::to_string);
            }
        } else {
            added = true;
            let mut entry = WatchlistEntry::new(&ticker);
            entry.name = name.map(str::to_string);
            entry.asset_type = asset_type.map(|t| t.trim().to_ascii_lowercase());
            entry.category = category.map(str::to_string);
            self.watchlist.push(entry);
        }
        Ok(added)
    }

    /// Remove a ticker. Returns true when it was present. Removing the last
    /// entry sets `use_default_watchlist = false` so the built-in defaults do
    /// not reappear.
    pub fn remove_ticker(&mut self, ticker: &str) -> bool {
        let ticker = normalize_ticker(ticker);
        if self.uses_default_watchlist() {
            self.watchlist = builtin_entries();
        }
        let before = self.watchlist.len();
        self.watchlist.retain(|e| e.ticker != ticker);
        let removed = self.watchlist.len() != before;
        if removed && self.watchlist.is_empty() {
            self.use_default_watchlist = Some(false);
        }
        removed
    }

    /// Build the watchlist assets for this config.
    pub fn build_assets(&self) -> Vec<Asset> {
        if self.watchlist.is_empty() {
            return if self.uses_default_watchlist() {
                example_assets()
            } else {
                Vec::new()
            };
        }
        let builtin = example_assets();
        self.watchlist
            .iter()
            .map(|entry| {
                let mut entry = entry.clone();
                entry.ticker = normalize_ticker(&entry.ticker);
                entry
            })
            .filter(|entry| !entry.ticker.is_empty())
            .map(|entry| asset_from_entry(&entry, &builtin))
            .collect()
    }
}

/// Write the starter config; refuses to overwrite unless `force`.
pub fn init_config(path: &Path, force: bool) -> Result<(), ConfigError> {
    if path.exists() && !force {
        return Err(ConfigError::Exists(path.to_path_buf()));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| ConfigError::Io(parent.to_path_buf(), e))?;
    }
    write_private(path, STARTER_CONFIG)?;
    if let Some(parent) = path.parent() {
        restrict_dir_permissions(parent);
    }
    Ok(())
}

/// Write a file readable and writable only by its owner (0600 on Unix).
/// The file is created with 0600 so its contents are never briefly readable
/// by other users.
fn write_private(path: &Path, contents: &str) -> Result<(), ConfigError> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| ConfigError::Io(path.to_path_buf(), e))?;
    file.write_all(contents.as_bytes())
        .map_err(|e| ConfigError::Io(path.to_path_buf(), e))?;
    restrict_permissions(path);
    Ok(())
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) {}

/// Make the config directory private (0700), but only when it is Tulip
/// Trader's own `tulip-trader` directory, so a custom `--config` path never
/// changes permissions on a shared directory such as the home directory.
#[cfg(unix)]
fn restrict_dir_permissions(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if dir.file_name().is_some_and(|n| n == "tulip-trader") {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
}

#[cfg(not(unix))]
fn restrict_dir_permissions(_dir: &Path) {}

fn category_key(category: Category) -> &'static str {
    match category {
        Category::Oil => "oil",
        Category::LatinAmerica => "latam",
        Category::India => "india",
        Category::Bonds => "bonds",
        Category::Custom(name) => name,
    }
}

/// The built-in 13 example assets as watchlist entries.
pub fn builtin_entries() -> Vec<WatchlistEntry> {
    example_assets()
        .iter()
        .map(|a| WatchlistEntry {
            ticker: a.ticker.to_string(),
            name: Some(a.name.to_string()),
            asset_type: Some(a.kind.label().to_ascii_lowercase()),
            category: Some(category_key(a.category).to_string()),
            cash_app_override: None,
        })
        .collect()
}

/// Parse `stock`, `etf`, or `bond` (case-insensitive; plural accepted).
pub fn parse_asset_type(value: &str) -> Result<AssetType, ConfigError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "stock" | "stocks" | "equity" => Ok(AssetType::Stock),
        "etf" | "etfs" | "fund" => Ok(AssetType::Etf),
        "bond" | "bonds" | "yield" => Ok(AssetType::Bond),
        other => Err(ConfigError::Invalid(format!(
            "unknown asset type {other:?} (use stock, etf, or bond)"
        ))),
    }
}

/// Parse a Cash App status override.
pub fn parse_cash_app_override(value: &str) -> Option<CashAppStatus> {
    match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "buyable" | "confirmed" | "confirmed-buyable" => Some(CashAppStatus::ConfirmedBuyable),
        "likely" | "likely-eligible" => Some(CashAppStatus::LikelyEligible),
        "sell-only" | "sellonly" => Some(CashAppStatus::SellOnly),
        "unavailable" | "no" => Some(CashAppStatus::Unavailable),
        "unknown" => Some(CashAppStatus::Unknown),
        _ => None,
    }
}

/// Map a category name to a built-in category, or a leaked custom label.
pub fn category_from_name(value: &str) -> Category {
    let key = value.trim().to_lowercase();
    match key.as_str() {
        "oil" | "commodities" | "oil & commodities" => Category::Oil,
        "latin" | "latam" | "latin america" | "latin america etfs" => Category::LatinAmerica,
        "india" => Category::India,
        "bonds" | "treasuries" | "us treasuries & bonds" => Category::Bonds,
        _ => Category::Custom(leak(value.trim().to_string())),
    }
}

/// Keep a config-owned string alive for the process lifetime so `Asset` can
/// keep its existing `&'static str` fields. Watchlists are small and loaded once.
fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn asset_from_entry(entry: &WatchlistEntry, builtin: &[Asset]) -> Asset {
    let mut asset = match builtin.iter().find(|a| a.ticker == entry.ticker) {
        Some(base) => *base,
        None => Asset {
            ticker: leak(entry.ticker.clone()),
            name: leak(entry.ticker.clone()),
            kind: AssetType::Stock,
            category: Category::Custom("Uncategorized"),
            cash_app: CashAppStatus::Unknown,
            verified: None,
            daily_change: 0.0,
            history: &[],
            holdings: &[],
            nport_date: None,
            note: "Added from config.toml; no example history",
        },
    };
    if let Some(name) = entry.name.as_deref().filter(|n| !n.trim().is_empty()) {
        asset.name = leak(name.to_string());
    }
    if let Some(kind) = entry
        .asset_type
        .as_deref()
        .and_then(|t| parse_asset_type(t).ok())
    {
        asset.kind = kind;
    }
    if let Some(category) = entry.category.as_deref().filter(|c| !c.trim().is_empty()) {
        asset.category = category_from_name(category);
    }
    if let Some(status) = entry
        .cash_app_override
        .as_deref()
        .and_then(parse_cash_app_override)
    {
        asset.cash_app = status;
        asset.verified = None;
    }
    // Verified Cash App dataset wins: any of the resolved verified tickers is
    // ConfirmedBuyable with its verification date.
    let (status, verified) = cash_app::apply_verified(asset.ticker, asset.cash_app, asset.verified);
    asset.cash_app = status;
    asset.verified = verified;
    asset
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    /// Unique temporary directory for a test.
    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("tulip-test-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolves_xdg_and_override_paths() {
        let env = EnvVars::from_pairs([("HOME", "/home/u")]);
        assert_eq!(
            resolve_config_path(None, &env),
            (
                PathBuf::from("/home/u/.config/tulip-trader/config.toml"),
                PathSource::Default
            )
        );
        assert_eq!(
            default_cache_path(&env),
            PathBuf::from("/home/u/.cache/tulip-trader/cache.db")
        );
        let env = EnvVars::from_pairs([
            ("HOME", "/home/u"),
            ("XDG_CONFIG_HOME", "/xdg/cfg"),
            ("XDG_CACHE_HOME", "/xdg/cache"),
            ("TULIP_CONFIG", "/env/t.toml"),
        ]);
        assert_eq!(
            resolve_config_path(None, &env).0,
            PathBuf::from("/env/t.toml")
        );
        assert_eq!(
            resolve_config_path(Some(Path::new("/flag.toml")), &env),
            (PathBuf::from("/flag.toml"), PathSource::Flag)
        );
        assert_eq!(
            default_cache_path(&env),
            PathBuf::from("/xdg/cache/tulip-trader/cache.db")
        );
        let env = EnvVars::from_pairs([("HOME", "/home/u"), ("XDG_CONFIG_HOME", "relative")]);
        assert_eq!(
            resolve_config_path(None, &env).0,
            PathBuf::from("/home/u/.config/tulip-trader/config.toml")
        );
    }

    #[test]
    fn init_writes_starter_and_refuses_overwrite() {
        let dir = temp_dir("init");
        let path = dir.join("nested").join("config.toml");
        init_config(&path, false).unwrap();
        let (cfg, found) = Config::load(&path).unwrap();
        assert!(found);
        assert_eq!(cfg, Config::default());
        assert!(matches!(
            init_config(&path, false),
            Err(ConfigError::Exists(_))
        ));
        fs::write(&path, "poll_secs = 9\n").unwrap();
        init_config(&path, true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), STARTER_CONFIG);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn missing_file_loads_defaults_and_bad_file_errors() {
        let dir = temp_dir("load");
        let (cfg, found) = Config::load(&dir.join("none.toml")).unwrap();
        assert!(!found);
        assert_eq!(cfg.build_assets().len(), 13);
        let bad = dir.join("bad.toml");
        fs::write(&bad, "poll_secs = \"oops").unwrap();
        assert!(matches!(Config::load(&bad), Err(ConfigError::Parse(..))));
    }

    #[test]
    fn add_remove_roundtrip_persists() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("config.toml");
        let (mut cfg, _) = Config::load(&path).unwrap();
        assert!(
            cfg.add_ticker("aapl", Some("Apple"), Some("stock"), Some("Tech"))
                .unwrap()
        );
        // Built-ins were materialized, plus AAPL.
        assert_eq!(cfg.watchlist.len(), 14);
        cfg.save(&path).unwrap();
        let (mut cfg, _) = Config::load(&path).unwrap();
        assert_eq!(cfg.watchlist.last().unwrap().ticker, "AAPL");
        assert!(!cfg.add_ticker("AAPL", None, None, None).unwrap());
        assert!(cfg.remove_ticker("xle"));
        assert!(!cfg.remove_ticker("NOPE"));
        cfg.save(&path).unwrap();
        let (cfg, _) = Config::load(&path).unwrap();
        let tickers: Vec<_> = cfg.watchlist.iter().map(|e| e.ticker.as_str()).collect();
        assert!(!tickers.contains(&"XLE"));
        assert!(tickers.contains(&"AAPL"));
        assert_eq!(tickers.len(), 13);
        assert!(
            cfg.clone()
                .add_ticker("bad ticker", None, None, None)
                .is_err()
        );
        assert!(
            cfg.clone()
                .add_ticker("MSFT", None, Some("coin"), None)
                .is_err()
        );
    }

    #[test]
    fn env_keys_take_precedence_over_config_keys() {
        let cfg = Config {
            api_keys: ApiKeys {
                finnhub: Some("file-finnhub".into()),
                massive: Some("file-massive".into()),
                fred: Some("file-fred".into()),
            },
            ..Config::default()
        };
        let none = EnvVars::default();
        let p = cfg.provider_config(&none);
        assert_eq!(p.finnhub_key.as_deref(), Some("file-finnhub"));
        assert_eq!(p.fred_key.as_deref(), Some("file-fred"));
        let env = EnvVars::from_pairs([("FINNHUB_API_KEY", "env-finnhub"), ("FRED_API_KEY", "  ")]);
        let p = cfg.provider_config(&env);
        assert_eq!(p.finnhub_key.as_deref(), Some("env-finnhub"));
        assert_eq!(p.massive_key.as_deref(), Some("file-massive"));
        assert_eq!(p.fred_key.as_deref(), Some("file-fred"));
    }

    #[test]
    fn custom_watchlist_cross_references_verified_cash_app_dataset() {
        let cfg: Config = toml::from_str(
            r#"
            [[watchlist]]
            ticker = "aapl"
            name = "Apple"
            category = "Tech"

            [[watchlist]]
            ticker = "ZZZZ"
            cash_app_override = "likely"

            [[watchlist]]
            ticker = "XLE"
            cash_app_override = "unavailable"
            "#,
        )
        .unwrap();
        let assets = cfg.build_assets();
        assert_eq!(assets.len(), 3);
        assert_eq!(assets[0].ticker, "AAPL");
        assert_eq!(assets[0].name, "Apple");
        assert_eq!(assets[0].category, Category::Custom("Tech"));
        assert_eq!(assets[0].category.label(), "Tech");
        // AAPL is in the verified dataset.
        assert!(cash_app::lookup("AAPL").is_some());
        assert_eq!(assets[0].cash_app, CashAppStatus::ConfirmedBuyable);
        assert!(assets[0].verified.is_some());
        assert_eq!(assets[1].cash_app, CashAppStatus::LikelyEligible);
        // Built-in metadata reused, and verified status beats the override.
        assert_eq!(assets[2].name, "Energy Select Sector");
        assert!(!assets[2].history.is_empty());
        assert_eq!(assets[2].cash_app, CashAppStatus::ConfirmedBuyable);
    }

    #[test]
    fn saved_config_is_private_and_config_dir_is_0700() {
        let dir = temp_dir("perms");
        let path = dir.join("tulip-trader").join("config.toml");
        let mut cfg = Config::default();
        cfg.ignore_ticker("uso").unwrap();
        cfg.save(&path).unwrap();
        // Saving again over an existing, loosened file restores 0600.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o755)).unwrap();
        }
        cfg.save(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
        let (loaded, _) = Config::load(&path).unwrap();
        assert_eq!(loaded.ignored, vec!["USO".to_string()]);
    }

    #[test]
    fn ignored_list_is_normalized_and_roundtrips() {
        let cfg: Config =
            toml::from_str("ignored = [\" uso \", \"USO\", \"gld\", \"\"]\n").unwrap();
        let dir = temp_dir("ignored");
        let path = dir.join("config.toml");
        let mut cfg = cfg;
        cfg.normalize_ignored();
        assert_eq!(cfg.ignored, vec!["USO".to_string(), "GLD".to_string()]);
        assert!(cfg.is_ignored("uso"));
        assert!(!cfg.ignore_ticker("GLD").unwrap());
        assert!(cfg.ignore_ticker("bad ticker").is_err());
        assert!(cfg.unignore_ticker("uso"));
        assert!(!cfg.unignore_ticker("uso"));
        cfg.save(&path).unwrap();
        let (loaded, _) = Config::load(&path).unwrap();
        assert_eq!(loaded.ignored, vec!["GLD".to_string()]);
    }

    #[test]
    fn custom_only_keeps_empty_watchlist_empty() {
        let mut cfg = Config::default();
        assert_eq!(cfg.build_assets().len(), 13);
        // Remove every built-in ticker; the last removal disables defaults.
        for entry in builtin_entries() {
            assert!(cfg.remove_ticker(&entry.ticker));
        }
        assert!(cfg.watchlist.is_empty());
        assert_eq!(cfg.use_default_watchlist, Some(false));
        assert!(cfg.build_assets().is_empty());
        let text = cfg.to_toml();
        let again: Config = toml::from_str(&text).unwrap();
        assert!(again.build_assets().is_empty());
        // Adding in custom-only mode does not bring the defaults back.
        let mut again = again;
        assert!(again.add_ticker("NVDA", None, None, Some("Tech")).unwrap());
        let tickers: Vec<_> = again.build_assets().iter().map(|a| a.ticker).collect();
        assert_eq!(tickers, vec!["NVDA"]);
    }

    #[test]
    fn old_config_files_without_new_fields_still_load() {
        let cfg: Config =
            toml::from_str("poll_secs = 45\n\n[[watchlist]]\nticker = \"XLE\"\n").unwrap();
        assert!(cfg.ignored.is_empty());
        assert_eq!(cfg.use_default_watchlist, None);
        assert_eq!(cfg.view, ViewConfig::default());
        assert!(cfg.view.show_lookthrough);
        let cfg: Config = toml::from_str(
            "[view]\nsort_by = \"Price\"\nsort_desc = true\nshow_lookthrough = false\n",
        )
        .unwrap();
        assert_eq!(cfg.view.sort_by, SortField::Price);
        assert!(cfg.view.sort_desc);
        assert!(!cfg.view.show_lookthrough);
        // Defaults are not written back out.
        assert!(!Config::default().to_toml().contains("[view]"));
    }
}
