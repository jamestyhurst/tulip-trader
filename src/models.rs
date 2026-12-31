//! Strongly typed core data model for Tulip Trader.

use std::fmt;

/// A calendar date (no time zone). Kept dependency-free for the prototype.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl Date {
    pub const fn new(year: i32, month: u8, day: u8) -> Self {
        Self { year, month, day }
    }

    /// ISO format: year-month-day.
    pub fn iso(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// Year and month, used for compact cursor readouts.
    pub fn year_month(self) -> String {
        format!("{:04}-{:02}", self.year, self.month)
    }

    /// Short month and two-digit year (e.g. "Dec 25"), for dense axis ticks.
    pub fn month_year_short(self) -> String {
        let full = self.month_year();
        let (month, year) = full.split_once(' ').unwrap_or((full.as_str(), ""));
        let yy = year.get(year.len().saturating_sub(2)..).unwrap_or(year);
        format!("{month} {yy}")
    }

    /// Abbreviated month and year, used for chart axis ticks.
    pub fn month_year(self) -> String {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let name = MONTHS
            .get(usize::from(self.month.saturating_sub(1)))
            .copied()
            .unwrap_or("???");
        format!("{name} {}", self.year)
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.iso())
    }
}

/// What kind of instrument an asset is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssetType {
    Stock,
    Etf,
    Bond,
}

impl AssetType {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stock => "Stock",
            Self::Etf => "ETF",
            Self::Bond => "Bond",
        }
    }
}

impl fmt::Display for AssetType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Asset category groups used by the category filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Oil,
    LatinAmerica,
    India,
    Bonds,
    /// A user-defined category name from config.toml.
    Custom(&'static str),
}

impl Category {
    pub const ALL: [Category; 4] = [Self::Oil, Self::LatinAmerica, Self::India, Self::Bonds];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Oil => "Oil & Commodities",
            Self::LatinAmerica => "Latin America ETFs",
            Self::India => "India",
            Self::Bonds => "US Treasuries & Bonds",
            Self::Custom(name) => name,
        }
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Example Cash App availability of an asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CashAppStatus {
    ConfirmedBuyable,
    LikelyEligible,
    SellOnly,
    Unavailable,
    Unknown,
}

impl CashAppStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::ConfirmedBuyable => "Buyable",
            Self::LikelyEligible => "Likely",
            Self::SellOnly => "Sell-only",
            Self::Unavailable => "Unavailable",
            Self::Unknown => "Unknown",
        }
    }
}

impl fmt::Display for CashAppStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Which Cash App statuses the watchlist shows. The c key cycles through these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CashAppFilterMode {
    #[default]
    All,
    BuyableOnly,
    BuyableAndLikely,
}

impl CashAppFilterMode {
    pub const ALL: [CashAppFilterMode; 3] = [Self::All, Self::BuyableOnly, Self::BuyableAndLikely];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::BuyableOnly => "Buyable Only",
            Self::BuyableAndLikely => "Buyable + Likely",
        }
    }

    /// Next mode, wrapping around.
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::BuyableOnly,
            Self::BuyableOnly => Self::BuyableAndLikely,
            Self::BuyableAndLikely => Self::All,
        }
    }

    pub const fn accepts(self, status: CashAppStatus) -> bool {
        match self {
            Self::All => true,
            Self::BuyableOnly => matches!(status, CashAppStatus::ConfirmedBuyable),
            Self::BuyableAndLikely => matches!(
                status,
                CashAppStatus::ConfirmedBuyable | CashAppStatus::LikelyEligible
            ),
        }
    }
}

/// One weekly closing price.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PricePoint {
    pub date: Date,
    pub close: f64,
}

/// One monthly macro observation (for example US CPI YoY, in percent).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MacroPoint {
    pub date: Date,
    pub value: f64,
}

/// One line of an ETF's holdings (look-through).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EtfHolding {
    pub symbol: &'static str,
    pub name: &'static str,
    /// Percent of the fund.
    pub weight: f64,
}

/// A tracked asset with its example history and metadata.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Asset {
    pub ticker: &'static str,
    pub name: &'static str,
    pub kind: AssetType,
    pub category: Category,
    pub cash_app: CashAppStatus,
    pub verified: Option<Date>,
    /// Percent change on the latest day.
    pub daily_change: f64,
    pub history: &'static [PricePoint],
    pub holdings: &'static [EtfHolding],
    pub nport_date: Option<Date>,
    pub note: &'static str,
}

impl Asset {
    /// Latest example price (last point of the history).
    pub fn price(&self) -> f64 {
        self.history.last().map_or(0.0, |p| p.close)
    }

    pub fn closes(&self) -> Vec<f64> {
        self.history.iter().map(|p| p.close).collect()
    }

    pub fn dates(&self) -> Vec<Date> {
        self.history.iter().map(|p| p.date).collect()
    }
}
