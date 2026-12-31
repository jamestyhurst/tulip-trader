//! CLI integration tests for config.toml and the SQLite cache.
//! Every test uses a temporary directory via XDG_* variables, so the real
//! ~/.config and ~/.cache are never touched.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

use tulip_trader::cache::Cache;
use tulip_trader::models::Date;
use tulip_trader::providers::{ProviderKind, ProviderUpdate, Quote};

static COUNTER: AtomicU32 = AtomicU32::new(0);

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("tulip-cli-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn config(&self) -> PathBuf {
        self.root.join("config/tulip-trader/config.toml")
    }

    fn cache(&self) -> PathBuf {
        self.root.join("cache/tulip-trader/cache.db")
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_tulip-trader"))
            .args(args)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env_remove("TULIP_CONFIG")
            .env_remove("FINNHUB_API_KEY")
            .env_remove("MASSIVE_API_KEY")
            .env_remove("FRED_API_KEY")
            .output()
            .unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn seed_cache(path: &Path) {
    let mut cache = Cache::open(path).unwrap();
    let mut t = ProviderUpdate::empty(ProviderKind::Treasury);
    t.quotes.push(Quote {
        ticker: "US10Y".into(),
        price: 4.56,
        change_pct: 0.25,
        as_of: Some(Date::new(2026, 12, 30)),
    });
    t.treasury_10y_history = vec![
        (Date::new(2026, 12, 29), 4.55),
        (Date::new(2026, 12, 30), 4.56),
    ];
    cache.store_update(&t).unwrap();
    let mut f = ProviderUpdate::empty(ProviderKind::Finnhub);
    f.quotes.push(Quote {
        ticker: "AAPL".into(),
        price: 250.5,
        change_pct: 1.1,
        as_of: Some(Date::new(2026, 12, 30)),
    });
    cache.store_update(&f).unwrap();
}

#[test]
fn config_path_uses_xdg_directories() {
    let sb = Sandbox::new();
    let out = sb.run(&["--config-path"]);
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains(&sb.config().display().to_string()), "{text}");
    assert!(text.contains(&sb.cache().display().to_string()), "{text}");
    assert!(text.contains("not created yet"));
}

#[test]
fn init_config_writes_once_unless_forced() {
    let sb = Sandbox::new();
    assert!(sb.run(&["--init-config"]).status.success());
    let text = std::fs::read_to_string(sb.config()).unwrap();
    assert!(text.contains("[api_keys]"));
    assert!(text.contains("take precedence"));
    let again = sb.run(&["--init-config"]);
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("--force"));
    assert!(sb.run(&["--init-config", "--force"]).status.success());
}

