//! Shared real-time market data catalog, formatting, Yahoo Finance batch poller,
//! and multi-monitor quote cache for the `stocks` desktop widget.

use chrono::{DateTime, Local};
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const MAX_SELECTED_SYMBOLS: usize = 6;
pub const DEFAULT_MARKET_SYMBOLS: &[&str] = &["^N225", "USDJPY=X", "BTC-JPY"];

const REALTIME_POLL_SECS: u64 = 15;
const BACKOFF_STEPS_SECS: &[u64] = &[15, 30, 60, 120];
const FALLBACK_5D_TTL_SECS: u64 = 300;
const SPARKLINE_MAX_POINTS: usize = 48;
const SPARK_BATCH_LIMIT: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarketCategory {
    Index,
    Forex,
    Crypto,
    Custom,
}

impl MarketCategory {
    pub const fn label_ja(self) -> &'static str {
        match self {
            Self::Index => "株式指数",
            Self::Forex => "為替相場",
            Self::Crypto => "暗号資産",
            Self::Custom => "カスタム",
        }
    }

    pub const fn short_tag(self) -> &'static str {
        match self {
            Self::Index => "指数",
            Self::Forex => "為替",
            Self::Crypto => "暗号",
            Self::Custom => "銘柄",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MarketInstrument {
    pub symbol: &'static str,
    pub category: MarketCategory,
    pub card_label: &'static str,
    pub sub_label: &'static str,
    pub chip_label: &'static str,
    pub currency_prefix: &'static str,
    pub decimals: Option<usize>,
}

pub const MARKET_INSTRUMENTS: &[MarketInstrument] = &[
    // 株式指数 (10)
    MarketInstrument {
        symbol: "^N225",
        category: MarketCategory::Index,
        card_label: "日経平均",
        sub_label: "^N225",
        chip_label: "日経平均",
        currency_prefix: "",
        decimals: None,
    },
    MarketInstrument {
        symbol: "^GSPC",
        category: MarketCategory::Index,
        card_label: "S&P 500",
        sub_label: "^GSPC",
        chip_label: "S&P 500",
        currency_prefix: "",
        decimals: None,
    },
    MarketInstrument {
        symbol: "^DJI",
        category: MarketCategory::Index,
        card_label: "NYダウ",
        sub_label: "^DJI",
        chip_label: "NYダウ",
        currency_prefix: "",
        decimals: None,
    },
    MarketInstrument {
        symbol: "^IXIC",
        category: MarketCategory::Index,
        card_label: "NASDAQ",
        sub_label: "^IXIC",
        chip_label: "NASDAQ",
        currency_prefix: "",
        decimals: None,
    },
    MarketInstrument {
        symbol: "^NDX",
        category: MarketCategory::Index,
        card_label: "NASDAQ100",
        sub_label: "^NDX",
        chip_label: "NASDAQ 100",
        currency_prefix: "",
        decimals: None,
    },
    MarketInstrument {
        symbol: "^SOX",
        category: MarketCategory::Index,
        card_label: "SOX",
        sub_label: "^SOX",
        chip_label: "SOX (半導体)",
        currency_prefix: "",
        decimals: None,
    },
    MarketInstrument {
        symbol: "^FTSE",
        category: MarketCategory::Index,
        card_label: "FTSE 100",
        sub_label: "^FTSE",
        chip_label: "FTSE 100",
        currency_prefix: "",
        decimals: None,
    },
    MarketInstrument {
        symbol: "^GDAXI",
        category: MarketCategory::Index,
        card_label: "DAX",
        sub_label: "^GDAXI",
        chip_label: "DAX (独)",
        currency_prefix: "",
        decimals: None,
    },
    MarketInstrument {
        symbol: "^HSI",
        category: MarketCategory::Index,
        card_label: "ハンセン",
        sub_label: "^HSI",
        chip_label: "香港ハンセン",
        currency_prefix: "",
        decimals: None,
    },
    MarketInstrument {
        symbol: "^VIX",
        category: MarketCategory::Index,
        card_label: "VIX",
        sub_label: "^VIX",
        chip_label: "VIX (恐怖指数)",
        currency_prefix: "",
        decimals: Some(2),
    },
    // 為替相場 (9)
    MarketInstrument {
        symbol: "USDJPY=X",
        category: MarketCategory::Forex,
        card_label: "ドル/円",
        sub_label: "USD/JPY",
        chip_label: "ドル/円 (USD/JPY)",
        currency_prefix: "",
        decimals: Some(3),
    },
    MarketInstrument {
        symbol: "EURJPY=X",
        category: MarketCategory::Forex,
        card_label: "ユーロ/円",
        sub_label: "EUR/JPY",
        chip_label: "ユーロ/円 (EUR/JPY)",
        currency_prefix: "",
        decimals: Some(3),
    },
    MarketInstrument {
        symbol: "GBPJPY=X",
        category: MarketCategory::Forex,
        card_label: "ポンド/円",
        sub_label: "GBP/JPY",
        chip_label: "ポンド/円 (GBP/JPY)",
        currency_prefix: "",
        decimals: Some(3),
    },
    MarketInstrument {
        symbol: "AUDJPY=X",
        category: MarketCategory::Forex,
        card_label: "豪ドル/円",
        sub_label: "AUD/JPY",
        chip_label: "豪ドル/円 (AUD/JPY)",
        currency_prefix: "",
        decimals: Some(3),
    },
    MarketInstrument {
        symbol: "CHFJPY=X",
        category: MarketCategory::Forex,
        card_label: "スイス/円",
        sub_label: "CHF/JPY",
        chip_label: "スイス/円 (CHF/JPY)",
        currency_prefix: "",
        decimals: Some(3),
    },
    MarketInstrument {
        symbol: "CADJPY=X",
        category: MarketCategory::Forex,
        card_label: "カナダ/円",
        sub_label: "CAD/JPY",
        chip_label: "カナダ/円 (CAD/JPY)",
        currency_prefix: "",
        decimals: Some(3),
    },
    MarketInstrument {
        symbol: "CNYJPY=X",
        category: MarketCategory::Forex,
        card_label: "人民元/円",
        sub_label: "CNY/JPY",
        chip_label: "人民元/円 (CNY/JPY)",
        currency_prefix: "",
        decimals: Some(3),
    },
    MarketInstrument {
        symbol: "EURUSD=X",
        category: MarketCategory::Forex,
        card_label: "ユーロ/ドル",
        sub_label: "EUR/USD",
        chip_label: "ユーロ/ドル (EUR/USD)",
        currency_prefix: "",
        decimals: Some(4),
    },
    MarketInstrument {
        symbol: "GBPUSD=X",
        category: MarketCategory::Forex,
        card_label: "ポンド/ドル",
        sub_label: "GBP/USD",
        chip_label: "ポンド/ドル (GBP/USD)",
        currency_prefix: "",
        decimals: Some(4),
    },
    // 暗号資産 (9)
    MarketInstrument {
        symbol: "BTC-JPY",
        category: MarketCategory::Crypto,
        card_label: "BTC/JPY",
        sub_label: "ビットコイン",
        chip_label: "BTC/JPY (ビットコイン)",
        currency_prefix: "¥",
        decimals: None,
    },
    MarketInstrument {
        symbol: "ETH-JPY",
        category: MarketCategory::Crypto,
        card_label: "ETH/JPY",
        sub_label: "イーサリアム",
        chip_label: "ETH/JPY (イーサリアム)",
        currency_prefix: "¥",
        decimals: None,
    },
    MarketInstrument {
        symbol: "XRP-JPY",
        category: MarketCategory::Crypto,
        card_label: "XRP/JPY",
        sub_label: "リップル",
        chip_label: "XRP/JPY (リップル)",
        currency_prefix: "¥",
        decimals: None,
    },
    MarketInstrument {
        symbol: "SOL-JPY",
        category: MarketCategory::Crypto,
        card_label: "SOL/JPY",
        sub_label: "ソラナ",
        chip_label: "SOL/JPY (ソラナ)",
        currency_prefix: "¥",
        decimals: None,
    },
    MarketInstrument {
        symbol: "DOGE-JPY",
        category: MarketCategory::Crypto,
        card_label: "DOGE/JPY",
        sub_label: "ドージコイン",
        chip_label: "DOGE/JPY (ドージ)",
        currency_prefix: "¥",
        decimals: None,
    },
    MarketInstrument {
        symbol: "BTC-USD",
        category: MarketCategory::Crypto,
        card_label: "BTC/USD",
        sub_label: "Bitcoin",
        chip_label: "BTC/USD (Bitcoin)",
        currency_prefix: "$",
        decimals: None,
    },
    MarketInstrument {
        symbol: "ETH-USD",
        category: MarketCategory::Crypto,
        card_label: "ETH/USD",
        sub_label: "Ethereum",
        chip_label: "ETH/USD (Ethereum)",
        currency_prefix: "$",
        decimals: None,
    },
    MarketInstrument {
        symbol: "SOL-USD",
        category: MarketCategory::Crypto,
        card_label: "SOL/USD",
        sub_label: "Solana",
        chip_label: "SOL/USD (Solana)",
        currency_prefix: "$",
        decimals: None,
    },
    MarketInstrument {
        symbol: "XRP-USD",
        category: MarketCategory::Crypto,
        card_label: "XRP/USD",
        sub_label: "XRP",
        chip_label: "XRP/USD (XRP)",
        currency_prefix: "$",
        decimals: None,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceTickDir {
    Flat,
    Up,
    Down,
}

#[derive(Debug, Clone)]
pub struct MarketQuote {
    pub symbol: String,
    pub price: f64,
    pub change_pct: f64,
    pub series: Vec<f64>,
    pub market_time: Option<i64>,
    pub fetched_at: DateTime<Local>,
    pub tick_dir: PriceTickDir,
}

#[derive(Debug, Clone)]
pub struct MarketSnapshot {
    pub revision: u64,
    pub quotes: HashMap<String, MarketQuote>,
    pub last_updated: Option<DateTime<Local>>,
    pub last_error: bool,
    pub fetching: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedMarketQuote {
    pub symbol: String,
    pub price: f64,
    pub change_pct: f64,
    pub series: Vec<f64>,
    pub market_time: Option<i64>,
}

pub fn default_symbols() -> Vec<String> {
    DEFAULT_MARKET_SYMBOLS.iter().map(|s| (*s).to_string()).collect()
}

pub fn find_instrument(symbol: &str) -> Option<&'static MarketInstrument> {
    let trimmed = symbol.trim();
    MARKET_INSTRUMENTS
        .iter()
        .find(|inst| inst.symbol.eq_ignore_ascii_case(trimmed))
}

pub fn presets_for_category(cat: MarketCategory) -> Vec<&'static MarketInstrument> {
    MARKET_INSTRUMENTS
        .iter()
        .filter(|inst| inst.category == cat)
        .collect()
}

pub fn display_labels_for(symbol: &str) -> (String, String, MarketCategory) {
    if let Some(inst) = find_instrument(symbol) {
        (
            inst.card_label.to_string(),
            inst.sub_label.to_string(),
            inst.category,
        )
    } else {
        (
            symbol.trim().to_string(),
            "銘柄".to_string(),
            MarketCategory::Custom,
        )
    }
}

pub fn normalize_custom_symbol(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 20 {
        return None;
    }
    let upper = trimmed.to_ascii_uppercase();
    if upper
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'^' | b'.' | b'-' | b'=' | b'_'))
    {
        if let Some(inst) = find_instrument(&upper) {
            Some(inst.symbol.to_string())
        } else {
            Some(upper)
        }
    } else {
        None
    }
}

