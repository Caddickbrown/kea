//! The HTTP API, route for route and shape for shape as `Kea.Web/Program.cs`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path as UrlPath, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use futures::StreamExt;
use kea_core::{natural, netpath, packaging, SaveFormat};
use serde::Serialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::access::{self, AccessControl, AccessDecision};
use crate::config::KeaOptions;
use crate::jobs::{BodyError, JobQueue, JobRequest, SubmitError};
use crate::json::{self, NetTime};
use crate::library::{self, Library};

pub struct AppState {
    pub options: KeaOptions,
    pub access: AccessControl,
    pub library: Arc<Library>,
    pub queue: Arc<JobQueue>,
    pub stopping: CancellationToken,
    /// Where the built web UI lives.
    pub wwwroot: String,
}

type AppStateRef = State<Arc<AppState>>;

const JSON_TYPE: &str = "application/json; charset=utf-8";

fn json_response<T: Serialize + ?Sized>(status: StatusCode, value: &T) -> Response {
    let mut r = Response::new(Body::from(json::to_vec(value)));
    *r.status_mut() = status;
    r.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(JSON_TYPE));
    r
}

fn ok<T: Serialize + ?Sized>(value: &T) -> Response {
    json_response(StatusCode::OK, value)
}

fn error(status: StatusCode, message: &str) -> Response {
    json_response(status, &json!({ "error": message }))
}

fn bare(status: StatusCode) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = status;
    r
}

/// Query values by name, ignoring case; the first value wins.
fn query(uri: &Uri) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (k, v) in form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
        out.entry(k.to_lowercase()).or_insert_with(|| v.into_owned());
    }
    out
}

fn path_param(uri: &Uri) -> Option<String> {
    query(uri).remove("path")
}

fn peer(req: &Request) -> Option<std::net::IpAddr> {
    req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip())
}

fn token_from(headers: &HeaderMap) -> (Option<String>, Option<String>) {
    let header = headers
        .get(access::HEADER_NAME)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
    let cookie = headers
        .get_all(header::COOKIE)
        .iter()
        .find_map(|v| access::find_cookie(&String::from_utf8_lossy(v.as_bytes()), access::COOKIE_NAME));
    (header, cookie)
}

fn decide(state: &AppState, req: &Request) -> AccessDecision {
    let (header, cookie) = token_from(req.headers());
    state.access.check(peer(req), header.as_deref(), cookie.as_deref())
}

fn starts_with_segments(path: &str, prefix: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p == prefix || p.starts_with(&format!("{prefix}/"))
}

/// Everything under /api is closed unless the request passes the access check, except the
/// login endpoint, the config probe the login page needs, and the bare health probe.
async fn guard(State(state): AppStateRef, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let open = !starts_with_segments(&path, "/api")
        || starts_with_segments(&path, "/api/auth/login")
        || starts_with_segments(&path, "/api/config")
        || path.eq_ignore_ascii_case("/api/health");
    if open {
        return next.run(req).await;
    }
    let decision = decide(&state, &req);
    if decision == AccessDecision::Allowed {
        return next.run(req).await;
    }
    let message = if decision == AccessDecision::TokenRequired {
        "An access token is required."
    } else {
        "This server only answers local requests. Set an access token to use it remotely."
    };
    json_response(
        StatusCode::UNAUTHORIZED,
        &json!({ "error": message, "reason": decision.name() }),
    )
}

async fn config(State(state): AppStateRef, req: Request) -> Response {
    let formats: Vec<_> = SaveFormat::ALL
        .iter()
        .map(|f| json!({ "value": f.cli_name(), "label": f.display_name() }))
        .collect();
    ok(&json!({
        "tokenRequired": state.access.token_required(),
        "authenticated": decide(&state, &req) == AccessDecision::Allowed,
        "formats": formats,
        "maxUrlsPerJob": state.options.max_urls_per_job,
    }))
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            let media = v.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            media == "application/json" || media.ends_with("+json")
        })
        .unwrap_or(false)
}

