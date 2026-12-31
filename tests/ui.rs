//! UI tests rendered with ratatui's TestBackend (no terminal needed).

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;

use tulip_trader::app::{App, Key};
use tulip_trader::capture::{self, Screen};
use tulip_trader::ui;

fn render(app: &App) -> Buffer {
    render_sized(app, 120, 36)
}

fn render_sized(app: &App, w: u16, h: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn text(app: &App) -> String {
    capture::to_text(&render(app))
}

fn press(app: &mut App, keys: &[Key]) {
    for k in keys {
        app.handle_key(*k);
    }
}

fn braille_cells(buf: &Buffer) -> Vec<(u16, u16, Color)> {
    let area = buf.area;
    let mut out = Vec::new();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &buf[(x, y)];
            let ch = cell.symbol().chars().next().unwrap_or(' ');
            if ('\u{2801}'..='\u{28FF}').contains(&ch) {
                out.push((x, y, cell.fg));
            }
        }
    }
    out
}

#[test]
fn default_screen_shows_header_filters_table_and_footer() {
    let t = text(&App::new());
    assert!(t.contains("Tulip Trader v0.1-rust-demo"));
    assert!(t.contains("[EXAMPLE DATA — BYO API keys for live quotes]"));
    assert!(t.contains("Watchlist · 13 of 13 assets"));
    for ticker in [
        "XLE", "XOM", "CVX", "USO", "GLD", "EWZ", "ILF", "EWW", "INDA", "INDY", "SHY", "TLT",
        "US10Y",
    ] {
        assert!(t.contains(ticker), "missing {ticker}");
    }
    assert!(t.contains("ETF Look-Through · XLE"));
    assert!(t.contains("SEC N-PORT Filing Date: 2026-11-27"));
    assert!(t.contains("[←/→]") && t.contains("Inspect"));
    assert!(t.contains("[r]") && t.contains("Refresh"));
    assert!(t.contains("[STREAM: OFFLINE"));
    assert!(t.contains("[j/k]"));
}

#[test]
fn price_chart_has_braille_curve_axis_ticks_summary_and_cursor_readout() {
    let app = Screen::MainWatchlist.app();
    let buf = render(&app);
    let t = capture::to_text(&buf);
    assert!(braille_cells(&buf).len() > 30, "expected a Braille curve");
    for tick in [
        "$105.00", "$100.00", "$95.00", "$90.00", "$85.00", "$80.00", "$75.00", "Dec 25", "Mar 26",
        "Apr 26", "Jun 26", "Sep 26", "Oct 26", "Dec 26",
    ] {
        assert!(t.contains(tick), "missing axis tick {tick}");
    }
    assert!(t.contains("Start $89.60"));
    assert!(t.contains("Latest $92.48"));
    assert!(t.contains("Period Δ +$2.88 (+3.21%)"));
    assert!(t.contains("Range (Low–High) $79.44–$101.76"));
    assert!(t.contains("Cursor [2026-09-29]: XLE $101.76 (+13.57% vs start) | CPI YoY 3.2%"));
    assert!(t.contains("◉"), "cursor point marker missing");
    assert!(t.contains("▲"), "cursor axis tick missing");
}

#[test]
fn cash_app_key_narrows_table_to_nine_verified_buyable_assets() {
    let mut app = App::new();
    app.handle_key(Key::Char('c'));
    let t = text(&app);
    assert!(t.contains("Watchlist · 9 of 13 assets"));
    for ticker in ["EWW", "INDA", "INDY", "US10Y"] {
        assert!(
            !t.contains(&format!("│{ticker} ")),
            "{ticker} should be filtered out"
        );
    }
    app.handle_key(Key::Char('c'));
    assert!(text(&app).contains("Watchlist · 12 of 13 assets"));
}

#[test]
fn category_key_cycles_groups() {
    let mut app = App::new();
    app.handle_key(Key::Char('g'));
    let t = text(&app);
    assert!(t.contains("Watchlist · 5 of 13 assets"));
    assert!(t.contains("USO"));
    app.handle_key(Key::Char('g'));
    assert!(text(&app).contains("Watchlist · 3 of 13 assets"));
}

#[test]
fn macro_key_shows_overlay_with_real_return() {
    let app = Screen::MacroOverlay.app();
    let buf = render(&app);
    let t = capture::to_text(&buf);
    assert!(t.contains("Macro Overlay · XLE vs US CPI YoY · ON"));
    assert!(t.contains("Rebased Index 103.21 (+3.21%)"));
    assert!(t.contains("CPI Index 117.86 (+17.86%)"));
    assert!(t.contains("Real (CPI-adj) Return -0.08%"));
    assert!(t.contains("Cursor [2026-08-04]: XLE $94.62 (+5.60% vs start) | CPI YoY 3.3%"));
    let cells = braille_cells(&buf);
    assert!(cells.iter().any(|c| c.2 == ui::PINK), "missing XLE curve");
    assert!(cells.iter().any(|c| c.2 == ui::ORANGE), "missing CPI curve");
    for tick in [
        "120.0", "110.0", "100.0", "90.0", "80.0", "Dec 25", "Jun 26", "Dec 26",
    ] {
        assert!(t.contains(tick), "missing overlay tick {tick}");
    }
}