fn canonicalize_symbol(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inst) = find_instrument(trimmed) {
        inst.symbol.to_string()
    } else {
        trimmed.to_ascii_uppercase()
    }
}

pub fn sanitize_symbol_list(symbols: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(MAX_SELECTED_SYMBOLS);
    let mut seen = HashSet::with_capacity(MAX_SELECTED_SYMBOLS);
    for s in symbols {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            continue;
        }
        let canon = canonicalize_symbol(trimmed);
        let key = canon.to_ascii_uppercase();
        if seen.insert(key) {
            out.push(canon);
            if out.len() >= MAX_SELECTED_SYMBOLS {
                break;
            }
        }
    }
    if out.is_empty() {
        default_symbols()
    } else {
        out
    }
}

pub fn toggle_symbol_selection(current: &[String], symbol: &str) -> Vec<String> {
    let mut next = sanitize_symbol_list(current);
    let canon = canonicalize_symbol(symbol);
    if canon.is_empty() {
        return next;
    }
    if let Some(pos) = next.iter().position(|s| s.eq_ignore_ascii_case(&canon)) {
        if next.len() > 1 {
            next.remove(pos);
        }
    } else {
        if next.len() >= MAX_SELECTED_SYMBOLS {
            next.remove(0);
        }
        next.push(canon);
    }
    next
}

