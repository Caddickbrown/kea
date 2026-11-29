//! File and folder names that are legal on Windows, macOS and Linux alike.
//!
//! A straight port of `FileNaming.cs`. Lengths are counted in UTF-16 units, as .NET does, so a
//! long name is cut at the same place.

use std::path::Path;

use crate::netpath;

const ALWAYS_INVALID: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

const RESERVED_STEMS: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Longest name this will emit, leaving room for extensions and parent paths.
pub const MAX_LENGTH: usize = 120;

fn trim_end_dots_spaces(s: &str) -> &str {
    s.trim_end_matches(['.', ' '])
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Keeps the first `n` UTF-16 units. A surrogate pair cut in half is dropped whole.
fn truncate_utf16(s: &str, n: usize) -> &str {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        let w = c.len_utf16();
        if units + w > n {
            return &s[..i];
        }
        units += w;
    }
    s
}

/// Strips characters any supported platform rejects. Returns `fallback` if nothing is left.
pub fn sanitize(name: Option<&str>, fallback: &str) -> String {
    let name = match name {
        Some(n) if !n.trim().is_empty() => n,
        _ => return fallback.to_string(),
    };

    let mut builder = String::with_capacity(name.len());
    for c in name.trim().chars() {
        if c.is_control() {
            continue;
        }
        builder.push(if ALWAYS_INVALID.contains(&c) { ' ' } else { c });
    }

    // Split on spaces, trim each piece, drop empty ones, join with single spaces.
    let cleaned: Vec<&str> = builder
        .split(' ')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut cleaned = trim_end_dots_spaces(&cleaned.join(" ")).to_string();

    if utf16_len(&cleaned) > MAX_LENGTH {
        cleaned = trim_end_dots_spaces(truncate_utf16(&cleaned, MAX_LENGTH)).to_string();
    }
    if cleaned.is_empty() {
        return fallback.to_string();
    }

    let stem = netpath::file_stem(&cleaned);
    if RESERVED_STEMS.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        cleaned = format!("_{cleaned}");
    }
    cleaned
}

/// Names a chapter folder or file, e.g. `(7) The Big Fight`.
pub fn chapter_label(chapter_number: i32, chapter_name: Option<&str>) -> String {
    let fallback = format!("chapter {chapter_number}");
    let safe = sanitize(chapter_name, &fallback);
    sanitize(Some(&format!("({chapter_number}) {safe}")), &fallback)
}

/// Names one downloaded image; the index is zero padded so name order is page order.
pub fn image_file_name(comic: &str, chapter_number: i32, index: usize, extension: &str) -> String {
    let extension = if extension.starts_with('.') {
        extension.to_string()
    } else {
        format!(".{extension}")
    };
    let safe_comic = sanitize(Some(comic), "comic");
    let index = format!("{index:04}");
    let fallback = format!("Ch{chapter_number}.{index}");
    sanitize(Some(&format!("{safe_comic} Ch{chapter_number}.{index}")), &fallback) + &extension
}

/// Appends " (2)", " (3)" ... until the path is free, so a rerun never overwrites.
pub fn ensure_unique(path: &str) -> std::io::Result<String> {
    let taken = |p: &str| Path::new(p).exists();
    if !taken(path) {
        return Ok(path.to_string());
    }
    let dir = netpath::directory_name(path).unwrap_or_default();
    let stem = netpath::file_stem(path);
    let ext = netpath::extension(path);
    for i in 2..10_000 {
        let candidate = netpath::combine(&dir, &format!("{stem} ({i}){ext}"));
        if !taken(&candidate) {
            return Ok(candidate);
        }
    }
    Err(std::io::Error::other(format!(
        "Could not find a free filename near '{path}'."
    )))
}
