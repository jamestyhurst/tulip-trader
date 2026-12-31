//! Ratatui rendering for the Tulip Trader terminal UI.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Axis, Block, BorderType, Cell, Chart, Dataset, GraphType, Paragraph, Row, Table, TableState,
};

use crate::app::{App, RowSource};
use crate::filters::{
    align_macro, change_vs_start, evenly_spaced_indices, nice_ticks, real_return_pct,
    rebase_to_100, series_stats, tick_target,
};
use crate::models::{Asset, AssetType, CashAppFilterMode, CashAppStatus};

pub const BG: Color = Color::Rgb(0x10, 0x13, 0x1c);
pub const SURFACE: Color = Color::Rgb(0x17, 0x1c, 0x28);
pub const HEADER_BG: Color = Color::Rgb(0x29, 0x20, 0x33);
pub const PANEL: Color = Color::Rgb(0x25, 0x2d, 0x3d);
pub const SELECTED_BG: Color = Color::Rgb(0x30, 0x39, 0x4f);
pub const STRIPE: Color = Color::Rgb(0x15, 0x1a, 0x25);
pub const BORDER: Color = Color::Rgb(0x41, 0x4c, 0x61);
pub const PINK: Color = Color::Rgb(0xf6, 0xa5, 0xc8);
pub const ORANGE: Color = Color::Rgb(0xff, 0xd1, 0x66);
pub const TEXT: Color = Color::Rgb(0xe6, 0xea, 0xf2);
pub const MUTED: Color = Color::Rgb(0xa5, 0xaf, 0xc2);
pub const GRID_DOT: Color = Color::Rgb(0x2b, 0x34, 0x47);
pub const GRID: Color = Color::Rgb(0x52, 0x60, 0x79);
pub const GREEN: Color = Color::Rgb(0x72, 0xe6, 0xa8);
pub const CYAN: Color = Color::Rgb(0x6d, 0xd8, 0xef);
pub const RED: Color = Color::Rgb(0xf2, 0x8b, 0x91);
pub const CURSOR: Color = Color::Rgb(0x9d, 0xb4, 0xff);

pub const EXAMPLE_LABEL: &str = "[EXAMPLE DATA — BYO API keys for live quotes]";

pub fn status_color(status: CashAppStatus) -> Color {
    match status {
        CashAppStatus::ConfirmedBuyable => GREEN,
        CashAppStatus::LikelyEligible => CYAN,
        CashAppStatus::SellOnly => ORANGE,
        CashAppStatus::Unavailable => RED,
        CashAppStatus::Unknown => MUTED,
    }
}

fn change_color(value: f64) -> Color {
    if value >= 0.0 { GREEN } else { RED }
}

pub fn money(value: f64) -> String {
    let sign = if value < 0.0 { "-" } else { "" };
    let abs = value.abs();
    let whole = abs.trunc() as u64;
    let cents = (abs.fract() * 100.0).round() as u64;
    let (whole, cents) = if cents == 100 {
        (whole + 1, 0)
    } else {
        (whole, cents)
    };
    let digits = whole.to_string();
    let mut grouped = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    format!("{sign}${grouped}.{cents:02}")
}

fn signed_money(value: f64) -> String {
    if value >= 0.0 {
        format!("+{}", money(value))
    } else {
        format!("-{}", money(-value))
    }
}

fn signed_pct(value: f64) -> String {
    format!("{value:+.2}%")
}

fn base_style() -> Style {
    Style::default().fg(TEXT).bg(BG)
}

/// Draw the whole UI.
pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    frame.render_widget(Block::default().style(base_style()), area);

    let visible = app.visible();
    let search_rows = u16::from(app.searching || !app.query.is_empty());
    let prompt_rows = u16::from(app.prompt_row_visible());
    let table_rows = (visible.len().max(1) as u16) + 3; // header + borders
    let [
        header,
        stream,
        filters,
        search,
        table,
        details,
        prompt,
        footer,
    ] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Length(search_rows),
        Constraint::Length(table_rows),
        Constraint::Min(10),
        Constraint::Length(prompt_rows),
        Constraint::Length(1),
    ])
    .areas(area);

    draw_header(frame, header, app);
    draw_stream_status(frame, stream, app);
    draw_filters(frame, filters, app);
    if search_rows == 1 {
        draw_search(frame, search, app);
    }
    draw_table(frame, table, app, &visible);

    if app.show_lookthrough() {
        let [chart_area, side_area] =
            Layout::horizontal([Constraint::Min(40), Constraint::Length(44)]).areas(details);
        draw_chart_pane(frame, chart_area, app);
        draw_side_pane(frame, side_area, app);
    } else {
        draw_chart_pane(frame, details, app);
    }
    if prompt_rows == 1 {
        draw_prompt(frame, prompt, app);
    }
    draw_footer(frame, footer);
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let inner = Rect {
        x: area.x + 1,
        width: area.width.saturating_sub(2),
        ..area
    };
    let style = Style::default().bg(HEADER_BG);
    frame.render_widget(Block::default().style(style), area);
    let left = Line::from(vec![
        Span::styled("✦ ", Style::default().fg(PINK)),
        Span::styled(
            "Tulip Trader v0.1-rust-demo",
            Style::default().fg(PINK).bold(),
        ),
    ]);
    let any_live = app
        .assets
        .iter()
        .any(|a| matches!(app.row_source(a.ticker), RowSource::Live(_)));
    let any_cached = app.has_cached_rows();
    let right_text = if app.stream.offline {
        if any_cached {
            "[OFFLINE • CACHE rows are previously fetched data]"
        } else {
            EXAMPLE_LABEL
        }
    } else if any_live {
        "[LIVE rows marked LIVE • CACHE rows await refresh • others EXAMPLE]"
    } else if any_cached {
        "[CACHE rows are previously fetched data • waiting for live stream]"
    } else {
        "[EXAMPLE DATA • waiting for live stream]"
    };
    let right = Line::from(Span::styled(
        right_text,
        Style::default()
            .fg(if any_live && !app.stream.offline {
                GREEN
            } else {
                ORANGE
            })
            .bold(),
    ))
    .alignment(Alignment::Right);
    frame.render_widget(Paragraph::new(left).style(style), inner);
    frame.render_widget(Paragraph::new(right).style(style), inner);
}

