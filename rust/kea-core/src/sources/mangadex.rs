//! mangadex.org, through its public API (https://api.mangadex.org/docs/).
//!
//! The API allows about five requests a second, and the image-server lookup about forty a
//! minute, so calls are spaced out to stay well inside both.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::Mutex;
use url::Url;

use super::{host, ProgressFn, Source};
use crate::http::Http;
use crate::models::{Chapter, DownloadProgress, PageImage, Series};
use crate::Error;

const API: &str = "https://api.mangadex.org";
const API_GAP: Duration = Duration::from_millis(300);
const AT_HOME_GAP: Duration = Duration::from_millis(1600);
const FEED_LIMIT: usize = 500;
/// MangaDex asks API clients to say who they are rather than pose as a browser.
const AGENT: &str = concat!("Kea/", env!("CARGO_PKG_VERSION"), " (self-hosted comic downloader)");

#[derive(Default)]
pub struct MangaDex {
    last_api: Mutex<Option<Instant>>,
    last_at_home: Mutex<Option<Instant>>,
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

async fn wait_turn(slot: &Mutex<Option<Instant>>, gap: Duration) {
    let mut last = slot.lock().await;
    if let Some(t) = *last {
        let since = t.elapsed();
        if since < gap {
            tokio::time::sleep(gap - since).await;
        }
    }
    *last = Some(Instant::now());
}

fn headers() -> Vec<(&'static str, String)> {
    vec![
        ("User-Agent", AGENT.to_string()),
        ("Accept", "application/json".to_string()),
    ]
}

/// Builds a chapter's title, e.g. "Ch. 12 - The Duel", "Vol. 2 Ch. 12" or "Oneshot".
pub fn chapter_title(attrs: &Value) -> String {
    let chapter = attrs["chapter"].as_str().filter(|s| !s.is_empty());
    let title = attrs["title"].as_str().map(str::trim).filter(|s| !s.is_empty());
    match (chapter, title) {
        (Some(c), Some(t)) => format!("Ch. {c} - {t}"),
        (Some(c), None) => format!("Ch. {c}"),
        (None, Some(t)) => t.to_string(),
        (None, None) => "Oneshot".to_string(),
    }
}

/// Reads one page of the chapter feed. Returns the chapters and the total the API reports.
/// Chapters hosted elsewhere, or with no pages, are skipped; when several groups uploaded the
/// same chapter number, the first one is kept.
pub fn parse_feed(body: &Value, seen: &mut HashSet<String>) -> (Vec<Chapter>, usize) {
    let total = body["total"].as_u64().unwrap_or(0) as usize;
    let mut out = Vec::new();
    for item in body["data"].as_array().into_iter().flatten() {
        let attrs = &item["attributes"];
        let Some(id) = item["id"].as_str() else { continue };
        if !attrs["externalUrl"].is_null() || attrs["pages"].as_u64() == Some(0) {
            continue;
        }
        let number = attrs["chapter"].as_str().and_then(|c| c.parse::<f64>().ok());
        let dedupe = match attrs["chapter"].as_str() {
            Some(c) if !c.is_empty() => format!("c{c}"),
            _ => format!("id{id}"),
        };
        if !seen.insert(dedupe) {
            continue;
        }
        out.push(Chapter {
            url: format!("https://mangadex.org/chapter/{id}"),
            name: chapter_title(attrs),
            number,
        });
    }
    (out, total)
}

/// Turns an at-home server answer into page links.
pub fn parse_at_home(body: &Value) -> Result<Vec<String>, Error> {
    let base = body["baseUrl"]
        .as_str()
        .ok_or_else(|| Error::msg("MangaDex gave no image server."))?;
    let hash = body["chapter"]["hash"]
        .as_str()
        .ok_or_else(|| Error::msg("MangaDex gave no chapter hash."))?;
    let files = body["chapter"]["data"]
        .as_array()
        .ok_or_else(|| Error::msg("MangaDex gave no page list."))?;
    Ok(files
        .iter()
        .filter_map(Value::as_str)
        .map(|f| format!("{base}/data/{hash}/{f}"))
        .collect())
}

impl MangaDex {
    async fn get_json(&self, http: &Http, url: &str, at_home: bool) -> Result<Value, Error> {
        wait_turn(&self.last_api, API_GAP).await;
        if at_home {
            wait_turn(&self.last_at_home, AT_HOME_GAP).await;
        }
        let text = http.get_text(url, &headers()).await?;
        let v: Value =
            serde_json::from_str(&text).map_err(|_| Error::msg("MangaDex sent an answer Kea could not read."))?;
        if v["result"].as_str() == Some("error") {
            let detail = v["errors"][0]["detail"].as_str().unwrap_or("unknown error");
            return Err(Error::msg(format!("MangaDex refused the request: {detail}")));
        }
        Ok(v)
    }
}

#[async_trait]
impl Source for MangaDex {
    fn id(&self) -> &'static str {
        "mangadex"
    }