#[test]
fn add_and_remove_roundtrip_through_cli() {
    let sb = Sandbox::new();
    let out = sb.run(&[
        "--add",
        "aapl",
        "--name",
        "Apple",
        "--type",
        "stock",
        "--category",
        "Tech",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(text.contains("Added AAPL"), "{text}");
    assert!(text.contains("verified Cash App dataset"), "{text}");
    let cfg = std::fs::read_to_string(sb.config()).unwrap();
    assert!(cfg.contains("ticker = \"AAPL\""));
    assert!(cfg.contains("category = \"Tech\""));
    assert!(cfg.contains("ticker = \"XLE\""), "built-ins materialized");

    // The custom watchlist shows up in --list, with AAPL confirmed buyable.
    let list = stdout(&sb.run(&["--list", "--offline"]));
    let aapl = list.lines().find(|l| l.starts_with("AAPL")).expect(&list);
    assert!(aapl.contains("Apple"));
    assert!(aapl.contains("Tech"));
    assert!(aapl.contains("Buyable"));
    assert_eq!(
        list.lines()
            .filter(|l| l.contains("Buyable")
                || l.contains("Likely")
                || l.contains("Unavailable")
                || l.contains("Unknown")
                || l.contains("Sell-only"))
            .count(),
        14
    );

    let custom = stdout(&sb.run(&["--list", "--offline", "--category", "Tech"]));
    assert!(custom.contains("AAPL"));
    assert!(!custom.contains("XLE "));

    let out = sb.run(&["--remove", "XLE"]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("Removed XLE"));
    let list = stdout(&sb.run(&["--list", "--offline"]));
    assert!(!list.lines().any(|l| l.starts_with("XLE")));

    let missing = sb.run(&["--remove", "NOPE"]);
    assert!(!missing.status.success());
}

#[test]
fn custom_config_flag_is_honored() {
    let sb = Sandbox::new();
    let custom = sb.root.join("custom.toml");
    let path = custom.to_str().unwrap();
    assert!(
        sb.run(&["--config", path, "--init-config"])
            .status
            .success()
    );
    assert!(custom.exists());
    assert!(!sb.config().exists());
    let out = stdout(&sb.run(&["--config", path, "--config-path"]));
    assert!(out.contains(path));
}

#[test]
fn cache_stats_reports_seeded_rows_without_creating_missing_db() {
    let sb = Sandbox::new();
    let empty = stdout(&sb.run(&["--cache-stats"]));
    assert!(empty.contains("not created yet"), "{empty}");
    assert!(!sb.cache().exists());

    seed_cache(&sb.cache());
    let stats = stdout(&sb.run(&["--cache-stats"]));
    assert!(stats.contains(&sb.cache().display().to_string()));
    let row = |name: &str| {
        stats
            .lines()
            .find(|l| l.trim_start().starts_with(name))
            .unwrap_or_else(|| panic!("{name} missing in {stats}"))
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_string()
    };
    assert_eq!(row("quotes"), "2");
    assert_eq!(row("price_history"), "2");
    assert_eq!(row("macro_series"), "0");
    assert!(stats.contains("schema version 2"));

    let disabled = stdout(&sb.run(&["--cache-stats", "--no-cache"]));
    assert!(disabled.contains("Cache disabled"));
}

#[test]
fn startup_hydration_shows_cached_values_and_no_cache_disables_it() {
    let sb = Sandbox::new();
    seed_cache(&sb.cache());
    assert!(
        sb.run(&["--add", "AAPL", "--name", "Apple"])
            .status
            .success()
    );

    let cached = stdout(&sb.run(&["--list", "--offline"]));
    let us10y = cached.lines().find(|l| l.starts_with("US10Y")).unwrap();
    assert!(
        us10y.contains("$4.56") && us10y.contains("+0.25%"),
        "{cached}"
    );
    let aapl = cached.lines().find(|l| l.starts_with("AAPL")).unwrap();
    assert!(aapl.contains("$250.50"), "{cached}");

    let fresh = stdout(&sb.run(&["--list", "--offline", "--no-cache"]));
    let aapl = fresh.lines().find(|l| l.starts_with("AAPL")).unwrap();
    assert!(!aapl.contains("$250.50"), "{fresh}");
    let us10y = fresh.lines().find(|l| l.starts_with("US10Y")).unwrap();
    assert!(!us10y.contains("$4.56"), "{fresh}");
}

#[test]
fn cache_path_from_config_is_used() {
    let sb = Sandbox::new();
    let db = sb.root.join("elsewhere.db");
    std::fs::create_dir_all(sb.config().parent().unwrap()).unwrap();
    std::fs::write(sb.config(), format!("cache_path = \"{}\"\n", db.display())).unwrap();
    seed_cache(&db);
    let stats = stdout(&sb.run(&["--cache-stats"]));
    assert!(stats.contains(&db.display().to_string()), "{stats}");
    assert!(!sb.cache().exists());
}

#[test]
fn invalid_config_is_reported() {
    let sb = Sandbox::new();
    std::fs::create_dir_all(sb.config().parent().unwrap()).unwrap();
    std::fs::write(sb.config(), "poll_secs = \"fast\"\n").unwrap();
    let out = sb.run(&["--list"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid config"));
}

#[test]
fn holdings_command_prints_cached_nport_rows_and_top_cap() {
    let sb = Sandbox::new();
    let mut cache = Cache::open(&sb.cache()).unwrap();
    let filing = tulip_trader::cache::CachedFiling {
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
                ("ExxonMobil Holdings Corp".into(), 24.0765, None),
                ("Chevron Corp".into(), 18.0866, None),
                ("ConocoPhillips".into(), 6.7397, None),
            ],
        )
        .unwrap();
    drop(cache);
    let out = sb.run(&["--holdings", "xle", "--offline"]);
    let text = stdout(&out);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("XLE  SEC EDGAR N-PORT holdings  [CACHE]"),
        "{text}"
    );
    assert!(text.contains("Filing date: 2026-11-25"), "{text}");
    assert!(text.contains("Holdings: 3"), "{text}");
    assert!(text.contains("ExxonMobil Holdings Corp"), "{text}");

    let out = sb.run(&[
        "--holdings",
        "XLE",
        "--offline",
        "--top",
        "1",
        "--cache-stats",
    ]);
    let text = stdout(&out);
    assert!(text.contains("showing top 1"), "{text}");
    assert!(!text.contains("Chevron Corp"), "{text}");
    assert!(text.contains("etf_holdings"), "{text}");

    let out = sb.run(&["--holdings", "TLT", "--offline"]);
    assert!(!out.status.success());
}

#[test]
fn ignore_unignore_and_list_ignored_through_cli() {
    let sb = Sandbox::new();
    let out = sb.run(&["--ignore", "uso"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout(&out).contains("Hid USO"), "{}", stdout(&out));
    assert!(sb.run(&["--ignore", "GLD"]).status.success());
    let listed = stdout(&sb.run(&["--list-ignored"]));
    assert_eq!(listed.trim(), "USO\nGLD");

    // Ignored tickers are hidden from --list.
    let list = stdout(&sb.run(&["--list", "--offline"]));
    assert!(!list.lines().any(|l| l.starts_with("USO")), "{list}");
    assert!(!list.lines().any(|l| l.starts_with("GLD")), "{list}");
    assert!(list.lines().any(|l| l.starts_with("XLE")), "{list}");

    let out = sb.run(&["--unignore", "USO"]);
    assert!(stdout(&out).contains("Unhid USO"), "{}", stdout(&out));
    let listed = stdout(&sb.run(&["--list-ignored"]));
    assert_eq!(listed.trim(), "GLD");
    let list = stdout(&sb.run(&["--list", "--offline"]));
    assert!(list.lines().any(|l| l.starts_with("USO")), "{list}");

    let bad = sb.run(&["--ignore", "bad ticker"]);
    assert!(!bad.status.success());
}

#[test]
fn removing_last_ticker_keeps_watchlist_empty() {
    let sb = Sandbox::new();
    assert!(sb.run(&["--custom-only"]).status.success());
    let cfg = std::fs::read_to_string(sb.config()).unwrap();
    assert!(cfg.contains("use_default_watchlist = false"), "{cfg}");
    let list = stdout(&sb.run(&["--list", "--offline"]));
    assert!(!list.lines().any(|l| l.starts_with("XLE")), "{list}");

    // Removing every built-in ticker also disables the defaults.
    let sb = Sandbox::new();
    for t in [
        "XLE", "XOM", "CVX", "USO", "GLD", "EWZ", "ILF", "EWW", "INDA", "INDY", "SHY", "TLT",
        "US10Y",
    ] {
        let out = sb.run(&["--remove", t]);
        assert!(
            out.status.success(),
            "{t}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let cfg = std::fs::read_to_string(sb.config()).unwrap();
    assert!(cfg.contains("use_default_watchlist = false"), "{cfg}");
    let list = stdout(&sb.run(&["--list", "--offline"]));
    assert!(!list.lines().any(|l| l.starts_with("XLE")), "{list}");
    assert!(sb.run(&["--add", "AAPL"]).status.success());
    let list = stdout(&sb.run(&["--list", "--offline"]));
    assert!(list.lines().any(|l| l.starts_with("AAPL")), "{list}");
    assert!(!list.lines().any(|l| l.starts_with("XLE")), "{list}");
}

#[cfg(unix)]
#[test]
fn config_writes_are_private_0600_and_dir_0700() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new();
    assert!(sb.run(&["--ignore", "USO"]).status.success());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&sb.config()), 0o600);
    assert_eq!(mode(sb.config().parent().unwrap()), 0o700);
    // Loosen, rewrite, and confirm privacy is restored.
    std::fs::set_permissions(sb.config(), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(sb.run(&["--unignore", "USO"]).status.success());
    assert_eq!(mode(&sb.config()), 0o600);
}