fn draw_stream_status(frame: &mut Frame, area: Rect, app: &App) {
    let style = Style::default().bg(SURFACE);
    frame.render_widget(Block::default().style(style), area);
    let text = app.stream_status_text();
    let live = !app.stream.offline && !app.stream.live_sources.is_empty();
    let color = if app.stream.offline {
        MUTED
    } else if !app.stream.errors.is_empty() {
        ORANGE
    } else if live {
        GREEN
    } else {
        CYAN
    };
    frame.render_widget(
        Paragraph::new(Span::styled(text, Style::default().fg(color).bold())).style(style),
        Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(2),
            ..area
        },
    );
}

fn pill(label: &str, active: bool, active_bg: Color) -> Span<'static> {
    let text = format!(" {label} ");
    if active {
        Span::styled(text, Style::default().fg(BG).bg(active_bg).bold())
    } else {
        Span::styled(text, Style::default().fg(TEXT))
    }
}

fn draw_filters(frame: &mut Frame, area: Rect, app: &App) {
    let style = Style::default().bg(SURFACE);
    frame.render_widget(Block::default().style(style), area);
    let inner_width = area.width.saturating_sub(2);

    let mut cats = vec![
        Span::styled("Category ", Style::default().fg(MUTED).bold()),
        pill("All", app.category.is_none(), PINK),
    ];
    for category in app.categories() {
        cats.push(Span::raw("  "));
        cats.push(pill(category.label(), app.category == Some(category), PINK));
    }
    cats.push(Span::styled("   [g] cycle", Style::default().fg(GRID)));

    let mut cash = vec![Span::styled("Cash App ", Style::default().fg(MUTED).bold())];
    for mode in CashAppFilterMode::ALL {
        cash.push(pill(mode.label(), app.cash_app == mode, GREEN));
        cash.push(Span::raw(" "));
    }
    cash.push(Span::styled("  [c] cycle", Style::default().fg(GRID)));

    let hint = "Cash App statuses are examples";
    let used: usize = cash.iter().map(Span::width).sum();
    let pad = (inner_width as usize).saturating_sub(used + hint.len());
    cash.push(Span::raw(" ".repeat(pad)));
    cash.push(Span::styled(hint, Style::default().fg(MUTED)));

    let lines = vec![Line::from(cats), Line::from(cash)];
    let inner = Rect {
        x: area.x + 1,
        width: inner_width,
        ..area
    };
    frame.render_widget(Paragraph::new(lines).style(style), inner);
}

fn draw_search(frame: &mut Frame, area: Rect, app: &App) {
    let style = Style::default().bg(HEADER_BG);
    let text = if app.searching {
        format!(" Search: {}▏  [Enter] apply  [Esc] clear", app.query)
    } else {
        format!(" Search: {}  [Esc] clear", app.query)
    };
    frame.render_widget(
        Paragraph::new(text).style(style.fg(ORANGE)),
        Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(2),
            ..area
        },
    );
}

