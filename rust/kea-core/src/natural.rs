//! The two "natural order" comparers the C# code uses, so "(2)" sorts before "(10)".
//!
//! Both work on UTF-16 units and .NET's notion of a digit (Unicode category Nd), so ties and
//! odd names sort exactly as they did before.

use std::cmp::Ordering;

use crate::netpath::upper_unit;

/// First code point of each run of ten decimal digits (category Nd) in the BMP, Unicode 15.
const ND_STARTS: [u16; 37] = [
    0x0030, 0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6,
    0x0D66, 0x0DE6, 0x0E50, 0x0ED0, 0x0F20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80,
    0x1A90, 0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0,
    0xFF10,
];

/// `char.IsDigit` for one UTF-16 unit.
pub fn is_digit(u: u16) -> bool {
    ND_STARTS.iter().any(|&s| u >= s && u < s + 10)
}

/// `char.ToLowerInvariant` for one UTF-16 unit.
fn lower_unit(u: u16) -> u16 {
    match char::from_u32(u as u32) {
        Some(c) => {
            let mut low = c.to_lowercase();
            match (low.next(), low.next()) {
                (Some(single), None) if (single as u32) <= 0xFFFF => single as u32 as u16,
                _ => u,
            }
        }
        None => u,
    }
}

/// The comparer used for CBZ entries and for choosing the order of files to repack
/// (`ChapterPackager.NaturalStringComparer` and `LibraryService.NaturalFileComparer`).
pub fn compare_files(x: &str, y: &str) -> Ordering {
    let x: Vec<u16> = x.encode_utf16().collect();
    let y: Vec<u16> = y.encode_utf16().collect();
    let (mut i, mut j) = (0usize, 0usize);
    while i < x.len() && j < y.len() {
        if is_digit(x[i]) && is_digit(y[j]) {
            let (xs, ys) = (i, j);
            while i < x.len() && is_digit(x[i]) {
                i += 1;
            }
            while j < y.len() && is_digit(y[j]) {
                j += 1;
            }
            let cmp = (i - xs).cmp(&(j - ys));
            if cmp != Ordering::Equal {
                return cmp;
            }
            let cmp = x[xs..i].cmp(&y[ys..j]);
            if cmp != Ordering::Equal {
                return cmp;
            }
        } else {
            let cmp = lower_unit(x[i]).cmp(&lower_unit(y[j]));
            if cmp != Ordering::Equal {
                return cmp;
            }
            i += 1;
            j += 1;
        }
    }
    (x.len() - i).cmp(&(y.len() - j))
}

/// Splits into alternating digit / non-digit chunks, like `Regex.Split(s, @"(\d+)")`.
fn chunks(s: &[u16]) -> Vec<&[u16]> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < s.len() {
        let digit = is_digit(s[start]);
        let mut end = start + 1;
        while end < s.len() && is_digit(s[end]) == digit {
            end += 1;
        }
        out.push(&s[start..end]);
        start = end;
    }
    out
}

/// `long.TryParse` on a chunk: ASCII digits only, must fit in an i64.
fn parse_long(chunk: &[u16]) -> Option<i64> {
    if chunk.is_empty() || !chunk.iter().all(|&u| (0x30..=0x39).contains(&u)) {
        return None;
    }
    String::from_utf16_lossy(chunk).parse::<i64>().ok()
}

fn compare_ignore_case(a: &[u16], b: &[u16]) -> Ordering {
    let a: Vec<u16> = a.iter().map(|&u| upper_unit(u)).collect();
    let b: Vec<u16> = b.iter().map(|&u| upper_unit(u)).collect();
    a.cmp(&b)
}

/// The comparer used to order a library listing (`LibraryService.NaturalComparer`).
pub fn compare_listing(x: &str, y: &str) -> Ordering {
    let xs: Vec<u16> = x.encode_utf16().collect();
    let ys: Vec<u16> = y.encode_utf16().collect();
    let cx = chunks(&xs);
    let cy = chunks(&ys);
    for (a, b) in cx.iter().zip(cy.iter()) {
        let cmp = match (parse_long(a), parse_long(b)) {
            (Some(av), Some(bv)) => av.cmp(&bv),
            _ => compare_ignore_case(a, b),
        };
        if cmp != Ordering::Equal {
            return cmp;
        }
    }
    cx.len().cmp(&cy.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_sort_by_value() {
        assert_eq!(compare_files("(2) a", "(10) a"), Ordering::Less);
        assert_eq!(compare_files("ep9", "ep10"), Ordering::Less);
        assert_eq!(compare_files("A", "a"), Ordering::Equal);
        assert_eq!(compare_files("007", "7"), Ordering::Greater);
        assert_eq!(compare_listing("(2) foo", "(10) foo"), Ordering::Less);
        assert_eq!(compare_listing("007", "7"), Ordering::Equal);
        assert_eq!(compare_listing("b", "A"), Ordering::Greater);
    }
}
