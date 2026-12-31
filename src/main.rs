//! Command-line entry point for the Tulip Trader Rust prototype.

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use tulip_trader::app::{App, Key};
use tulip_trader::cache::{self, Cache};
use tulip_trader::capture::{self, Screen};
use tulip_trader::config::{self, Config, EnvVars};
use tulip_trader::filters::parse_category;
use tulip_trader::models::{CashAppFilterMode, Category};
use tulip_trader::providers::edgar::{
    self, EdgarClient, EdgarEndpoints, HoldingsEvent, fetch_fund_map, fetch_lookthrough,
};
use tulip_trader::providers::treasury::TreasuryProvider;
use tulip_trader::providers::{MarketDataProvider, ProviderKind, UreqClient};
use tulip_trader::stream::{self, ProviderConfig, StreamHandle};
use tulip_trader::ui::{self, money};

const HELP: &str = "Tulip Trader Rust demo.

Rows are synthetic EXAMPLE DATA unless marked LIVE. The keyless U.S. Treasury
yield curve makes the US10Y row live; stocks/ETFs need FINNHUB_API_KEY or
MASSIVE_API_KEY, and live CPI needs FRED_API_KEY.

Usage: tulip-trader [OPTIONS]

Options:
  --list                     Print a plain table instead of opening the TUI
  --cash-app [MODE]          buyable (default when flag is used) or likely
  --category NAME            all, oil, latam, india, bonds, a full name, or a custom category
  --search TEXT              Search ticker, name, type, or category
  --poll-secs N              Live polling interval in seconds (default 30, minimum 5)
  --offline                  Disable all network calls (cached data is still shown)
  --live-check               Poll the keyless U.S. Treasury yield curve once and print it

Configuration:
  --config PATH              Use a custom config file (default:
                             $XDG_CONFIG_HOME/tulip-trader/config.toml or
                             ~/.config/tulip-trader/config.toml; TULIP_CONFIG also works)
  --init-config              Write a commented starter config.toml
  --force                    Allow --init-config to overwrite an existing file
  --add TICKER               Add a ticker to the config watchlist (creates the config)
  --name NAME                Display name for --add
  --type TYPE                stock, etf, or bond (for --add)
  --category NAME            With --add: category for the new ticker; otherwise
                             filter: all, oil, latam, india, bonds, or a full name
  --remove TICKER            Remove a ticker from the config watchlist
  --config-path              Print the resolved config and cache paths

Cache:
  --no-cache                 Do not read or write the SQLite cache
  --cache-stats              Print cache path, size, and row counts per table

SEC EDGAR N-PORT holdings (keyless):
  --holdings TICKER          Print the full SEC N-PORT holdings of an ETF
                             (cached copy if present, otherwise fetched live)
  --top N                    With --holdings: show only the N largest holdings
  --refresh-holdings         With --holdings: refetch from SEC EDGAR even if cached
  --dump-screenshots DIR     Render the demo screens headlessly into DIR
                             (writes .txt, .html, and .json cell dumps; polls
                             live Treasury data unless --offline is given)
  --size WxH                 Terminal size for --dump-screenshots (default 120x36)
  -h, --help                 Show this help

Keys: j/k asset, Left/Right inspect point, c Cash App, g category,
      m macro overlay, / search, r refresh now, q quit
      a add ticker, x hide/restore ticker, H show hidden, s/S sort, L look-through pane

Local watchlist customization (saved only to your config.toml):
  --ignore TICKER            Hide a ticker from the watchlist
  --unignore TICKER          Show a previously hidden ticker again
  --list-ignored             Print hidden tickers
  --custom-only              Keep an empty watchlist empty instead of showing
                             the built-in example assets
";

struct Options {
    list: bool,
    cash_app: CashAppFilterMode,
    category: Option<Category>,
    search: String,
    dump: Option<PathBuf>,
    size: (u16, u16),
    poll_secs: Option<u64>,
    offline: bool,
    live_check: bool,
    config: Option<PathBuf>,
    init_config: bool,
    force: bool,
    add: Option<String>,
    name: Option<String>,
    asset_type: Option<String>,
    category_name: Option<String>,
    remove: Option<String>,
    config_path: bool,
    no_cache: bool,
    cache_stats: bool,
    holdings: Option<String>,
    top: Option<usize>,
    refresh_holdings: bool,
    ignore: Option<String>,
    unignore: Option<String>,
    list_ignored: bool,
    custom_only: bool,
    cash_app_set: bool,
    category_set: bool,
}

