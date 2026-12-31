# Tulip Trader

An open-source, multi-asset terminal tracker for stocks, ETFs, bonds, and commodities, built in Rust with [ratatui](https://ratatui.rs). This is the initial v1 scaffold.

**Data:** Stocks and ETFs use synthetic example data unless you configure your own API key. Even with a key, only the latest stock/ETF quotes are updated; their chart histories and the ETF holdings remain synthetic.

## Features

- Multi-asset watchlist grouped and filtered by category, with text search.
- High-precision Braille charts with 5–7 axis ticks, exact value summaries, and an interactive cursor for inspecting individual points.
- Macro CPI overlay that rebases the selected asset and inflation to a common index.
- ETF look-through panel showing example holdings.
- Non-blocking background polling with backoff on errors: keyless U.S. Treasury yields plus pluggable Finnhub, Massive, and FRED providers.
- Cash App filter backed by 130 manually verified securities in [`data/cash_app_verified.json`](data/cash_app_verified.json): 128 resolved tickers and 2 ambiguous fund names awaiting ticker confirmation.

This initial watchlist contains 13 assets. The persistent SQLite cache, live SEC N-PORT holdings, and native packaging are tracked in [GitHub issues](https://github.com/jamestyhurst/tulip-trader/issues).

## Quickstart

Requires Rust stable (edition 2024).

```bash
cargo run                         # Open the terminal UI
cargo run -- --list               # Print a plain table (example data)
cargo run -- --poll-secs 60       # Set polling interval (default 30 s, minimum 5 s)
cargo run -- --live-check         # Fetch and print U.S. Treasury yields once
cargo run -- --offline            # Disable all network calls
cargo run -- --help               # Show all options
```

| Key | Action |
|---|---|
| `j` / `k` | Move between assets |
| `←` / `→` | Inspect a chart point |
| `c` | Toggle Cash App filter |
| `g` | Change category |
| `m` | Toggle macro CPI overlay |
| `/` | Search |
| `r` | Refresh now |
| `q` | Quit |

## Market data

U.S. Treasury data works without a key. For other data, bring your own API keys:

| Environment variable | Data |
|---|---|
| `FINNHUB_API_KEY` | Real-time stock and ETF quotes (preferred when set) |
| `MASSIVE_API_KEY` | Previous-day stock and ETF closes (used if Finnhub is not set) |
| `FRED_API_KEY` | US CPI for the macro overlay |

Export the variables in your shell before running; do not commit keys to the repository.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

[GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-or-later`).
