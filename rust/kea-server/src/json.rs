//! JSON written the way System.Text.Json writes it, so the API and the saved job list are the
//! same bytes the C# server produced: the same escaping (non-ASCII and HTML-sensitive
//! characters as `\uXXXX`), the same number format and the same two-space indenting.

use std::io;

use chrono::{DateTime, FixedOffset, NaiveDateTime, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::ser::{CharEscape, Formatter};

/// A serde_json formatter that mimics System.Text.Json with the default encoder.
#[derive(Default)]
pub struct NetFormatter {
    indent: Option<usize>,
    has_value: bool,
}

impl NetFormatter {
    pub fn compact() -> Self {
        NetFormatter {
            indent: None,
            has_value: false,
        }
    }
    pub fn indented() -> Self {
        NetFormatter {
            indent: Some(0),
            has_value: false,
        }
    }
    fn newline<W: ?Sized + io::Write>(&self, w: &mut W) -> io::Result<()> {
        if let Some(level) = self.indent {
            w.write_all(b"\n")?;
            for _ in 0..level {
                w.write_all(b"  ")?;
            }
        }
        Ok(())
    }
}

fn escape_unit<W: ?Sized + io::Write>(w: &mut W, u: u16) -> io::Result<()> {
    write!(w, "\\u{u:04X}")
}

/// Formats a double like .NET's shortest round-trip "G" format ("0.5", "1", "1E-05").
pub fn format_double(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let sci = format!("{v:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..15).contains(&exp) {
        format!("{v}")
    } else {
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{mantissa}E{sign}{:02}", exp.abs())
    }
}

impl Formatter for NetFormatter {
    fn write_f64<W: ?Sized + io::Write>(&mut self, w: &mut W, value: f64) -> io::Result<()> {
        w.write_all(format_double(value).as_bytes())
    }

    fn write_f32<W: ?Sized + io::Write>(&mut self, w: &mut W, value: f32) -> io::Result<()> {
        self.write_f64(w, value as f64)
    }

    fn write_string_fragment<W: ?Sized + io::Write>(&mut self, w: &mut W, fragment: &str) -> io::Result<()> {
        let mut start = 0;
        for (i, c) in fragment.char_indices() {
            let needs = !c.is_ascii() || matches!(c, '&' | '\'' | '+' | '<' | '>' | '`' | '\u{7f}');
            if needs {
                w.write_all(&fragment.as_bytes()[start..i])?;
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    escape_unit(w, *u)?;
                }
                start = i + c.len_utf8();
            }
        }
        w.write_all(&fragment.as_bytes()[start..])
    }

    fn write_char_escape<W: ?Sized + io::Write>(&mut self, w: &mut W, escape: CharEscape) -> io::Result<()> {
        match escape {
            CharEscape::Quote => escape_unit(w, b'"' as u16),
            CharEscape::ReverseSolidus => w.write_all(b"\\\\"),
            CharEscape::Solidus => w.write_all(b"/"),
            CharEscape::Backspace => w.write_all(b"\\b"),
            CharEscape::FormFeed => w.write_all(b"\\f"),
            CharEscape::LineFeed => w.write_all(b"\\n"),
            CharEscape::CarriageReturn => w.write_all(b"\\r"),
            CharEscape::Tab => w.write_all(b"\\t"),
            CharEscape::AsciiControl(b) => escape_unit(w, b as u16),
        }
    }

    fn begin_array<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        if let Some(l) = self.indent.as_mut() {
            *l += 1;
        }
        self.has_value = false;
        w.write_all(b"[")
    }

    fn end_array<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        if let Some(l) = self.indent.as_mut() {
            *l -= 1;
        }
        if self.has_value {
            self.newline(w)?;
        }
        w.write_all(b"]")
    }

    fn begin_array_value<W: ?Sized + io::Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if !first {
            w.write_all(b",")?;
        }
        self.newline(w)
    }

    fn end_array_value<W: ?Sized + io::Write>(&mut self, _w: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }

    fn begin_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        if let Some(l) = self.indent.as_mut() {
            *l += 1;
        }
        self.has_value = false;
        w.write_all(b"{")
    }

    fn end_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        if let Some(l) = self.indent.as_mut() {
            *l -= 1;
        }
        if self.has_value {
            self.newline(w)?;
        }
        w.write_all(b"}")
    }

    fn begin_object_key<W: ?Sized + io::Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if !first {
            w.write_all(b",")?;
        }
        self.newline(w)
    }

    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(if self.indent.is_some() { b": " } else { b":" })
    }

    fn end_object_value<W: ?Sized + io::Write>(&mut self, _w: &mut W) -> io::Result<()> {
        self.has_value = true;
        Ok(())
    }
}

fn write<T: Serialize + ?Sized>(value: &T, f: NetFormatter) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    let mut ser = serde_json::Serializer::with_formatter(&mut out, f);
    value.serialize(&mut ser).expect("serialising to memory cannot fail");
    out
}