async fn login(State(state): AppStateRef, headers: HeaderMap, body: Bytes) -> Response {
    // The C# endpoint read the body first and had no handler for a bad one: a 500.
    if !is_json(&headers) {
        return bare(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let token: Option<String> = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(serde_json::Value::Null) => None,
        Ok(serde_json::Value::Object(o)) => {
            let mut t = None;
            for (k, v) in o {
                if k.eq_ignore_ascii_case("token") {
                    t = match v {
                        serde_json::Value::String(s) => Some(s),
                        serde_json::Value::Null => None,
                        _ => return bare(StatusCode::INTERNAL_SERVER_ERROR),
                    };
                }
            }
            t
        }
        _ => return bare(StatusCode::INTERNAL_SERVER_ERROR),
    };
    if !state.access.token_required() {
        return error(StatusCode::BAD_REQUEST, "This server has no access token configured.");
    }
    let Some(token) = token.filter(|t| state.access.is_valid_token(Some(t))) else {
        return error(StatusCode::UNAUTHORIZED, "That token was not accepted.");
    };
    let mut r = ok(&json!({ "ok": true }));
    let cookie = format!(
        "{}={}; max-age=2592000; path=/; samesite=strict; httponly",
        access::COOKIE_NAME,
        access::escape_cookie(&token)
    );
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        r.headers_mut().insert(header::SET_COOKIE, v);
    }
    r
}

async fn logout() -> Response {
    let mut r = ok(&json!({ "ok": true }));
    r.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("kea_token=; expires=Thu, 01 Jan 1970 00:00:00 GMT; path=/"),
    );
    r
}

fn submit_response(result: Result<crate::jobs::JobView, SubmitError>) -> Response {
    match result {
        Ok(view) => ok(&view),
        Err(SubmitError::Invalid(m)) => error(StatusCode::BAD_REQUEST, &m),
        Err(SubmitError::Full(m)) => error(StatusCode::SERVICE_UNAVAILABLE, &m),
    }
}

