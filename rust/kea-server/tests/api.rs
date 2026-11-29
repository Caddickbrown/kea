//! The HTTP API end to end, in process, without the network.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use kea_server::config::KeaOptions;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

struct App {
    _dir: tempfile::TempDir,
    root: String,
    router: axum::Router,
}

fn app(token: &str) -> App {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path())
        .unwrap()
        .join("library")
        .to_string_lossy()
        .into_owned();
    let options = KeaOptions {
        library_path: root.clone(),
        access_token: token.into(),
        ..Default::default()
    };
    let (router, _) = kea_server::build(options, "/nonexistent-wwwroot", CancellationToken::new()).unwrap();
    App {
        _dir: dir,
        root,
        router,
    }
}

async fn call(
    app: &App,
    method: &str,
    uri: &str,
    peer: &str,
    body: Option<&str>,
    headers: &[(&str, &str)],
) -> (StatusCode, String, axum::http::HeaderMap) {
    let mut b = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    if body.is_some() {
        b = b.header("content-type", "application/json");
    }
    let mut req = b.body(Body::from(body.unwrap_or("").to_string())).unwrap();
    let addr: SocketAddr = format!("{peer}:5555").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    let resp = app.router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned(), headers)
}

#[tokio::test]
async fn health_is_open_and_the_rest_needs_access() {
    let a = app("");
    assert_eq!(
        call(&a, "GET", "/api/health", "203.0.113.9", None, &[]).await.1,
        r#"{"status":"ok"}"#
    );
    let (s, body, _) = call(&a, "GET", "/api/jobs", "203.0.113.9", None, &[]).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(
        body,
        r#"{"error":"This server only answers local requests. Set an access token to use it remotely.","reason":"LoopbackOnly"}"#
    );
    assert_eq!(call(&a, "GET", "/api/jobs", "127.0.0.1", None, &[]).await.1, "[]");
}

