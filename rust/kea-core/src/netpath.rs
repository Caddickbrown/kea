//! Path helpers that behave like .NET's `System.IO.Path` on Unix.
//!
//! The C# server builds every library path with `Path.Combine`, `Path.GetFullPath` and
//! `Path.GetRelativePath`. Their rules differ from `std::path` in small ways (".." is resolved
//! textually, trailing slashes are kept, and so on), and the library's trust boundary and the
//! paths reported in the API depend on those rules, so they are copied here exactly.

/// True on Linux, where .NET compares paths case-sensitively. macOS compares ignoring case.
pub fn case_sensitive() -> bool {
    cfg!(target_os = "linux")
}

/// Compares two paths the way .NET's `PathInternal.StringComparison` does on this OS.
pub fn path_eq(a: &str, b: &str) -> bool {
    if case_sensitive() {
        a == b
    } else {
        upper(a) == upper(b)
    }
}

/// `string.StartsWith` with the OS path comparison.
pub fn path_starts_with(s: &str, prefix: &str) -> bool {
    if case_sensitive() {
        s.starts_with(prefix)
    } else {
        let s: Vec<u16> = upper(s);
        let p: Vec<u16> = upper(prefix);
        s.starts_with(&p)
    }
}

fn upper(s: &str) -> Vec<u16> {
    s.encode_utf16().map(upper_unit).collect()
}

/// Ordinal-ignore-case folding of one UTF-16 unit (simple upper-case mapping).
pub fn upper_unit(u: u16) -> u16 {
    match char::from_u32(u as u32) {
        Some(c) => {
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(single), None) if (single as u32) <= 0xFFFF => single as u32 as u16,
                _ => u,
            }
        }
        None => u,
    }
}

pub fn is_rooted(path: &str) -> bool {
    path.starts_with('/')
}

/// `Path.Combine(a, b)`.
pub fn combine(a: &str, b: &str) -> String {
    if b.is_empty() {
        return a.to_string();
    }
    if a.is_empty() || is_rooted(b) {
        return b.to_string();
    }
    if a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

/// `Path.GetFullPath`, resolving relative paths against the working directory.
pub fn full_path(path: &str) -> String {
    let path = if is_rooted(path) {
        path.to_string()
    } else {
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "/".to_string());
        combine(&cwd, path)
    };
    let collapsed = remove_relative_segments(&path, 1);
    if collapsed.is_empty() {
        "/".to_string()
    } else {
        collapsed
    }
}

/// `PathInternal.RemoveRelativeSegments`, ported line for line. Works on UTF-16 units.
fn remove_relative_segments(path: &str, root_length: usize) -> String {
    let p: Vec<u16> = path.encode_utf16().collect();
    let sep = b'/' as u16;
    let dot = b'.' as u16;
    let is_sep = |c: u16| c == sep;
    let mut skip = root_length;
    if skip > 0 && skip <= p.len() && is_sep(p[skip - 1]) {
        skip -= 1;
    }
    let mut sb: Vec<u16> = Vec::with_capacity(p.len());
    if skip > 0 {
        sb.extend_from_slice(&p[..skip]);
    }
    let mut i = skip;
    while i < p.len() {
        let c = p[i];
        if is_sep(c) && i + 1 < p.len() {
            if is_sep(p[i + 1]) {
                i += 1;
                continue;
            }
            if (i + 2 == p.len() || is_sep(p[i + 2])) && p[i + 1] == dot {
                i += 2;
                continue;
            }
            if i + 2 < p.len() && (i + 3 == p.len() || is_sep(p[i + 3])) && p[i + 1] == dot && p[i + 2] == dot {
                let mut s = sb.len() as isize - 1;
                while s >= skip as isize {
                    if is_sep(sb[s as usize]) {
                        let keep = if i + 3 >= p.len() && s as usize == skip {
                            s as usize + 1
                        } else {
                            s as usize
                        };
                        sb.truncate(keep);
                        break;
                    }
                    s -= 1;
                }
                if s < skip as isize {
                    sb.truncate(skip);
                }
                i += 3;
                continue;
            }
        }
        sb.push(c);
        i += 1;
    }
    String::from_utf16_lossy(&sb)
}

