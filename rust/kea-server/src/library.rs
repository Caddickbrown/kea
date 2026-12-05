//! Browses and serves the downloaded files (a port of `Library/LibraryService.cs`).
//!
//! Every path from a caller goes through [`Library::resolve`] first; it is the whole trust
//! boundary. It copies the C# rules exactly: a leading slash is read relative to the library,
//! ".." is resolved textually and must stay inside, and no path may cross a symbolic link.

use std::collections::HashSet;
use std::path::Path;

use kea_core::{natural, netpath};
use serde::Serialize;

use crate::json::{self, NetTime};

pub const META_FILE: &str = ".kea-meta.json";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LibraryEntry {
    pub name: String,
    pub path: String,
    pub is_directory: bool,
    pub size: u64,
    pub modified: NetTime,
    /// Folders only: whether it holds a `.kea-meta.json`, so "Check for new" can work on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_recheck: Option<bool>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LibraryListing {
    pub path: String,
    pub entries: Vec<LibraryEntry>,
    pub breadcrumbs: Vec<LibraryEntry>,
    pub can_recheck: bool,
    pub recheck_interval_days: i32,
}

/// Saved as `.kea-meta.json` in a comic's folder; drives Recheck and the scheduled checks.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct KeaMeta {
    pub url: String,
    pub format: String,
    #[serde(rename = "comicFolders")]
    pub comic_folders: bool,
    #[serde(rename = "chapterFolders")]
    pub chapter_folders: bool,
    #[serde(rename = "lastChapter")]
    pub last_chapter: i32,
    #[serde(rename = "recheckIntervalDays")]
    pub recheck_interval_days: i32,
    #[serde(rename = "lastCheckedAt")]
    pub last_checked_at: Option<NetTime>,
}

impl Default for KeaMeta {
    fn default() -> Self {
        KeaMeta {
            url: String::new(),
            format: "cbz".into(),
            comic_folders: true,
            chapter_folders: false,
            last_chapter: 0,
            recheck_interval_days: 0,
            last_checked_at: None,
        }
    }
}

impl KeaMeta {
    /// Reads a meta file, matching property names ignoring case as the C# reader did.
    pub fn parse(text: &str) -> Option<KeaMeta> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        let obj = v.as_object()?;
        let mut m = KeaMeta::default();
        for (k, v) in obj {
            match k.to_lowercase().as_str() {
                "url" => m.url = v.as_str()?.to_string(),
                "format" => m.format = v.as_str()?.to_string(),
                "comicfolders" => m.comic_folders = v.as_bool()?,
                "chapterfolders" => m.chapter_folders = v.as_bool()?,
                "lastchapter" => m.last_chapter = i32::try_from(v.as_i64()?).ok()?,
                "recheckintervaldays" => m.recheck_interval_days = i32::try_from(v.as_i64()?).ok()?,
                "lastcheckedat" => {
                    m.last_checked_at = if v.is_null() {
                        None
                    } else {
                        Some(NetTime::parse(v.as_str()?)?)
                    }
                }
                _ => {}
            }
        }
        // `url` and `format` cannot be null in the C# type.
        Some(m)
    }

    pub fn to_json(&self) -> Vec<u8> {
        json::to_vec_indented(self)
    }
}

pub struct Library {
    root: String,
}

fn is_symlink(path: &str) -> Result<bool, ()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) => Ok(m.file_type().is_symlink()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(()),
    }
}