pub fn add_custom_symbol(current: &[String], raw: &str) -> Option<Vec<String>> {
    let norm = normalize_custom_symbol(raw)?;
    let mut next = sanitize_symbol_list(current);
    if !next.iter().any(|s| s.eq_ignore_ascii_case(&norm)) {
        if next.len() >= MAX_SELECTED_SYMBOLS {
            next.remove(0);
        }
        next.push(norm);
    }
    Some(next)
}

pub fn remove_symbol(current: &[String], symbol: &str) -> Vec<String> {
    let mut next = sanitize_symbol_list(current);
    if next.len() <= 1 {
        return next;
    }
    let canon = canonicalize_symbol(symbol);
    if let Some(pos) = next.iter().position(|s| s.eq_ignore_ascii_case(&canon)) {
        next.remove(pos);
    }
    next
}

pub fn move_symbol(current: &[String], idx: usize, delta: isize) -> Vec<String> {
    let mut next = sanitize_symbol_list(current);
    let target = idx as isize + delta;
    if idx < next.len() && target >= 0 && (target as usize) < next.len() {
        next.swap(idx, target as usize);
    }
    next
}

pub fn encode_yahoo_symbol(sym: &str) -> String {
    let mut out = String::with_capacity(sym.len() + 6);
    for b in sym.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'=') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

pub fn format_with_commas(val: f64, decimals: usize) -> String {
    if !val.is_finite() {
        return "—".to_string();
    }
    let neg = val < 0.0;
    let formatted = format!("{:.*}", decimals, val.abs());
    let (int_part, frac_part) = match formatted.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (formatted.as_str(), None),
    };

    let bytes = int_part.as_bytes();
    let mut grouped = String::with_capacity(int_part.len() + int_part.len() / 3 + 1);
    for (idx, &ch) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch as char);
    }

    let mut out = String::with_capacity(grouped.len() + decimals + 3);
    if neg && int_part != "0" || (neg && frac_part.is_some_and(|f| f.bytes().any(|b| b != b'0'))) {
        out.push('-');
    }
    out.push_str(&grouped);
    if let Some(frac) = frac_part {
        if decimals > 0 {
            out.push('.');
            out.push_str(frac);
        }
    }
    out
}