/// Loaded configuration and resolved paths.
struct Runtime {
    config_path: PathBuf,
    config_found: bool,
    config: Config,
    cache_path: PathBuf,
    env: EnvVars,
    poll_secs: u64,
}

impl Runtime {
    fn providers(&self) -> ProviderConfig {
        self.config.provider_config(&self.env)
    }

    fn open_cache(&self, no_cache: bool) -> Option<Cache> {
        if no_cache {
            return None;
        }
        match Cache::open(&self.cache_path) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("warning: cache unavailable ({e}); continuing without cache");
                None
            }
        }
    }
}

fn load_runtime(opts: &Options) -> Result<Runtime, String> {
    let env = EnvVars::from_process();
    let (config_path, _) = config::resolve_config_path(opts.config.as_deref(), &env);
    let (config, config_found) = Config::load(&config_path).map_err(|e| e.to_string())?;
    let cache_path = config.cache_path(&env);
    let poll_secs = opts
        .poll_secs
        .or(config.poll_secs)
        .map_or(stream::DEFAULT_POLL_SECS, stream::clamp_poll_secs);
    Ok(Runtime {
        config_path,
        config_found,
        config,
        cache_path,
        env,
        poll_secs,
    })
}

fn parse_args() -> Result<Option<Options>, String> {
    let mut opts = Options {
        list: false,
        cash_app: CashAppFilterMode::All,
        category: None,
        search: String::new(),
        dump: None,
        size: (120, 36),
        poll_secs: None,
        offline: false,
        live_check: false,
        config: None,
        init_config: false,
        force: false,
        add: None,
        name: None,
        asset_type: None,
        category_name: None,
        remove: None,
        config_path: false,
        no_cache: false,
        cache_stats: false,
        holdings: None,
        top: None,
        refresh_holdings: false,
        ignore: None,
        unignore: None,
        list_ignored: false,
        custom_only: false,
        cash_app_set: false,
        category_set: false,
    };
    let mut args = std::env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "--list" => opts.list = true,
            "--offline" => opts.offline = true,
            "--live-check" => opts.live_check = true,
            "--poll-secs" => {
                let value = args.next().ok_or("--poll-secs needs a number")?;
                let secs: u64 = value
                    .parse()
                    .map_err(|_| "--poll-secs must be a whole number of seconds")?;
                opts.poll_secs = Some(stream::clamp_poll_secs(secs));
            }
            "--cash-app" => {
                opts.cash_app_set = true;
                let mode = match args.peek().map(String::as_str) {
                    Some("likely") => {
                        args.next();
                        CashAppFilterMode::BuyableAndLikely
                    }
                    Some("buyable") => {
                        args.next();
                        CashAppFilterMode::BuyableOnly
                    }
                    Some("all") => {
                        args.next();
                        CashAppFilterMode::All
                    }
                    _ => CashAppFilterMode::BuyableOnly,
                };
                opts.cash_app = mode;
            }
            "--category" => {
                opts.category_set = true;
                let value = args.next().ok_or("--category needs a value")?;
                opts.category_name = Some(value);
            }
            "--config" => {
                opts.config = Some(PathBuf::from(args.next().ok_or("--config needs a path")?));
            }
            "--init-config" => opts.init_config = true,
            "--force" => opts.force = true,
            "--add" => opts.add = Some(args.next().ok_or("--add needs a ticker")?),
            "--name" => opts.name = Some(args.next().ok_or("--name needs a value")?),
            "--type" => opts.asset_type = Some(args.next().ok_or("--type needs a value")?),
            "--remove" => opts.remove = Some(args.next().ok_or("--remove needs a ticker")?),
            "--ignore" => opts.ignore = Some(args.next().ok_or("--ignore needs a ticker")?),
            "--unignore" => {
                opts.unignore = Some(args.next().ok_or("--unignore needs a ticker")?);
            }
            "--list-ignored" => opts.list_ignored = true,
            "--custom-only" => opts.custom_only = true,
            "--config-path" => opts.config_path = true,
            "--no-cache" => opts.no_cache = true,
            "--cache-stats" => opts.cache_stats = true,
            "--holdings" => {
                opts.holdings = Some(args.next().ok_or("--holdings needs a ticker")?);
            }
            "--top" => {
                let value = args.next().ok_or("--top needs a number")?;
                opts.top = Some(value.parse().map_err(|_| "--top must be a whole number")?);
            }
            "--refresh-holdings" => opts.refresh_holdings = true,
            "--search" => opts.search = args.next().ok_or("--search needs a value")?,
            "--dump-screenshots" => {
                opts.dump = Some(PathBuf::from(
                    args.next().ok_or("--dump-screenshots needs a directory")?,
                ));
            }
            "--size" => {
                let value = args.next().ok_or("--size needs WxH")?;
                let (w, h) = value
                    .split_once('x')
                    .ok_or("--size must look like 120x36")?;
                opts.size = (
                    w.parse().map_err(|_| "bad width")?,
                    h.parse().map_err(|_| "bad height")?,
                );
            }
            other => return Err(format!("Unknown argument: {other}")),
        }
    }
    Ok(Some(opts))
}