/// `Path.GetFileName`.
pub fn file_name(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

/// `Path.GetDirectoryName`, for rooted Unix paths. `None` for the root itself.
pub fn directory_name(path: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let root_len = if is_rooted(path) { 1 } else { 0 };
    let mut end = path.len();
    // Walk back over the file name.
    while end > root_len && !path[..end].ends_with('/') {
        end -= path[..end].chars().next_back().map(char::len_utf8).unwrap_or(1);
    }
    if end <= root_len {
        return if root_len > 0 && path.len() > root_len {
            Some("/".to_string())
        } else if root_len == 0 {
            // A bare relative name: .NET gives an empty string, not null.
            Some(String::new())
        } else {
            None
        };
    }
    // Trim the separators between the directory and the name.
    let mut dir_end = end;
    while dir_end > root_len && path[..dir_end].ends_with('/') {
        dir_end -= 1;
    }
    let dir = &path[..dir_end];
    Some(remove_duplicate_separators(dir))
}

fn remove_duplicate_separators(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut last_sep = false;
    for c in path.chars() {
        if c == '/' {
            if last_sep {
                continue;
            }
            last_sep = true;
        } else {
            last_sep = false;
        }
        out.push(c);
    }
    out
}

/// `Path.GetExtension`: from the last dot of the file name, empty when the dot is last.
pub fn extension(path: &str) -> &str {
    let name = file_name(path);
    match name.rfind('.') {
        Some(i) if i + 1 < name.len() => &name[i..],
        _ => "",
    }
}

/// `Path.GetFileNameWithoutExtension`.
pub fn file_stem(path: &str) -> &str {
    let name = file_name(path);
    match name.rfind('.') {
        Some(i) => &name[..i],
        None => name,
    }
}

/// `Path.TrimEndingDirectorySeparator`.
pub fn trim_end_separator(path: &str) -> &str {
    if path.len() > 1 && path.ends_with('/') {
        &path[..path.len() - 1]
    } else {
        path
    }
}

fn equal_starting_count(a: &[u16], b: &[u16], ignore_case: bool) -> usize {
    a.iter()
        .zip(b.iter())
        .take_while(|(x, y)| {
            if ignore_case {
                upper_unit(**x) == upper_unit(**y)
            } else {
                x == y
            }
        })
        .count()
}

fn common_path_length(first: &[u16], second: &[u16], ignore_case: bool) -> usize {
    let sep = b'/' as u16;
    let mut common = equal_starting_count(first, second, ignore_case);
    if common == 0 {
        return 0;
    }
    if common == first.len() && (common == second.len() || second[common] == sep) {
        return common;
    }
    if common == second.len() && first[common] == sep {
        return common;
    }
    while common > 0 && first[common - 1] != sep {
        common -= 1;
    }
    common
}

/// `Path.GetRelativePath(relativeTo, path)`.
pub fn relative_path(relative_to: &str, path: &str) -> String {
    let rel = full_path(relative_to);
    let pth = full_path(path);
    let ignore_case = !case_sensitive();
    let r: Vec<u16> = rel.encode_utf16().collect();
    let p: Vec<u16> = pth.encode_utf16().collect();
    let sep = b'/' as u16;

    let mut common = common_path_length(&r, &p, ignore_case);
    if common == 0 {
        return pth;
    }
    let mut rel_len = r.len();
    if r.last() == Some(&sep) {
        rel_len -= 1;
    }
    let path_ends_sep = p.last() == Some(&sep);
    let mut path_len = p.len();
    if path_ends_sep {
        path_len -= 1;
    }
    if rel_len == path_len && common >= rel_len {
        return ".".to_string();
    }
    let mut sb: Vec<u16> = Vec::new();
    if common < rel_len {
        sb.extend("..".encode_utf16());
        for &c in &r[common + 1..rel_len] {
            if c == sep {
                sb.push(sep);
                sb.extend("..".encode_utf16());
            }
        }
    } else if common < p.len() && p[common] == sep {
        common += 1;
    }
    let mut diff = path_len as isize - common as isize;
    if path_ends_sep {
        diff += 1;
    }
    if diff > 0 {
        if !sb.is_empty() {
            sb.push(sep);
        }
        sb.extend_from_slice(&p[common..common + diff as usize]);
    }
    String::from_utf16_lossy(&sb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_path_resolves_dots_textually() {
        assert_eq!(full_path("/lib/a/.."), "/lib");
        assert_eq!(full_path("/lib/.."), "/");
        assert_eq!(full_path("/lib/a/../"), "/lib/");
        assert_eq!(full_path("/lib/./a"), "/lib/a");
        assert_eq!(full_path("/lib//a"), "/lib/a");
        assert_eq!(full_path("/lib/a/."), "/lib/a");
        assert_eq!(full_path("/lib/../../x"), "/x");
        assert_eq!(full_path("/lib/....//x"), "/lib/..../x");
    }

    #[test]
    fn relative_paths_match_dotnet() {
        assert_eq!(relative_path("/lib", "/lib"), ".");
        assert_eq!(relative_path("/lib", "/lib/a/b"), "a/b");
        assert_eq!(relative_path("/lib", "/other/x"), "../other/x");
        assert_eq!(relative_path("/lib", "/library2"), "../library2");
        assert_eq!(relative_path("/lib/", "/lib/a"), "a");
    }

    #[test]
    fn names_and_extensions() {
        assert_eq!(extension("/a/b.pdf"), ".pdf");
        assert_eq!(extension("/a/b."), "");
        assert_eq!(file_stem("a.tar.gz"), "a.tar");
        assert_eq!(file_stem(".hidden"), "");
        assert_eq!(directory_name("/lib/a"), Some("/lib".into()));
        assert_eq!(directory_name("/lib"), Some("/".into()));
        assert_eq!(directory_name("/"), None);
        assert_eq!(directory_name("a"), Some(String::new()));
        assert_eq!(directory_name("a/b"), Some("a".into()));
    }
}