async fn create_job(State(state): AppStateRef, headers: HeaderMap, body: Bytes) -> Response {
    if !is_json(&headers) {
        return bare(StatusCode::INTERNAL_SERVER_ERROR);
    }
    match JobRequest::from_body(&body) {
        Ok(Some(request)) => submit_response(state.queue.submit(request)),
        Ok(None) => error(StatusCode::BAD_REQUEST, "Empty request."),
        Err(BodyError::Invalid(m)) => error(StatusCode::BAD_REQUEST, &format!("Could not read the request: {m}")),
        Err(BodyError::NullUrls) => bare(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn list_jobs(State(state): AppStateRef) -> Response {
    ok(&state.queue.list())
}

fn job_id(id: &str) -> Option<Uuid> {
    Uuid::parse_str(id.trim_matches(|c| c == '(' || c == ')')).ok()
}

async fn get_job(State(state): AppStateRef, UrlPath(id): UrlPath<String>) -> Response {
    let Some(id) = job_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Not a job id.");
    };
    match state.queue.get(id) {
        Some(job) => ok(&job),
        None => error(StatusCode::NOT_FOUND, "No such job."),
    }
}

async fn cancel_job(State(state): AppStateRef, UrlPath(id): UrlPath<String>) -> Response {
    let Some(id) = job_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Not a job id.");
    };
    if state.queue.cancel(id) {
        ok(&json!({ "ok": true }))
    } else {
        error(StatusCode::BAD_REQUEST, "That job is not running.")
    }
}

async fn delete_job(State(state): AppStateRef, UrlPath(id): UrlPath<String>) -> Response {
    let Some(id) = job_id(&id) else {
        return error(StatusCode::BAD_REQUEST, "Not a job id.");
    };
    if state.queue.remove(id) {
        ok(&json!({ "ok": true }))
    } else {
        error(StatusCode::BAD_REQUEST, "That job is still running, or does not exist.")
    }
}

/// Server-sent events: one `event:` / `data:` pair per job change.
async fn events(State(state): AppStateRef) -> Response {
    let rx = state.queue.subscribe();
    let stop = state.stopping.clone();
    let updates = tokio_stream::wrappers::BroadcastStream::new(rx)
        // A client too slow to keep up just misses some updates, as before.
        .filter_map(|e| async move { e.ok() })
        .map(|e| {
            let data = String::from_utf8(json::to_vec(&e.job)).unwrap_or_default();
            Ok::<Bytes, std::io::Error>(Bytes::from(format!("event: {}\ndata: {data}\n\n", e.kind)))
        })
        .take_until(async move { stop.cancelled().await });
    let first = futures::stream::once(async { Ok::<Bytes, std::io::Error>(Bytes::from_static(b": connected\n\n")) });
    let mut r = Response::new(Body::from_stream(first.chain(updates)));
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    r
}

async fn library_list(State(state): AppStateRef, uri: Uri) -> Response {
    match state.library.list(path_param(&uri).as_deref()) {
        Some(listing) => ok(&listing),
        None => error(StatusCode::NOT_FOUND, "No such folder."),
    }
}

async fn library_delete(State(state): AppStateRef, uri: Uri) -> Response {
    if state.library.delete(path_param(&uri).as_deref()) {
        ok(&json!({ "ok": true }))
    } else {
        error(StatusCode::BAD_REQUEST, "Could not delete that.")
    }
}

/// `Content-Disposition` as ASP.NET writes it for a named download.
pub fn content_disposition(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| if c.is_ascii() && !c.is_ascii_control() { c } else { '_' })
        .collect();
    let needs_quotes = ascii.chars().any(|c| " ()<>@,;:\\\"/[]?={}\t".contains(c));
    let plain = if needs_quotes {
        format!("\"{}\"", ascii.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        ascii
    };
    let star = encode_5987(name);
    format!("attachment; filename={plain}; filename*=UTF-8''{star}")
}

/// RFC 5987 encoding, keeping `attr-char` as .NET does.
fn encode_5987(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Parses a single `bytes=` range against a file length.
fn parse_range(value: &str, len: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = value.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None; // several ranges: send the whole file
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    let range = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 {
            return Some(Err(()));
        }
        (len.saturating_sub(n), len.saturating_sub(1))
    } else {
        let start: u64 = a.parse().ok()?;
        let end: u64 = if b.is_empty() {
            len.saturating_sub(1)
        } else {
            b.parse::<u64>().ok()?.min(len.saturating_sub(1))
        };
        if start >= len || (!b.is_empty() && b.parse::<u64>().ok()? < start) {
            return Some(Err(()));
        }
        (start, end)
    };
    if len == 0 {
        return Some(Err(()));
    }
    Some(Ok(range))
}

/// Sends a file with ranges and Last-Modified, like `Results.File(..., enableRangeProcessing: true)`.
async fn send_file(path: &str, content_type: &str, name: &str, headers: &HeaderMap, ranges: bool) -> Response {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return bare(StatusCode::NOT_FOUND);
    };
    let Ok(meta) = file.metadata().await else {
        return bare(StatusCode::NOT_FOUND);
    };
    let len = meta.len();
    let modified = meta.modified().ok();

    let mut status = StatusCode::OK;
    let mut range = None;
    if ranges {
        if let Some(value) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
            match parse_range(value, len) {
                Some(Ok(r)) => {
                    status = StatusCode::PARTIAL_CONTENT;
                    range = Some(r);
                }
                Some(Err(())) => {
                    let mut r = bare(StatusCode::RANGE_NOT_SATISFIABLE);
                    let h = r.headers_mut();
                    if let Ok(v) = HeaderValue::from_str(&format!("bytes */{len}")) {
                        h.insert(header::CONTENT_RANGE, v);
                    }
                    file_headers(h, content_type, Some(name), modified, None);
                    h.insert(header::CONTENT_LENGTH, HeaderValue::from(0));
                    return r;
                }
                None => {}
            }
        }
    }

    let (start, count) = match range {
        Some((a, b)) => (a, b - a + 1),
        None => (0, len),
    };
    if start > 0 && file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return bare(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let stream = tokio_util::io::ReaderStream::with_capacity(file.take(count), 64 * 1024);
    let mut r = Response::new(Body::from_stream(stream));
    *r.status_mut() = status;
    let h = r.headers_mut();
    file_headers(h, content_type, Some(name), if ranges { modified } else { None }, None);
    if !ranges {
        h.remove(header::ACCEPT_RANGES);
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(count));
    if let Some((a, b)) = range {
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {a}-{b}/{len}")) {
            h.insert(header::CONTENT_RANGE, v);
        }
    }
    r
}