impl Library {
    /// Creates the library folder if needed. `library_path` must already be absolute.
    pub fn new(library_path: &str) -> std::io::Result<Self> {
        let root = netpath::full_path(library_path);
        std::fs::create_dir_all(&root)?;
        Ok(Library { root })
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    /// Turns a caller's relative path into an absolute one inside the library, or refuses.
    pub fn resolve(&self, relative: Option<&str>) -> Option<String> {
        let relative = match relative {
            Some(r) if !r.trim().is_empty() && r != "/" => r,
            _ => return Some(self.root.clone()),
        };
        let candidate = relative.replace('\\', "/");
        let candidate = candidate.trim_matches('/');
        if candidate.is_empty() {
            return Some(self.root.clone());
        }
        if candidate.contains('\0') || netpath::is_rooted(candidate) {
            return None;
        }
        let combined = netpath::full_path(&netpath::combine(&self.root, candidate));
        if !self.is_inside_root(&combined) || self.crosses_symlink(&combined) {
            return None;
        }
        Some(combined)
    }

    fn is_inside_root(&self, full: &str) -> bool {
        if netpath::path_eq(full, &self.root) {
            return true;
        }
        let with_sep = if self.root.ends_with('/') {
            self.root.clone()
        } else {
            format!("{}/", self.root)
        };
        netpath::path_starts_with(full, &with_sep)
    }

    fn crosses_symlink(&self, full: &str) -> bool {
        let mut current = full.to_string();
        while !netpath::path_eq(&current, &self.root) {
            match is_symlink(&current) {
                Ok(true) | Err(()) => return true,
                Ok(false) => {}
            }
            match netpath::directory_name(&current) {
                Some(p) if !p.is_empty() && p != current => current = p,
                _ => break,
            }
        }
        false
    }

    fn to_relative(&self, full: &str) -> String {
        let r = netpath::relative_path(&self.root, full);
        if r == "." {
            String::new()
        } else {
            r
        }
    }

    /// Lists one folder, folders first, each in natural order. `None` if refused or not a folder.
    pub fn list(&self, relative: Option<&str>) -> Option<LibraryListing> {
        let full = self.resolve(relative)?;
        if !Path::new(&full).is_dir() {
            return None;
        }
        let mut entries = Vec::new();
        for item in std::fs::read_dir(&full).ok()?.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            let Ok(meta) = std::fs::symlink_metadata(item.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() || name.starts_with('.') {
                continue;
            }
            let item_full = netpath::combine(&full, &name);
            let is_dir = meta.is_dir();
            entries.push(LibraryEntry {
                path: self.to_relative(&item_full),
                name,
                is_directory: is_dir,
                size: if is_dir { 0 } else { meta.len() },
                modified: meta
                    .modified()
                    .map(NetTime::from_system)
                    .unwrap_or_else(|_| NetTime::min()),
                can_recheck: is_dir.then(|| Path::new(&netpath::combine(&item_full, META_FILE)).is_file()),
            });
        }
        // A stable sort, like LINQ's OrderBy: ties keep the directory's own order.
        entries.sort_by(|a, b| {
            b.is_directory
                .cmp(&a.is_directory)
                .then_with(|| natural::compare_listing(&a.name, &b.name))
        });

        let meta_path = netpath::combine(&full, META_FILE);
        let can_recheck = Path::new(&meta_path).is_file();
        let interval = if can_recheck {
            read_meta_file(&meta_path).map_or(0, |m| m.recheck_interval_days)
        } else {
            0
        };
        Some(LibraryListing {
            path: self.to_relative(&full),
            entries,
            breadcrumbs: self.breadcrumbs(&full),
            can_recheck,
            recheck_interval_days: interval,
        })
    }

    fn breadcrumbs(&self, full: &str) -> Vec<LibraryEntry> {
        let crumb = |name: &str, path: &str| LibraryEntry {
            name: name.into(),
            path: path.into(),
            is_directory: true,
            size: 0,
            modified: NetTime::min(),
            can_recheck: None,
        };
        let mut trail = vec![crumb("library", "")];
        let relative = self.to_relative(full);
        let mut running = String::new();
        for segment in relative.split('/').filter(|s| !s.is_empty()) {
            running = if running.is_empty() {
                segment.to_string()
            } else {
                format!("{running}/{segment}")
            };
            trail.push(crumb(segment, &running));
        }
        trail
    }

    pub fn read_meta(&self, relative: Option<&str>) -> Option<KeaMeta> {
        let full = self.resolve(relative)?;
        read_meta_file(&netpath::combine(&full, META_FILE))
    }

    pub fn write_meta(&self, relative: Option<&str>, meta: &KeaMeta) -> bool {
        let Some(full) = self.resolve(relative) else {
            return false;
        };
        if !Path::new(&full).is_dir() {
            return false;
        }
        std::fs::write(netpath::combine(&full, META_FILE), meta.to_json()).is_ok()
    }

    /// Every top-level comic folder whose meta file can be read, in natural name order.
    pub fn comics_with_meta(&self) -> Vec<(String, KeaMeta)> {
        let mut out = Vec::new();
        let Ok(dir) = std::fs::read_dir(&self.root) else {
            return out;
        };
        for item in dir.flatten() {
            if !item.path().is_dir() {
                continue;
            }
            let full = netpath::combine(&self.root, &item.file_name().to_string_lossy());
            if let Some(meta) = read_meta_file(&netpath::combine(&full, META_FILE)) {
                out.push((netpath::relative_path(&self.root, &full), meta));
            }
        }
        out.sort_by(|a, b| natural::compare_listing(&a.0, &b.0));
        out
    }

    /// Top-level comic folders with a schedule switched on.
    pub fn scheduled_comics(&self) -> Vec<(String, KeaMeta)> {
        self.comics_with_meta()
            .into_iter()
            .filter(|(_, m)| m.recheck_interval_days > 0)
            .collect()
    }

    /// Works out what a meta file for a folder without one would say, from the chapter files
    /// in it. Only a top-level comic folder qualifies, as that is where a download saves.
    /// Writes nothing.
    pub fn link_preview(&self, relative: Option<&str>) -> Result<LinkPreview, String> {
        let full = self.resolve(relative).ok_or("No such folder.")?;
        if !Path::new(&full).is_dir() {
            return Err("No such folder.".into());
        }
        let rel = self.to_relative(&full);
        if rel.is_empty() || rel.contains('/') {
            return Err("Only a comic's own folder, at the top of the library, can be linked to its page.".into());
        }
        if Path::new(&netpath::combine(&full, META_FILE)).exists() {
            return Err("This folder already knows its link.".into());
        }
        // Chapter numbers per format: "(7) Name.cbz" files, or "(7) Name" folders of images.
        let kinds = [("cbz", ".cbz"), ("pdf", ".pdf"), ("one-image", ".png"), ("images", "")];
        let mut found: Vec<HashSet<i32>> = vec![HashSet::new(); kinds.len()];
        for item in std::fs::read_dir(&full)
            .map_err(|_| "Could not read that folder.")?
            .flatten()
        {
            let name = item.file_name().to_string_lossy().into_owned();
            let Ok(meta) = std::fs::symlink_metadata(item.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() || name.starts_with('.') {
                continue;
            }
            let Some(number) = chapter_number(&name) else {
                continue;
            };
            let ext = netpath::extension(&name).to_lowercase();
            let kind = if meta.is_dir() {
                kinds.len() - 1
            } else {
                match kinds.iter().position(|(_, e)| !e.is_empty() && *e == ext) {
                    Some(k) => k,
                    None => continue,
                }
            };
            found[kind].insert(number);
        }
        // The format with the most chapters wins; ties go to the earlier one in the list.
        let best = (0..kinds.len())
            .rev()
            .max_by_key(|&k| found[k].len())
            .filter(|&k| !found[k].is_empty())
            .ok_or("No chapter files here (named like (1) Name.cbz), so Kea cannot tell how far it got.")?;
        Ok(LinkPreview {
            folder: rel,
            format: kinds[best].0.into(),
            chapter_folders: best == kinds.len() - 1,
            chapters: found[best].len(),
            last_chapter: found[best].iter().copied().max().unwrap_or(0),
            suggested_url: None,
        })
    }

    /// Resolves a path that must be an existing file.
    pub fn resolve_file(&self, relative: Option<&str>) -> Option<String> {
        let full = self.resolve(relative)?;
        Path::new(&full).is_file().then_some(full)
    }

    /// Deletes a file or folder inside the library. Never the root itself.
    pub fn delete(&self, relative: Option<&str>) -> bool {
        let Some(full) = self.resolve(relative) else {
            return false;
        };
        if netpath::path_eq(&full, &self.root) {
            return false;
        }
        let p = Path::new(&full);
        if p.is_dir() {
            return std::fs::remove_dir_all(p).is_ok();
        }
        if p.is_file() {
            return std::fs::remove_file(p).is_ok();
        }
        false
    }
}

/// What `POST /api/library/link` would write for a folder, as `GET` shows it.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LinkPreview {
    pub folder: String,
    pub format: String,
    pub chapter_folders: bool,
    /// How many chapters of that format are here.
    pub chapters: usize,
    /// The highest chapter number among them; a recheck starts after it.
    pub last_chapter: i32,
    /// A link for this folder from the job history, offered but never written by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_url: Option<String>,
}

/// The number in a chapter name like "(7) The Big Fight.cbz".
fn chapter_number(name: &str) -> Option<i32> {
    let rest = name.strip_prefix('(')?;
    let (digits, _) = rest.split_once(')')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| *n > 0)
}

pub fn read_meta_file(path: &str) -> Option<KeaMeta> {
    KeaMeta::parse(&std::fs::read_to_string(path).ok()?)
}

/// Best-effort content type for a download.
pub fn content_type_for(path: &str) -> &'static str {
    match netpath::extension(path).to_lowercase().as_str() {
        ".pdf" => "application/pdf",
        ".cbz" => "application/vnd.comicbook+zip",
        ".zip" => "application/zip",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_round_trips_in_the_csharp_layout() {
        let m = KeaMeta {
            url: "https://x".into(),
            last_chapter: 3,
            ..Default::default()
        };
        let text = String::from_utf8(m.to_json()).unwrap();
        assert_eq!(
            text,
            "{\n  \"url\": \"https://x\",\n  \"format\": \"cbz\",\n  \"comicFolders\": true,\n  \"chapterFolders\": false,\n  \"lastChapter\": 3,\n  \"recheckIntervalDays\": 0,\n  \"lastCheckedAt\": null\n}"
        );
        assert_eq!(KeaMeta::parse(&text), Some(m));
        assert_eq!(
            KeaMeta::parse("{\"URL\":\"a\",\"LastChapter\":2}")
                .unwrap()
                .last_chapter,
            2
        );
    }
}
