//! Port of tests/Kea.Core.Tests/WebtoonUrlTests.cs.

use kea_core::models::{Series, SeriesJob};
use kea_core::sources::webtoons::WebtoonUrl;

const LIST_LINK: &str = "https://www.webtoons.com/en/action/hero-killer/list?title_no=2745";

fn series() -> Series {
    let (_, s) = kea_core::sources::parse_link(Some(LIST_LINK)).unwrap();
    s
}

#[test]
fn try_parse_accepts_a_list_link() {
    let url = WebtoonUrl::parse(Some(LIST_LINK)).unwrap();
    assert_eq!(url.language, "en");
    assert_eq!(url.genre, "action");
    assert_eq!(url.slug, "hero-killer");
    assert_eq!(url.title_no, 2745);
}

#[test]
fn try_parse_rejects_a_single_episode_link() {
    let err = WebtoonUrl::parse(Some(
        "https://www.webtoons.com/en/action/hero-killer/episode-1/viewer?title_no=2745&episode_no=1",
    ))
    .unwrap_err();
    assert!(err.to_lowercase().contains("list"));
}

#[test]
fn try_parse_rewrites_the_mobile_host() {
    let url = WebtoonUrl::parse(Some("https://m.webtoons.com/en/action/hero-killer/list?title_no=2745")).unwrap();
    assert!(url.list_url().starts_with("https://www.webtoons.com/"));
}

#[test]
fn try_parse_strips_extra_query_parameters() {
    let url = WebtoonUrl::parse(Some(&format!("{LIST_LINK}&page=4&from=search"))).unwrap();
    assert_eq!(url.list_url(), LIST_LINK);
}

#[test]
fn try_parse_rejects_bad_input() {
    for input in [
        "",
        "not a url",
        "ftp://www.webtoons.com/en/action/x/list?title_no=1",
        "https://example.com/en/action/x/list?title_no=1",
        "https://www.webtoons.com/en/action/x/list",
    ] {
        assert!(WebtoonUrl::parse(Some(input)).is_err(), "{input}");
    }
}

#[test]
fn page_url_appends_the_page_parameter() {
    let url = WebtoonUrl::parse(Some(LIST_LINK)).unwrap();
    assert_eq!(url.page_url(3), format!("{LIST_LINK}&page=3"));
}

#[test]
fn resolve_range_clamps_to_what_exists() {
    for (start, end, es, ee) in [
        (1, None, 0, 10),
        (3, None, 2, 10),
        (2, Some(5), 1, 5),
        (1, Some(999), 0, 10),
        (50, None, 10, 10),
    ] {
        let job = SeriesJob::new(series(), start, end).unwrap();
        assert_eq!(job.resolve_range(10), (es, ee), "{start} {end:?}");
    }
}

#[test]
fn toon_job_rejects_an_inverted_range() {
    assert!(SeriesJob::new(series(), 5, Some(2)).is_err());
}

#[test]
fn toon_job_rejects_a_zero_start_chapter() {
    assert!(SeriesJob::new(series(), 0, None).is_err());
}

#[test]
fn other_sites_are_recognised() {
    let (s, series) = kea_core::sources::parse_link(Some("https://www.mangago.me/read-manga/jinx/")).unwrap();
    assert_eq!(s.id(), "mangago");
    assert_eq!(series.name, "jinx");
    let (s, series) = kea_core::sources::parse_link(Some(
        "https://mangadex.org/title/a1c7c817-4e59-43b7-9365-09675a149a6f/one-piece",
    ))
    .unwrap();
    assert_eq!(s.id(), "mangadex");
    assert_eq!(series.name, "one-piece");
    assert!(kea_core::sources::parse_link(Some("https://example.com/x"))
        .err()
        .unwrap()
        .contains("supports"));
}
