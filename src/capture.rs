//! Headless rendering of demo screens and export of the TestBackend buffer
//! to plain text, JSON, and styled HTML for screenshot conversion.

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use crate::app::{App, Key};

/// The three demo states captured for review.
#[derive(Debug, Clone, Copy)]
pub enum Screen {
    MainWatchlist,
    CashAppFilter,
    MacroOverlay,
}

impl Screen {
    pub const ALL: [Screen; 3] = [Self::MainWatchlist, Self::CashAppFilter, Self::MacroOverlay];

    pub const fn file_stem(self) -> &'static str {
        match self {
            Self::MainWatchlist => "01_main_watchlist",
            Self::CashAppFilter => "02_cash_app_filter",
            Self::MacroOverlay => "03_macro_overlay",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::MainWatchlist => "Tulip Trader v0.1-rust-demo",
            Self::CashAppFilter => "Tulip Trader v0.1-rust-demo — Cash App: Buyable Only",
            Self::MacroOverlay => "Tulip Trader v0.1-rust-demo — Macro Overlay",
        }
    }

    /// Build the app state for this screen by replaying key presses.
    pub fn app(self) -> App {
        let mut app = App::new();
        let keys: &[Key] = match self {
            // Cursor on the 52-week peak, 2026-09-29 (13 weeks back from the end).
            Self::MainWatchlist => &[
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
            ],
            Self::CashAppFilter => &[Key::Char('c')],
            // Buyable-only list, overlay on, cursor on the August 2026 reading.
            Self::MacroOverlay => &[
                Key::Char('c'),
                Key::Char('m'),
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
                Key::Left,
            ],
        };
        for key in keys {
            app.handle_key(*key);
        }
        app
    }
}

fn color_css(color: Color, default: &str) -> String {
    let rgb = |r: u8, g: u8, b: u8| format!("#{r:02x}{g:02x}{b:02x}");
    match color {
        Color::Reset => default.to_string(),
        Color::Rgb(r, g, b) => rgb(r, g, b),
        Color::Black => rgb(0x1c, 0x1c, 0x1c),
        Color::Red => rgb(0xcc, 0x55, 0x55),
        Color::Green => rgb(0x55, 0xcc, 0x77),
        Color::Yellow => rgb(0xdd, 0xbb, 0x55),
        Color::Blue => rgb(0x55, 0x77, 0xcc),
        Color::Magenta => rgb(0xcc, 0x66, 0xcc),
        Color::Cyan => rgb(0x55, 0xcc, 0xcc),
        Color::Gray => rgb(0xcc, 0xcc, 0xcc),
        Color::DarkGray => rgb(0x77, 0x77, 0x77),
        Color::White => rgb(0xff, 0xff, 0xff),
        Color::Indexed(i) => format!("#{:02x}{:02x}{:02x}", i, i, i),
        _ => default.to_string(),
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Plain-text rendering, one line per terminal row.
pub fn to_text(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = String::new();
    for y in area.top()..area.bottom() {
        let mut line = String::new();
        for x in area.left()..area.right() {
            line.push_str(buf[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// JSON cell dump: rows of [symbol, fg, bg, modifiers].
pub fn to_json(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = format!(
        "{{\"width\":{},\"height\":{},\"rows\":[\n",
        area.width, area.height
    );
    for y in area.top()..area.bottom() {
        let mut cells = Vec::new();
        for x in area.left()..area.right() {
            let c = &buf[(x, y)];
            let sym = c.symbol().replace('\\', "\\\\").replace('"', "\\\"");
            cells.push(format!(
                "[\"{sym}\",\"{}\",\"{}\",\"{:?}\"]",
                color_css(c.fg, "#e6eaf2"),
                color_css(c.bg, "#10131c"),
                c.modifier
            ));
        }
        out.push('[');
        out.push_str(&cells.join(","));
        out.push(']');
        if y + 1 < area.bottom() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("]}\n");
    out
}

/// Styled HTML rendering with a fixed monospace grid (DejaVu Sans Mono).
pub fn to_html(buf: &Buffer, title: &str) -> String {
    let area = buf.area;
    let mut body = String::new();
    for y in area.top()..area.bottom() {
        body.push_str("<div class=\"row\">");
        let mut x = area.left();
        while x < area.right() {
            let cell = &buf[(x, y)];
            let style_key = |c: &ratatui::buffer::Cell| (c.fg, c.bg, c.modifier);
            let key = style_key(cell);
            let mut text = String::new();
            let mut width = 0;
            while x < area.right() && style_key(&buf[(x, y)]) == key {
                text.push_str(buf[(x, y)].symbol());
                width += 1;
                x += 1;
            }
            let (fg, bg, modifier) = key;
            let mut style = format!(
                "color:{};background:{};width:calc(var(--cw) * {width})",
                color_css(fg, "#e6eaf2"),
                color_css(bg, "#10131c")
            );
            if modifier.contains(Modifier::BOLD) {
                style.push_str(";font-weight:700");
            }
            if modifier.contains(Modifier::DIM) {
                style.push_str(";opacity:0.6");
            }
            if modifier.contains(Modifier::ITALIC) {
                style.push_str(";font-style:italic");
            }
            if modifier.contains(Modifier::UNDERLINED) {
                style.push_str(";text-decoration:underline");
            }
            body.push_str(&format!("<span style=\"{style}\">{}</span>", escape(&text)));
        }
        body.push_str("</div>\n");
    }

    format!(
        r#"<!doctype html>
<html><head><meta charset="utf-8"><title>{title}</title>
<style>
@font-face {{ font-family: "DejaVu Sans Mono"; src: url("file:///usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"); font-weight: 400; }}
@font-face {{ font-family: "DejaVu Sans Mono"; src: url("file:///usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf"); font-weight: 700; }}
:root {{ --cw: 9.64px; --ch: 20px; }}
html, body {{ margin: 0; padding: 0; background: #10131c; }}
.row {{ height: var(--ch); line-height: var(--ch); white-space: pre; font-size: 16px; }}
.row span {{ display: inline-block; height: var(--ch); overflow: visible; vertical-align: top; }}
#term {{ font-family: "DejaVu Sans Mono", monospace; background: #10131c; color: #e6eaf2;
  width: calc(var(--cw) * {w}); }}
</style></head>
<body><div id="term">
{body}</div></body></html>
"#,
        title = escape(title),
        w = area.width,
    )
}
