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

The default watchlist contains 13 assets and can be customized in `config.toml`. Live results are saved to a local SQLite cache. Live SEC N-PORT holdings and native packaging are tracked in [GitHub issues](https://github.com/jamestyhurst/tulip-trader/issues).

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

## Configuration and cache

The config file lives at `$XDG_CONFIG_HOME/tulip-trader/config.toml` (or `~/.config/tulip-trader/config.toml`). Use `--config PATH` or `TULIP_CONFIG` to point somewhere else. It can set `poll_secs`, `cache_path`, `[api_keys]` (`finnhub`, `massive`, `fred`), and `[[watchlist]]` entries (`ticker`, `name`, `asset_type`, `category`, `cash_app_override`). Environment variables always override API keys in the file. If the watchlist is empty, the built-in 13 assets are used. Tickers from the verified Cash App dataset show as Buyable automatically, and custom category names appear in the category cycle.

The SQLite cache (compiled into the binary) defaults to `$XDG_CACHE_HOME/tulip-trader/cache.db` (or `~/.cache/tulip-trader/cache.db`). On startup, previously fetched quotes, the 10-year Treasury history, and CPI are restored and marked `CACHE` in the `Src` column until a fresh poll marks them `LIVE`. Cache write failures only produce a warning.

```bash
tulip-trader --init-config                 # Write a commented starter config (won't overwrite unless --force)
tulip-trader --add AAPL --name Apple --type stock --category Tech
tulip-trader --remove AAPL                 # Remove a ticker from the config watchlist
tulip-trader --config-path                 # Print the resolved config and cache paths
tulip-trader --cache-stats                 # Show cache path, size, and row counts
tulip-trader --no-cache                    # Run without reading or writing the cache
```

## Market data

U.S. Treasury data works without a key. For other data, bring your own API keys:

| Environment variable | Data |
|---|---|
| `FINNHUB_API_KEY` | Real-time stock and ETF quotes (preferred when set) |
| `MASSIVE_API_KEY` | Previous-day stock and ETF closes (used if Finnhub is not set) |
| `FRED_API_KEY` | US CPI for the macro overlay |

Export the variables in your shell before running; do not commit keys to the repository. Keys can also go in `[api_keys]` in `config.toml`, but environment variables take precedence.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

[GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-or-later`).