/// Content type, disposition, ranges, Last-Modified and ETag, as ASP.NET sets them.
fn file_headers(
    h: &mut HeaderMap,
    content_type: &str,
    name: Option<&str>,
    modified: Option<std::time::SystemTime>,
    etag: Option<String>,
) {
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type).unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    if let Some(name) = name {
        if let Ok(v) = HeaderValue::from_str(&content_disposition(name)) {
            h.insert(header::CONTENT_DISPOSITION, v);
        }
    }
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(m) = modified {
        if let Ok(v) = HeaderValue::from_str(&httpdate::fmt_http_date(m)) {
            h.insert(header::LAST_MODIFIED, v);
        }
    }
    if let Some(e) = etag.and_then(|e| HeaderValue::from_str(&e).ok()) {
        h.insert(header::ETAG, e);
    }
}

/// The content types ASP.NET's static file provider gives the files the web UI is made of.
/// Like ASP.NET, a file of any other type is not served.
fn static_content_type(path: &str) -> Option<&'static str> {
    Some(match netpath::extension(path).to_lowercase().as_str() {
        ".html" | ".htm" => "text/html",
        ".js" | ".mjs" => "text/javascript",
        ".css" => "text/css",
        ".svg" => "image/svg+xml",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        ".ico" => "image/x-icon",
        ".json" => "application/json",
        ".webmanifest" => "application/manifest+json",
        ".woff" => "application/font-woff",
        ".woff2" => "font/woff2",
        ".ttf" => "application/x-font-ttf",
        ".txt" => "text/plain",
        ".map" => "text/plain",
        ".xml" => "text/xml",
        _ => return None,
    })
}

/// Serves the built web UI from `wwwroot`, with `index.html` for folders, ETag and
/// Last-Modified (both computed the way ASP.NET's static file middleware does) and 304s.
async fn static_file(State(state): AppStateRef, method: Method, uri: Uri, headers: HeaderMap) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return bare(StatusCode::NOT_FOUND);
    }
    let path = percent_encoding::percent_decode_str(uri.path())
        .decode_utf8_lossy()
        .into_owned();
    if path
        .split('/')
        .any(|s| s == ".." || s.starts_with('.') && !s.is_empty() && s != ".well-known")
        || path.contains('\\')
        || path.contains('\0')
    {
        return bare(StatusCode::NOT_FOUND);
    }
    let mut full = format!("{}{}", state.wwwroot.trim_end_matches('/'), path);
    if std::path::Path::new(&full).is_dir() {
        if !path.ends_with('/') {
            // ASP.NET redirects a folder without its trailing slash.
            let mut r = bare(StatusCode::MOVED_PERMANENTLY);
            let q = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
            if let Ok(v) = HeaderValue::from_str(&format!("{path}/{q}")) {
                r.headers_mut().insert(header::LOCATION, v);
            }
            return r;
        }
        full = format!("{full}index.html");
    }
    let Some(content_type) = static_content_type(&full) else {
        return bare(StatusCode::NOT_FOUND);
    };
    let Ok(meta) = tokio::fs::metadata(&full).await else {
        return bare(StatusCode::NOT_FOUND);
    };
    if !meta.is_file() {
        return bare(StatusCode::NOT_FOUND);
    }
    let len = meta.len();
    let modified = meta.modified().ok().map(|m| {
        // Whole seconds, as HTTP dates have no finer resolution.
        let secs = m
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)
    });
    let etag = modified.map(|m| {
        // DateTimeOffset.ToFileTime(): 100 ns ticks since 1601, XOR the length, in hex.
        let unix = m
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0) as i64;
        let file_time = (unix + 11_644_473_600) * 10_000_000;
        format!("\"{:x}\"", file_time ^ len as i64)
    });

    let not_modified = match (headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()), &etag) {
        (Some(inm), Some(e)) => inm.split(',').any(|t| t.trim() == e || t.trim() == "*"),
        _ => match (
            headers
                .get(header::IF_MODIFIED_SINCE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| httpdate::parse_http_date(v).ok()),
            modified,
        ) {
            (Some(since), Some(m)) => m <= since,
            _ => false,
        },
    };
    if not_modified {
        let mut r = bare(StatusCode::NOT_MODIFIED);
        let h = r.headers_mut();
        file_headers(h, content_type, None, modified, etag);
        h.remove(header::CONTENT_TYPE);
        return r;
    }
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        match tokio::fs::File::open(&full).await {
            Ok(f) => Body::from_stream(tokio_util::io::ReaderStream::with_capacity(f, 64 * 1024)),
            Err(_) => return bare(StatusCode::NOT_FOUND),
        }
    };
    let mut r = Response::new(body);
    let h = r.headers_mut();
    file_headers(h, content_type, None, modified, etag);
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    r
}

