//! Port of tests/Kea.Core.Tests/WebtoonScraperTests.cs.

use kea_core::sources::webtoons::{parse_chapter_images, parse_chapter_list};

const LIST_HTML: &str = r#"
<html><body>
<ul id="_listUl">
  <li id="episode_3">
    <a href="https://www.webtoons.com/en/action/x/ep-3/viewer?title_no=1&amp;episode_no=3">
      <span class="subj"><span>Episode 3</span></span>
    </a>
  </li>
  <li id="episode_2">
    <a href="https://www.webtoons.com/en/action/x/ep-2/viewer?title_no=1&amp;episode_no=2">
      <span class="subj"><span>Episode 2</span></span>
    </a>
  </li>
  <li id="episode_1">
    <a href="https://www.webtoons.com/en/action/x/ep-1/viewer?title_no=1&amp;episode_no=1">
      <span class="subj"><span>Episode 1</span></span>
    </a>
  </li>
</ul>
</body></html>
"#;

#[test]
fn parse_chapter_list_reads_links_and_titles() {
    let chapters = parse_chapter_list(LIST_HTML);
    assert_eq!(chapters.len(), 3);
    assert_eq!(chapters.iter().map(|c| c.0).collect::<Vec<_>>(), vec![3, 2, 1]);
    assert_eq!(chapters[0].2, "Episode 3");
    assert!(chapters[0].1.contains("episode_no=3"));
}

#[test]
fn parse_chapter_list_ignores_markup_it_recognises_but_cannot_use() {
    let noisy = r#"
    <ul id="_listUl">
      <li><a href="/en/action/x/list?title_no=1">back to list</a></li>
      <li>
        <a href="/en/action/x/ep-9/viewer?title_no=1&amp;episode_no=9">
          <span class="subj">Nine</span>
        </a>
      </li>
    </ul>"#;
    let chapters = parse_chapter_list(noisy);
    assert_eq!(chapters.len(), 1);
    assert_eq!(chapters[0].0, 9);
    assert_eq!(chapters[0].2, "Nine");
}

#[test]
fn parse_chapter_list_deduplicates_repeated_episodes() {
    assert_eq!(parse_chapter_list(&format!("{LIST_HTML}{LIST_HTML}")).len(), 3);
}

#[test]
fn parse_chapter_list_returns_empty_for_unrelated_markup() {
    assert!(parse_chapter_list("<html><body><p>nothing here</p></body></html>").is_empty());
}

#[test]
fn parse_chapter_list_falls_back_to_the_anchor_text() {
    let html = r#"<ul id="_listUl"><li><a href="/v?title_no=1&amp;episode_no=4">  Plain   Title  </a></li></ul>"#;
    let chapters = parse_chapter_list(html);
    assert_eq!(chapters.len(), 1);
    assert_eq!(chapters[0].2, "Plain Title");
}

#[test]
fn parse_chapter_images_prefers_the_lazy_loaded_data_url() {
    let html = r#"
    <div id="_imageList">
      <img src="https://cdn.example.com/placeholder.png" data-url="https://cdn.example.com/1.jpg">
      <img src="https://cdn.example.com/placeholder.png" data-url="https://cdn.example.com/2.jpg">
    </div>"#;
    let images = parse_chapter_images(html);
    assert_eq!(images.len(), 2);
    assert_eq!(images[0], "https://cdn.example.com/1.jpg");
}

#[test]
fn parse_chapter_images_handles_protocol_relative_urls_and_skips_inline_data() {
    let html = r#"
    <div id="_imageList">
      <img data-url="//cdn.example.com/a.jpg">
      <img data-url="data:image/gif;base64,R0lGOD">
      <img src="https://cdn.example.com/b.jpg">
    </div>"#;
    assert_eq!(
        parse_chapter_images(html),
        vec!["https://cdn.example.com/a.jpg", "https://cdn.example.com/b.jpg"]
    );
}

#[test]
fn parse_chapter_images_returns_empty_when_there_is_no_image_list() {
    assert!(parse_chapter_images("<html><body></body></html>").is_empty());
}