fn draw_table(frame: &mut Frame, area: Rect, app: &App, visible: &[&Asset]) {
    let hidden_note = if app.show_hidden() && app.ignored_count() > 0 {
        format!(" · {} hidden shown", app.ignored_count())
    } else if app.ignored_count() > 0 {
        format!(" · {} hidden", app.ignored_count())
    } else {
        String::new()
    };
    let title = format!(
        " Watchlist · {} of {} assets{}{} ",
        visible.len(),
        app.assets.len(),
        hidden_note,
        app.sort_indicator()
    );
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER))
        .title(Span::styled(title, Style::default().fg(TEXT).bold()))
        .style(Style::default().bg(BG));

    let header = Row::new([
        Cell::from("Ticker"),
        Cell::from("Name"),
        Cell::from("Type"),
        Cell::from("Category"),
        Cell::from(Line::from("Price / Yield").alignment(Alignment::Right)),
        Cell::from("Src"),
        Cell::from(Line::from("1D %").alignment(Alignment::Right)),
        Cell::from("Cash App"),
        Cell::from("Verified"),
    ])
    .style(Style::default().fg(TEXT).bg(PANEL).bold());

    let rows = visible.iter().enumerate().map(|(i, asset)| {
        let bg = if i % 2 == 1 { STRIPE } else { BG };
        let hidden = app.is_ignored(asset.ticker);
        let name = if hidden {
            format!("{} [HIDDEN]", asset.name)
        } else {
            asset.name.to_string()
        };
        let verified = asset.verified.map_or("—".to_string(), |d| d.iso());
        let (value, change) = app.display_value(asset);
        let value_text = if app.shows_yield(asset.ticker) {
            format!("{value:.2}% yld")
        } else {
            money(value)
        };
        let source = app.row_source(asset.ticker);
        let src_color = match source {
            RowSource::Live(_) => GREEN,
            RowSource::Cached(_) => CYAN,
            RowSource::Example => MUTED,
        };
        Row::new(vec![
            Cell::from(Span::styled(asset.ticker, Style::default().bold())),
            Cell::from(name),
            Cell::from(Span::styled(asset.kind.label(), Style::default().fg(MUTED))),
            Cell::from(asset.category.label()),
            Cell::from(Line::from(value_text).alignment(Alignment::Right)),
            Cell::from(Span::styled(
                source.badge(),
                Style::default().fg(src_color).bold(),
            )),
            Cell::from(
                Line::from(Span::styled(
                    signed_pct(change),
                    Style::default().fg(change_color(change)),
                ))
                .alignment(Alignment::Right),
            ),
            Cell::from(Span::styled(
                asset.cash_app.label(),
                Style::default().fg(status_color(asset.cash_app)).bold(),
            )),
            Cell::from(Span::styled(verified, Style::default().fg(MUTED))),
        ])
        .style(if hidden {
            Style::default()
                .fg(MUTED)
                .bg(bg)
                .add_modifier(ratatui::style::Modifier::DIM)
        } else {
            Style::default().fg(TEXT).bg(bg)
        })
    });

    let widths = [
        Constraint::Length(7),
        Constraint::Min(20),
        Constraint::Length(5),
        Constraint::Length(21),
        Constraint::Length(13),
        Constraint::Length(5),
        Constraint::Length(8),
        Constraint::Length(13),
        Constraint::Length(11),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .column_spacing(1)
        .row_highlight_style(Style::default().bg(SELECTED_BG).fg(Color::White).bold());

    let mut state = TableState::default();
    if !visible.is_empty() {
        state.select(Some(app.selected_index()));
    }
    frame.render_stateful_widget(table, area, &mut state);

    if visible.is_empty() {
        let msg_area = Rect {
            x: area.x + 2,
            y: area.y + 2,
            width: area.width.saturating_sub(4),
            height: 1,
        };
        let msg = if app.assets.is_empty() {
            "Watchlist is empty. Press [a] to add a ticker."
        } else {
            "No assets match these filters."
        };
        frame.render_widget(
            Paragraph::new(msg).style(Style::default().fg(MUTED)),
            msg_area,
        );
    }
}

/// Everything the chart pane needs, computed once from app state.
struct ChartData {
    ticker: &'static str,
    dates: Vec<crate::models::Date>,
    /// Values plotted for the asset (price, or rebased index in overlay mode).
    asset_values: Vec<f64>,
    /// Raw closes, always in dollars.
    closes: Vec<f64>,
    cpi_raw: Vec<f64>,
    cpi_index: Vec<f64>,
    overlay: bool,
    /// True when the plotted values are yields in percent.
    is_yield: bool,
    source: RowSource,
    cpi_live: bool,
    cpi_cached: bool,
    daily_change: f64,
}

impl ChartData {
    fn build(app: &App, asset: &Asset) -> Self {
        let (dates, closes, is_yield) = app.chart_history(asset);
        let cpi_raw = align_macro(&dates, app.cpi_series());
        let overlay = app.macro_overlay;
        Self {
            ticker: asset.ticker,
            dates,
            asset_values: if overlay {
                rebase_to_100(&closes)
            } else {
                closes.clone()
            },
            cpi_index: rebase_to_100(&cpi_raw),
            closes,
            cpi_raw,
            overlay,
            is_yield,
            source: app.row_source(asset.ticker),
            cpi_live: app.cpi_is_live(),
            cpi_cached: app.cpi_is_cached(),
            daily_change: app.display_value(asset).1,
        }
    }

    fn fmt_value(&self, v: f64) -> String {
        if self.is_yield {
            format!("{v:.2}%")
        } else {
            money(v)
        }
    }

    fn fmt_signed(&self, v: f64) -> String {
        if self.is_yield {
            format!("{v:+.2} pp")
        } else {
            signed_money(v)
        }
    }
}