/// Compact, as the API writes it.
pub fn to_vec<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    write(value, NetFormatter::compact())
}

/// Indented, as the saved job list and the meta files are written.
pub fn to_vec_indented<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    write(value, NetFormatter::indented())
}

/// A `DateTimeOffset`: kept to .NET's 100 ns precision and written as
/// `2026-11-29T19:00:00.1234567+00:00`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NetTime(pub DateTime<FixedOffset>);

impl NetTime {
    pub fn now() -> Self {
        Self::from_utc(Utc::now())
    }

    pub fn from_utc(t: DateTime<Utc>) -> Self {
        let nanos = t.timestamp_subsec_nanos();
        let t = t - chrono::Duration::nanoseconds((nanos % 100) as i64);
        NetTime(t.fixed_offset())
    }

    pub fn from_system(t: std::time::SystemTime) -> Self {
        Self::from_utc(t.into())
    }

    /// `default(DateTimeOffset)`.
    pub fn min() -> Self {
        let t = NaiveDateTime::parse_from_str("0001-01-01T00:00:00", "%Y-%m-%dT%H:%M:%S").expect("valid");
        NetTime(t.and_utc().fixed_offset())
    }

    pub fn utc(&self) -> DateTime<Utc> {
        self.0.with_timezone(&Utc)
    }

    pub fn format(&self) -> String {
        let t = self.0;
        let mut s = t.format("%Y-%m-%dT%H:%M:%S").to_string();
        let ticks = t.timestamp_subsec_nanos() / 100;
        if ticks > 0 {
            let frac = format!("{ticks:07}");
            s.push('.');
            s.push_str(frac.trim_end_matches('0'));
        }
        let off = t.offset().local_minus_utc();
        let sign = if off < 0 { '-' } else { '+' };
        let off = off.abs();
        s.push_str(&format!("{sign}{:02}:{:02}", off / 3600, (off % 3600) / 60));
        s
    }

    pub fn parse(s: &str) -> Option<Self> {
        if let Ok(t) = DateTime::parse_from_rfc3339(s) {
            return Some(NetTime(t));
        }
        for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d"] {
            if let Ok(t) = NaiveDateTime::parse_from_str(s, fmt) {
                return Some(NetTime(t.and_utc().fixed_offset()));
            }
        }
        chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .map(|t| NetTime(t.and_utc().fixed_offset()))
    }

    #[allow(dead_code)]
    pub fn rfc3339(&self) -> String {
        self.0.to_rfc3339_opts(SecondsFormat::AutoSi, false)
    }
}

impl Serialize for NetTime {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        // System.Text.Json writes dates itself, past the encoder, so the '+' of the offset is
        // not escaped the way it would be in an ordinary string.
        let raw = serde_json::value::RawValue::from_string(format!("\"{}\"", self.format()))
            .map_err(serde::ser::Error::custom)?;
        raw.serialize(s)
    }
}

impl<'de> Deserialize<'de> for NetTime {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        NetTime::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("not a date: {s}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_match_dotnet() {
        assert_eq!(format_double(1.0), "1");
        assert_eq!(format_double(0.5), "0.5");
        assert_eq!(format_double(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(format_double(1.0 / 3.0), "0.3333333333333333");
        assert_eq!(format_double(0.00001), "1E-05");
        assert_eq!(format_double(3.3333333333333335e-5), "3.3333333333333335E-05");
        assert_eq!(format_double(0.0001), "0.0001");
    }

    #[test]
    fn strings_are_escaped_like_dotnet() {
        let s = String::from_utf8(to_vec("a\"b\\c<d>&'+`\u{e9}\u{1F600}\n")).unwrap();
        assert_eq!(
            s,
            r#""a\u0022b\\c\u003Cd\u003E\u0026\u0027\u002B\u0060\u00E9\uD83D\uDE00\n""#
        );
    }

    #[test]
    fn times_match_dotnet() {
        let t = NetTime::parse("2026-11-29T19:00:00.1234567+00:00").unwrap();
        assert_eq!(t.format(), "2026-11-29T19:00:00.1234567+00:00");
        let t = NetTime::parse("2026-11-29T19:00:00.5Z").unwrap();
        assert_eq!(t.format(), "2026-11-29T19:00:00.5+00:00");
        assert_eq!(NetTime::min().format(), "0001-01-01T00:00:00+00:00");
    }

    #[test]
    fn indenting_matches_dotnet() {
        let v = serde_json::json!({"a": [], "b": [1, 2], "c": {}});
        let s = String::from_utf8(to_vec_indented(&v)).unwrap();
        assert_eq!(s, "{\n  \"a\": [],\n  \"b\": [\n    1,\n    2\n  ],\n  \"c\": {}\n}");
    }
}