    fn matches(&self, url: &Url) -> bool {
        matches!(host(url).as_str(), "mangadex.org" | "www.mangadex.org")
    }

    fn parse(&self, url: &Url) -> Result<Series, String> {
        let segments: Vec<&str> = url.path().split('/').filter(|s| !s.is_empty()).collect();
        match segments.as_slice() {
            ["title", id, rest @ ..] if is_uuid(id) => {
                let id = id.to_ascii_lowercase();
                let name = rest.first().map(|s| s.to_string()).unwrap_or_else(|| id.clone());
                Ok(Series {
                    source: "mangadex",
                    key: id.clone(),
                    name,
                    url: match rest.first() {
                        Some(slug) => format!("https://mangadex.org/title/{id}/{slug}"),
                        None => format!("https://mangadex.org/title/{id}"),
                    },
                })
            }
            _ => Err(
                "not a MangaDex comic link \u{2014} use the comic's page, the one with /title/ in the address".into(),
            ),
        }
    }

    async fn chapters(&self, http: &Http, series: &Series, progress: ProgressFn<'_>) -> Result<Vec<Chapter>, Error> {
        let mut seen = HashSet::new();
        let mut chapters = Vec::new();
        let mut offset = 0;
        loop {
            progress(DownloadProgress::new(
                format!(
                    "reading the chapter list of {} ({} so far)",
                    series.name,
                    chapters.len()
                ),
                None,
            ));
            let url = format!(
                "{API}/manga/{}/feed?translatedLanguage[]=en&order[volume]=asc&order[chapter]=asc\
                 &limit={FEED_LIMIT}&offset={offset}&contentRating[]=safe&contentRating[]=suggestive\
                 &contentRating[]=erotica&contentRating[]=pornographic",
                series.key
            );
            let body = self.get_json(http, &url, false).await?;
            let count = body["data"].as_array().map_or(0, Vec::len);
            let (page, total) = parse_feed(&body, &mut seen);
            chapters.extend(page);
            offset += count;
            if count == 0 || offset >= total {
                break;
            }
        }
        if chapters.is_empty() {
            return Err(Error::msg(format!(
                "No English chapters found for {} on MangaDex. Some comics are only hosted on other sites.",
                series.name
            )));
        }
        Ok(chapters)
    }

    async fn images(&self, http: &Http, chapter: &Chapter) -> Result<Vec<PageImage>, Error> {
        let id = chapter.url.rsplit('/').next().unwrap_or("");
        let body = self.get_json(http, &format!("{API}/at-home/server/{id}"), true).await?;
        let pages = parse_at_home(&body)?;
        if pages.is_empty() {
            return Err(Error::msg(format!(
                "No images found in chapter '{}' ({}).",
                chapter.name, chapter.url
            )));
        }
        Ok(pages.into_iter().map(PageImage::new).collect())
    }

    fn image_headers(&self, _chapter: &Chapter, _image: &PageImage) -> Vec<(&'static str, String)> {
        vec![("User-Agent", AGENT.to_string())]
    }
}