fn draw_chart_pane(frame: &mut Frame, area: Rect, app: &App) {
    let selected = app.selected_asset();
    let overlay = app.macro_overlay;
    let title = match (overlay, selected) {
        (true, Some(a)) => format!(" Macro Overlay · {} vs US CPI YoY · ON ", a.ticker),
        (false, Some(a)) => format!(
            " Price History · 52 weeks · {} · Braille precision ",
            a.ticker
        ),
        (_, None) => " Price History ".to_string(),
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if overlay {
            Color::Rgb(0xa8, 0x8b, 0x45)
        } else {
            BORDER
        }))
        .title(Span::styled(title, Style::default().fg(TEXT).bold()))
        .style(Style::default().bg(SURFACE));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(asset) = selected else {
        frame.render_widget(
            Paragraph::new("No assets match these filters.")
                .style(Style::default().fg(MUTED).bg(SURFACE)),
            inner,
        );
        return;
    };
    let data = ChartData::build(app, asset);
    let cursor = app.cursor_index();
    if data.dates.is_empty() {
        let (value, _) = app.display_value(asset);
        let mut lines = vec![Line::from(Span::styled(
            "No price history yet for this ticker.",
            Style::default().fg(MUTED),
        ))];
        if value != 0.0 {
            lines.push(Line::from(label(&format!(
                "Latest quote: {}",
                money(value)
            ))));
        } else {
            lines.push(Line::from(label(
                "History and quotes appear once a data provider or the local cache has data.",
            )));
        }
        frame.render_widget(
            Paragraph::new(lines).style(Style::default().fg(MUTED).bg(SURFACE)),
            Rect {
                x: inner.x + 1,
                width: inner.width.saturating_sub(2),
                ..inner
            },
        );
        return;
    }

    let [
        legend_area,
        summary_area,
        summary2_area,
        cursor_area,
        chart_area,
    ] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(4),
    ])
    .areas(inner);

    let surface = Style::default().bg(SURFACE);
    frame.render_widget(
        Paragraph::new(legend_line(&data, asset)).style(surface),
        legend_area,
    );
    let [summary_top, summary_bottom] = summary_lines(&data);
    frame.render_widget(Paragraph::new(summary_top).style(surface), summary_area);
    frame.render_widget(Paragraph::new(summary_bottom).style(surface), summary2_area);
    frame.render_widget(
        Paragraph::new(cursor_line(&data, cursor)).style(surface),
        cursor_area,
    );

    render_chart(frame.buffer_mut(), chart_area, &data, cursor);
}

fn legend_line(data: &ChartData, asset: &Asset) -> Line<'static> {
    let mut spans = vec![Span::styled("● ", Style::default().fg(PINK))];
    if data.overlay {
        let last = data.asset_values.last().copied().unwrap_or(100.0);
        spans.push(Span::styled(
            format!("{} index {last:.2}", data.ticker),
            Style::default().fg(PINK).bold(),
        ));
        let cpi_last = data.cpi_index.last().copied().unwrap_or(100.0);
        spans.push(Span::styled("    ◆ ", Style::default().fg(ORANGE)));
        spans.push(Span::styled(
            format!("CPI YoY index {cpi_last:.2}"),
            Style::default().fg(ORANGE).bold(),
        ));
        spans.push(Span::styled(
            "    (rebased to 100 at start)",
            Style::default().fg(MUTED),
        ));
    } else {
        spans.push(Span::styled(
            format!("{}  ", data.ticker),
            Style::default().fg(PINK).bold(),
        ));
        let latest = data.closes.last().copied().unwrap_or(asset.price());
        spans.push(Span::styled(
            data.fmt_value(latest),
            Style::default().fg(TEXT).bold(),
        ));
        if data.is_yield {
            spans.push(Span::styled(" yield", Style::default().fg(MUTED)));
        }
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            signed_pct(data.daily_change),
            Style::default().fg(change_color(data.daily_change)),
        ));
        spans.push(Span::styled(
            if data.is_yield {
                " vs prior day"
            } else {
                " today"
            },
            Style::default().fg(MUTED),
        ));
        spans.push(Span::styled(
            format!("    [{}]", data.source.badge()),
            Style::default()
                .fg(match data.source {
                    RowSource::Example => ORANGE,
                    RowSource::Cached(_) => CYAN,
                    RowSource::Live(_) => GREEN,
                })
                .bold(),
        ));
        spans.push(Span::styled("    ┊ cursor", Style::default().fg(CURSOR)));
    }
    Line::from(spans)
}

fn label(text: &str) -> Span<'static> {
    Span::styled(text.to_string(), Style::default().fg(MUTED))
}

fn value(text: String) -> Span<'static> {
    Span::styled(text, Style::default().fg(TEXT).bold())
}