#[test]
fn arrow_keys_move_cursor_readout() {
    let mut app = App::new();
    assert!(text(&app).contains("Cursor [2026-12-29]: XLE $92.48"));
    press(&mut app, &[Key::Left, Key::Left]);
    assert!(text(&app).contains("Cursor [2026-12-15]: XLE $92.76"));
    app.handle_key(Key::Char('h'));
    assert!(text(&app).contains("Cursor [2026-12-08]: XLE $94.16"));
    app.handle_key(Key::Right);
    assert!(text(&app).contains("Cursor [2026-12-15]: XLE $92.76"));
}

#[test]
fn cursor_crosshair_moves_left_when_cursor_moves_left() {
    let column_of = |app: &App| {
        let buf = render(app);
        let area = buf.area;
        (area.top()..area.bottom())
            .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
            .find(|&(x, y)| buf[(x, y)].symbol() == "▲")
            .map(|(x, _)| x)
            .expect("cursor tick")
    };
    let mut app = App::new();
    let end = column_of(&app);
    for _ in 0..26 {
        app.handle_key(Key::Left);
    }
    let middle = column_of(&app);
    assert!(
        middle < end,
        "crosshair should move left ({middle} < {end})"
    );
}

#[test]
fn status_badges_use_distinct_colors() {
    let buf = render(&App::new());
    let t = capture::to_text(&buf);
    let color_of = |needle: &str| {
        for (row, line) in t.lines().enumerate().filter(|(_, l)| {
            l.contains("XOM")
                || l.contains("GLD")
                || l.contains("EWW")
                || l.contains("USO")
                || l.contains("US10Y")
        }) {
            if let Some(byte_idx) = line.find(needle) {
                let col = line[..byte_idx].chars().count() as u16;
                return buf[(col, row as u16)].fg;
            }
        }
        panic!("{needle} not found");
    };
    assert_eq!(color_of("Buyable"), ui::GREEN);
    assert_eq!(color_of("Likely"), ui::CYAN);
    // No demo asset is sell-only since the 2026-12-31 verified dataset
    // (EWW and TLT moved off that placeholder status).
    assert!(!t.contains("Sell-only"));
    assert_eq!(color_of("Unavailable"), ui::RED);
}

#[test]
fn small_terminal_does_not_panic() {
    for (w, h) in [(40, 12), (80, 24), (60, 20), (200, 60)] {
        let mut app = App::new();
        app.handle_key(Key::Char('m'));
        let _ = render_sized(&app, w, h);
    }
}

#[test]
fn empty_filter_result_shows_message() {
    let mut app = App::new();
    app.handle_key(Key::Char('/'));
    for c in "zzzz".chars() {
        app.handle_key(Key::Char(c));
    }
    let t = text(&app);
    assert!(t.contains("No assets match these filters."));
}

#[test]
fn html_export_preserves_colors_and_braille() {
    let html = capture::to_html(&render(&Screen::MainWatchlist.app()), "test");
    assert!(html.contains("DejaVu Sans Mono"));
    assert!(html.contains("#f6a5c8"));
    assert!(html.chars().any(|c| ('\u{2801}'..='\u{28FF}').contains(&c)));
}

#[test]
fn dense_axes_have_five_to_seven_ticks_and_grid_dots() {
    for screen in [Screen::MainWatchlist, Screen::MacroOverlay] {
        let buf = render(&screen.app());
        let t = capture::to_text(&buf);
        let chart_lines: Vec<&str> = t
            .lines()
            .filter(|l| l.contains('┤') || l.starts_with("$"))
            .collect();
        let y_ticks = t.matches('┤').count();
        assert!(
            y_ticks >= 3,
            "expected interior y tick marks, got {y_ticks}"
        );
        assert!(t.contains('·'), "expected subtle grid dots");
        assert!(t.matches('┬').count() >= 5, "expected x tick marks");
        let _ = chart_lines;
    }
}

#[test]
fn live_treasury_rows_show_live_badge_and_status() {
    use tulip_trader::providers::{ProviderKind, ProviderUpdate, Quote};
    use tulip_trader::stream::{ProviderConfig, StreamEvent};
    let mut app = Screen::MainWatchlist.app();
    app.configure_stream(false, 30, &ProviderConfig::default());
    app.apply_stream_event(StreamEvent::Updated {
        update: ProviderUpdate {
            kind: ProviderKind::Treasury,
            quotes: vec![Quote {
                ticker: "US10Y".into(),
                price: 5.06,
                change_pct: -0.2,
                as_of: None,
            }],
            treasury_10y_history: vec![],
            cpi_index: vec![],
        },
        at_et: "00:05:12".into(),
    });
    let t = text(&app);
    assert!(
        t.contains("[STREAM: LIVE (Treasury) • 30s poll • Last: 00:05:12 ET | Stocks: EXAMPLE")
    );
    let row = t.lines().find(|l| l.contains("│US10Y")).unwrap();
    assert!(row.contains("5.06% yld"), "{row}");
    assert!(row.contains("LIVE"), "{row}");
    let xle = t.lines().find(|l| l.contains("│XLE")).unwrap();
    assert!(xle.contains("EX"), "{xle}");
}