pub fn format_market_price(symbol: &str, price: f64, compact: bool) -> String {
    if !price.is_finite() {
        return "—".to_string();
    }
    let abs_p = price.abs();
    if let Some(inst) = find_instrument(symbol) {
        match inst.category {
            MarketCategory::Forex => {
                let decimals = inst.decimals.unwrap_or(3);
                format_with_commas(price, decimals)
            }
            MarketCategory::Crypto => {
                let prefix = inst.currency_prefix;
                let decimals = if prefix == "¥" {
                    if abs_p >= 10_000.0 {
                        0
                    } else if abs_p >= 100.0 {
                        1
                    } else if abs_p >= 1.0 {
                        2
                    } else {
                        4
                    }
                } else if abs_p >= 10_000.0 {
                    if compact { 0 } else { 1 }
                } else if abs_p >= 1.0 {
                    2
                } else if abs_p >= 0.01 {
                    4
                } else {
                    6
                };
                format!("{prefix}{}", format_with_commas(price, decimals))
            }
            MarketCategory::Index => {
                let decimals = if let Some(d) = inst.decimals {
                    d
                } else if abs_p >= 10_000.0 {
                    if compact { 0 } else { 1 }
                } else if abs_p >= 1_000.0 {
                    if compact { 1 } else { 2 }
                } else {
                    2
                };
                format_with_commas(price, decimals)
            }
            MarketCategory::Custom => {
                let decimals = if abs_p >= 10_000.0 {
                    1
                } else if abs_p >= 1.0 {
                    2
                } else {
                    4
                };
                format_with_commas(price, decimals)
            }
        }
    } else {
        let decimals = if abs_p >= 10_000.0 {
            1
        } else if abs_p >= 1.0 {
            2
        } else {
            4
        };
        format_with_commas(price, decimals)
    }
}

pub fn format_change_pct(change_pct: f64) -> String {
    if !change_pct.is_finite() {
        return "—".to_string();
    }
    let v = if change_pct.abs() < 0.005 { 0.0 } else { change_pct };
    format!("{v:+.2}%")
}

pub fn downsample_series(series: &[f64], max_points: usize) -> Vec<f64> {
    let finite: Vec<f64> = series.iter().copied().filter(|v| v.is_finite()).collect();
    if max_points == 0 {
        return Vec::new();
    }
    if finite.len() <= max_points {
        return finite;
    }
    if max_points == 1 {
        return vec![finite[finite.len() - 1]];
    }
    let last = finite.len() - 1;
    let denom = max_points - 1;
    let mut out = Vec::with_capacity(max_points);
    for i in 0..max_points {
        let idx = (i * last) / denom;
        out.push(finite[idx]);
    }
    out
}

/// Parses Yahoo Finance `/v8/finance/spark` JSON, matching by top-level JSON keys
/// (because Yahoo rewrites `USDJPY=X` internal `"symbol"` field to `"JPY=X"`).
pub fn parse_spark_response(
    requested_symbols: &[String],
    raw: &[u8],
) -> HashMap<String, ParsedMarketQuote> {
    let mut out = HashMap::new();
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(raw) else {
        return out;
    };
    let Some(obj) = val.as_object() else {
        return out;
    };
    for req_sym in requested_symbols {
        let entry = obj.get(req_sym.as_str()).or_else(|| {
            obj.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(req_sym))
                .map(|(_, v)| v)
        });
        let Some(entry) = entry else {
            continue;
        };
        let closes: Vec<f64> = entry
            .get("close")
            .and_then(|c| c.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_f64())
                    .filter(|v| v.is_finite())
                    .collect()
            })
            .unwrap_or_default();
        let price = entry
            .get("fulldayPrice")
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite())
            .or_else(|| closes.last().copied());
        let Some(price) = price else {
            continue;
        };
        let prev = entry
            .get("previousClose")
            .or_else(|| entry.get("chartPreviousClose"))
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite() && *v > 0.0);
        let change_pct = entry
            .get("fulldayChangePercent")
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite())
            .unwrap_or_else(|| match prev {
                Some(p) if p > 0.0 => (price - p) / p * 100.0,
                _ => 0.0,
            });
        let market_time = entry
            .get("timestamp")
            .and_then(|t| t.as_array())
            .and_then(|arr| arr.iter().rev().find_map(|v| v.as_i64()));
        let series = downsample_series(&closes, SPARKLINE_MAX_POINTS);
        out.insert(
            req_sym.clone(),
            ParsedMarketQuote {
                symbol: req_sym.clone(),
                price,
                change_pct,
                series,
                market_time,
            },
        );
    }
    out
}

pub fn parse_spark_series_only(requested_symbols: &[String], raw: &[u8]) -> HashMap<String, Vec<f64>> {
    let mut out = HashMap::new();
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(raw) else {
        return out;
    };
    let Some(obj) = val.as_object() else {
        return out;
    };
    for req_sym in requested_symbols {
        let entry = obj.get(req_sym.as_str()).or_else(|| {
            obj.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(req_sym))
                .map(|(_, v)| v)
        });
        let Some(entry) = entry else {
            continue;
        };
        let closes: Vec<f64> = entry
            .get("close")
            .and_then(|c| c.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_f64())
                    .filter(|v| v.is_finite())
                    .collect()
            })
            .unwrap_or_default();
        let series = downsample_series(&closes, SPARKLINE_MAX_POINTS);
        out.insert(req_sym.clone(), series);
    }
    out
}