/// Build the app from local config: watchlist, ignored tickers, saved view,
/// and the config path used to persist TUI customization.
fn configured_app(opts: &Options, rt: &Runtime) -> App {
    let mut app = App::new();
    app.attach_config(rt.config.clone(), Some(rt.config_path.clone()));
    app.category = opts.category;
    app.cash_app = opts.cash_app;
    app.query = opts.search.clone();
    app.apply_view_defaults(opts.category_set, opts.cash_app_set);
    app
}

fn stock_tickers(app: &App) -> Vec<String> {
    app.assets
        .iter()
        .filter(|a| a.kind != tulip_trader::models::AssetType::Bond)
        .map(|a| a.ticker.to_string())
        .collect()
}

fn print_list(opts: &Options, app: &App) {
    // Applies category, Cash App, and search filters, hides ignored tickers,
    // and uses the saved sort order.
    let visible = app.visible();
    println!("Tulip Trader v0.1-rust-demo   {}", ui::EXAMPLE_LABEL);
    println!(
        "{:<7} {:<22} {:<6} {:<22} {:>11} {:>8}  {:<12} Verified",
        "Ticker", "Name", "Type", "Category", "Price", "1D %", "Cash App"
    );
    for a in &visible {
        println!(
            "{:<7} {:<22} {:<6} {:<22} {:>11} {:>8}  {:<12} {}",
            a.ticker,
            a.name,
            a.kind.label(),
            a.category.label(),
            money(app.display_value(a).0),
            format!("{:+.2}%", app.display_value(a).1),
            a.cash_app.label(),
            a.verified.map_or("-".to_string(), |d| d.iso()),
        );
    }
    println!(
        "{} assets | Category: {} | Cash App: {}",
        visible.len(),
        opts.category.map_or("All", Category::label),
        opts.cash_app.label()
    );
}

fn map_key(code: KeyCode) -> Option<Key> {
    Some(match code {
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Esc,
        KeyCode::Backspace => Key::Backspace,
        _ => return None,
    })
}

