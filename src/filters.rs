//! Pure filtering and calculation functions shared by the CLI and the TUI.

use crate::models::{Asset, CashAppFilterMode, Category, Date, MacroPoint};

/// Return the assets matching the category, Cash App mode, and search query.
///
/// Every whitespace-separated search term must appear in the ticker, name,
/// type, or category (case-insensitive), matching the Python demo.
pub fn filter_assets<'a>(
    assets: &'a [Asset],
    category: Option<Category>,
    cash_app: CashAppFilterMode,
    query: &str,
) -> Vec<&'a Asset> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    assets
        .iter()
        .filter(|asset| category.is_none_or(|c| asset.category == c))
        .filter(|asset| cash_app.accepts(asset.cash_app))
        .filter(|asset| {
            if terms.is_empty() {
                return true;
            }
            let text = format!(
                "{} {} {} {}",
                asset.ticker, asset.name, asset.kind, asset.category
            )
            .to_lowercase();
            terms.iter().all(|term| text.contains(term.as_str()))
        })
        .collect()
}

/// Next category in the cycle All -> Oil -> Latin America -> India -> Bonds -> All.
pub fn next_category(current: Option<Category>) -> Option<Category> {
    match current {
        None => Some(Category::ALL[0]),
        Some(category) => {
            let index = Category::ALL.iter().position(|c| *c == category)?;
            Category::ALL.get(index + 1).copied()
        }
    }
}

/// Parse a category name or alias; Ok(None) means "all".
pub fn parse_category(value: &str) -> Result<Option<Category>, String> {
    let key = value.trim().to_lowercase();
    let parsed = match key.as_str() {
        "all" => None,
        "oil" | "commodities" | "oil & commodities" => Some(Category::Oil),
        "latin" | "latam" | "latin america etfs" => Some(Category::LatinAmerica),
        "india" => Some(Category::India),
        "bonds" | "treasuries" | "us treasuries & bonds" => Some(Category::Bonds),
        _ => {
            return Err(
                "Unknown category. Use all, oil, latam, india, bonds, or a full category name."
                    .to_string(),
            );
        }
    };
    Ok(parsed)
}

/// Scale a series so its first value becomes 100.
pub fn rebase_to_100(values: &[f64]) -> Vec<f64> {
    match values.first() {
        Some(&first) if first != 0.0 => values.iter().map(|v| v / first * 100.0).collect(),
        _ => values.to_vec(),
    }
}

/// Latest monthly macro observation on or before each date (carry forward).
///
/// Dates before the first observation use the first observation.
pub fn align_macro(dates: &[Date], macro_points: &[MacroPoint]) -> Vec<f64> {
    dates
        .iter()
        .map(|day| {
            macro_points
                .iter()
                .rfind(|m| m.date <= *day)
                .or_else(|| macro_points.first())
                .map_or(f64::NAN, |m| m.value)
        })
        .collect()
}

/// Summary statistics for one series over the displayed period.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeriesStats {
    pub start: f64,
    pub end: f64,
    pub low: f64,
    pub high: f64,
    /// End minus start, in the series' own units.
    pub change: f64,
    /// Percent change from start to end.
    pub change_pct: f64,
}

pub fn series_stats(values: &[f64]) -> Option<SeriesStats> {
    let (&start, &end) = (values.first()?, values.last()?);
    let low = values.iter().copied().fold(f64::INFINITY, f64::min);
    let high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let change = end - start;
    let change_pct = if start != 0.0 {
        change / start * 100.0
    } else {
        0.0
    };
    Some(SeriesStats {
        start,
        end,
        low,
        high,
        change,
        change_pct,
    })
}

/// Percent change from the first value of a series to the value at index.
pub fn change_vs_start(values: &[f64], index: usize) -> Option<f64> {
    let &start = values.first()?;
    let &value = values.get(index)?;
    (start != 0.0).then_some((value / start - 1.0) * 100.0)
}

/// Inflation-adjusted return (Fisher equation), all inputs in percent.
///
/// real = ((1 + nominal) / (1 + inflation) - 1) * 100
pub fn real_return_pct(nominal_pct: f64, inflation_pct: f64) -> f64 {
    ((1.0 + nominal_pct / 100.0) / (1.0 + inflation_pct / 100.0) - 1.0) * 100.0
}