#[tokio::test]
async fn config_lists_the_formats() {
    let a = app("");
    let (_, body, h) = call(&a, "GET", "/api/config", "127.0.0.1", None, &[]).await;
    assert_eq!(h["content-type"], "application/json; charset=utf-8");
    assert!(body
        .starts_with(r#"{"tokenRequired":false,"authenticated":true,"formats":[{"value":"pdf","label":"PDF file"}"#));
    assert!(body.ends_with(r#""maxUrlsPerJob":25}"#));
}

#[tokio::test]
async fn login_sets_a_cookie_that_then_works() {
    let a = app("ab+/c=");
    let (s, _, h) = call(
        &a,
        "POST",
        "/api/auth/login",
        "203.0.113.9",
        Some(r#"{"token":"ab+/c="}"#),
        &[],
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let cookie = h["set-cookie"].to_str().unwrap().to_string();
    assert_eq!(
        cookie,
        "kea_token=ab%2B%2Fc%3D; max-age=2592000; path=/; samesite=strict; httponly"
    );
    let pair = cookie.split(';').next().unwrap();
    assert_eq!(
        call(&a, "GET", "/api/jobs", "203.0.113.9", None, &[("cookie", pair)])
            .await
            .0,
        StatusCode::OK
    );
    let (s, body, _) = call(
        &a,
        "POST",
        "/api/auth/login",
        "203.0.113.9",
        Some(r#"{"token":"no"}"#),
        &[],
    )
    .await;
    assert_eq!(
        (s, body.as_str()),
        (StatusCode::UNAUTHORIZED, r#"{"error":"That token was not accepted."}"#)
    );
}

#[tokio::test]
async fn jobs_are_validated_queued_and_saved() {
    let a = app("");
    let (s, body, _) = call(
        &a,
        "POST",
        "/api/jobs",
        "127.0.0.1",
        Some(r#"{"urls":["https://example.com/x"]}"#),
        &[],
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(
        body.contains("No usable links. https://example.com/x \\u2014 not a link"),
        "{body}"
    );

    let (s, body, _) = call(
        &a,
        "POST",
        "/api/jobs",
        "127.0.0.1",
        Some(r#"{"urls":["https://www.webtoons.com/en/action/x/list?title_no=1"],"start":5,"end":2}"#),
        &[],
    )
    .await;
    assert_eq!(
        (s, body.as_str()),
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":"The start chapter must be smaller than the end chapter."}"#
        )
    );

    // A cancelled job never touches the network: cancel it before a worker could start it.
    let (s, body, _) = call(
        &a,
        "POST",
        "/api/jobs",
        "127.0.0.1",
        Some(r#"{"urls":["https://www.webtoons.com/en/action/x/list?title_no=1"],"format":"cbz"}"#),
        &[],
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let view: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["status"], "queued");
    assert_eq!(view["comics"][0], "x");
    assert!(view.get("end").is_none());
    let id = view["id"].as_str().unwrap();
    assert_eq!(
        call(&a, "POST", &format!("/api/jobs/{id}/cancel"), "127.0.0.1", None, &[])
            .await
            .0,
        StatusCode::OK
    );

    let saved = std::fs::read_to_string(format!("{}/.kea-state/jobs.json", a.root)).unwrap();
    assert!(
        saved.starts_with("[\n  {\n    \"request\": {\n      \"urls\": ["),
        "{saved}"
    );
    assert_eq!(
        call(&a, "GET", "/api/jobs/not-a-guid", "127.0.0.1", None, &[]).await.1,
        r#"{"error":"Not a job id."}"#
    );
    assert_eq!(
        call(
            &a,
            "GET",
            &format!("/api/jobs/{}", uuid::Uuid::new_v4()),
            "127.0.0.1",
            None,
            &[]
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn library_listing_and_files() {
    let a = app("");
    std::fs::create_dir_all(format!("{}/Comic", a.root)).unwrap();
    std::fs::write(format!("{}/Comic/(1) One.pdf", a.root), b"0123456789").unwrap();
    let (s, body, _) = call(&a, "GET", "/api/library?path=Comic", "127.0.0.1", None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.starts_with(r#"{"path":"Comic","entries":[{"name":"(1) One.pdf","path":"Comic/(1) One.pdf","isDirectory":false,"size":10,"modified":""#), "{body}");
    assert!(body.ends_with(r#""breadcrumbs":[{"name":"library","path":"","isDirectory":true,"size":0,"modified":"0001-01-01T00:00:00+00:00"},{"name":"Comic","path":"Comic","isDirectory":true,"size":0,"modified":"0001-01-01T00:00:00+00:00"}],"canRecheck":false,"recheckIntervalDays":0}"#), "{body}");

    let (s, body, h) = call(
        &a,
        "GET",
        "/api/library/file?path=Comic%2F(1)%20One.pdf",
        "127.0.0.1",
        None,
        &[("range", "bytes=2-4")],
    )
    .await;
    assert_eq!((s, body.as_str()), (StatusCode::PARTIAL_CONTENT, "234"));
    assert_eq!(h["content-range"], "bytes 2-4/10");
    assert_eq!(h["content-type"], "application/pdf");

    assert_eq!(
        call(&a, "GET", "/api/library?path=..", "127.0.0.1", None, &[]).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&a, "POST", "/api/library/recheck?path=Comic", "127.0.0.1", None, &[])
            .await
            .1,
        r#"{"error":"No recheck data found for that folder."}"#
    );
    assert_eq!(
        call(&a, "DELETE", "/api/library?path=", "127.0.0.1", None, &[]).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn schedules_are_saved_in_the_meta_file() {
    let a = app("");
    std::fs::create_dir_all(format!("{}/Comic", a.root)).unwrap();
    std::fs::write(
        format!("{}/Comic/.kea-meta.json", a.root),
        r#"{"url":"https://www.webtoons.com/en/action/x/list?title_no=1","format":"cbz","comicFolders":true,"chapterFolders":false,"lastChapter":4,"recheckIntervalDays":0,"lastCheckedAt":null}"#,
    )
    .unwrap();
    let (s, body, _) = call(
        &a,
        "POST",
        "/api/library/schedule?path=Comic",
        "127.0.0.1",
        Some(r#"{"intervalDays":7}"#),
        &[],
    )
    .await;
    assert_eq!(
        (s, body.as_str()),
        (StatusCode::OK, r#"{"ok":true,"recheckIntervalDays":7}"#)
    );
    let (_, body, _) = call(
        &a,
        "POST",
        "/api/library/schedule?path=Comic",
        "127.0.0.1",
        Some(r#"{"intervalDays":3}"#),
        &[],
    )
    .await;
    assert_eq!(
        body,
        r#"{"error":"intervalDays must be 0 (off), 7 (weekly) or 30 (monthly)."}"#
    );
    let listing = call(&a, "GET", "/api/library?path=Comic", "127.0.0.1", None, &[])
        .await
        .1;
    assert!(listing.ends_with(r#""canRecheck":true,"recheckIntervalDays":7}"#));
}
