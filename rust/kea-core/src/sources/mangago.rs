//! mangago.me.
//!
//! A chapter page carries its image list in an inline `var imgsrcs = '...'`: base64 of an
//! AES-128-CBC ciphertext with zero padding. The key and IV are in the site's `chapter.js`,
//! which is wrapped in a char-code packer; it is fetched and unpacked at run time, with the
//! last known values as a fallback. Some images (`cspiclink` URLs) are cut into a 9 x 9 grid and
//! shuffled; the per-image tile order also comes from `chapter.js`, and [`descramble`] puts the
//! tiles back. If the site's bot check refuses a request, Kea reports that and stops;
//! it does not try to get round it.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, KeyIvInit};
use async_trait::async_trait;
use base64::Engine;
use regex::Regex;
use scraper::{Html, Selector};
use tokio::sync::Mutex;
use url::Url;

use super::{absolute, host, squash_whitespace, ProgressFn, Source};
use crate::http::Http;
use crate::models::{Chapter, DownloadProgress, PageImage, Series};
use crate::Error;

const FALLBACK_KEY: &str = "e11adc3949ba59abbe56e057f20f883e";
const FALLBACK_IV: &str = "1234567890abcdef1234567890abcdef";
const FALLBACK_GRID: u32 = 9;
const BASE: &str = "https://www.mangago.me";
/// One page request a second, like other readers for this site.
const PAGE_GAP: Duration = Duration::from_millis(1000);

#[derive(Default)]
pub struct Mangago {
    http: OnceLock<Http>,
    last_request: Mutex<Option<Instant>>,
    keys: Mutex<HashMap<String, ScriptKeys>>,
}

/// What `chapter.js` provides.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptKeys {
    /// The first key and IV in the script, the ones the image list uses.
    pub key: Vec<u8>,
    pub iv: Vec<u8>,
    /// Every key / IV pair the script defines, in order, tried in turn if the first fails.
    pub others: Vec<(Vec<u8>, Vec<u8>)>,
    pub grid: u32,
    pub default_tiles: Option<String>,
    /// (hex marker in the image URL, tile key), checked in order; later matches win.
    pub tile_keys: Vec<(String, String)>,
}

impl Default for ScriptKeys {
    fn default() -> Self {
        ScriptKeys {
            key: hex(FALLBACK_KEY),
            iv: hex(FALLBACK_IV),
            others: Vec::new(),
            grid: FALLBACK_GRID,
            default_tiles: None,
            tile_keys: Vec::new(),
        }
    }
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .filter_map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid regex"))
}

