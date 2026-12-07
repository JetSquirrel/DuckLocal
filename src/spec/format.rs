//! Named plot number formats (`usd`, `pct1`, `num2`, etc.) for full, short, and axis tick labels.

use crate::ui::chart::{format_ticks, format_value};

pub(crate) const FORMATS: &[&str] = &[
    "num0", "num1", "num2", "pct", "pct0", "pct1", "pct2", "usd", "usd0", "eur", "eur0", "gbp",
    "gbp0", "cny", "cny0", "jpy",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NumberFormat {
    Number { decimals: u8 },
    Percent { decimals: u8 },
    Currency { symbol: &'static str, decimals: u8 },
}

impl NumberFormat {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        use NumberFormat::*;
        Some(match name {
            "num0" => Number { decimals: 0 },
            "num1" => Number { decimals: 1 },
            "num2" => Number { decimals: 2 },
            "pct0" => Percent { decimals: 0 },
            "pct" | "pct1" => Percent { decimals: 1 },
            "pct2" => Percent { decimals: 2 },
            "usd" => Currency {
                symbol: "$",
                decimals: 2,
            },
            "usd0" => Currency {
                symbol: "$",
                decimals: 0,
            },
            "eur" => Currency {
                symbol: "€",
                decimals: 2,
            },
            "eur0" => Currency {
                symbol: "€",
                decimals: 0,
            },
            "gbp" => Currency {
                symbol: "£",
                decimals: 2,
            },
            "gbp0" => Currency {
                symbol: "£",
                decimals: 0,
            },
            "cny" => Currency {
                symbol: "¥",
                decimals: 2,
            },
            "cny0" | "jpy" => Currency {
                symbol: "¥",
                decimals: 0,
            },
            _ => return None,
        })
    }

    pub(crate) fn full(self, value: f64) -> String {
        match self {
            Self::Number { decimals } => grouped(value, decimals),
            Self::Percent { decimals } => format!("{}%", grouped(value * 100., decimals)),
            Self::Currency { symbol, decimals } => money(symbol, &grouped(value, decimals)),
        }
    }

    pub(crate) fn short(self, value: f64) -> String {
        if value.abs() < 10_000. {
            return self.full(value);
        }
        match self {
            Self::Percent { .. } => self.full(value),
            Self::Number { .. } => format_value(value),
            Self::Currency { symbol, .. } => money(symbol, &format_value(value)),
        }
    }

    pub(crate) fn ticks(self, ticks: &[f64]) -> Vec<String> {
        match self {
            Self::Number { .. } => format_ticks(ticks),
            Self::Percent { .. } => {
                // Round back to tick (0.07 * 100 = 7.000000000000001) without overflowing huge or zeroing tiny ticks.
                let pcts: Vec<f64> = ticks
                    .iter()
                    .map(|&t| {
                        let pct = t * 100.;
                        let r = (pct * 1e6).round() / 1e6;
                        if r.is_finite() && (pct == 0. || r != 0.) {
                            r
                        } else {
                            pct
                        }
                    })
                    .collect();
                format_ticks(&pcts)
                    .into_iter()
                    .map(|s| format!("{s}%"))
                    .collect()
            }
            Self::Currency { symbol, .. } => format_ticks(ticks)
                .iter()
                .map(|s| money(symbol, s))
                .collect(),
        }
    }
}

pub(crate) fn full_text(format: Option<NumberFormat>, value: f64) -> String {
    format.map_or_else(|| format_value(value), |f| f.full(value))
}

pub(crate) fn short_text(format: Option<NumberFormat>, value: f64) -> String {
    format.map_or_else(|| format_value(value), |f| f.short(value))
}

/// Format currency with minus before symbol (`-$1,234`).
fn money(symbol: &str, number: &str) -> String {
    match number.strip_prefix('-') {
        Some(mag) => format!("-{symbol}{mag}"),
        None => format!("{symbol}{number}"),
    }
}

/// Insert thousands commas into an ASCII integer digit string.
pub(crate) fn insert_commas(whole: &str) -> String {
    let mut out = String::with_capacity(whole.len() + whole.len() / 3);
    for (i, ch) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn grouped(value: f64, decimals: u8) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    // Round half away from zero when scaling stays finite (large finite f64s are already exact integers).
    let scale = 10f64.powi(decimals as i32);
    let scaled = value.abs() * scale;
    let mag = if scaled.is_finite() {
        scaled.round() / scale
    } else {
        value.abs()
    };
    let text = format!("{:.*}", decimals as usize, mag);
    let (whole, frac) = text
        .split_once('.')
        .map_or((text.as_str(), None), |(w, f)| (w, Some(f)));
    let mut out = insert_commas(whole);
    if let Some(frac) = frac {
        out.push('.');
        out.push_str(frac);
    }
    if value < 0. && out.bytes().any(|b| matches!(b, b'1'..=b'9')) {
        out.insert(0, '-');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{NumberFormat, FORMATS};

    fn format(name: &str) -> NumberFormat {
        NumberFormat::parse(name).unwrap()
    }

    #[test]
    fn every_listed_name_parses() {
        for name in FORMATS {
            assert!(NumberFormat::parse(name).is_some(), "{name}");
        }
        assert_eq!(NumberFormat::parse("dollars"), None);
    }

    #[test]
    fn a_number_in_full() {
        assert_eq!(format("usd").full(1234.5), "$1,234.50");
        assert_eq!(format("usd").full(-1234.5), "-$1,234.50");
        assert_eq!(format("usd0").full(999.5), "$1,000");
        assert_eq!(format("eur").full(0.), "€0.00");
        assert_eq!(format("pct").full(0.4213), "42.1%");
        assert_eq!(format("pct0").full(1.), "100%");
        assert_eq!(format("num2").full(1234567.891), "1,234,567.89");
        assert_eq!(format("num0").full(-0.4), "0");
        let large = format("num2").full(-1e307).replace(',', "");
        assert_eq!(large, format!("{:.2}", -1e307));
        assert_eq!(format("jpy").full(12345.6), "¥12,346");
    }

    #[test]
    fn a_short_number_abbreviates_past_ten_thousand() {
        assert_eq!(format("usd").short(1_900_000.), "$1.9M");
        assert_eq!(format("usd").short(-12_345.), "-$12K");
        assert_eq!(format("usd").short(9_999.), "$9,999.00");
        assert_eq!(format("num2").short(12.3456), "12.35");
        assert_eq!(format("pct1").short(0.5), "50.0%");
    }

    #[test]
    fn axis_ticks_share_one_unit_in_the_format() {
        assert_eq!(
            format("usd").ticks(&[0., 5000., 10000.]),
            ["$0", "$5K", "$10K"]
        );
        assert_eq!(
            format("pct").ticks(&[0., 0.05, 0.07, 0.1]),
            ["0%", "5%", "7%", "10%"]
        );
        assert_eq!(format("usd").ticks(&[-20000., 0.]), ["-$20K", "$0"]);
    }
}