/// Exact numeric summary strip (two lines so every figure fits the chart pane).
fn summary_lines(data: &ChartData) -> [Line<'static>; 2] {
    let sep = || label("   ");
    if data.overlay {
        let asset = series_stats(&data.asset_values).unwrap_or_else(empty_stats);
        let cpi = series_stats(&data.cpi_index).unwrap_or_else(empty_stats);
        let closes = series_stats(&data.closes).unwrap_or_else(empty_stats);
        let inflation = data.cpi_raw.last().copied().unwrap_or(0.0);
        let real = real_return_pct(closes.change_pct, inflation);
        let top = Line::from(vec![
            label("Rebased Index "),
            Span::styled(
                format!("{:.2}", asset.end),
                Style::default().fg(PINK).bold(),
            ),
            label(&format!(" ({})", signed_pct(asset.change_pct))),
            sep(),
            label("CPI Index "),
            Span::styled(
                format!("{:.2}", cpi.end),
                Style::default().fg(ORANGE).bold(),
            ),
            label(&format!(" ({})", signed_pct(cpi.change_pct))),
        ]);
        let bottom = Line::from(vec![
            label("Nominal "),
            Span::styled(
                format!(
                    "{} ({})",
                    signed_money(closes.change),
                    signed_pct(closes.change_pct)
                ),
                Style::default().fg(change_color(closes.change_pct)).bold(),
            ),
            sep(),
            label(&format!("CPI YoY {inflation:.1}%")),
            sep(),
            label("Real (CPI-adj) Return "),
            Span::styled(
                signed_pct(real),
                Style::default().fg(change_color(real)).bold(),
            ),
        ]);
        [top, bottom]
    } else {
        let s = series_stats(&data.closes).unwrap_or_else(empty_stats);
        let top = Line::from(vec![
            label("Start "),
            value(data.fmt_value(s.start)),
            sep(),
            label("Latest "),
            value(data.fmt_value(s.end)),
            sep(),
            label("Period Δ "),
            Span::styled(
                format!(
                    "{} ({})",
                    data.fmt_signed(s.change),
                    signed_pct(s.change_pct)
                ),
                Style::default().fg(change_color(s.change)).bold(),
            ),
        ]);
        let bottom = Line::from(vec![
            label("Range (Low–High) "),
            value(format!(
                "{}–{}",
                data.fmt_value(s.low),
                data.fmt_value(s.high)
            )),
            sep(),
            label(&match (data.is_yield, data.source) {
                (true, _) => format!("{} daily 10Y yields, LIVE U.S. Treasury", data.closes.len()),
                (false, RowSource::Live(k)) => {
                    format!("{} closes, latest LIVE ({})", data.closes.len(), k.label())
                }
                (false, RowSource::Cached(k)) => {
                    format!(
                        "{} closes, latest CACHED ({})",
                        data.closes.len(),
                        k.label()
                    )
                }
                (false, RowSource::Example) => {
                    format!("{} weekly closes, example data", data.closes.len())
                }
            }),
        ]);
        [top, bottom]
    }
}

fn empty_stats() -> crate::filters::SeriesStats {
    crate::filters::SeriesStats {
        start: 0.0,
        end: 0.0,
        low: 0.0,
        high: 0.0,
        change: 0.0,
        change_pct: 0.0,
    }
}

/// Exact readout for the inspected point.
fn cursor_line(data: &ChartData, cursor: usize) -> Line<'static> {
    let Some(date) = data.dates.get(cursor) else {
        return Line::default();
    };
    let close = data.closes.get(cursor).copied().unwrap_or(0.0);
    let pct = change_vs_start(&data.closes, cursor).unwrap_or(0.0);
    let cpi = data.cpi_raw.get(cursor).copied().unwrap_or(f64::NAN);
    let mut spans = vec![
        Span::styled("┊ ", Style::default().fg(CURSOR)),
        Span::styled(
            format!("Cursor [{}]", date.iso()),
            Style::default().fg(CURSOR).bold(),
        ),
        Span::styled(": ", Style::default().fg(MUTED)),
        Span::styled(
            format!("{} {}", data.ticker, data.fmt_value(close)),
            Style::default().fg(PINK).bold(),
        ),
        Span::styled(
            format!(" ({} vs start)", signed_pct(pct)),
            Style::default().fg(change_color(pct)),
        ),
    ];
    spans.push(Span::styled(" | ", Style::default().fg(GRID)));
    spans.push(Span::styled(
        format!(
            "CPI YoY {cpi:.1}%{}",
            if data.cpi_cached {
                " (CACHED FRED)"
            } else if data.cpi_live {
                " (LIVE FRED)"
            } else {
                ""
            }
        ),
        Style::default().fg(ORANGE),
    ));
    Line::from(spans)
}

fn render_chart(buf: &mut Buffer, area: Rect, data: &ChartData, cursor: usize) {
    if area.width < 12 || area.height < 4 {
        return;
    }
    let n = data.dates.len();
    let asset_points: Vec<(f64, f64)> = data
        .asset_values
        .iter()
        .enumerate()
        .map(|(i, v)| (i as f64, *v))
        .collect();
    let cpi_points: Vec<(f64, f64)> = data
        .cpi_index
        .iter()
        .enumerate()
        .map(|(i, v)| (i as f64, *v))
        .collect();

    let mut all: Vec<f64> = data.asset_values.clone();
    if data.overlay {
        all.extend(data.cpi_index.iter().copied());
    }
    let low = all.iter().copied().fold(f64::INFINITY, f64::min);
    let high = all.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    // Denser axes: 5-7 nicely rounded Y ticks depending on plot height, and
    // 5-7 evenly spaced X date ticks depending on plot width.
    let y_target = tick_target(area.height.saturating_sub(1));
    let mut y_ticks = nice_ticks(low, high, y_target);
    if area.height < 7 && y_ticks.len() > 5 {
        y_ticks = nice_ticks(low, high, 5);
    }
    let y_low = y_ticks[0];
    let y_high = *y_ticks.last().unwrap_or(&1.0);

    let fmt_y = |v: f64| {
        if data.overlay {
            format!("{v:.1}")
        } else if data.is_yield {
            format!("{v:.2}%")
        } else {
            money(v)
        }
    };
    let y_labels: Vec<String> = y_ticks.iter().map(|v| fmt_y(*v)).collect();
    // "Dec 25" labels need about 8 columns each; use 7 when they fit.
    let plot_width = area.width.saturating_sub(10);
    let x_count = if plot_width >= 56 {
        7
    } else if plot_width >= 40 {
        6
    } else {
        5
    };
    let x_idx = evenly_spaced_indices(n, x_count);
    // Placeholder labels reserve the label row; exact positions are redrawn below.
    let x_labels: Vec<String> = x_idx
        .iter()
        .map(|&i| data.dates[i].month_year_short())
        .collect();

    let mut datasets = vec![
        Dataset::default()
            .name(data.ticker)
            .marker(Marker::Braille)
            .graph_type(GraphType::Line)
            .style(Style::default().fg(PINK))
            .data(&asset_points),
    ];
    if data.overlay {
        datasets.push(
            Dataset::default()
                .name("CPI YoY")
                .marker(Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(ORANGE))
                .data(&cpi_points),
        );
    }

    let axis_style = Style::default().fg(GRID);
    let chart = Chart::new(datasets)
        .style(Style::default().bg(SURFACE))
        .legend_position(None)
        .x_axis(
            Axis::default()
                .style(axis_style)
                .labels(
                    x_labels
                        .iter()
                        .cloned()
                        .map(|l| Span::styled(l, Style::default().fg(MUTED))),
                )
                .bounds([0.0, (n - 1) as f64]),
        )
        .y_axis(
            Axis::default()
                .style(axis_style)
                .labels(
                    y_labels
                        .iter()
                        .cloned()
                        .map(|l| Span::styled(l, Style::default().fg(MUTED))),
                )
                .bounds([y_low, y_high]),
        );
    ratatui::widgets::Widget::render(chart, area, buf);

    draw_axis_ticks(buf, area, data, &y_ticks, &x_idx, &y_labels, &x_labels);
    draw_cursor(buf, area, data, cursor, y_low, y_high);
}

