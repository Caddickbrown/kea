//! The shapes passed between the sources, the downloader and the server.

use crate::SaveFormat;

/// A comic on some site, as understood from its link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Series {
    /// The source's id, e.g. "webtoons".
    pub source: &'static str,
    /// Identifies the comic on its site; two links with the same key are the same comic.
    pub key: String,
    /// Display and folder name. For Webtoons this is the URL slug, as before.
    pub name: String,
    /// The canonical link, saved for rechecks.
    pub url: String,
}

/// One chapter, as listed on the series page. Lists are returned oldest first.
#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    /// Where its images are listed.
    pub url: String,
    /// Its title, unsanitised.
    pub name: String,
    /// The site's own chapter or episode number, when it has one.
    pub number: Option<f64>,
}

/// One page image of a chapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageImage {
    pub url: String,
    /// Extra data a source needs to finish the image after download (e.g. an unscramble key).
    pub extra: Option<String>,
}

impl PageImage {
    pub fn new(url: impl Into<String>) -> Self {
        PageImage {
            url: url.into(),
            extra: None,
        }
    }
}

/// A comic queued for download, with the chapter range to fetch (1-based, inclusive).
#[derive(Debug, Clone)]
pub struct SeriesJob {
    pub series: Series,
    pub start: i32,
    pub end: Option<i32>,
}

impl SeriesJob {
    pub fn new(series: Series, start: i32, end: Option<i32>) -> Result<Self, String> {
        if start < 1 {
            return Err("The start chapter must be greater than zero.".into());
        }
        if matches!(end, Some(e) if e < 1) {
            return Err("The end chapter must be greater than zero.".into());
        }
        if matches!(end, Some(e) if e < start) {
            return Err("The start chapter must be smaller than the end chapter.".into());
        }
        Ok(SeriesJob { series, start, end })
    }

    pub fn name(&self) -> &str {
        &self.series.name
    }

    /// Clamps the range against how many chapters exist. Returns a 0-based half-open range.
    pub fn resolve_range(&self, available: usize) -> (usize, usize) {
        let available = available as i64;
        let start = (self.start as i64 - 1).min(available);
        let end = (self.end.map(i64::from).unwrap_or(available)).min(available);
        (start as usize, start.max(end) as usize)
    }
}

/// Everything the downloader needs beyond the queue itself.
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    pub save_path: String,
    pub format: SaveFormat,
    pub comic_folders: bool,
    pub chapter_folders: bool,
    pub max_parallel_downloads: usize,
    pub max_stitched_height: u32,
}

/// A progress update. `fraction` is overall completion between 0 and 1, when known.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadProgress {
    pub status: String,
    pub fraction: Option<f64>,
}

impl DownloadProgress {
    pub fn new(status: impl Into<String>, fraction: Option<f64>) -> Self {
        DownloadProgress {
            status: status.into(),
            fraction,
        }
    }
}

/// The outcome of one chapter. `chapter_number` is 1-based within the comic's list.
#[derive(Debug, Clone, PartialEq)]
pub struct ChapterResult {
    pub comic: String,
    pub chapter_number: i32,
    pub name: String,
    pub output_path: Option<String>,
    pub error: Option<String>,
}

/// The outcome of a whole queue.
#[derive(Debug, Clone, Default)]
pub struct DownloadReport {
    pub chapters: Vec<ChapterResult>,
}

impl DownloadReport {
    pub fn succeeded(&self) -> usize {
        self.chapters.iter().filter(|c| c.error.is_none()).count()
    }
    pub fn failed(&self) -> usize {
        self.chapters.iter().filter(|c| c.error.is_some()).count()
    }
}