async fn library_file(State(state): AppStateRef, uri: Uri, headers: HeaderMap) -> Response {
    let Some(full) = state.library.resolve_file(path_param(&uri).as_deref()) else {
        return error(StatusCode::NOT_FOUND, "No such file.");
    };
    send_file(
        &full,
        library::content_type_for(&full),
        netpath::file_name(&full),
        &headers,
        true,
    )
    .await
}

async fn library_schedule(State(state): AppStateRef, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    // Body binding as minimal APIs do it: wrong type 415, unreadable 400, empty or null => none.
    let days = if body.is_empty() {
        None
    } else {
        if !is_json(&headers) {
            return bare(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        match serde_json::from_slice::<serde_json::Value>(&body) {
            Ok(serde_json::Value::Null) => None,
            Ok(serde_json::Value::Object(o)) => {
                let mut d = 0i64;
                for (k, v) in o {
                    if k.eq_ignore_ascii_case("intervalDays") {
                        d = match &v {
                            serde_json::Value::Number(n) => match n.as_i64().filter(|n| i32::try_from(*n).is_ok()) {
                                Some(n) => n,
                                None => return bare(StatusCode::BAD_REQUEST),
                            },
                            serde_json::Value::String(s) => match s.parse::<i32>() {
                                Ok(n) => n as i64,
                                Err(_) => return bare(StatusCode::BAD_REQUEST),
                            },
                            _ => return bare(StatusCode::BAD_REQUEST),
                        };
                    }
                }
                Some(d as i32)
            }
            _ => return bare(StatusCode::BAD_REQUEST),
        }
    };
    let Some(days) = days else {
        return error(StatusCode::BAD_REQUEST, "Empty request.");
    };
    let path = path_param(&uri);
    let Some(mut meta) = state.library.read_meta(path.as_deref()) else {
        return error(StatusCode::BAD_REQUEST, "No recheck data found for that folder.");
    };
    if ![0, 1, 7, 30].contains(&days) {
        return error(
            StatusCode::BAD_REQUEST,
            "intervalDays must be 0 (off), 1 (daily), 7 (weekly) or 30 (monthly).",
        );
    }
    meta.recheck_interval_days = days;
    // Reset so the next sweep does not think it is overdue straight away.
    meta.last_checked_at = if days == 0 { None } else { Some(NetTime::now()) };
    if state.library.write_meta(path.as_deref(), &meta) {
        ok(&json!({ "ok": true, "recheckIntervalDays": days }))
    } else {
        error(StatusCode::BAD_REQUEST, "Could not save schedule.")
    }
}

async fn library_merge(State(state): AppStateRef, uri: Uri) -> Response {
    let q = query(&uri);
    let Some(meta) = state.library.read_meta(q.get("path").map(String::as_str)) else {
        return error(StatusCode::BAD_REQUEST, "No download data found for that folder.");
    };
    let format = if q.get("format").map(String::as_str) == Some("merged-pdf") {
        "merged-pdf"
    } else {
        "merged-cbz"
    };
    submit_response(state.queue.submit(JobRequest {
        urls: vec![meta.url],
        format: Some(format.into()),
        start: 1,
        end: None,
        comic_folders: meta.comic_folders,
        chapter_folders: false,
        recheck: false,
    }))
}

async fn library_recheck(State(state): AppStateRef, uri: Uri) -> Response {
    let path = path_param(&uri);
    let Some(meta) = state.library.read_meta(path.as_deref()) else {
        return error(StatusCode::BAD_REQUEST, "No recheck data found for that folder.");
    };
    let relative = state
        .library
        .resolve(path.as_deref())
        .map(|full| netpath::relative_path(state.library.root(), &full))
        .unwrap_or_default();
    submit_response(
        state
            .queue
            .queue_recheck(&state.library, &relative, meta, NetTime::now()),
    )
}

/// Queues a check for new chapters of every top-level comic that knows its link.
async fn library_recheck_all(State(state): AppStateRef) -> Response {
    let (queued, skipped) = state.queue.recheck_all(&state.library);
    if queued.is_empty() && skipped.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "Nothing to check: no comic here knows its link yet. Open a comic folder and link it to its page first.",
        );
    }
    if queued.is_empty() {
        let full = skipped.iter().any(|(_, e)| matches!(e, SubmitError::Full(_)));
        let (_, first) = &skipped[0];
        let m = match first {
            SubmitError::Invalid(m) | SubmitError::Full(m) => m.clone(),
        };
        let status = if full {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::BAD_REQUEST
        };
        return error(status, &format!("Could not queue any checks. {m}"));
    }
    let skipped: Vec<_> = skipped
        .iter()
        .map(|(path, e)| {
            let m = match e {
                SubmitError::Invalid(m) | SubmitError::Full(m) => m,
            };
            json!({ "path": path, "error": m })
        })
        .collect();
    let ids: Vec<&str> = queued.iter().map(|v| v.id.as_str()).collect();
    ok(&json!({ "ok": true, "queued": queued.len(), "jobIds": ids, "skipped": skipped }))
}