/// Unwraps the `fromCharCode.apply(null, "105k102r40b...")` packer around `chapter.js`.
pub fn unpack_script(js: &str) -> String {
    static PACKED: OnceLock<Regex> = OnceLock::new();
    let packed = re(&PACKED, r#"\(null,\s*"([0-9a-zA-Z]{200,})""#);
    let Some(m) = packed.captures(js) else {
        return js.to_string();
    };
    m[1].split(|c: char| c.is_ascii_alphabetic())
        .filter(|s| !s.is_empty())
        .filter_map(|n| n.parse::<u32>().ok().and_then(char::from_u32))
        .collect()
}

/// The site's "un-order" step: four digits taken out of the string drive a series of swaps.
pub fn dorder(src: &str) -> String {
    let c: Vec<char> = src.chars().collect();
    if c.len() < 41 {
        return src.to_string();
    }
    let k: Vec<usize> = [c[19], c[23], c[31], c[39]]
        .iter()
        .map(|d| d.to_digit(10).unwrap_or(0) as usize)
        .collect();
    let mut s: Vec<char> = Vec::with_capacity(c.len() - 4);
    s.extend_from_slice(&c[..19]);
    s.extend_from_slice(&c[20..23]);
    s.extend_from_slice(&c[24..31]);
    s.extend_from_slice(&c[32..39]);
    s.extend_from_slice(&c[40..]);
    let n = s.len();
    for &kj in k.iter().rev() {
        let mut i = n as isize - 1;
        while i - kj as isize >= 0 {
            if i % 2 != 0 {
                s.swap((i - kj as isize) as usize, i as usize);
            }
            i -= 1;
        }
    }
    s.into_iter().collect()
}

/// Reads the AES key and IV and the tile keys out of an unpacked `chapter.js`.
pub fn parse_script(js: &str) -> ScriptKeys {
    static KEYIV: OnceLock<Regex> = OnceLock::new();
    static GRID: OnceLock<Regex> = OnceLock::new();
    static DEFAULT: OnceLock<Regex> = OnceLock::new();
    static IMGKEYS: OnceLock<Regex> = OnceLock::new();
    static SPECIAL: OnceLock<Regex> = OnceLock::new();
    static SPECIAL_OTHER: OnceLock<Regex> = OnceLock::new();

    let mut out = ScriptKeys::default();
    let mut pending_key: Option<Vec<u8>> = None;
    let mut pairs = Vec::new();
    for c in re(
        &KEYIV,
        r#"var\s+(key|iv)\s*=\s*CryptoJS\.enc\.Hex\.parse\("([0-9a-fA-F]{32})"\)"#,
    )
    .captures_iter(js)
    {
        match (&c[1], pending_key.take()) {
            ("key", _) => pending_key = Some(hex(&c[2])),
            (_, Some(k)) => pairs.push((k, hex(&c[2]))),
            _ => {}
        }
    }
    if let Some((k, iv)) = pairs.first() {
        out.key = k.clone();
        out.iv = iv.clone();
    }
    out.others = pairs.into_iter().skip(1).collect();
    if let Some(c) = re(&GRID, r"widthnum\s*=\s*heightnum\s*=\s*(\d+)").captures(js) {
        out.grid = c[1].parse().unwrap_or(FALLBACK_GRID);
    }
    out.default_tiles = re(&DEFAULT, r#"var key = "([0-9a]+)";"#)
        .captures(js)
        .map(|c| c[1].to_string());
    for c in re(&IMGKEYS, r#"_imgkeys_\["([0-9a-f]{32})"\]="([0-9a]+)""#).captures_iter(js) {
        out.tile_keys.push((c[1].to_string(), c[2].to_string()));
    }
    // Two markers whose keys are themselves "un-ordered" before use; they override the rest.
    if let Some(c) = re(
        &SPECIAL,
        r#"img\.src\.indexOf\("([0-9a-f]{32})"\)>0\?"([0-9a]+)":"([0-9a]+)""#,
    )
    .captures(js)
    {
        let first = c[1].to_string();
        let (yes, no) = (dorder(&c[2]), dorder(&c[3]));
        out.tile_keys.push((first, yes));
        if let Some(o) = re(&SPECIAL_OTHER, r#"\|\|img\.src\.indexOf\("([0-9a-f]{32})"\)>0\)\{"#).captures(js) {
            out.tile_keys.push((o[1].to_string(), no));
        }
    }
    out
}

/// Decrypts an `imgsrcs` value to the list of page links (empty strings for pages this
/// batch leaves out). The trailing flag the site sometimes adds is dropped.
pub fn decrypt_list(encoded: &str, keys: &ScriptKeys) -> Result<Vec<String>, Error> {
    let fallback = (hex(FALLBACK_KEY), hex(FALLBACK_IV));
    let mut first_err = None;
    let candidates = std::iter::once((&keys.key, &keys.iv))
        .chain(keys.others.iter().map(|(k, v)| (k, v)))
        .chain(std::iter::once((&fallback.0, &fallback.1)));
    for (key, iv) in candidates {
        match decrypt_with(encoded, key, iv) {
            Ok(list) => return Ok(list),
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    Err(first_err.unwrap_or_else(|| Error::msg("Could not decrypt the chapter's image list.")))
}

fn decrypt_with(encoded: &str, key: &[u8], iv: &[u8]) -> Result<Vec<String>, Error> {
    type Dec = cbc::Decryptor<aes::Aes128>;
    let mut data = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|_| Error::msg("The chapter's image list is not valid base64."))?;
    if data.is_empty() || data.len() % 16 != 0 {
        return Err(Error::msg("The chapter's image list has an unexpected length."));
    }
    let dec =
        Dec::new_from_slices(key, iv).map_err(|_| Error::msg("The site's image key has an unexpected length."))?;
    let plain = dec
        .decrypt_padded_mut::<NoPadding>(&mut data)
        .map_err(|_| Error::msg("Could not decrypt the chapter's image list."))?;
    let end = plain.iter().rposition(|&b| b != 0).map_or(0, |p| p + 1);
    let mut text = String::from_utf8(plain[..end].to_vec())
        .map_err(|_| Error::msg("Could not decrypt the chapter's image list (wrong key?)."))?;
    let chars: Vec<char> = text.chars().collect();
    if !text.starts_with("http") && chars.len() > 40 && [19, 23, 31, 39].iter().all(|&i| chars[i].is_ascii_digit()) {
        text = dorder(&text);
    }
    let mut parts: Vec<String> = text.split(',').map(str::to_string).collect();
    if parts.last().is_some_and(|p| !p.starts_with("http")) {
        parts.pop();
    }
    if !parts.iter().any(|p| p.starts_with("http")) {
        return Err(Error::msg("Could not decrypt the chapter's image list (wrong key?)."));
    }
    Ok(parts)
}

/// The page script drops the seventh character of a file name when it is a 'z'.
pub fn fix_name(url: &str) -> String {
    let (head, name) = match url.rfind('/') {
        Some(i) => (&url[..=i], &url[i + 1..]),
        None => ("", url),
    };
    let chars: Vec<char> = name.chars().collect();
    if chars.len() > 6 && chars[6] == 'z' {
        let fixed: String = chars[..6].iter().chain(chars[7..].iter()).collect();
        format!("{head}{fixed}")
    } else {
        url.to_string()
    }
}

/// The tile order for a scrambled image, as "grid:key", or `None` when it is not scrambled.
pub fn tile_key_for(url: &str, keys: &ScriptKeys) -> Option<String> {
    if !url.contains("cspiclink") {
        return None;
    }
    let mut key = keys.default_tiles.clone()?;
    for (marker, k) in &keys.tile_keys {
        if url.find(marker.as_str()).is_some_and(|p| p > 0) {
            key = k.clone();
        }
    }
    Some(format!("{}:{key}", keys.grid))
}

/// Puts a scrambled image's tiles back. `spec` is "grid:key" from [`tile_key_for`].
pub fn descramble(img: &image::RgbImage, spec: &str) -> Result<image::RgbImage, Error> {
    let (grid, key) = spec.split_once(':').ok_or_else(|| Error::msg("Bad tile key."))?;
    let n: u32 = grid.parse().map_err(|_| Error::msg("Bad tile key."))?;
    let order: Vec<u32> = key.split('a').map(|s| s.parse().unwrap_or(0)).collect();
    let mut check = order.clone();
    check.sort_unstable();
    if n == 0 || check != (0..n * n).collect::<Vec<_>>() {
        return Err(Error::msg("The image's tile key is not a full set of tiles."));
    }
    let (w, h) = img.dimensions();
    let (tw, th) = (w / n, h / n);
    let mut out = img.clone();
    for (i, &dst) in order.iter().enumerate() {
        let i = i as u32;
        let (sx, sy) = ((i % n) * tw, (i / n) * th);
        let (dx, dy) = ((dst % n) * tw, (dst / n) * th);
        let tile = image::imageops::crop_imm(img, sx, sy, tw, th).to_image();
        image::imageops::replace(&mut out, &tile, dx as i64, dy as i64);
    }
    Ok(out)
}

/// A chapter row from the series page: (title, link).
pub fn parse_chapter_list(html: &str, page_url: &str) -> Vec<(String, String)> {
    let doc = Html::parse_document(html);
    let mut out = Vec::new();
    for css in [
        "table#chapter_table a.chico",
        "table#raws_table a.chico",
        "table.uk-table a.chico",
    ] {
        let sel = Selector::parse(css).expect("valid selector");
        for a in doc.select(&sel) {
            let Some(href) = a.value().attr("href") else { continue };
            let Some(link) = absolute(page_url, href) else { continue };
            let title = squash_whitespace(&a.text().collect::<String>());
            out.push((title, link));
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

fn chapter_number(title: &str) -> Option<f64> {
    static NUM: OnceLock<Regex> = OnceLock::new();
    re(&NUM, r"(?i)\bch(?:apter)?\.?\s*(\d+(?:\.\d+)?)")
        .captures(title)
        .and_then(|c| c[1].parse().ok())
}

fn page_headers(referer: Option<&str>) -> Vec<(&'static str, String)> {
    let mut h = vec![
        (
            "Accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".to_string(),
        ),
        ("Accept-Language", "en-US,en;q=0.9".to_string()),
    ];
    if let Some(r) = referer {
        h.push(("Referer", r.to_string()));
    }
    h
}

/// What one chapter page holds: the encrypted list, the decoder script and the page template.
pub struct ChapterPage {
    pub imgsrcs: Option<String>,
    pub script: Option<String>,
    pub page_template: Option<String>,
    pub total_pages: Option<usize>,
}

pub fn parse_chapter_page(html: &str, page_url: &str) -> ChapterPage {
    static IMGSRCS: OnceLock<Regex> = OnceLock::new();
    static TOTAL: OnceLock<Regex> = OnceLock::new();
    let imgsrcs = re(&IMGSRCS, r#"var\s+imgsrcs\s*=\s*['"]([A-Za-z0-9+/=]+)['"]"#)
        .captures(html)
        .map(|c| c[1].to_string());
    let total_pages = re(&TOTAL, r"total_pages\s*=\s*(\d+)")
        .captures(html)
        .and_then(|c| c[1].parse().ok());
    let doc = Html::parse_document(html);
    let script = doc
        .select(&Selector::parse("script[src*='chapter.js']").expect("valid selector"))
        .next()
        .and_then(|s| s.value().attr("src"))
        .and_then(|s| absolute(page_url, s));
    let page_template = doc
        .select(&Selector::parse("input#curl").expect("valid selector"))
        .next()
        .and_then(|i| i.value().attr("value"))
        .map(str::to_string);
    ChapterPage {
        imgsrcs,
        script,
        page_template,
        total_pages,
    }
}

impl Mangago {
    fn client(&self) -> &Http {
        self.http.get_or_init(Http::new)
    }

    async fn polite_get(&self, url: &str, referer: Option<&str>) -> Result<String, Error> {
        {
            let mut last = self.last_request.lock().await;
            if let Some(t) = *last {
                let since = t.elapsed();
                if since < PAGE_GAP {
                    tokio::time::sleep(PAGE_GAP - since).await;
                }
            }
            *last = Some(Instant::now());
        }
        let text = self.client().get_text(url, &page_headers(referer)).await?;
        if text.contains("cf-mitigated") || text.contains("<title>Just a moment...</title>") {
            return Err(Error::msg(
                "mangago.me asked for a browser check, so Kea cannot read it right now. Try again later.",
            ));
        }
        Ok(text)
    }

    async fn script_keys(&self, script_url: Option<&str>) -> ScriptKeys {
        let Some(url) = script_url else {
            return ScriptKeys::default();
        };
        if let Some(k) = self.keys.lock().await.get(url) {
            return k.clone();
        }
        let keys = match self.client().get_text(url, &[]).await {
            Ok(js) => parse_script(&unpack_script(&js)),
            Err(_) => ScriptKeys::default(),
        };
        self.keys.lock().await.insert(url.to_string(), keys.clone());
        keys
    }
}

#[async_trait]
impl Source for Mangago {
    fn id(&self) -> &'static str {
        "mangago"
    }

    fn matches(&self, url: &Url) -> bool {
        matches!(
            host(url).as_str(),
            "www.mangago.me" | "mangago.me" | "www.mangago.zone" | "mangago.zone"
        )
    }

    fn parse(&self, url: &Url) -> Result<Series, String> {
        let segments: Vec<&str> = url.path().split('/').filter(|s| !s.is_empty()).collect();
        match segments.as_slice() {
            ["read-manga", slug, ..] => Ok(Series {
                source: "mangago",
                key: slug.to_string(),
                name: slug.to_string(),
                url: format!("{BASE}/read-manga/{slug}/"),
            }),
            _ => Err(
                "not a mangago.me comic link \u{2014} use the comic's page, the one with /read-manga/ in the address"
                    .into(),
            ),
        }
    }

    async fn chapters(&self, _http: &Http, series: &Series, progress: ProgressFn<'_>) -> Result<Vec<Chapter>, Error> {
        progress(DownloadProgress::new(
            format!("reading the chapter list of {}", series.name),
            None,
        ));
        let html = self.polite_get(&series.url, None).await?;
        let mut rows = parse_chapter_list(&html, &series.url);
        if rows.is_empty() {
            return Err(Error::msg(format!(
                "No chapters found for {}. The link may be wrong, or mangago.me may have changed its page layout.",
                series.name
            )));
        }
        // The site lists newest first.
        rows.reverse();
        let mut seen = std::collections::HashSet::new();
        Ok(rows
            .into_iter()
            .filter(|(_, link)| seen.insert(link.clone()))
            .map(|(title, link)| Chapter {
                number: chapter_number(&title),
                name: title,
                url: link,
            })
            .collect())
    }

    async fn images(&self, _http: &Http, chapter: &Chapter) -> Result<Vec<PageImage>, Error> {
        let html = self.polite_get(&chapter.url, None).await?;
        let page = parse_chapter_page(&html, &chapter.url);
        let encoded = page.imgsrcs.ok_or_else(|| {
            Error::msg(format!(
                "No images found in chapter '{}' ({}).",
                chapter.name, chapter.url
            ))
        })?;
        let keys = self.script_keys(page.script.as_deref()).await;
        let mut list = decrypt_list(&encoded, &keys)?;
        if let Some(total) = page.total_pages {
            if list.len() < total {
                list.resize(total, String::new());
            }
        }

        // A batch can leave pages out; their own pg-N pages carry them.
        let mut tries = 0;
        while let Some(missing) = list.iter().position(String::is_empty) {
            tries += 1;
            let Some(template) = page.page_template.as_deref() else {
                break;
            };
            if tries > 20 {
                break;
            }
            let path = template.replace("{page}", &(missing + 1).to_string());
            let Some(url) = absolute(&chapter.url, &path) else {
                break;
            };
            let more_html = self.polite_get(&url, Some(&chapter.url)).await?;
            let more = parse_chapter_page(&more_html, &url);
            let Some(enc) = more.imgsrcs else { break };
            let batch = decrypt_list(&enc, &keys)?;
            let mut filled = false;
            for (i, u) in batch.into_iter().enumerate() {
                if i < list.len() && list[i].is_empty() && !u.is_empty() {
                    list[i] = u;
                    filled = true;
                }
            }
            if !filled {
                break;
            }
        }
        if list.iter().any(String::is_empty) {
            return Err(Error::msg(format!(
                "Some pages of chapter '{}' could not be found ({}).",
                chapter.name, chapter.url
            )));
        }
        Ok(list
            .into_iter()
            .map(|u| {
                let extra = tile_key_for(&u, &keys);
                PageImage {
                    url: fix_name(&u),
                    extra,
                }
            })
            .collect())
    }

    fn image_headers(&self, _chapter: &Chapter, _image: &PageImage) -> Vec<(&'static str, String)> {
        vec![
            ("Referer", format!("{BASE}/")),
            ("Accept", "image/avif,image/webp,image/*,*/*;q=0.8".to_string()),
        ]
    }

    fn finish_image(&self, image: &PageImage, bytes: Vec<u8>) -> Result<Vec<u8>, Error> {
        let Some(spec) = &image.extra else { return Ok(bytes) };
        let decoded = image::load_from_memory(&bytes)
            .map_err(|e| Error::msg(format!("Could not read a scrambled image: {e}")))?
            .to_rgb8();
        let fixed = descramble(&decoded, spec)?;
        crate::pdf::encode_jpeg(&image::DynamicImage::ImageRgb8(fixed), 92)
    }
}