/// Draw subtle horizontal grid dots at each Y tick, small tick marks on both
/// axes, and place the X date labels exactly under their data positions.
#[allow(clippy::too_many_arguments)]
fn draw_axis_ticks(
    buf: &mut Buffer,
    area: Rect,
    data: &ChartData,
    y_ticks: &[f64],
    x_idx: &[usize],
    y_labels: &[String],
    x_labels: &[String],
) {
    let Some((axis_x, axis_y)) = find_axis_corner(buf, area) else {
        return;
    };
    let left = axis_x + 1;
    let right = area.right().saturating_sub(2);
    let top = area.top();
    let bottom = axis_y.saturating_sub(1);
    if right < left || bottom < top {
        return;
    }
    let (y_low, y_high) = (y_ticks[0], *y_ticks.last().unwrap_or(&1.0));
    let span = (y_high - y_low).max(f64::EPSILON);

    // Horizontal reference dots at interior ticks only (skip the frame edges).
    for &t in y_ticks.iter().skip(1).take(y_ticks.len().saturating_sub(2)) {
        let frac = ((t - y_low) / span).clamp(0.0, 1.0);
        let y = bottom - (frac * f64::from(bottom - top)).round() as u16;
        for x in left..=right {
            if let Some(cell) = buf.cell_mut((x, y))
                && cell.symbol() == " "
            {
                cell.set_symbol("·").set_fg(GRID_DOT);
            }
        }
        if let Some(cell) = buf.cell_mut((axis_x, y))
            && cell.symbol() == "│"
        {
            cell.set_symbol("┤").set_fg(GRID);
        }
    }
    let _ = y_labels;

    // X axis: clear the placeholder labels, then draw ticks + labels at data positions.
    let label_y = axis_y + 1;
    if label_y >= area.bottom() {
        return;
    }
    for x in area.left()..area.right() {
        if let Some(cell) = buf.cell_mut((x, label_y)) {
            cell.set_symbol(" ");
        }
    }
    let n = data.dates.len();
    let width = right - left;
    let mut occupied: Vec<(u16, u16)> = Vec::new();
    for (k, &i) in x_idx.iter().enumerate() {
        let frac = if n > 1 {
            i as f64 / (n - 1) as f64
        } else {
            0.0
        };
        let x = left + (frac * f64::from(width)).round() as u16;
        if let Some(cell) = buf.cell_mut((x, axis_y))
            && cell.symbol() == "─"
        {
            cell.set_symbol("┬").set_fg(GRID);
        }
        let label = &x_labels[k];
        let len = label.chars().count() as u16;
        let start = if k == 0 {
            x.min(right.saturating_sub(len - 1))
        } else if k + 1 == x_idx.len() {
            (x + 1).saturating_sub(len).max(left)
        } else {
            x.saturating_sub(len / 2).max(left)
        };
        let end = start + len;
        if occupied.iter().any(|&(s, e)| start <= e && s <= end) {
            continue; // would collide with a neighbor label
        }
        occupied.push((start, end));
        for (j, ch) in label.chars().enumerate() {
            if let Some(cell) = buf.cell_mut((start + j as u16, label_y))
                && start + (j as u16) < area.right()
            {
                cell.set_symbol(&ch.to_string()).set_fg(MUTED);
            }
        }
    }
}