/// What linking a folder without meta to its page would write. Writes nothing.
async fn library_link_preview(State(state): AppStateRef, uri: Uri) -> Response {
    match state.library.link_preview(path_param(&uri).as_deref()) {
        Ok(mut preview) => {
            preview.suggested_url = state.queue.link_from_history(&preview.folder);
            ok(&preview)
        }
        Err(m) => error(StatusCode::BAD_REQUEST, &m),
    }
}

/// Links a folder downloaded without meta to its series page: writes `.kea-meta.json` with the
/// last chapter and format read from the files there, so "Check for new chapters" works.
async fn library_link(State(state): AppStateRef, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    if !is_json(&headers) {
        return bare(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let url = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(serde_json::Value::Object(o)) => o
            .into_iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("url"))
            .and_then(|(_, v)| v.as_str().map(|s| s.trim().to_string())),
        _ => return error(StatusCode::BAD_REQUEST, "Could not read the request."),
    };
    let Some(url) = url.filter(|u| !u.is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "Paste the link to the comic's page.");
    };
    let path = path_param(&uri);
    let preview = match state.library.link_preview(path.as_deref()) {
        Ok(p) => p,
        Err(m) => return error(StatusCode::BAD_REQUEST, &m),
    };
    let series = match kea_core::sources::parse_link(Some(&url)) {
        Ok((_, s)) => s,
        Err(e) => return error(StatusCode::BAD_REQUEST, &format!("That link did not work: {e}")),
    };
    // A download saves into a folder named after the link, so a link for another name would
    // send new chapters somewhere else.
    let expected = kea_core::naming::sanitize(Some(&series.name), "comic");
    if expected != preview.folder {
        return error(
            StatusCode::BAD_REQUEST,
            &format!(
                "That link is for a comic named {expected}, but this folder is named {}. New chapters would be saved in another folder.",
                preview.folder
            ),
        );
    }
    let meta = library::KeaMeta {
        url: series.url,
        format: preview.format.clone(),
        comic_folders: true,
        chapter_folders: preview.chapter_folders,
        last_chapter: preview.last_chapter,
        recheck_interval_days: 0,
        last_checked_at: None,
    };
    if !state.library.write_meta(Some(&preview.folder), &meta) {
        return error(StatusCode::BAD_REQUEST, "Could not save the link.");
    }
    ok(&json!({ "ok": true, "url": meta.url, "format": meta.format, "lastChapter": meta.last_chapter }))
}