pub fn parse_chart_response(symbol: &str, raw: &[u8]) -> Option<ParsedMarketQuote> {
    let val: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let res = val.get("chart")?.get("result")?.get(0)?;
    let meta = res.get("meta")?;
    let price = meta
        .get("regularMarketPrice")?
        .as_f64()
        .filter(|v| v.is_finite())?;
    let prev = meta
        .get("chartPreviousClose")
        .or_else(|| meta.get("previousClose"))
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(price);
    let change_pct = if prev > 0.0 {
        (price - prev) / prev * 100.0
    } else {
        0.0
    };
    let market_time = meta.get("regularMarketTime").and_then(|v| v.as_i64());
    let closes: Vec<f64> = res
        .get("indicators")
        .and_then(|i| i.get("quote"))
        .and_then(|q| q.get(0))
        .and_then(|q| q.get("close"))
        .and_then(|c| c.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_f64())
                .filter(|v| v.is_finite())
                .collect()
        })
        .unwrap_or_default();
    Some(ParsedMarketQuote {
        symbol: symbol.to_string(),
        price,
        change_pct,
        series: downsample_series(&closes, SPARKLINE_MAX_POINTS),
        market_time,
    })
}

fn curl_get(url: &str) -> Option<Vec<u8>> {
    let out = Command::new("curl")
        .args(["-fsS", "--max-time", "6", "-A", "Mozilla/5.0", url])
        .output()
        .ok()?;
    if out.status.success() {
        Some(out.stdout)
    } else {
        None
    }
}

fn fetch_spark_chunk(chunk: &[String], range: &str, interval: &str) -> Option<Vec<u8>> {
    let encoded = chunk
        .iter()
        .map(|s| encode_yahoo_symbol(s))
        .collect::<Vec<_>>()
        .join(",");
    for host in ["query1.finance.yahoo.com", "query2.finance.yahoo.com"] {
        let url = format!(
            "https://{host}/v8/finance/spark?symbols={encoded}&range={range}&interval={interval}"
        );
        if let Some(bytes) = curl_get(&url) {
            return Some(bytes);
        }
    }
    None
}

fn fetch_chart_single(symbol: &str) -> Option<ParsedMarketQuote> {
    let enc = encode_yahoo_symbol(symbol);
    for host in ["query1.finance.yahoo.com", "query2.finance.yahoo.com"] {
        let url = format!(
            "https://{host}/v8/finance/chart/{enc}?interval=5m&range=1d"
        );
        if let Some(bytes) = curl_get(&url) {
            if let Some(parsed) = parse_chart_response(symbol, &bytes) {
                return Some(parsed);
            }
        }
    }
    None
}

fn fetch_yahoo_batch(symbols: &[String]) -> HashMap<String, ParsedMarketQuote> {
    let mut results = HashMap::new();
    for chunk in symbols.chunks(SPARK_BATCH_LIMIT) {
        if let Some(raw) = fetch_spark_chunk(chunk, "1d", "1m") {
            let parsed = parse_spark_response(chunk, &raw);
            results.extend(parsed);
        }
        for sym in chunk {
            if !results.contains_key(sym) {
                if let Some(single) = fetch_chart_single(sym) {
                    results.insert(sym.clone(), single);
                }
            }
        }
    }
    results
}

fn fetch_yahoo_5d_series(symbols: &[String]) -> HashMap<String, Vec<f64>> {
    let mut results = HashMap::new();
    for chunk in symbols.chunks(SPARK_BATCH_LIMIT) {
        if let Some(raw) = fetch_spark_chunk(chunk, "5d", "15m") {
            results.extend(parse_spark_series_only(chunk, &raw));
        }
    }
    results
}

struct HubState {
    active_widgets: usize,
    active_symbols: Vec<String>,
    quotes: HashMap<String, MarketQuote>,
    fallback_5d: ringo_ipc::BoundedLruCache<String, (Instant, Vec<f64>)>,
    last_updated: Option<DateTime<Local>>,
    last_error: bool,
    fetching: bool,
    force_refresh: bool,
    backoff_idx: usize,
    poller_started: bool,
}

impl Default for HubState {
    fn default() -> Self {
        Self {
            active_widgets: 0,
            active_symbols: Vec::new(),
            quotes: HashMap::new(),
            fallback_5d: ringo_ipc::BoundedLruCache::new(32, 256 * 1024),
            last_updated: None,
            last_error: false,
            fetching: false,
            force_refresh: false,
            backoff_idx: 0,
            poller_started: false,
        }
    }
}

struct MarketHub {
    revision: AtomicU64,
    state: Mutex<HubState>,
    cvar: Condvar,
}

static MARKET_HUB: OnceLock<MarketHub> = OnceLock::new();

fn hub() -> &'static MarketHub {
    MARKET_HUB.get_or_init(|| MarketHub {
        revision: AtomicU64::new(0),
        state: Mutex::new(HubState::default()),
        cvar: Condvar::new(),
    })
}

