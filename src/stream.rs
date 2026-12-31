//! Background polling stream: a worker thread polls providers and sends typed
//! StreamEvents over a channel to the TUI loop, which never blocks on I/O.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::models::Date;
use crate::providers::finnhub::FinnhubProvider;
use crate::providers::fred::FredProvider;
use crate::providers::massive::MassiveProvider;
use crate::providers::treasury::TreasuryProvider;
use crate::providers::{
    HttpClient, MarketDataProvider, ProviderError, ProviderKind, ProviderUpdate, UreqClient,
};

pub const DEFAULT_POLL_SECS: u64 = 30;
pub const MIN_POLL_SECS: u64 = 5;
const MAX_BACKOFF_SECS: u64 = 600;

/// Commands from the UI to the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamCommand {
    RefreshNow,
    Stop,
}

/// Updates from the worker to the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    Updated {
        update: ProviderUpdate,
        at_et: String,
    },
    Failed {
        kind: ProviderKind,
        error: ProviderError,
        backoff_secs: u64,
    },
}

/// Which providers are configured (keys present).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderConfig {
    pub finnhub_key: Option<String>,
    pub massive_key: Option<String>,
    pub fred_key: Option<String>,
}

impl ProviderConfig {
    /// Read BYO keys from the environment (empty values count as unset).
    pub fn from_env() -> Self {
        let key = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        Self {
            finnhub_key: key("FINNHUB_API_KEY"),
            massive_key: key("MASSIVE_API_KEY"),
            fred_key: key("FRED_API_KEY"),
        }
    }

    /// Stock/ETF quote provider: Finnhub preferred, else Massive.
    pub fn stock_kind(&self) -> Option<ProviderKind> {
        if self.finnhub_key.is_some() {
            Some(ProviderKind::Finnhub)
        } else if self.massive_key.is_some() {
            Some(ProviderKind::Massive)
        } else {
            None
        }
    }
}

/// Clamp a requested poll interval to at least MIN_POLL_SECS.
pub fn clamp_poll_secs(secs: u64) -> u64 {
    secs.max(MIN_POLL_SECS)
}

/// Exponential backoff after consecutive failures, honoring Retry-After.
pub fn backoff_secs(poll_secs: u64, failures: u32, retry_after: Option<u64>) -> u64 {
    let exp = poll_secs.saturating_mul(1u64 << failures.min(6));
    exp.max(retry_after.unwrap_or(0)).min(MAX_BACKOFF_SECS)
}

struct Slot {
    provider: Box<dyn MarketDataProvider>,
    failures: u32,
    next_due: Instant,
}

/// Build the provider list for a configuration. Treasury is always included.
pub fn build_providers(config: &ProviderConfig, year: i32) -> Vec<Box<dyn MarketDataProvider>> {
    let mut providers: Vec<Box<dyn MarketDataProvider>> =
        vec![Box::new(TreasuryProvider::new(year))];
    match config.stock_kind() {
        Some(ProviderKind::Finnhub) => providers.push(Box::new(FinnhubProvider::new(
            config.finnhub_key.clone().unwrap_or_default(),
        ))),
        Some(ProviderKind::Massive) => providers.push(Box::new(MassiveProvider::new(
            config.massive_key.clone().unwrap_or_default(),
        ))),
        _ => {}
    }
    if let Some(key) = &config.fred_key {
        providers.push(Box::new(FredProvider::new(key.clone())));
    }
    providers
}

/// Handle to a running polling thread.
pub struct StreamHandle {
    pub rx: Receiver<StreamEvent>,
    cmd: Sender<StreamCommand>,
    join: Option<JoinHandle<()>>,
}

impl StreamHandle {
    pub fn refresh_now(&self) {
        let _ = self.cmd.send(StreamCommand::RefreshNow);
    }

