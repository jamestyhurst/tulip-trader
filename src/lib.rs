//! Tulip Trader — Rust terminal prototype library.
//!
//! The default prices, ETF holdings, filing dates, and macro readings are
//! synthetic EXAMPLE DATA; configured providers supply market data by polling.
//! Cash App statuses from `data/cash_app_verified.json` were verified in-app;
//! other Cash App statuses are example classifications.

pub mod app;
pub mod cache;
pub mod capture;
pub mod cash_app;
pub mod config;
pub mod filters;
pub mod models;
pub mod providers;
pub mod sample_data;
pub mod stream;
pub mod ui;
