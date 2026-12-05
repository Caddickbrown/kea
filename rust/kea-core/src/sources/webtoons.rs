//! webtoons.com, ported from `WebtoonUrl.cs`, `WebtoonScraper.cs` and `WebtoonClient.cs`.

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use async_trait::async_trait;
use regex::Regex;
use scraper::{ElementRef, Html, Selector};
use url::Url;

use super::{host, squash_whitespace, ProgressFn, Source};
use crate::http::Http;
use crate::models::{Chapter, DownloadProgress, PageImage, Series};
use crate::Error;

/// Webtoons serves an interstitial without this consent cookie.
const CONSENT_COOKIE: &str = "pagGDPR=true; needGDPR=false; needCCPA=false; needCOPPA=false";

/// Safety net so a pagination change cannot spin forever.
const MAX_LIST_PAGES: u32 = 200;

pub struct Webtoons;

/// A parsed list link, e.g. `https://www.webtoons.com/en/action/some-comic/list?title_no=1234`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebtoonUrl {
    pub language: String,
    pub genre: String,
    pub slug: String,
    pub title_no: i32,
}

impl WebtoonUrl {
    /// The canonical list link, with tracking and page parameters stripped.
    pub fn list_url(&self) -> String {
        format!(
            "https://www.webtoons.com/{}/{}/{}/list?title_no={}",
            self.language, self.genre, self.slug, self.title_no
        )
    }

    pub fn page_url(&self, page: u32) -> String {
        format!("{}&page={page}", self.list_url())
    }

    /// Parses any text the way `WebtoonUrl.TryParse` did, with the same messages.
    pub fn parse(input: Option<&str>) -> Result<WebtoonUrl, String> {
        let text = match input {
            Some(t) if !t.trim().is_empty() => t.trim(),
            _ => return Err("the line is empty".into()),
        };
        if text.starts_with('/') {
            return Err("only http and https links are supported".into());
        }
        let url = Url::parse(text).map_err(|_| "not a valid URL".to_string())?;
        if url.scheme() != "http" && url.scheme() != "https" {
            return Err("only http and https links are supported".into());
        }
        if !Webtoons.matches(&url) {
            return Err("not a webtoons.com link".into());
        }
        Self::from_url(&url)
    }

    fn from_url(url: &Url) -> Result<WebtoonUrl, String> {
        static PATH: OnceLock<Regex> = OnceLock::new();
        let re =
            PATH.get_or_init(|| Regex::new(r"(?i)^/(?P<lang>[^/]+)/(?P<genre>[^/]+)/(?P<slug>[^/]+)/list/?$").unwrap());
        let caps = re.captures(url.path()).ok_or_else(|| {
            "not a chapter list link \u{2014} use the comic's 'list' page, not a single episode".to_string()
        })?;

        let mut title_no = 0;
        for pair in url.query().unwrap_or("").split('&').filter(|p| !p.is_empty()) {
            let mut parts = pair.splitn(2, '=');
            let (k, v) = (parts.next().unwrap_or(""), parts.next());
            if let Some(v) = v {
                if k.eq_ignore_ascii_case("title_no") {
                    if let Some(n) = parse_int(v) {
                        title_no = n;
                        break;
                    }
                }
            }
        }
        if title_no <= 0 {
            return Err("the link is missing a title_no parameter".into());
        }
        Ok(WebtoonUrl {
            language: caps["lang"].to_string(),
            genre: caps["genre"].to_string(),
            slug: caps["slug"].to_string(),
            title_no,
        })
    }
}

/// `int.TryParse` with the default (Integer) number style.
fn parse_int(s: &str) -> Option<i32> {
    let t = s.trim();
    let t = t.strip_prefix('+').unwrap_or(t);
    if t.is_empty() || !t.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    t.parse::<i32>().ok()
}

fn sel(css: &str) -> Selector {
    Selector::parse(css).expect("valid selector")
}

fn episode_no(href: &str) -> Option<Option<i32>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)[?&]episode_no=(?P<no>\d+)").unwrap());
    // Outer None: no match. Inner None: matched but not a usable number.
    re.captures(href).map(|c| c["no"].parse::<i32>().ok())
}

fn inner_text(el: ElementRef<'_>) -> String {
    el.text().collect()
}

fn chapter_name(anchor: ElementRef<'_>, episode: i32) -> String {
    static SUBJ: OnceLock<Selector> = OnceLock::new();
    static TITLE: OnceLock<Selector> = OnceLock::new();
    let subj = SUBJ.get_or_init(|| sel("span[class*='subj']"));
    let title = TITLE.get_or_init(|| sel("span[class*='title']"));
    let node = anchor.select(subj).next().or_else(|| anchor.select(title).next());
    let name = squash_whitespace(&inner_text(node.unwrap_or(anchor)));
    if name.is_empty() {
        format!("Episode {episode}")
    } else {
        name
    }
}

/// One parsed episode link: (episode_no, href, title).
pub type EpisodeLink = (i32, String, String);