pub struct MarketWidgetLease {
    _private: (),
}

impl Drop for MarketWidgetLease {
    fn drop(&mut self) {
        let h = hub();
        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        st.active_widgets = st.active_widgets.saturating_sub(1);
    }
}

pub fn register_widget_lease(symbols: &[String]) -> MarketWidgetLease {
    let h = hub();
    let clean = sanitize_symbol_list(symbols);
    let mut bump_rev = false;
    {
        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        let was_inactive = st.active_widgets == 0;
        st.active_widgets += 1;
        let symbols_changed = st.active_symbols != clean;
        let missing_any = clean.iter().any(|s| !st.quotes.contains_key(s));
        st.active_symbols = clean;

        if !st.poller_started {
            st.poller_started = true;
            std::thread::Builder::new()
                .name("ringo-market-poller".to_string())
                .spawn(|| poller_loop())
                .ok();
        }
        if was_inactive || symbols_changed || missing_any {
            st.force_refresh = true;
            if missing_any {
                st.fetching = true;
                bump_rev = true;
            }
            h.cvar.notify_all();
        }
    }
    if bump_rev {
        h.revision.fetch_add(1, Ordering::Release);
    }
    MarketWidgetLease { _private: () }
}

pub fn request_refresh_now() {
    let h = hub();
    let mut bump_rev = false;
    {
        let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.active_widgets > 0 && !st.active_symbols.is_empty() {
            st.force_refresh = true;
            st.backoff_idx = 0;
            if !st.fetching {
                st.fetching = true;
                bump_rev = true;
            }
            h.cvar.notify_all();
        }
    }
    if bump_rev {
        h.revision.fetch_add(1, Ordering::Release);
    }
}

pub fn revision() -> u64 {
    hub().revision.load(Ordering::Acquire)
}

pub fn snapshot() -> MarketSnapshot {
    let h = hub();
    let rev = h.revision.load(Ordering::Acquire);
    let st = h.state.lock().unwrap_or_else(|e| e.into_inner());
    MarketSnapshot {
        revision: rev,
        quotes: st.quotes.clone(),
        last_updated: st.last_updated,
        last_error: st.last_error,
        fetching: st.fetching,
    }
}

