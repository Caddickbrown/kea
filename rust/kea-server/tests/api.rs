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
    app_with(token, 1, |_| {})
}

/// `workers` 0 leaves every job queued, so nothing ever reaches a real site. `seed` can put
/// files in the library before the server starts.
fn app_with(token: &str, workers: usize, seed: impl FnOnce(&str)) -> App {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path())
        .unwrap()
        .join("library")
        .to_string_lossy()
        .into_owned();
    std::fs::create_dir_all(&root).unwrap();
    seed(&root);
    let options = KeaOptions {
        library_path: root.clone(),
        access_token: token.into(),
        max_concurrent_jobs: workers,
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
        r#"{"error":"intervalDays must be 0 (off), 1 (daily), 7 (weekly) or 30 (monthly)."}"#
    );
    let (s, body, _) = call(
        &a,
        "POST",
        "/api/library/schedule?path=Comic",
        "127.0.0.1",
        Some(r#"{"intervalDays":1}"#),
        &[],
    )
    .await;
    assert_eq!(
        (s, body.as_str()),
        (StatusCode::OK, r#"{"ok":true,"recheckIntervalDays":1}"#)
    );
    let (_, body, _) = call(
        &a,
        "POST",
        "/api/library/schedule?path=Comic",
        "127.0.0.1",
        Some(r#"{"intervalDays":7}"#),
        &[],
    )
    .await;
    assert_eq!(body, r#"{"ok":true,"recheckIntervalDays":7}"#);
    let listing = call(&a, "GET", "/api/library?path=Comic", "127.0.0.1", None, &[])
        .await
        .1;
    assert!(listing.ends_with(r#""canRecheck":true,"recheckIntervalDays":7}"#));
}

const STEP: &str = "https://www.webtoons.com/en/canvas/step-by-step/list?title_no=1127362";

fn write_meta(root: &str, folder: &str, url: &str, last: i32) {
    std::fs::create_dir_all(format!("{root}/{folder}")).unwrap();
    std::fs::write(
        format!("{root}/{folder}/.kea-meta.json"),
        format!(r#"{{"url":"{url}","format":"cbz","comicFolders":true,"chapterFolders":false,"lastChapter":{last},"recheckIntervalDays":0,"lastCheckedAt":null}}"#),
    )
    .unwrap();
}

fn json(body: &str) -> serde_json::Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
}

#[tokio::test]
async fn directory_entries_say_whether_they_can_be_rechecked() {
    let a = app_with("", 0, |_| {});
    write_meta(
        &a.root,
        "Linked",
        "https://www.webtoons.com/en/action/linked/list?title_no=1",
        3,
    );
    std::fs::create_dir_all(format!("{}/Old", a.root)).unwrap();
    std::fs::write(format!("{}/loose.pdf", a.root), "x").unwrap();
    let (s, body, _) = call(&a, "GET", "/api/library", "127.0.0.1", None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    let v = json(&body);
    let entries = v["entries"].as_array().unwrap();
    let by_name = |n: &str| entries.iter().find(|e| e["name"] == n).unwrap().clone();
    assert_eq!(by_name("Linked")["canRecheck"], true);
    assert_eq!(by_name("Old")["canRecheck"], false);
    // Files and breadcrumbs leave the field out.
    assert!(by_name("loose.pdf").get("canRecheck").is_none());
    assert!(v["breadcrumbs"][0].get("canRecheck").is_none());
    assert_eq!(v["canRecheck"], false);
}

#[tokio::test]
async fn recheck_all_queues_one_check_per_linked_comic() {
    let a = app_with("", 0, |_| {});
    let (s, body, _) = call(&a, "POST", "/api/library/recheck-all", "127.0.0.1", None, &[]).await;
    assert_eq!(
        (s, body.as_str()),
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":"Nothing to check: no comic here knows its link yet. Open a comic folder and link it to its page first."}"#
        )
    );

    write_meta(
        &a.root,
        "alpha",
        "https://www.webtoons.com/en/action/alpha/list?title_no=1",
        4,
    );
    write_meta(&a.root, "step-by-step", STEP, 21);
    std::fs::create_dir_all(format!("{}/No Meta", a.root)).unwrap();
    let (s, body, _) = call(&a, "POST", "/api/library/recheck-all", "127.0.0.1", None, &[]).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let v = json(&body);
    assert_eq!(v["ok"], true);
    assert_eq!(v["queued"], 2);
    assert_eq!(v["skipped"], serde_json::json!([]));
    let ids: Vec<String> = v["jobIds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i.as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids.len(), 2);

    // Each job starts after the folder's last chapter and is marked as a check.
    let job = json(
        &call(&a, "GET", &format!("/api/jobs/{}", ids[1]), "127.0.0.1", None, &[])
            .await
            .1,
    );
    assert_eq!(job["comics"][0], "step-by-step");
    assert_eq!(job["start"], 22);
    assert_eq!(job["format"], "cbz");
    assert_eq!(job["recheck"], true);
    assert_eq!(job["status"], "queued");

    for folder in ["alpha", "step-by-step"] {
        let meta = json(&std::fs::read_to_string(format!("{}/{folder}/.kea-meta.json", a.root)).unwrap());
        assert!(meta["lastCheckedAt"].is_string(), "{folder}: {meta}");
    }
    assert!(!std::path::Path::new(&format!("{}/No Meta/.kea-meta.json", a.root)).exists());
}

#[tokio::test]
async fn a_folder_without_meta_can_be_linked_to_its_page() {
    let a = app_with("", 0, |_| {});
    let dir = format!("{}/step-by-step", a.root);
    std::fs::create_dir_all(&dir).unwrap();
    for n in 1..=21 {
        std::fs::write(format!("{dir}/({n}) Episode {n}.cbz"), "z").unwrap();
    }
    let meta_path = format!("{dir}/.kea-meta.json");

    // The preview reads the files and writes nothing.
    let (s, body, _) = call(&a, "GET", "/api/library/link?path=step-by-step", "127.0.0.1", None, &[]).await;
    assert_eq!(
        (s, body.as_str()),
        (
            StatusCode::OK,
            r#"{"folder":"step-by-step","format":"cbz","chapterFolders":false,"chapters":21,"lastChapter":21}"#
        )
    );
    assert!(!std::path::Path::new(&meta_path).exists());

    // A link for another comic is refused: new chapters would land in another folder.
    let (s, body, _) = call(
        &a,
        "POST",
        "/api/library/link?path=step-by-step",
        "127.0.0.1",
        Some(r#"{"url":"https://www.webtoons.com/en/action/other/list?title_no=5"}"#),
        &[],
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(
        body.contains("That link is for a comic named other, but this folder is named step-by-step."),
        "{body}"
    );
    let (s, body, _) = call(
        &a,
        "POST",
        "/api/library/link?path=step-by-step",
        "127.0.0.1",
        Some(r#"{"url":"https://example.com/nope"}"#),
        &[],
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(body.starts_with(r#"{"error":"That link did not work: "#), "{body}");
    assert!(!std::path::Path::new(&meta_path).exists());

    // Dan's Webtoons Canvas link.
    let (s, body, _) = call(
        &a,
        "POST",
        "/api/library/link?path=step-by-step",
        "127.0.0.1",
        Some(&format!(r#"{{"url":"{STEP}"}}"#)),
        &[],
    )
    .await;
    assert_eq!(
        (s, body.as_str()),
        (
            StatusCode::OK,
            format!(r#"{{"ok":true,"url":"{STEP}","format":"cbz","lastChapter":21}}"#).as_str()
        )
    );
    let meta = json(&std::fs::read_to_string(&meta_path).unwrap());
    assert_eq!(meta["url"], STEP);
    assert_eq!(meta["format"], "cbz");
    assert_eq!(meta["lastChapter"], 21);
    assert_eq!(meta["comicFolders"], true);
    assert_eq!(meta["chapterFolders"], false);
    assert_eq!(meta["recheckIntervalDays"], 0);

    let listing = json(
        &call(&a, "GET", "/api/library?path=step-by-step", "127.0.0.1", None, &[])
            .await
            .1,
    );
    assert_eq!(listing["canRecheck"], true);
    let (s, body, _) = call(&a, "GET", "/api/library/link?path=step-by-step", "127.0.0.1", None, &[]).await;
    assert_eq!(
        (s, body.as_str()),
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":"This folder already knows its link."}"#
        )
    );

    // And the check it now allows starts at chapter 22, with Webtoons.
    let job = json(
        &call(
            &a,
            "POST",
            "/api/library/recheck?path=step-by-step",
            "127.0.0.1",
            None,
            &[],
        )
        .await
        .1,
    );
    assert_eq!(job["start"], 22);
    assert_eq!(job["comics"][0], "step-by-step");
}

#[tokio::test]
async fn the_job_history_suggests_a_link_without_writing_it() {
    let a = app_with("", 0, |root| {
        std::fs::create_dir_all(format!("{root}/step-by-step")).unwrap();
        for n in 1..=3 {
            std::fs::write(format!("{root}/step-by-step/({n}) Ep.cbz"), "z").unwrap();
        }
        std::fs::create_dir_all(format!("{root}/.kea-state")).unwrap();
        std::fs::write(
            format!("{root}/.kea-state/jobs.json"),
            format!(
                r#"[{{"request":{{"urls":["{STEP}"],"format":"cbz","start":1,"comicFolders":true,"chapterFolders":false}},
                     "view":{{"id":"3f2b8a8e-8f4e-4a43-9d7e-2b0e4a2f4c11","status":"completed","statusText":"done","progress":1.0,
                              "comics":["step-by-step"],"format":"cbz","start":1,"createdAt":"2026-11-01T10:00:00+00:00",
                              "succeeded":3,"failed":0,"chapters":[]}}}}]"#
            ),
        )
        .unwrap();
    });
    let (s, body, _) = call(&a, "GET", "/api/library/link?path=step-by-step", "127.0.0.1", None, &[]).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["suggestedUrl"], STEP);
    assert_eq!(json(&body)["lastChapter"], 3);
    assert!(!std::path::Path::new(&format!("{}/step-by-step/.kea-meta.json", a.root)).exists());
    // Listing does not write it either.
    call(&a, "GET", "/api/library?path=step-by-step", "127.0.0.1", None, &[]).await;
    call(&a, "GET", "/api/library", "127.0.0.1", None, &[]).await;
    assert!(!std::path::Path::new(&format!("{}/step-by-step/.kea-meta.json", a.root)).exists());
}