/// Extracts the chapters listed on one page of the list, newest first as the site shows them.
pub fn parse_chapter_list(html: &str) -> Vec<EpisodeLink> {
    let doc = Html::parse_document(html);
    let primary = sel("ul[id='_listUl'] li a[href]");
    let fallback = sel("a[href*='episode_no=']");
    let mut anchors: Vec<ElementRef> = doc.select(&primary).collect();
    if anchors.is_empty() {
        anchors = doc.select(&fallback).collect();
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for a in anchors {
        let href = a.value().attr("href").unwrap_or("").trim().to_string();
        if href.is_empty() {
            continue;
        }
        let Some(Some(no)) = episode_no(&href) else { continue };
        if !seen.insert(no) {
            continue;
        }
        let name = chapter_name(a, no);
        out.push((no, href, name));
    }
    out
}

/// Extracts a chapter's image links from viewer HTML, in reading order.
pub fn parse_chapter_images(html: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    let primary = sel("div[id='_imageList'] img");
    let fallback = sel("img[data-url]");
    let mut nodes: Vec<ElementRef> = doc.select(&primary).collect();
    if nodes.is_empty() {
        nodes = doc.select(&fallback).collect();
    }

    let mut out = Vec::new();
    for n in nodes {
        let mut raw = n.value().attr("data-url").unwrap_or("");
        if raw.trim().is_empty() {
            raw = n.value().attr("src").unwrap_or("");
        }
        if raw.trim().is_empty() {
            continue;
        }
        let mut raw = raw.trim().to_string();
        if raw.starts_with("//") {
            raw = format!("https:{raw}");
        }
        if raw.len() >= 5 && raw[..5].eq_ignore_ascii_case("data:") {
            continue;
        }
        if let Ok(u) = Url::parse(&raw) {
            if u.scheme() == "http" || u.scheme() == "https" {
                out.push(unescape_unreserved(u.as_str()));
            }
        }
    }
    out
}

/// Decodes `%XX` escapes of unreserved characters (letters, digits, `-._~`), as .NET's
/// `Uri` does when it normalises a link. Both forms name the same resource.
fn unescape_unreserved(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                if v.is_ascii_alphanumeric() || matches!(v, b'-' | b'.' | b'_' | b'~') {
                    out.push(v as char);
                    i += 3;
                    continue;
                }
            }
        }
        let c = s[i..].chars().next().unwrap_or('\0');
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn page_headers() -> Vec<(&'static str, String)> {
    vec![
        ("Cookie", CONSENT_COOKIE.to_string()),
        ("Accept", "text/html,application/xhtml+xml".to_string()),
    ]
}

#[async_trait]
impl Source for Webtoons {
    fn id(&self) -> &'static str {
        "webtoons"
    }

    fn matches(&self, url: &Url) -> bool {
        matches!(
            host(url).as_str(),
            "www.webtoons.com" | "webtoons.com" | "m.webtoons.com"
        )
    }

    fn parse(&self, url: &Url) -> Result<Series, String> {
        let w = WebtoonUrl::from_url(url)?;
        Ok(Series {
            source: "webtoons",
            key: w.title_no.to_string(),
            name: w.slug.clone(),
            url: w.list_url(),
        })
    }

    async fn chapters(&self, http: &Http, series: &Series, progress: ProgressFn<'_>) -> Result<Vec<Chapter>, Error> {
        let w = WebtoonUrl::parse(Some(&series.url)).map_err(Error::msg)?;
        // Keyed and sorted by the site's own episode_no, oldest first.
        let mut by_episode: BTreeMap<i32, Chapter> = BTreeMap::new();
        for page in 1..=MAX_LIST_PAGES {
            progress(DownloadProgress::new(format!("scoping tab {page} of {}", w.slug), None));
            let html = match http.get_text(&w.page_url(page), &page_headers()).await {
                Ok(h) => h,
                Err(e) if e.status() == Some(404) => break,
                Err(e) => return Err(e),
            };
            let found = parse_chapter_list(&html);
            if found.is_empty() {
                break;
            }
            // Past the last page the site re-serves the final page, so stop once nothing is new.
            let mut added = 0;
            let page_url = w.page_url(page);
            for (no, href, name) in found {
                let href = super::absolute(&page_url, &href).unwrap_or(href);
                by_episode.entry(no).or_insert_with(|| {
                    added += 1;
                    Chapter {
                        url: href,
                        name,
                        number: Some(no as f64),
                    }
                });
            }
            if added == 0 {
                break;
            }
        }
        if by_episode.is_empty() {
            return Err(Error::msg(format!(
                "No chapters found for {}. The link may be wrong, the comic may be region locked, \
                 or webtoons.com may have changed its page layout.",
                w.slug
            )));
        }
        Ok(by_episode.into_values().collect())
    }

    async fn images(&self, http: &Http, chapter: &Chapter) -> Result<Vec<PageImage>, Error> {
        let html = http.get_text(&chapter.url, &page_headers()).await?;
        let images = parse_chapter_images(&html);
        if images.is_empty() {
            return Err(Error::msg(format!(
                "No images found in chapter '{}' ({}).",
                chapter.name, chapter.url
            )));
        }
        Ok(images.into_iter().map(PageImage::new).collect())
    }

    fn image_headers(&self, chapter: &Chapter, _image: &PageImage) -> Vec<(&'static str, String)> {
        vec![
            ("Cookie", CONSENT_COOKIE.to_string()),
            ("Referer", chapter.url.clone()),
            ("Accept", "image/avif,image/webp,image/*,*/*;q=0.8".to_string()),
        ]
    }
}
