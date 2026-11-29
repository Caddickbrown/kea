//! MangaDex API answers, trimmed from the documented shapes.

use std::collections::HashSet;

use kea_core::sources::mangadex::{parse_at_home, parse_feed};

#[test]
fn the_feed_skips_external_and_duplicate_chapters() {
    let body = serde_json::json!({
        "result": "ok", "total": 4,
        "data": [
            {"id": "c1", "attributes": {"chapter": "1", "title": "Romance Dawn", "pages": 50, "externalUrl": null}},
            {"id": "c1b", "attributes": {"chapter": "1", "title": "Romance Dawn", "pages": 50, "externalUrl": null}},
            {"id": "c2", "attributes": {"chapter": "2", "title": null, "pages": 20, "externalUrl": "https://elsewhere"}},
            {"id": "c3", "attributes": {"chapter": "2.5", "title": "", "pages": 18, "externalUrl": null}}
        ]
    });
    let (chapters, total) = parse_feed(&body, &mut HashSet::new());
    assert_eq!(total, 4);
    let names: Vec<&str> = chapters.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["Ch. 1 - Romance Dawn", "Ch. 2.5"]);
    assert_eq!(chapters[0].url, "https://mangadex.org/chapter/c1");
    assert_eq!(chapters[1].number, Some(2.5));
}

#[test]
fn at_home_answers_become_page_links() {
    let body = serde_json::json!({
        "result": "ok", "baseUrl": "https://uploads.mangadex.org",
        "chapter": {"hash": "abc", "data": ["1-x.png", "2-y.png"], "dataSaver": []}
    });
    assert_eq!(
        parse_at_home(&body).unwrap(),
        vec![
            "https://uploads.mangadex.org/data/abc/1-x.png",
            "https://uploads.mangadex.org/data/abc/2-y.png"
        ]
    );
}