fn drain_stream(app: &mut App, handle: &StreamHandle, mut cache: Option<&mut Cache>) {
    loop {
        match handle.rx.try_recv() {
            Ok(event) => {
                if let (Some(c), tulip_trader::stream::StreamEvent::Updated { update, .. }) =
                    (cache.as_deref_mut(), &event)
                {
                    app.persist_update(c, update);
                }
                app.apply_stream_event(event);
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => break,
        }
    }
}

fn run_tui(opts: &Options, rt: &Runtime, mut cache: Option<Cache>) -> io::Result<()> {
    let mut app = configured_app(opts, rt);
    if let Some(c) = &cache {
        app.hydrate_from_cache(c);
        app.hydrate_holdings_from_cache(c);
    }
    let config = rt.providers();
    app.configure_stream(opts.offline, rt.poll_secs, &config);
    let handle =
        (!opts.offline).then(|| stream::spawn_live(&config, stock_tickers(&app), rt.poll_secs));
    // Background SEC EDGAR N-PORT look-through: only ETFs without cached holdings.
    let holdings_handle = (!opts.offline).then(|| {
        edgar::spawn_holdings_worker(rt.config.sec_user_agent(&rt.env), EdgarEndpoints::default())
    });
    if let Some(h) = &holdings_handle {
        let missing = app.etfs_missing_holdings();
        app.mark_holdings_pending(&missing);
        h.fetch(missing);
    }

    let mut terminal = ratatui::init();
    let result = loop {
        if let Some(h) = &handle {
            drain_stream(&mut app, h, cache.as_mut());
        }
        if let Some(h) = &holdings_handle {
            drain_holdings(&mut app, h, cache.as_mut());
        }
        if let Err(e) = terminal.draw(|frame| ui::draw(frame, &app)) {
            break Err(e);
        }
        // Wake up regularly so background stream updates are drawn promptly.
        match event::poll(Duration::from_millis(200)) {
            Ok(true) => match event::read() {
                Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('c')
                    {
                        break Ok(());
                    }
                    if let Some(k) = map_key(key.code) {
                        app.handle_key(k);
                    }
                    if app.take_refresh_request()
                        && let Some(h) = &handle
                    {
                        h.refresh_now();
                    }
                    if app.take_holdings_refresh_request()
                        && let Some(h) = &holdings_handle
                    {
                        // Refresh the selected ETF's holdings, or every ETF if
                        // the selection is not an ETF.
                        let targets = match app.selected_asset() {
                            Some(a) if app.etf_tickers().iter().any(|t| t == a.ticker) => {
                                vec![a.ticker.to_string()]
                            }
                            _ => app.etf_tickers(),
                        };
                        app.mark_holdings_pending(&targets);
                        h.fetch(targets);
                    }
                    if app.should_quit {
                        break Ok(());
                    }
                }
                Ok(_) => {}
                Err(e) => break Err(e),
            },
            Ok(false) => {}
            Err(e) => break Err(e),
        }
    };
    ratatui::restore();
    if let Some(h) = handle {
        h.stop();
    }
    if let Some(h) = holdings_handle {
        h.stop();
    }
    result
}

fn drain_holdings(app: &mut App, handle: &edgar::HoldingsHandle, mut cache: Option<&mut Cache>) {
    while let Ok(event) = handle.rx.try_recv() {
        if let (Some(c), HoldingsEvent::Loaded(l)) = (cache.as_deref_mut(), &event) {
            app.persist_lookthrough(c, l);
        }
        app.apply_holdings_event(event);
    }
}

