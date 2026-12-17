//! The numbers in the selected cells: how many, their sum, average, smallest
//! and largest, as a spreadsheet's status bar says them.
//!
//! The cells are text, and the sums are decimal: a DECIMAL or a HUGEINT must
//! not pass through an `f64`. What an `i128` cannot hold exactly gives no
//! numbers at all rather than wrong ones.

/// The average of whole numbers is worth showing to this many places.
const AVERAGE_PLACES: u32 = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellStats {
    /// How many cells were numbers: what the average divides by.
    pub count: usize,
    pub sum: String,
    pub average: String,
    pub min: String,
    pub max: String,
}

/// Over `cells`, the text of numbers. `None` when there are none, or when one
/// of them — an infinity, a NaN, a very large or very small float — or their
/// sum is past what can be added exactly.
pub fn of<'a>(cells: impl Iterator<Item = &'a str>) -> Option<CellStats> {
    let mut count = 0usize;
    let mut scale = 0u32;
    let (mut sum, mut min, mut max) = (0i128, i128::MAX, i128::MIN);
    for cell in cells {
        let (mut digits, places) = parse(cell)?;
        if places > scale {
            let by = 10i128.checked_pow(places - scale)?;
            sum = sum.checked_mul(by)?;
            if count > 0 {
                min = min.checked_mul(by)?;
                max = max.checked_mul(by)?;
            }
            scale = places;
        } else {
            digits = digits.checked_mul(10i128.checked_pow(scale - places)?)?;
        }
        sum = sum.checked_add(digits)?;
        min = min.min(digits);
        max = max.max(digits);
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let (average, places) = average(sum, scale, count as i128);
    Some(CellStats {
        count,
        sum: written(sum, scale),
        average: written(average, places),
        min: written(min, scale),
        max: written(max, scale),
    })
}

/// `-12.50` as its digits, `-1250`, and how many of them follow the point.
fn parse(text: &str) -> Option<(i128, u32)> {
    let (negative, body) = match text.strip_prefix('-') {
        Some(body) => (true, body),
        None => (false, text),
    };
    let (mut digits, mut places, mut point, mut any) = (0i128, 0u32, false, false);
    for byte in body.bytes() {
        match byte {
            b'0'..=b'9' => {
                digits = digits
                    .checked_mul(10)?
                    .checked_add(i128::from(byte - b'0'))?;
                places += u32::from(point);
                any = true;
            }
            b'.' if !point => point = true,
            _ => return None,
        }
    }
    any.then_some((if negative { -digits } else { digits }, places))
}

/// `sum / count` rounded to a few more places than the numbers have, or as
/// many of those as fit.
fn average(sum: i128, scale: u32, count: i128) -> (i128, u32) {
    let wanted = AVERAGE_PLACES.max(scale + 2);
    let (scaled, places) = (scale..=wanted)
        .rev()
        .find_map(|places| {
            let by = 10i128.checked_pow(places - scale)?;
            Some((sum.checked_mul(by)?, places))
        })
        .unwrap_or((sum, scale));
    let (whole, rest) = (scaled / count, scaled % count);
    // Half away from zero, as DuckDB rounds.
    let up = i128::from(rest.unsigned_abs() * 2 >= count.unsigned_abs());
    (whole + up * scaled.signum(), places)
}

/// The digits with their point back, the whole part grouped and zeros at the
/// end of the fraction left off.
fn written(digits: i128, places: u32) -> String {
    let sign = if digits < 0 { "-" } else { "" };
    let by = 10u128.pow(places);
    let (whole, fraction) = (digits.unsigned_abs() / by, digits.unsigned_abs() % by);
    let whole = super::results::group_digits(whole);
    if fraction == 0 {
        return format!("{sign}{whole}");
    }
    let fraction = format!("{fraction:0width$}", width = places as usize);
    format!("{sign}{whole}.{}", fraction.trim_end_matches('0'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(cells: &[&str]) -> Option<[String; 4]> {
        of(cells.iter().copied()).map(|s| [s.sum, s.average, s.min, s.max])
    }

    #[test]
    fn decimals_add_up_exactly_whatever_their_places() {
        assert_eq!(
            said(&["0.1", "0.2", "-3", "1200.50"]).unwrap(),
            ["1,197.8", "299.45", "-3", "1,200.5"]
        );
        // Past an f64's 15 digits.
        assert_eq!(
            said(&["9007199254740993", "0.01"]).unwrap()[0],
            "9,007,199,254,740,993.01"
        );
    }

    #[test]
    fn an_average_rounds_and_keeps_small_numbers() {
        assert_eq!(said(&["1", "2", "2"]).unwrap()[1], "1.666667");
        assert_eq!(said(&["-1", "-2", "-2"]).unwrap()[1], "-1.666667");
        assert_eq!(
            said(&["0.000000001", "0.000000002"]).unwrap()[1],
            "0.0000000015"
        );
        let wide = "170141183460469231731687303715884105727";
        assert_eq!(
            said(&[wide]).unwrap()[1].replace(',', ""),
            wide,
            "no room for more places is no reason to lose the average"
        );
    }

    #[test]
    fn what_cannot_be_added_exactly_is_not_added() {
        assert_eq!(said(&[]), None);
        assert_eq!(said(&["1", "inf"]), None);
        assert_eq!(said(&["NaN"]), None);
        assert_eq!(said(&["."]), None);
        let huge = "170141183460469231731687303715884105727";
        assert_eq!(said(&[huge, huge]), None);
        assert_eq!(said(&[&format!("{}", 1e-300)]), None);
    }
}