/// Overlay a vertical crosshair and a point marker at the cursor position.
///
/// The chart's plot rectangle is recovered from the rendered axes: the corner
/// where the y axis meets the x axis.
fn draw_cursor(
    buf: &mut Buffer,
    area: Rect,
    data: &ChartData,
    cursor: usize,
    y_low: f64,
    y_high: f64,
) {
    let Some((axis_x, axis_y)) = find_axis_corner(buf, area) else {
        return;
    };
    let left = axis_x + 1;
    let right = area.right().saturating_sub(2);
    let top = area.top();
    let bottom = axis_y.saturating_sub(1);
    if right < left || bottom < top {
        return;
    }
    let n = data.dates.len();
    let frac_x = if n > 1 {
        cursor as f64 / (n - 1) as f64
    } else {
        0.0
    };
    let x = left + (frac_x * f64::from(right - left)).round() as u16;

    for y in top..=bottom {
        let cell = &mut buf[(x, y)];
        if cell.symbol() == " " || cell.symbol() == "·" {
            cell.set_symbol("┊").set_fg(CURSOR);
        }
    }
    // Tick on the x axis under the cursor.
    if let Some(cell) = buf.cell_mut((x, axis_y)) {
        cell.set_symbol("▲").set_fg(CURSOR);
    }

    let mark = |buf: &mut Buffer, value: f64, symbol: &str, color: Color| {
        let frac_y = ((value - y_low) / (y_high - y_low)).clamp(0.0, 1.0);
        let y = bottom - (frac_y * f64::from(bottom - top)).round() as u16;
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_symbol(symbol).set_fg(color).set_bg(SURFACE);
        }
    };
    if data.overlay {
        mark(
            buf,
            data.cpi_index.get(cursor).copied().unwrap_or(0.0),
            "◆",
            ORANGE,
        );
    }
    mark(
        buf,
        data.asset_values.get(cursor).copied().unwrap_or(0.0),
        "◉",
        PINK,
    );
}

fn find_axis_corner(buf: &Buffer, area: Rect) -> Option<(u16, u16)> {
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if buf.cell((x, y)).is_some_and(|c| c.symbol() == "└") {
                return Some((x, y));
            }
        }
    }
    None
}

fn draw_side_pane(frame: &mut Frame, area: Rect, app: &App) {
    let selected = app.selected_asset();
    let title = match selected {
        Some(a)
            if !a.holdings.is_empty()
                || a.kind == AssetType::Etf
                || app.etf_holdings(a.ticker).is_some() =>
        {
            format!(" ETF Look-Through · {} ", a.ticker)
        }
        Some(a) => format!(" Details · {} ", a.ticker),
        None => " Details ".to_string(),
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER))
        .title(Span::styled(title, Style::default().fg(TEXT).bold()))
        .style(Style::default().bg(SURFACE));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let inner = Rect {
        x: inner.x + 1,
        width: inner.width.saturating_sub(2),
        ..inner
    };

    let Some(asset) = selected else {
        frame.render_widget(
            Paragraph::new("Change filters or clear the search.")
                .style(Style::default().fg(MUTED).bg(SURFACE)),
            inner,
        );
        return;
    };

    let width = inner.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    let row = |left: Span<'static>, right: Span<'static>| -> Line<'static> {
        let pad = width.saturating_sub(left.width() + right.width());
        Line::from(vec![left, Span::raw(" ".repeat(pad)), right])
    };

    let real = app.etf_holdings(asset.ticker);
    if let Some(real) = real {
        let badge_color = match real.source {
            crate::app::HoldingsSource::Live => GREEN,
            crate::app::HoldingsSource::Cached => ORANGE,
        };
        let filed = real.filing_date.iso();
        let long = format!("SEC N-PORT Filing Date: {filed}");
        let head_text = if long.chars().count() + 8 <= width {
            long
        } else {
            format!("N-PORT filed: {filed}")
        };
        let mut head = vec![label(&head_text)];
        head.push(Span::styled(
            format!(" [{}]", real.source.badge()),
            Style::default().fg(badge_color).bold(),
        ));
        lines.push(Line::from(head));
        if let Some(r) = real.report_date {
            lines.push(Line::from(label(&format!("Portfolio as of: {}", r.iso()))));
        }
        let total = real.holdings.len();
        // Header lines above plus the footer below leave this many rows.
        let used = lines.len() + 9;
        let rows = (inner.height as usize).saturating_sub(used).max(1);
        let start = app
            .holdings_scroll()
            .min(total.saturating_sub(rows.max(1)))
            .min(total.saturating_sub(1));
        let end = (start + rows).min(total);
        let first = if total == 0 { 0 } else { start + 1 };
        let long = format!("Showing {first}–{end} of {total} holdings • [ / ] scroll");
        let short = format!("{first}–{end} of {total} • [ / ] scroll");
        let showing = if long.chars().count() <= width {
            long
        } else {
            short
        };
        lines.push(Line::from(label(&showing)));
        lines.push(row(
            Span::styled("Holding", Style::default().fg(TEXT).bold()),
            Span::styled("Weight", Style::default().fg(TEXT).bold()),
        ));
        let name_width = width.saturating_sub(9);
        for h in &real.holdings[start..end] {
            let mut name = h.name.clone();
            if name.chars().count() > name_width && name_width > 1 {
                name = name.chars().take(name_width - 1).collect::<String>() + "…";
            }
            lines.push(row(
                Span::styled(name, Style::default().fg(TEXT)),
                Span::styled(format!("{:.2}%", h.weight_pct), Style::default().fg(PINK)),
            ));
        }
    } else if !asset.holdings.is_empty() || asset.kind == AssetType::Etf {
        match asset.nport_date {
            Some(d) => lines.push(Line::from(vec![
                label(&format!("SEC N-PORT Filing Date: {}", d.iso())),
                Span::styled(" [EX]", Style::default().fg(ORANGE).bold()),
            ])),
            None => lines.push(Line::from(label(asset.note))),
        }
        let status = if app.holdings_pending(asset.ticker) {
            "Fetching SEC N-PORT holdings…".to_string()
        } else if let Some(err) = app.holdings_error(asset.ticker) {
            format!("SEC N-PORT unavailable: {err}")
        } else {
            String::new()
        };
        if !status.is_empty() {
            let mut short = status;
            if short.chars().count() > width && width > 1 {
                short = short.chars().take(width - 1).collect::<String>() + "…";
            }
            lines.push(Line::from(Span::styled(short, Style::default().fg(MUTED))));
        }
        if !asset.holdings.is_empty() {
            lines.push(Line::from(Span::styled(
                "Illustrative holdings — EXAMPLE DATA",
                Style::default().fg(ORANGE),
            )));
            lines.push(row(
                Span::styled("Holding", Style::default().fg(TEXT).bold()),
                Span::styled("Weight", Style::default().fg(TEXT).bold()),
            ));
            let mut total = 0.0;
            for h in asset.holdings {
                total += h.weight;
                lines.push(row(
                    Span::styled(h.name, Style::default().fg(TEXT)),
                    Span::styled(format!("{:.1}%", h.weight), Style::default().fg(PINK)),
                ));
            }
            let other = 100.0 - total;
            if other > 0.05 {
                lines.push(row(
                    Span::styled("Other holdings", Style::default().fg(MUTED)),
                    Span::styled(format!("{other:.1}%"), Style::default().fg(MUTED)),
                ));
            }
        }
    } else {
        lines.push(Line::from(Span::styled(
            asset.name,
            Style::default().fg(TEXT).bold(),
        )));
        lines.push(Line::from(label(&format!(
            "{} · {}",
            asset.kind, asset.category
        ))));
    }

    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        "─".repeat(width),
        Style::default().fg(GRID),
    )));
    lines.push(Line::from(vec![
        label("Cash App: "),
        Span::styled(
            asset.cash_app.label(),
            Style::default().fg(status_color(asset.cash_app)).bold(),
        ),
    ]));
    let verified = asset
        .verified
        .map_or("Not checked".to_string(), |d| d.iso());
    lines.push(Line::from(label(&format!(
        "Verified: {verified} (example)"
    ))));
    let s = series_stats(&asset.closes()).unwrap_or_else(empty_stats);
    lines.push(row(
        Span::styled("52-week range", Style::default().fg(TEXT)),
        Span::styled(
            format!("{} – {}", money(s.low), money(s.high)),
            Style::default().fg(TEXT),
        ),
    ));
    lines.push(row(
        Span::styled("52-week change", Style::default().fg(TEXT)),
        Span::styled(
            signed_pct(s.change_pct),
            Style::default().fg(change_color(s.change_pct)),
        ),
    ));
    if asset.kind == AssetType::Bond {
        lines.push(Line::from(label("Price per 100 of face value.")));
    }

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(SURFACE)),
        inner,
    );
}