/// --holdings TICKER: print full SEC N-PORT holdings.
fn holdings_command(opts: &Options, rt: &Runtime, ticker: &str) -> ExitCode {
    let ticker = ticker.trim().to_ascii_uppercase();
    let mut cache = rt.open_cache(opts.no_cache);
    let mut rows: Vec<(String, f64)> = Vec::new();
    let mut filing_date = None;
    let mut report_date = None;
    let mut series = None;
    let mut source = "";

    if !opts.refresh_holdings
        && let Some(c) = &cache
        && let Ok(Some(cached)) = c.latest_lookthrough(&ticker)
        && !cached.holdings.is_empty()
    {
        filing_date = cached.filing.filing_date;
        report_date = cached.filing.report_date;
        series = cached.filing.series_id;
        rows = cached
            .holdings
            .into_iter()
            .map(|h| (h.holding_name, h.weight_pct))
            .collect();
        source = "CACHE";
    }

    if rows.is_empty() {
        if opts.offline {
            eprintln!("error: no cached SEC N-PORT holdings for {ticker} and --offline is set");
            return ExitCode::FAILURE;
        }
        let ua = rt.config.sec_user_agent(&rt.env);
        let mut client = EdgarClient::new(&ua);
        let endpoints = EdgarEndpoints::default();
        let fetched = fetch_fund_map(&mut client, &endpoints)
            .and_then(|map| fetch_lookthrough(&mut client, &endpoints, &map, &ticker));
        match fetched {
            Ok(l) => {
                if let Some(c) = cache.as_mut() {
                    let filing = cache::CachedFiling {
                        filing_date: Some(l.filing_date),
                        series_id: Some(l.series_id.clone()),
                        series_name: l.series_name.clone(),
                        accession: Some(l.accession.clone()),
                        report_date: l.report_date,
                    };
                    let stored: Vec<(String, f64, Option<f64>)> = l
                        .holdings
                        .iter()
                        .map(|h| (h.name.clone(), h.weight_pct, h.value_usd))
                        .collect();
                    if let Err(e) = c.store_lookthrough(&ticker, &filing, &stored) {
                        eprintln!("warning: could not cache holdings: {e}");
                    }
                }
                filing_date = Some(l.filing_date);
                report_date = l.report_date;
                series = Some(l.series_id.clone());
                rows = l
                    .holdings
                    .iter()
                    .map(|h| (h.name.clone(), h.weight_pct))
                    .collect();
                source = "LIVE";
            }
            Err(e) => {
                eprintln!("error: SEC EDGAR N-PORT lookup for {ticker} failed: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    let total = rows.len();
    println!("{ticker}  SEC EDGAR N-PORT holdings  [{source}]");
    println!(
        "Filing date: {}{}",
        filing_date.map_or("-".to_string(), |d| d.iso()),
        series.map_or(String::new(), |x| format!("   Series: {x}"))
    );
    if let Some(r) = report_date {
        println!("Portfolio as of (reporting period): {}", r.iso());
    }
    let shown = opts.top.map_or(total, |n| n.min(total));
    if shown < total {
        println!("Holdings: {total} (showing top {shown})");
    } else {
        println!("Holdings: {total}");
    }
    let name_width = rows
        .iter()
        .take(shown)
        .map(|(n, _)| n.chars().count())
        .max()
        .unwrap_or(7)
        .clamp(7, 60);
    println!(
        "{:>4}  {:<name_width$}  {:>9}",
        "Rank", "Holding", "Weight %"
    );
    for (i, (name, weight)) in rows.iter().take(shown).enumerate() {
        let weight_text = format!("{weight:.4}");
        println!("{:>4}  {:<name_width$}  {:>9}", i + 1, name, weight_text);
    }
    let sum: f64 = rows.iter().map(|(_, w)| w).sum();
    println!("Total weight: {sum:.2}%");
    ExitCode::SUCCESS
}

/// Poll live providers in the background and wait briefly for the first results.
fn collect_live(
    app: &mut App,
    poll_secs: u64,
    wait: Duration,
    config: ProviderConfig,
    mut cache: Option<&mut Cache>,
) {
    app.configure_stream(false, poll_secs, &config);
    let handle = stream::spawn_live(&config, stock_tickers(app), poll_secs);
    let expected =
        1 + usize::from(config.stock_kind().is_some()) + usize::from(config.fred_key.is_some());
    let deadline = Instant::now() + wait;
    let mut seen = 0;
    while seen < expected && Instant::now() < deadline {
        match handle
            .rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(event) => {
                seen += 1;
                if let (Some(c), tulip_trader::stream::StreamEvent::Updated { update, .. }) =
                    (cache.as_deref_mut(), &event)
                {
                    app.persist_update(c, update);
                }
                app.apply_stream_event(event);
            }
            Err(_) => break,
        }
    }
    drain_stream(app, &handle, cache);
    handle.stop();
}

fn dump_screenshots(
    dir: &PathBuf,
    (width, height): (u16, u16),
    opts: &Options,
    rt: &Runtime,
    mut cache: Option<Cache>,
) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut live = configured_app(opts, rt);
    if let Some(c) = &cache {
        live.hydrate_from_cache(c);
        live.hydrate_holdings_from_cache(c);
    }
    if opts.offline {
        live.configure_stream(true, rt.poll_secs, &ProviderConfig::default());
    } else {
        collect_live(
            &mut live,
            rt.poll_secs,
            Duration::from_secs(15),
            rt.providers(),
            cache.as_mut(),
        );
        println!("{}", live.stream_status_text());
    }
    for screen in Screen::ALL {
        let mut app = screen.app();
        // Carry the live stream state into each demo screen.
        let replay = app.clone();
        app = live.clone();
        app.category = replay.category;
        app.cash_app = replay.cash_app;
        app.macro_overlay = replay.macro_overlay;
        app.restore_view_from(&replay);

        let stem_name = match screen {
            Screen::MainWatchlist => "01_dense_axes_live_stream",
            Screen::MacroOverlay => "02_macro_overlay_dense_axes",
            Screen::CashAppFilter => "02_cash_app_filter",
        };
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| ui::draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let stem = dir.join(stem_name);
        std::fs::write(stem.with_extension("txt"), capture::to_text(buffer))?;
        std::fs::write(
            stem.with_extension("html"),
            capture::to_html(buffer, screen.title()),
        )?;
        std::fs::write(stem.with_extension("json"), capture::to_json(buffer))?;
        println!("wrote {}.{{txt,html,json}}", stem.display());
    }
    Ok(())
}

fn live_check(mut cache: Option<Cache>) -> ExitCode {
    let year = stream::eastern_now().0.year;
    let mut provider = TreasuryProvider::new(year);
    let started = Instant::now();
    match provider.poll(&UreqClient::default(), &[]) {
        Ok(update) => {
            println!("LIVE U.S. Treasury daily par yield curve (keyless)");
            let cached = cache.as_mut().map(|c| c.store_update(&update));
            for q in &update.quotes {
                println!(
                    "  {:<6} {:>6.2}%  as of {}  ({:+.2}% vs prior day)",
                    q.ticker,
                    q.price,
                    q.as_of.map_or("-".to_string(), |d| d.iso()),
                    q.change_pct
                );
            }
            if let Some((date, value)) = update.treasury_10y_history.last() {
                println!(
                    "Latest 10 Yr yield: {value:.2}% on record date {}",
                    date.iso()
                );
            }
            println!(
                "History points: {} | fetched in {:.2}s | checked at {} ET",
                update.treasury_10y_history.len(),
                started.elapsed().as_secs_f64(),
                stream::eastern_now().1
            );
            match cached {
                Some(Ok(n)) => println!(
                    "Cached {n} rows into {}",
                    cache
                        .as_ref()
                        .map_or(String::new(), |c| c.path().display().to_string())
                ),
                Some(Err(e)) => eprintln!("warning: cache write failed: {e}"),
                None => {}
            }
            let _ = ProviderKind::Treasury;
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Treasury live check failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn config_commands(opts: &Options, rt: &Runtime) -> Option<ExitCode> {
    let path = &rt.config_path;
    if opts.config_path {
        println!(
            "Config: {} ({})",
            path.display(),
            if rt.config_found {
                "found"
            } else {
                "not created yet"
            }
        );
        println!(
            "Cache:  {}{}",
            rt.cache_path.display(),
            if opts.no_cache {
                " (disabled by --no-cache)"
            } else {
                ""
            }
        );
        return Some(ExitCode::SUCCESS);
    }
    if opts.init_config {
        return Some(match config::init_config(path, opts.force) {
            Ok(()) => {
                println!("Wrote starter config to {}", path.display());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        });
    }
    if let Some(ticker) = &opts.add {
        let mut cfg = rt.config.clone();
        let result = cfg
            .add_ticker(
                ticker,
                opts.name.as_deref(),
                opts.asset_type.as_deref(),
                opts.category_name.as_deref(),
            )
            .and_then(|added| cfg.save(path).map(|()| added));
        return Some(match result {
            Ok(added) => {
                let t = config::normalize_ticker(ticker);
                println!(
                    "{} {t} in {} ({} watchlist entries)",
                    if added { "Added" } else { "Updated" },
                    path.display(),
                    cfg.watchlist.len()
                );
                if let Some(entry) = tulip_trader::cash_app::lookup(&t) {
                    println!(
                        "{t} is in the verified Cash App dataset (verified {}); it will show Buyable.",
                        entry.verified_date.iso()
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        });
    }
    if let Some(ticker) = &opts.remove {
        let mut cfg = rt.config.clone();
        if !cfg.remove_ticker(ticker) {
            eprintln!(
                "{} is not in the watchlist in {}",
                config::normalize_ticker(ticker),
                path.display()
            );
            return Some(ExitCode::FAILURE);
        }
        return Some(match cfg.save(path) {
            Ok(()) => {
                println!(
                    "Removed {} from {} ({} watchlist entries)",
                    config::normalize_ticker(ticker),
                    path.display(),
                    cfg.watchlist.len()
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        });
    }
    if opts.ignore.is_some() || opts.unignore.is_some() || opts.custom_only || opts.list_ignored {
        let mut cfg = rt.config.clone();
        let mut changed = false;
        if let Some(ticker) = &opts.ignore {
            match cfg.ignore_ticker(ticker) {
                Ok(added) => {
                    changed = true;
                    let t = config::normalize_ticker(ticker);
                    println!(
                        "{} {t}; {} ignored in {}",
                        if added { "Hid" } else { "Already hiding" },
                        cfg.ignored.len(),
                        path.display()
                    );
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    return Some(ExitCode::FAILURE);
                }
            }
        }
        if let Some(ticker) = &opts.unignore {
            let t = config::normalize_ticker(ticker);
            if cfg.unignore_ticker(&t) {
                changed = true;
                println!("Unhid {t} in {}", path.display());
            } else {
                println!("{t} was not ignored in {}", path.display());
            }
        }
        if opts.custom_only {
            cfg.set_custom_only();
            changed = true;
            println!(
                "Custom-only watchlist enabled in {} (an empty watchlist stays empty)",
                path.display()
            );
        }
        if changed && let Err(e) = cfg.save(path) {
            eprintln!("error: {e}");
            return Some(ExitCode::FAILURE);
        }
        if opts.list_ignored {
            if cfg.ignored.is_empty() {
                println!("No ignored tickers in {}", path.display());
            } else {
                for t in &cfg.ignored {
                    println!("{t}");
                }
            }
        }
        return Some(ExitCode::SUCCESS);
    }
    if opts.cache_stats && !opts.live_check && opts.holdings.is_none() {
        if opts.no_cache {
            println!("Cache disabled (--no-cache)");
            return Some(ExitCode::SUCCESS);
        }
        return Some(match cache::stats_for_path(&rt.cache_path) {
            Ok(stats) => {
                print!("{stats}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error reading cache stats: {e}");
                ExitCode::FAILURE
            }
        });
    }
    None
}

/// Resolve --category: built-in names and aliases, or a custom category name.
fn resolve_category_filter(opts: &mut Options) {
    let Some(name) = opts.category_name.clone() else {
        return;
    };
    if opts.add.is_some() {
        return;
    }
    opts.category = match parse_category(&name) {
        Ok(c) => c,
        Err(_) => Some(config::category_from_name(&name)),
    };
}

fn main() -> ExitCode {
    let mut opts = match parse_args() {
        Ok(Some(opts)) => opts,
        Ok(None) => return ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    resolve_category_filter(&mut opts);
    let rt = match load_runtime(&opts) {
        Ok(rt) => rt,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(2);
        }
    };

    if let Some(code) = config_commands(&opts, &rt) {
        return code;
    }

    if let Some(ticker) = opts.holdings.clone() {
        let code = holdings_command(&opts, &rt, &ticker);
        if opts.cache_stats && !opts.no_cache {
            match cache::stats_for_path(&rt.cache_path) {
                Ok(stats) => print!("{stats}"),
                Err(e) => eprintln!("error reading cache stats: {e}"),
            }
        }
        return code;
    }

    if opts.live_check {
        if opts.offline {
            eprintln!("--live-check cannot be combined with --offline");
            return ExitCode::from(2);
        }
        let code = live_check(rt.open_cache(opts.no_cache));
        if opts.cache_stats && !opts.no_cache {
            match cache::stats_for_path(&rt.cache_path) {
                Ok(stats) => print!("{stats}"),
                Err(e) => eprintln!("error reading cache stats: {e}"),
            }
        }
        return code;
    }

    if let Some(dir) = &opts.dump {
        let cache = rt.open_cache(opts.no_cache);
        return match dump_screenshots(dir, opts.size, &opts, &rt, cache) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error writing screenshots: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if opts.list || !io::stdout().is_terminal() {
        let mut app = configured_app(&opts, &rt);
        if let Some(c) = rt.open_cache(opts.no_cache) {
            app.hydrate_from_cache(&c);
        }
        print_list(&opts, &app);
        let _ = io::stdout().flush();
        return ExitCode::SUCCESS;
    }

    let cache = rt.open_cache(opts.no_cache);
    match run_tui(&opts, &rt, cache) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("terminal error: {e}");
            ExitCode::FAILURE
        }
    }
}