    pub fn stop(mut self) {
        let _ = self.cmd.send(StreamCommand::Stop);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Start polling in the background. The first poll runs immediately.
pub fn spawn(
    providers: Vec<Box<dyn MarketDataProvider>>,
    http: Box<dyn HttpClient>,
    tickers: Vec<String>,
    poll_secs: u64,
) -> StreamHandle {
    let (tx, rx) = mpsc::channel();
    let (cmd, cmd_rx) = mpsc::channel();
    let poll_secs = clamp_poll_secs(poll_secs);
    let join = thread::spawn(move || {
        run_worker(providers, http.as_ref(), tickers, poll_secs, &tx, &cmd_rx)
    });
    StreamHandle {
        rx,
        cmd,
        join: Some(join),
    }
}

/// Start the default live stream (real network client).
pub fn spawn_live(config: &ProviderConfig, tickers: Vec<String>, poll_secs: u64) -> StreamHandle {
    let year = eastern_now().0.year;
    spawn(
        build_providers(config, year),
        Box::new(UreqClient::default()),
        tickers,
        poll_secs,
    )
}

fn run_worker(
    providers: Vec<Box<dyn MarketDataProvider>>,
    http: &dyn HttpClient,
    tickers: Vec<String>,
    poll_secs: u64,
    tx: &Sender<StreamEvent>,
    cmd_rx: &Receiver<StreamCommand>,
) {
    let mut slots: Vec<Slot> = providers
        .into_iter()
        .map(|provider| Slot {
            provider,
            failures: 0,
            next_due: Instant::now(),
        })
        .collect();
    loop {
        let now = Instant::now();
        for slot in &mut slots {
            if slot.next_due > now {
                continue;
            }
            let kind = slot.provider.kind();
            let event = match slot.provider.poll(http, &tickers) {
                Ok(update) => {
                    slot.failures = 0;
                    slot.next_due = Instant::now() + Duration::from_secs(poll_secs);
                    StreamEvent::Updated {
                        update,
                        at_et: eastern_now().1,
                    }
                }
                Err(error) => {
                    slot.failures = slot.failures.saturating_add(1);
                    let retry_after = match error {
                        ProviderError::RateLimited { retry_after } => retry_after,
                        _ => None,
                    };
                    let wait = backoff_secs(poll_secs, slot.failures, retry_after);
                    slot.next_due = Instant::now() + Duration::from_secs(wait);
                    StreamEvent::Failed {
                        kind,
                        error,
                        backoff_secs: wait,
                    }
                }
            };
            if tx.send(event).is_err() {
                return;
            }
        }
        let wait = slots
            .iter()
            .map(|s| s.next_due.saturating_duration_since(Instant::now()))
            .min()
            .unwrap_or(Duration::from_secs(poll_secs));
        match cmd_rx.recv_timeout(wait) {
            Ok(StreamCommand::RefreshNow) => {
                for slot in &mut slots {
                    slot.next_due = Instant::now();
                }
            }
            Ok(StreamCommand::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Current Eastern time: (date, "HH:MM:SS"), using US daylight-saving rules.
pub fn eastern_now() -> (Date, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    eastern_from_unix(secs)
}

/// Convert Unix seconds to Eastern date and HH:MM:SS.
pub fn eastern_from_unix(unix: i64) -> (Date, String) {
    let year = civil_from_unix(unix).0.year;
    // DST: second Sunday of March 07:00 UTC to first Sunday of November 06:00 UTC.
    let dst_start = days_from_civil(year, 3, nth_sunday(year, 3, 2)) * 86_400 + 7 * 3_600;
    let dst_end = days_from_civil(year, 11, nth_sunday(year, 11, 1)) * 86_400 + 6 * 3_600;
    let offset_hours = if unix >= dst_start && unix < dst_end {
        4
    } else {
        5
    };
    let (date, sod) = civil_from_unix(unix - offset_hours * 3_600);
    let hms = format!("{:02}:{:02}:{:02}", sod / 3600, (sod % 3600) / 60, sod % 60);
    (date, hms)
}

fn nth_sunday(year: i32, month: u8, n: u8) -> u8 {
    // 1970-01-01 was a Thursday.
    let first = days_from_civil(year, month, 1);
    let weekday = (first + 4).rem_euclid(7); // 0 = Sunday
    let first_sunday = 1 + (7 - weekday) % 7;
    (first_sunday + 7 * i64::from(n - 1)) as u8
}

fn days_from_civil(y: i32, m: u8, d: u8) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_unix(unix: i64) -> (Date, i64) {
    let days = unix.div_euclid(86_400);
    let sod = unix.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    (Date::new((y + i64::from(m <= 2)) as i32, m, d), sod)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_interval_has_minimum() {
        assert_eq!(clamp_poll_secs(1), MIN_POLL_SECS);
        assert_eq!(clamp_poll_secs(30), 30);
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff_secs(30, 1, None), 60);
        assert_eq!(backoff_secs(30, 2, None), 120);
        assert_eq!(backoff_secs(30, 1, Some(90)), 90);
        assert_eq!(backoff_secs(30, 20, None), MAX_BACKOFF_SECS);
    }

    #[test]
    fn eastern_time_handles_standard_and_daylight() {
        // 2026-12-31 05:05:12 UTC = 00:05:12 EST.
        let unix = days_from_civil(2026, 12, 31) * 86_400 + 5 * 3600 + 5 * 60 + 12;
        assert_eq!(
            eastern_from_unix(unix),
            (Date::new(2026, 12, 31), "00:05:12".to_string())
        );
        // 2026-07-04 16:00:00 UTC = 12:00:00 EDT.
        let unix = days_from_civil(2026, 7, 4) * 86_400 + 16 * 3600;
        assert_eq!(
            eastern_from_unix(unix),
            (Date::new(2026, 7, 4), "12:00:00".to_string())
        );
        // 2026-01-01 02:00 UTC = 2025-12-31 21:00 EST.
        let unix = days_from_civil(2026, 1, 1) * 86_400 + 2 * 3600;
        assert_eq!(
            eastern_from_unix(unix),
            (Date::new(2025, 12, 31), "21:00:00".to_string())
        );
    }

    #[test]
    fn stock_provider_preference() {
        let mut c = ProviderConfig::default();
        assert_eq!(c.stock_kind(), None);
        c.massive_key = Some("m".into());
        assert_eq!(c.stock_kind(), Some(ProviderKind::Massive));
        c.finnhub_key = Some("f".into());
        assert_eq!(c.stock_kind(), Some(ProviderKind::Finnhub));
        assert_eq!(build_providers(&c, 2026).len(), 2);
        c.fred_key = Some("r".into());
        let names: Vec<_> = build_providers(&c, 2026).iter().map(|p| p.name()).collect();
        assert_eq!(names, ["Treasury", "Finnhub", "FRED"]);
    }
}