fn draw_prompt(frame: &mut Frame, area: Rect, app: &App) {
    let style = Style::default().bg(HEADER_BG);
    let text = if app.adding {
        format!(
            " Add ticker (e.g. NVDA or NVDA,Tech): {}▏  [Enter] add  [Esc] cancel",
            app.add_input
        )
    } else {
        format!(" {}", app.notice.as_deref().unwrap_or(""))
    };
    frame.render_widget(
        Paragraph::new(text).style(style.fg(ORANGE).bold()),
        Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(2),
            ..area
        },
    );
}

fn draw_footer(frame: &mut Frame, area: Rect) {
    let style = Style::default().bg(PANEL);
    frame.render_widget(Block::default().style(style), area);
    let keys = [
        ("[j/k]", "Move"),
        ("[←/→]", "Inspect"),
        ("[c]", "Cash"),
        ("[g]", "Cat"),
        ("[m]", "Macro"),
        ("[/]", "Find"),
        ("[a]", "Add"),
        ("[x]", "Hide"),
        ("[H]", "Hidden"),
        ("[s/S]", "Sort"),
        ("[L]", "Pane"),
        ("[r]", "Refresh"),
        ("[q]", "Quit"),
    ];
    // Pick the most spacious layout that fits: wide gaps, narrow gaps, then
    // narrow gaps without the space between each key and its label.
    let avail = area.width.saturating_sub(2) as usize;
    let base: usize = keys
        .iter()
        .map(|(k, t)| Span::raw(*k).width() + t.chars().count())
        .sum();
    let gaps = keys.len() - 1;
    let spaced = base + keys.len();
    let (gap, tight) = if spaced + 3 * gaps < avail {
        ("   ", false)
    } else if spaced + 2 * gaps < avail {
        ("  ", false)
    } else if spaced + gaps < avail {
        (" ", false)
    } else {
        (" ", true)
    };
    let mut spans = vec![Span::raw(" ")];
    for (i, (key, text)) in keys.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(gap));
        }
        spans.push(Span::styled(*key, Style::default().fg(PINK).bold()));
        let label = if tight {
            (*text).to_string()
        } else {
            format!(" {text}")
        };
        spans.push(Span::styled(label, Style::default().fg(TEXT)));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(style),
        Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(2),
            ..area
        },
    );
}
