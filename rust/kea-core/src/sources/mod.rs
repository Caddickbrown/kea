//! Comic sites. Each site is one file implementing [`Source`], listed once in [`registry`].

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use url::Url;

use crate::http::Http;
use crate::models::{Chapter, DownloadProgress, PageImage, Series};
use crate::Error;

pub mod mangadex;
pub mod mangago;
pub mod webtoons;

/// Reports progress while a source works through a long chapter list.
pub type ProgressFn<'a> = &'a (dyn Fn(DownloadProgress) + Send + Sync);

/// One comic site.
#[async_trait]
pub trait Source: Send + Sync {
    /// Short id, e.g. "webtoons".
    fn id(&self) -> &'static str;

    /// Whether a link belongs to this site (usually a host check).
    fn matches(&self, url: &Url) -> bool;

    /// Reads a link already known to belong to this site. The error is shown to the user.
    fn parse(&self, url: &Url) -> Result<Series, String>;

    /// Every chapter of a comic, oldest first.
    async fn chapters(&self, http: &Http, series: &Series, progress: ProgressFn<'_>) -> Result<Vec<Chapter>, Error>;

    /// A chapter's page images, in reading order.
    async fn images(&self, http: &Http, chapter: &Chapter) -> Result<Vec<PageImage>, Error>;

    /// Headers an image request needs (most CDNs want a referer).
    fn image_headers(&self, chapter: &Chapter, image: &PageImage) -> Vec<(&'static str, String)>;

    /// Turns downloaded bytes into the final image. Most sites need nothing here.
    fn finish_image(&self, _image: &PageImage, bytes: Vec<u8>) -> Result<Vec<u8>, Error> {
        Ok(bytes)
    }
}

/// Every supported site. Adding a site means adding its file and one line here.
pub fn registry() -> &'static [Arc<dyn Source>] {
    static SOURCES: OnceLock<Vec<Arc<dyn Source>>> = OnceLock::new();
    SOURCES.get_or_init(|| {
        vec![
            Arc::new(webtoons::Webtoons),
            Arc::new(mangago::Mangago::default()),
            Arc::new(mangadex::MangaDex::default()),
        ]
    })
}

/// Finds a source by id.
pub fn by_id(id: &str) -> Option<Arc<dyn Source>> {
    registry().iter().find(|s| s.id() == id).cloned()
}

/// Reads one pasted link. The checks and messages before the site check match the C# build.
pub fn parse_link(input: Option<&str>) -> Result<(Arc<dyn Source>, Series), String> {
    let text = match input {
        Some(t) if !t.trim().is_empty() => t.trim(),
        _ => return Err("the line is empty".into()),
    };
    // On Unix, .NET reads "/path" as a file:// link, so it fails the scheme check rather than
    // the URL check. Keep the same message.
    if text.starts_with('/') {
        return Err("only http and https links are supported".into());
    }
    let url = Url::parse(text).map_err(|_| "not a valid URL".to_string())?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("only http and https links are supported".into());
    }
    let source = registry()
        .iter()
        .find(|s| s.matches(&url))
        .ok_or_else(|| "not a link from a site Kea supports (webtoons.com, mangago.me, mangadex.org)".to_string())?;
    let series = source.parse(&url)?;
    Ok((source.clone(), series))
}

/// The lower-cased host of a link, without a leading "www.".
pub(crate) fn host(url: &Url) -> String {
    url.host_str().unwrap_or("").to_ascii_lowercase()
}

/// Makes a link absolute against the page it came from.
pub(crate) fn absolute(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.starts_with("//") {
        return Some(format!("https:{href}"));
    }
    Url::parse(base).ok()?.join(href).ok().map(|u| u.to_string())
}

/// Collapses runs of whitespace to single spaces, like `string.Join(' ', s.Split(null, ...))`.
pub(crate) fn squash_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