/// Round bounds outward to "nice" steps so axis ticks are readable numbers.
///
/// Returns (low, mid, high) where mid is halfway between low and high.
pub fn nice_bounds(low: f64, high: f64) -> (f64, f64, f64) {
    if !(low.is_finite() && high.is_finite()) {
        return (0.0, 0.5, 1.0);
    }
    let (low, high) = if (high - low).abs() < 1e-9 {
        (low - 1.0, high + 1.0)
    } else {
        (low, high)
    };
    let span = high - low;
    // Aim for roughly 4-6 intervals so the min/mid/max ticks stay close to the data.
    let raw_step = span / 6.0;
    let magnitude = 10f64.powf(raw_step.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .iter()
        .map(|m| m * magnitude)
        .find(|s| *s >= raw_step)
        .unwrap_or(10.0 * magnitude);
    let nice_low = (low / step).floor() * step;
    let mut nice_high = (high / step).ceil() * step;
    if nice_high <= nice_low {
        nice_high = nice_low + step;
    }
    // Make sure the midpoint is also a clean multiple when possible.
    let steps = ((nice_high - nice_low) / step).round() as i64;
    if steps % 2 != 0 {
        nice_high += step;
    }
    (nice_low, (nice_low + nice_high) / 2.0, nice_high)
}

/// Choose how many axis ticks to draw for a plot of the given size (5-7).
pub fn tick_target(extent: u16) -> usize {
    match extent {
        0..=6 => 5,
        7..=10 => 6,
        _ => 7,
    }
}

fn nice_step_at_least(raw: f64) -> f64 {
    let magnitude = 10f64.powf(raw.log10().floor());
    [1.0, 2.0, 2.5, 5.0, 10.0]
        .iter()
        .map(|m| m * magnitude)
        .find(|s| *s >= raw * (1.0 - 1e-9))
        .unwrap_or(10.0 * magnitude)
}

fn nice_step_below(step: f64) -> f64 {
    let magnitude = 10f64.powf(step.log10().floor());
    let candidates = [0.5, 1.0, 2.0, 2.5, 5.0].map(|m| m * magnitude);
    candidates
        .iter()
        .rev()
        .copied()
        .find(|s| *s < step * (1.0 - 1e-9))
        .unwrap_or(step / 2.0)
}

fn nice_step_above(step: f64) -> f64 {
    let magnitude = 10f64.powf(step.log10().floor());
    let candidates = [1.0, 2.0, 2.5, 5.0, 10.0, 20.0].map(|m| m * magnitude);
    candidates
        .iter()
        .copied()
        .find(|s| *s > step * (1.0 + 1e-9))
        .unwrap_or(step * 2.0)
}

fn ticks_for_step(low: f64, high: f64, step: f64) -> Vec<f64> {
    let start = (low / step).floor() * step;
    let end = (high / step).ceil() * step;
    let count = ((end - start) / step).round() as usize + 1;
    (0..count)
        .map(|i| {
            let v = start + step * i as f64;
            // Remove floating-point dust such as 0.30000000000000004.
            (v * 1e9).round() / 1e9
        })
        .collect()
}

/// Evenly spaced, nicely rounded Y-axis ticks covering the data range.
///
/// Returns between 5 and 7 ticks when possible (never more than 7), with the
/// first tick at or below `low` and the last at or above `high`.
pub fn nice_ticks(low: f64, high: f64, target: usize) -> Vec<f64> {
    let target = target.clamp(5, 7);
    if !(low.is_finite() && high.is_finite()) {
        return (0..target)
            .map(|i| i as f64 / (target - 1) as f64)
            .collect();
    }
    let (low, high) = (low.min(high), low.max(high));
    let (low, high) = if high - low < 1e-9 {
        (low - 1.0, high + 1.0)
    } else {
        (low, high)
    };
    let mut step = nice_step_at_least((high - low) / (target - 1) as f64);
    let mut ticks = ticks_for_step(low, high, step);
    // Prefer a finer step when it lands closer to the requested tick count
    // without exceeding 7 ticks.
    for _ in 0..4 {
        let finer = nice_step_below(step);
        let candidate = ticks_for_step(low, high, finer);
        let closer =
            candidate.len() <= 7 && candidate.len().abs_diff(target) < ticks.len().abs_diff(target);
        if !closer {
            break;
        }
        step = finer;
        ticks = candidate;
    }
    for _ in 0..12 {
        if ticks.len() > 7 {
            step = nice_step_above(step);
        } else if ticks.len() < 5 {
            step = nice_step_below(step);
        } else {
            break;
        }
        ticks = ticks_for_step(low, high, step);
    }
    ticks
}

/// Indices of `count` evenly spaced points across a series of length `n`,
/// always including the first and last point, without duplicates.
pub fn evenly_spaced_indices(n: usize, count: usize) -> Vec<usize> {
    if n == 0 {
        return Vec::new();
    }
    let count = count.clamp(1, n);
    if count == 1 {
        return vec![n - 1];
    }
    let mut out: Vec<usize> = Vec::with_capacity(count);
    for i in 0..count {
        let idx = (i as f64 * (n - 1) as f64 / (count - 1) as f64).round() as usize;
        if out.last() != Some(&idx) {
            out.push(idx);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample_data::{CPI_YOY, assets};

    fn tickers(list: &[&Asset]) -> Vec<&'static str> {
        list.iter().map(|a| a.ticker).collect()
    }

    #[test]
    fn all_assets_unfiltered() {
        let all = assets();
        assert_eq!(all.len(), 13);
        assert_eq!(
            filter_assets(&all, None, CashAppFilterMode::All, "").len(),
            13
        );
    }

    #[test]
    fn cash_app_buyable_only_keeps_nine_verified() {
        let all = assets();
        let got = filter_assets(&all, None, CashAppFilterMode::BuyableOnly, "");
        assert_eq!(
            tickers(&got),
            [
                "XLE", "XOM", "CVX", "USO", "GLD", "EWZ", "ILF", "SHY", "TLT"
            ]
        );
    }

    #[test]
    fn cash_app_buyable_and_likely_adds_likely() {
        let all = assets();
        let got = filter_assets(&all, None, CashAppFilterMode::BuyableAndLikely, "");
        assert_eq!(
            tickers(&got),
            [
                "XLE", "XOM", "CVX", "USO", "GLD", "EWZ", "ILF", "EWW", "INDA", "INDY", "SHY",
                "TLT",
            ]
        );
    }

    #[test]
    fn category_filter_and_combined_filters() {
        let all = assets();
        assert_eq!(
            tickers(&filter_assets(
                &all,
                Some(Category::Oil),
                CashAppFilterMode::All,
                ""
            )),
            ["XLE", "XOM", "CVX", "USO", "GLD"]
        );
        assert_eq!(
            tickers(&filter_assets(
                &all,
                Some(Category::Bonds),
                CashAppFilterMode::BuyableOnly,
                ""
            )),
            ["SHY", "TLT"]
        );
        assert_eq!(
            tickers(&filter_assets(
                &all,
                Some(Category::LatinAmerica),
                CashAppFilterMode::All,
                ""
            )),
            ["EWZ", "ILF", "EWW"]
        );
    }

    #[test]
    fn search_matches_all_terms_case_insensitively() {
        let all = assets();
        assert_eq!(
            tickers(&filter_assets(
                &all,
                None,
                CashAppFilterMode::All,
                "TREASURY"
            )),
            ["SHY", "TLT", "US10Y"]
        );
        assert_eq!(
            tickers(&filter_assets(
                &all,
                None,
                CashAppFilterMode::All,
                "ishares india"
            )),
            ["INDA", "INDY"]
        );
        assert!(filter_assets(&all, None, CashAppFilterMode::All, "zzz").is_empty());
    }

    #[test]
    fn category_cycle_wraps() {
        let mut c = None;
        let mut seen = vec![];
        for _ in 0..5 {
            c = next_category(c);
            seen.push(c);
        }
        assert_eq!(
            seen,
            [
                Some(Category::Oil),
                Some(Category::LatinAmerica),
                Some(Category::India),
                Some(Category::Bonds),
                None
            ]
        );
    }

    #[test]
    fn cash_app_mode_cycle_wraps() {
        let m = CashAppFilterMode::All;
        assert_eq!(m.next(), CashAppFilterMode::BuyableOnly);
        assert_eq!(m.next().next(), CashAppFilterMode::BuyableAndLikely);
        assert_eq!(m.next().next().next(), CashAppFilterMode::All);
    }

    #[test]
    fn parse_category_aliases() {
        assert_eq!(parse_category("all"), Ok(None));
        assert_eq!(parse_category("Oil"), Ok(Some(Category::Oil)));
        assert_eq!(parse_category("latam"), Ok(Some(Category::LatinAmerica)));
        assert_eq!(
            parse_category("US Treasuries & Bonds"),
            Ok(Some(Category::Bonds))
        );
        assert!(parse_category("crypto").is_err());
    }

    #[test]
    fn rebase_starts_at_100() {
        let r = rebase_to_100(&[50.0, 55.0, 45.0]);
        assert_eq!(r[0], 100.0);
        assert!((r[1] - 110.0).abs() < 1e-9);
        assert!((r[2] - 90.0).abs() < 1e-9);
        assert!(rebase_to_100(&[]).is_empty());
    }

    #[test]
    fn stats_cover_start_end_min_max_change() {
        let s = series_stats(&[10.0, 12.0, 8.0, 11.0]).unwrap();
        assert_eq!((s.start, s.end, s.low, s.high), (10.0, 11.0, 8.0, 12.0));
        assert!((s.change - 1.0).abs() < 1e-9);
        assert!((s.change_pct - 10.0).abs() < 1e-9);
        assert!(series_stats(&[]).is_none());
    }

    #[test]
    fn xle_example_stats_match_python_data() {
        let all = assets();
        let xle = all.iter().find(|a| a.ticker == "XLE").unwrap();
        let s = series_stats(&xle.closes()).unwrap();
        assert_eq!(s.start, 89.6);
        assert_eq!(s.end, 92.48);
        assert_eq!(s.low, 79.44);
        assert_eq!(s.high, 101.76);
        assert!((s.change_pct - 3.214).abs() < 0.01);
    }

    #[test]
    fn change_vs_start_uses_first_point() {
        assert!((change_vs_start(&[100.0, 110.0], 1).unwrap() - 10.0).abs() < 1e-9);
        assert!(change_vs_start(&[100.0], 3).is_none());
    }

    #[test]
    fn real_return_uses_fisher_equation() {
        // 10% nominal with 4% inflation -> about 5.77% real.
        assert!((real_return_pct(10.0, 4.0) - 5.7692).abs() < 1e-3);
        assert!((real_return_pct(0.0, 0.0)).abs() < 1e-12);
        assert!(real_return_pct(2.0, 3.3) < 0.0);
    }

    #[test]
    fn macro_alignment_carries_monthly_values_forward() {
        let all = assets();
        let dates = all[0].dates();
        let aligned = align_macro(&dates, CPI_YOY);
        assert_eq!(aligned.len(), dates.len());
        assert_eq!(aligned[0], 2.8); // 2025-12-30 -> Dec 2025 reading
        assert_eq!(*aligned.last().unwrap(), 3.3); // 2026-12-29 -> Dec 2026 reading
        // 2026-01-06 picks up the Jan 1 reading (2.8); Aug readings are 3.3.
        let aug = dates
            .iter()
            .position(|d| d.month == 8 && d.year == 2026)
            .unwrap();
        assert_eq!(aligned[aug], 3.3);
    }

    #[test]
    fn nice_bounds_produce_round_ticks() {
        let (lo, mid, hi) = nice_bounds(79.44, 101.76);
        assert!(lo <= 79.44 && hi >= 101.76);
        assert!((mid - (lo + hi) / 2.0).abs() < 1e-9);
        for v in [lo, mid, hi] {
            assert!(
                (v * 2.0 - (v * 2.0).round()).abs() < 1e-9,
                "{v} not a half-step"
            );
        }
        let (lo, _, hi) = nice_bounds(5.0, 5.0);
        assert!(lo < 5.0 && hi > 5.0);
    }
}

#[cfg(test)]
mod tick_tests {
    use super::*;

    fn assert_nice(ticks: &[f64], low: f64, high: f64) {
        assert!((5..=7).contains(&ticks.len()), "{ticks:?}");
        assert!(
            ticks[0] <= low && *ticks.last().unwrap() >= high,
            "{ticks:?}"
        );
        let step = ticks[1] - ticks[0];
        for w in ticks.windows(2) {
            assert!(w[1] > w[0], "not increasing {ticks:?}");
            assert!((w[1] - w[0] - step).abs() < 1e-6, "uneven {ticks:?}");
        }
    }

    #[test]
    fn xle_price_ticks_are_dense_and_round() {
        let t = nice_ticks(79.44, 101.76, 7);
        assert_nice(&t, 79.44, 101.76);
        assert_eq!(t, vec![75.0, 80.0, 85.0, 90.0, 95.0, 100.0, 105.0]);
    }

    #[test]
    fn overlay_index_ticks_are_dense() {
        assert_nice(&nice_ticks(86.0, 118.0, 7), 86.0, 118.0);
        assert_nice(&nice_ticks(2.8, 3.3, 6), 2.8, 3.3);
        assert_nice(&nice_ticks(4.9, 5.1, 5), 4.9, 5.1);
    }

    #[test]
    fn flat_and_invalid_ranges_still_give_ticks() {
        assert_nice(&nice_ticks(5.0, 5.0, 6), 4.0, 6.0);
        assert_eq!(nice_ticks(f64::NAN, 1.0, 5).len(), 5);
    }

    #[test]
    fn tick_target_depends_on_extent() {
        assert_eq!(tick_target(5), 5);
        assert_eq!(tick_target(8), 6);
        assert_eq!(tick_target(60), 7);
    }

    #[test]
    fn x_indices_are_even_unique_and_span_series() {
        let idx = evenly_spaced_indices(53, 7);
        assert_eq!(idx.len(), 7);
        assert_eq!(idx[0], 0);
        assert_eq!(*idx.last().unwrap(), 52);
        assert!(idx.windows(2).all(|w| w[1] > w[0]));
        assert_eq!(evenly_spaced_indices(4, 7), vec![0, 1, 2, 3]);
        assert!(evenly_spaced_indices(0, 7).is_empty());
    }
}