fn poller_loop() {
    let h = hub();
    loop {
        let symbols_to_fetch = {
            let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
            while st.active_widgets == 0 || st.active_symbols.is_empty() {
                st = h.cvar.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            if st.force_refresh {
                st.force_refresh = false;
                st.active_symbols.clone()
            } else {
                let base_wait = BACKOFF_STEPS_SECS
                    .get(st.backoff_idx)
                    .copied()
                    .unwrap_or(REALTIME_POLL_SECS);
                let mult = ringo_ipc::PressureLevel::from_u8(
                    crate::sysinfo::current_pressure_level_u8(),
                )
                .poll_multiplier() as u64;
                let mut wait_secs = base_wait.saturating_mul(mult);
                if crate::sysinfo::is_screen_locked() || crate::widgets::is_desktop_occluded() {
                    wait_secs = wait_secs.saturating_mul(2);
                }
                wait_secs = wait_secs.min(300);
                let (guard, timeout_res) = h
                    .cvar
                    .wait_timeout(st, Duration::from_secs(wait_secs))
                    .unwrap_or_else(|e| e.into_inner());
                st = guard;
                if st.active_widgets == 0 || st.active_symbols.is_empty() {
                    continue;
                }
                if st.force_refresh || timeout_res.timed_out() {
                    st.force_refresh = false;
                    st.active_symbols.clone()
                } else {
                    continue;
                }
            }
        };

        let mut fetched = fetch_yahoo_batch(&symbols_to_fetch);

        let short_series_syms: Vec<String> = fetched
            .iter()
            .filter(|(_, q)| q.series.len() < 2)
            .map(|(sym, _)| sym.clone())
            .collect();

        if !short_series_syms.is_empty() {
            let mut need_5d_fetch = Vec::new();
            let mut cached_5d: HashMap<String, Vec<f64>> = HashMap::new();
            {
                let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                for sym in &short_series_syms {
                    if let Some((at, series)) = st.fallback_5d.get(sym) {
                        if now.duration_since(*at).as_secs() < FALLBACK_5D_TTL_SECS {
                            cached_5d.insert(sym.clone(), series.clone());
                            continue;
                        }
                    }
                    need_5d_fetch.push(sym.clone());
                }
            }
            let fresh_5d = if need_5d_fetch.is_empty() {
                HashMap::new()
            } else {
                fetch_yahoo_5d_series(&need_5d_fetch)
            };

            if !fresh_5d.is_empty() || !need_5d_fetch.is_empty() {
                let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                for sym in need_5d_fetch {
                    let series = fresh_5d.get(&sym).cloned().unwrap_or_default();
                    let w_bytes = series.len() * std::mem::size_of::<f64>();
                    st.fallback_5d.insert(sym.clone(), (now, series.clone()), w_bytes);
                    cached_5d.insert(sym, series);
                }
            }
            for (sym, series) in cached_5d {
                if series.len() >= 2 {
                    if let Some(q) = fetched.get_mut(&sym) {
                        q.series = series;
                    }
                }
            }
        }

        let fetched_at = Local::now();
        {
            let mut st = h.state.lock().unwrap_or_else(|e| e.into_inner());
            if fetched.is_empty() && !symbols_to_fetch.is_empty() {
                st.last_error = true;
                st.backoff_idx = (st.backoff_idx + 1).min(BACKOFF_STEPS_SECS.len() - 1);
            } else {
                for (sym, parsed) in fetched {
                    let prev_q = st.quotes.get(&sym);
                    let tick_dir = match prev_q {
                        Some(p) => {
                            let diff = parsed.price - p.price;
                            if diff > 1e-9 {
                                PriceTickDir::Up
                            } else if diff < -1e-9 {
                                PriceTickDir::Down
                            } else {
                                PriceTickDir::Flat
                            }
                        }
                        None => PriceTickDir::Flat,
                    };
                    let series = if parsed.series.len() >= 2 {
                        parsed.series
                    } else if let Some(p) = prev_q {
                        if p.series.len() >= 2 {
                            p.series.clone()
                        } else {
                            parsed.series
                        }
                    } else {
                        parsed.series
                    };
                    st.quotes.insert(
                        sym,
                        MarketQuote {
                            symbol: parsed.symbol,
                            price: parsed.price,
                            change_pct: parsed.change_pct,
                            series,
                            market_time: parsed.market_time,
                            fetched_at,
                            tick_dir,
                        },
                    );
                }
                if st.quotes.len() > 32 {
                    let active_set: HashSet<&String> = st.active_symbols.iter().collect();
                    let keep_set: HashSet<String> = active_set.into_iter().cloned().collect();
                    st.quotes.retain(|k, _| keep_set.contains(k));
                }
                st.last_updated = Some(fetched_at);
                st.last_error = false;
                st.backoff_idx = 0;
            }
            st.fetching = false;
        }
        h.revision.fetch_add(1, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_catalog_has_expected_counts_and_unique_symbols() {
        assert_eq!(presets_for_category(MarketCategory::Index).len(), 10);
        assert_eq!(presets_for_category(MarketCategory::Forex).len(), 9);
        assert_eq!(presets_for_category(MarketCategory::Crypto).len(), 9);
        assert_eq!(MARKET_INSTRUMENTS.len(), 28);

        let mut seen = HashSet::new();
        for inst in MARKET_INSTRUMENTS {
            assert!(
                seen.insert(inst.symbol),
                "duplicate preset symbol: {}",
                inst.symbol
            );
            assert!(normalize_custom_symbol(inst.symbol).is_some());
        }
        for &def in DEFAULT_MARKET_SYMBOLS {
            assert!(find_instrument(def).is_some(), "missing default: {def}");
        }
    }

    #[test]
    fn symbol_selection_toggle_add_remove_and_move_work() {
        let base = default_symbols();
        assert_eq!(base, vec!["^N225", "USDJPY=X", "BTC-JPY"]);

        // Toggle off down to 1 minimum
        let after_rm1 = toggle_symbol_selection(&base, "BTC-JPY");
        assert_eq!(after_rm1, vec!["^N225", "USDJPY=X"]);
        let after_rm2 = toggle_symbol_selection(&after_rm1, "USDJPY=X");
        assert_eq!(after_rm2, vec!["^N225"]);
        let after_rm3 = toggle_symbol_selection(&after_rm2, "^N225");
        assert_eq!(after_rm3, vec!["^N225"]);

        // Fill to MAX_SELECTED_SYMBOLS (6) and check FIFO eviction on 7th
        let mut list = vec![
            "^N225".into(),
            "^GSPC".into(),
            "USDJPY=X".into(),
            "EURJPY=X".into(),
            "BTC-JPY".into(),
            "ETH-JPY".into(),
        ];
        list = toggle_symbol_selection(&list, "SOL-USD");
        assert_eq!(
            list,
            vec!["^GSPC", "USDJPY=X", "EURJPY=X", "BTC-JPY", "ETH-JPY", "SOL-USD"]
        );

        // Move up and down within bounds
        let moved = move_symbol(&list, 2, -1);
        assert_eq!(moved[1], "EURJPY=X");
        assert_eq!(moved[2], "USDJPY=X");
        assert_eq!(move_symbol(&moved, 0, -1), moved);
        assert_eq!(move_symbol(&moved, moved.len() - 1, 1), moved);

        // Remove helper preserves minimum 1 item
        assert_eq!(remove_symbol(&["AAPL".into()], "AAPL"), vec!["AAPL"]);
        assert_eq!(
            remove_symbol(&["AAPL".into(), "MSFT".into()], "aapl"),
            vec!["MSFT"]
        );

        // Custom symbol normalization & addition
        assert_eq!(normalize_custom_symbol("  aapl "), Some("AAPL".into()));
        assert_eq!(normalize_custom_symbol("7203.t"), Some("7203.T".into()));
        assert_eq!(normalize_custom_symbol("btc-jpy"), Some("BTC-JPY".into()));
        assert_eq!(normalize_custom_symbol(""), None);
        assert_eq!(normalize_custom_symbol("AAPL MSFT"), None);
        assert_eq!(normalize_custom_symbol("BAD/SYM"), None);

        let with_custom = add_custom_symbol(&base, " 7203.t ").unwrap();
        assert_eq!(with_custom, vec!["^N225", "USDJPY=X", "BTC-JPY", "7203.T"]);
    }

    #[test]
    fn encodes_yahoo_symbols_without_mangling_fx_or_crypto() {
        assert_eq!(encode_yahoo_symbol("^N225"), "%5EN225");
        assert_eq!(encode_yahoo_symbol("USDJPY=X"), "USDJPY=X");
        assert_eq!(encode_yahoo_symbol("BTC-JPY"), "BTC-JPY");
        assert_eq!(encode_yahoo_symbol("7203.T"), "7203.T");
    }

    #[test]
    fn formats_prices_and_changes_for_all_categories() {
        assert_eq!(format_market_price("^N225", 60755.81, false), "60,755.8");
        assert_eq!(format_market_price("^N225", 60755.81, true), "60,756");
        assert_eq!(format_market_price("^GSPC", 7418.97, false), "7,418.97");
        assert_eq!(format_market_price("^GSPC", 7418.97, true), "7,419.0");
        assert_eq!(format_market_price("^VIX", 15.43, false), "15.43");

        assert_eq!(format_market_price("USDJPY=X", 162.623, false), "162.623");
        assert_eq!(format_market_price("EURUSD=X", 1.0675, false), "1.0675");

        assert_eq!(format_market_price("BTC-JPY", 7894865.0, false), "¥7,894,865");
        assert_eq!(format_market_price("XRP-JPY", 123.32, false), "¥123.3");
        assert_eq!(format_market_price("DOGE-JPY", 7.6067, false), "¥7.61");
        assert_eq!(format_market_price("BTC-USD", 48421.13, false), "$48,421.1");
        assert_eq!(format_market_price("BTC-USD", 48421.13, true), "$48,421");
        assert_eq!(format_market_price("XRP-USD", 0.7579, false), "$0.7579");

        assert_eq!(format_market_price("AAPL", 234.567, false), "234.57");

        assert_eq!(format_change_pct(1.349), "+1.35%");
        assert_eq!(format_change_pct(-0.0307), "-0.03%");
        assert_eq!(format_change_pct(-0.001), "+0.00%");
    }

    #[test]
    fn downsamples_series_preserving_endpoints() {
        let vals: Vec<f64> = (0..100).map(|i| i as f64).collect();
        let ds = downsample_series(&vals, 48);
        assert_eq!(ds.len(), 48);
        assert_eq!(ds.first().copied(), Some(0.0));
        assert_eq!(ds.last().copied(), Some(99.0));

        let short = vec![1.0, 2.0, 3.0];
        assert_eq!(downsample_series(&short, 48), short);
    }

    #[test]
    fn parses_yahoo_spark_with_fx_internal_symbol_rewrite_and_fallback_chart() {
        let spark_json = br#"{
            "USDJPY=X": {
                "symbol": "JPY=X",
                "timestamp": [1798531900, 1798532000],
                "previousClose": 162.673,
                "chartPreviousClose": 162.673,
                "fulldayPrice": 162.623,
                "fulldayChangePercent": -0.0307,
                "close": [162.64, null, 162.623]
            },
            "^GDAXI": {
                "symbol": "^GDAXI",
                "timestamp": [],
                "previousClose": 26454.58,
                "chartPreviousClose": 26454.58,
                "fulldayPrice": 26454.58,
                "fulldayChangePercent": 0.0,
                "close": []
            }
        }"#;
        let syms = vec!["USDJPY=X".to_string(), "^GDAXI".to_string()];
        let parsed = parse_spark_response(&syms, spark_json);
        let fx = parsed.get("USDJPY=X").expect("USDJPY=X matched by top key");
        assert!((fx.price - 162.623).abs() < 1e-6);
        assert!((fx.change_pct - (-0.0307)).abs() < 1e-6);
        assert_eq!(fx.series, vec![162.64, 162.623]);
        assert_eq!(fx.market_time, Some(1798532000));

        let dax = parsed.get("^GDAXI").expect("^GDAXI present even with empty close");
        assert!((dax.price - 26454.58).abs() < 1e-6);
        assert!(dax.series.is_empty());

        let chart_json = br#"{
            "chart": {
                "result": [{
                    "meta": {
                        "regularMarketPrice": 7894865.0,
                        "chartPreviousClose": 7961376.5,
                        "regularMarketTime": 1798531925
                    },
                    "indicators": {
                        "quote": [{
                            "close": [7900000.0, null, 7894865.0]
                        }]
                    }
                }]
            }
        }"#;
        let chart = parse_chart_response("BTC-JPY", chart_json).unwrap();
        assert_eq!(chart.symbol, "BTC-JPY");
        assert!((chart.price - 7894865.0).abs() < 1e-6);
        assert_eq!(chart.series, vec![7900000.0, 7894865.0]);
    }
}