/// A scratch file in the library volume (not RAM-backed /tmp), removed when dropped.
struct TempFile(String);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Packs the CBZ files already in a folder into one CBZ or PDF and sends it. No network.
async fn library_repack(State(state): AppStateRef, uri: Uri, headers: HeaderMap) -> Response {
    let q = query(&uri);
    let Some(full) = state.library.resolve(q.get("path").map(String::as_str)) else {
        return error(StatusCode::NOT_FOUND, "Folder not found.");
    };
    if !std::path::Path::new(&full).is_dir() {
        return error(StatusCode::NOT_FOUND, "Folder not found.");
    }
    let pdf = q.get("format").is_some_and(|f| f.eq_ignore_ascii_case("pdf"));
    let (ext, content_type) = if pdf {
        (".pdf", "application/pdf")
    } else {
        (".cbz", "application/vnd.comicbook+zip")
    };
    let folder_name = netpath::file_name(full.trim_end_matches('/')).to_string();

    // A merged book saved earlier sits here under the comic's name; leave it out.
    let own_book = format!("{folder_name}.cbz").to_lowercase();
    let case_sensitive = netpath::case_sensitive();
    let mut cbz: Vec<String> = match std::fs::read_dir(&full) {
        Ok(d) => d
            .flatten()
            .filter(|e| std::fs::metadata(e.path()).map(|m| !m.is_dir()).unwrap_or(false))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| {
                if case_sensitive {
                    n.ends_with(".cbz")
                } else {
                    n.to_lowercase().ends_with(".cbz")
                }
            })
            .filter(|n| n.to_lowercase() != own_book)
            .map(|n| netpath::combine(&full, &n))
            .collect(),
        Err(_) => Vec::new(),
    };
    cbz.sort_by(|a, b| natural::compare_files(netpath::file_name(a), netpath::file_name(b)));
    if cbz.is_empty() {
        return error(StatusCode::BAD_REQUEST, "No CBZ files found in this folder.");
    }
    let output_name = format!("{folder_name}{ext}");

    let scratch_dir = netpath::combine(&netpath::combine(state.library.root(), ".kea-state"), "tmp");
    if std::fs::create_dir_all(&scratch_dir).is_err() {
        return bare(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let temp = TempFile(netpath::combine(
        &scratch_dir,
        &format!("kea-{}{ext}", Uuid::new_v4().simple()),
    ));
    let temp_path = temp.0.clone();
    let built = tokio::task::spawn_blocking(move || -> Result<(), kea_core::Error> {
        let file = std::fs::File::create(&temp_path)?;
        let mut w = std::io::BufWriter::new(file);
        if pdf {
            packaging::merge_cbz_to_pdf(&cbz, &mut w)?;
        } else {
            packaging::merge_cbz(&cbz, &mut w)?;
        }
        std::io::Write::flush(&mut w)?;
        Ok(())
    })
    .await;
    match built {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            tracing::error!("Repack of {full} failed: {e}");
            return bare(StatusCode::INTERNAL_SERVER_ERROR);
        }
        Err(_) => return bare(StatusCode::INTERNAL_SERVER_ERROR),
    }
    let mut r = send_file(&temp.0, content_type, &output_name, &headers, false).await;
    if !pdf {
        // The C# CBZ path wrote this header by hand, quoted and without filename*.
        if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{output_name}\"")) {
            r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
        }
    }
    // The file is open by the response stream, so removing it now is safe on Unix.
    drop(temp);
    r
}

async fn health() -> Response {
    ok(&json!({ "status": "ok" }))
}

/// Anything under /api that matched no route: an empty 404, as ASP.NET sends.
async fn api_not_found(method: Method) -> Response {
    let _ = method;
    bare(StatusCode::NOT_FOUND)
}

pub fn router(state: Arc<AppState>, wwwroot: &str) -> Router {
    let api = Router::new()
        .route("/api/config", get(config))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/jobs", post(create_job).get(list_jobs))
        .route("/api/jobs/{id}", get(get_job).delete(delete_job))
        .route("/api/jobs/{id}/cancel", post(cancel_job))
        .route("/api/events", get(events))
        .route("/api/library", get(library_list).delete(library_delete))
        .route("/api/library/file", get(library_file))
        .route("/api/library/schedule", post(library_schedule))
        .route("/api/library/merge", post(library_merge))
        .route("/api/library/repack", post(library_repack))
        .route("/api/library/recheck", post(library_recheck))
        .route("/api/library/recheck-all", post(library_recheck_all))
        .route("/api/library/link", get(library_link_preview).post(library_link))
        .route("/api/health", get(health))
        .route("/api/{*rest}", axum::routing::any(api_not_found));

    let _ = wwwroot;
    api.fallback(static_file)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}