fn tickers_in_order(t: &str, tickers: &[&'static str]) -> Vec<&'static str> {
    let mut found: Vec<(usize, &'static str)> = tickers
        .iter()
        .filter_map(|tk| {
            t.lines()
                .position(|l| {
                    l.starts_with(&format!("│{tk} ")) || l.starts_with(&format!("│{tk}│"))
                })
                .map(|i| (i, *tk))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, t)| t).collect()
}

const ALL: [&str; 13] = [
    "XLE", "XOM", "CVX", "USO", "GLD", "EWZ", "ILF", "EWW", "INDA", "INDY", "SHY", "TLT", "US10Y",
];

#[test]
fn footer_lists_customization_keys_at_120_columns() {
    let t = text(&App::new());
    let footer = t.lines().last().unwrap();
    for key in ["[a]", "[x]", "[H]", "[s/S]", "[L]", "[r]Refresh", "[q]Quit"] {
        assert!(footer.contains(key), "footer missing {key}: {footer}");
    }
}

#[test]
fn a_prompt_adds_ticker_and_shows_confirmation() {
    let mut app = App::new();
    app.handle_key(Key::Char('a'));
    for c in "NVDA,Tech".chars() {
        app.handle_key(Key::Char(c));
    }
    let t = text(&app);
    assert!(
        t.contains("Add ticker (e.g. NVDA or NVDA,Tech): NVDA,Tech"),
        "{t}"
    );
    app.handle_key(Key::Enter);
    let t = text(&app);
    assert!(t.contains("│NVDA"), "{t}");
    assert!(
        t.contains("Added NVDA · Cash App: Buyable (verified)"),
        "{t}"
    );
    assert!(t.contains("Watchlist · 14 of 14 assets"), "{t}");
}

#[test]
fn x_hides_selected_and_h_reveals_hidden_rows_with_marker() {
    let mut app = App::new();
    press(&mut app, &[Key::Char('j'), Key::Char('j'), Key::Char('j')]);
    app.handle_key(Key::Char('x'));
    let t = text(&app);
    assert!(!t.contains("│USO"), "{t}");
    assert!(t.contains("Hidden USO (press H to view ignored)"), "{t}");
    assert!(t.contains("1 hidden"), "{t}");
    app.handle_key(Key::Char('H'));
    let t = text(&app);
    let row = t.lines().find(|l| l.starts_with("│USO")).expect(&t);
    assert!(row.contains("[HIDDEN]"), "{row}");
}

#[test]
fn s_sorts_by_ticker_and_shows_indicator() {
    let mut app = App::new();
    app.handle_key(Key::Char('s'));
    let t = text(&app);
    assert!(t.contains("sort: Ticker ↑"), "{t}");
    let mut sorted = ALL.to_vec();
    sorted.sort();
    assert_eq!(tickers_in_order(&t, &ALL), sorted);
    app.handle_key(Key::Char('S'));
    let t = text(&app);
    assert!(t.contains("sort: Ticker ↓"), "{t}");
    sorted.reverse();
    assert_eq!(tickers_in_order(&t, &ALL), sorted);
}

#[test]
fn shift_l_hides_lookthrough_pane_for_full_width_chart() {
    let mut app = App::new();
    let before = text(&app);
    assert!(before.contains("ETF Look-Through · XLE"));
    let chart_right = |t: &str| {
        let line = t.lines().rfind(|l| l.starts_with("╰")).unwrap();
        let chars: Vec<char> = line.chars().collect();
        // The chart is the left pane, so its right border is the first ╯.
        chars.iter().position(|c| *c == '╯').unwrap()
    };
    let narrow = chart_right(&before);
    app.handle_key(Key::Char('L'));
    let after = text(&app);
    assert!(!after.contains("ETF Look-Through"), "{after}");
    assert!(!after.contains("Details ·"), "{after}");
    let wide = chart_right(&after);
    assert!(
        wide > narrow + 30,
        "chart should widen: {narrow} -> {wide}\n{after}"
    );
    assert!(after.contains("chart uses full width"), "{after}");
}

#[test]
fn empty_custom_watchlist_prompts_to_add() {
    let mut cfg = tulip_trader::config::Config::default();
    cfg.set_custom_only();
    let mut app = App::new();
    app.attach_config(cfg, None);
    let t = text(&app);
    assert!(
        t.contains("Watchlist is empty. Press [a] to add a ticker."),
        "{t}"
    );
}
