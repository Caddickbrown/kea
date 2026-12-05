//! Mangago decoding against pages saved from the live site (Jinx, chapter 101).

use kea_core::sources::mangago::*;

const SERIES: &str = include_str!("fixtures/mangago/series.html");
const CHAPTER: &str = include_str!("fixtures/mangago/chapter.html");
const SCRIPT: &str = include_str!("fixtures/mangago/chapter.js");
const EXPECTED: &str = include_str!("fixtures/mangago/expected_pages.txt");
const SPECIAL: &str = include_str!("fixtures/mangago/special_keys.json");

fn keys() -> ScriptKeys {
    parse_script(&unpack_script(SCRIPT))
}

#[test]
fn the_script_gives_the_key_iv_and_tile_keys() {
    let k = keys();
    let hex: String = k.key.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, "e11adc3949ba59abbe56e057f20f883e");
    assert_eq!(k.iv.len(), 16);
    assert_eq!(k.grid, 9);
    assert!(k.default_tiles.as_deref().unwrap().starts_with("18a72a69a64a"));
    assert!(k.tile_keys.len() > 20);
    // The two un-ordered keys match what the page script itself works out.
    let special: serde_json::Value = serde_json::from_str(SPECIAL).unwrap();
    for (marker, key) in special.as_object().unwrap() {
        let ours = k
            .tile_keys
            .iter()
            .rev()
            .find(|(m, _)| m == marker)
            .map(|(_, v)| v.clone());
        assert_eq!(ours.as_deref(), key.as_str(), "{marker}");
    }
    // Every tile key is a full permutation of the 81 tiles.
    for (_, key) in &k.tile_keys {
        let mut v: Vec<u32> = key.split('a').map(|s| s.parse().unwrap_or(0)).collect();
        v.sort_unstable();
        assert_eq!(v, (0..81).collect::<Vec<_>>());
    }
}

#[test]
fn the_chapter_page_decrypts_to_every_page_in_order() {
    let page = parse_chapter_page(
        CHAPTER,
        "https://www.mangago.me/read-manga/jinx/uu/br_chapter-380458/pg-1/",
    );
    assert_eq!(page.total_pages, Some(51));
    assert!(page.script.as_deref().unwrap().contains("chapter.js"));
    assert!(page.page_template.as_deref().unwrap().contains("{page}"));
    let list = decrypt_list(&page.imgsrcs.unwrap(), &keys()).unwrap();
    let fixed: Vec<String> = list.iter().map(|u| fix_name(u)).collect();
    let expected: Vec<&str> = EXPECTED.lines().collect();
    assert_eq!(fixed, expected);
}

#[test]
fn the_fallback_key_still_decrypts() {
    let page = parse_chapter_page(CHAPTER, "https://www.mangago.me/");
    assert_eq!(
        decrypt_list(&page.imgsrcs.unwrap(), &ScriptKeys::default())
            .unwrap()
            .len(),
        51
    );
}

#[test]
fn the_series_page_lists_chapters() {
    let rows = parse_chapter_list(SERIES, "https://www.mangago.me/read-manga/jinx/");
    assert_eq!(rows.len(), 138);
    assert!(rows
        .iter()
        .all(|(_, l)| l.starts_with("https://www.mangago.me/read-manga/jinx/")));
    assert!(rows.iter().all(|(t, _)| !t.is_empty()));
}

#[test]
fn file_names_lose_a_z_in_seventh_place() {
    assert_eq!(fix_name("https://x/a/123456z789.jpg"), "https://x/a/123456789.jpg");
    assert_eq!(fix_name("https://x/a/1234567.jpg"), "https://x/a/1234567.jpg");
}

#[test]
fn descramble_undoes_a_scramble() {
    let k = keys();
    let spec = format!("9:{}", k.default_tiles.unwrap());
    let order: Vec<u32> = spec[2..].split('a').map(|s| s.parse().unwrap_or(0)).collect();
    // 95 x 50: not a multiple of 9, so the edge strips must be left alone.
    let original = image::RgbImage::from_fn(95, 50, |x, y| {
        image::Rgb([(x * 2) as u8, (y * 5) as u8, ((x + y) % 256) as u8])
    });
    let (tw, th) = (95 / 9, 50 / 9);
    let mut scrambled = original.clone();
    for (i, &dst) in order.iter().enumerate() {
        let i = i as u32;
        let tile = image::imageops::crop_imm(&original, (dst % 9) * tw, (dst / 9) * th, tw, th).to_image();
        image::imageops::replace(&mut scrambled, &tile, ((i % 9) * tw) as i64, ((i / 9) * th) as i64);
    }
    assert_ne!(scrambled, original);
    assert_eq!(descramble(&scrambled, &spec).unwrap(), original);
}

#[test]
fn only_cspiclink_images_are_scrambled() {
    let k = keys();
    assert!(tile_key_for("https://iweb_7.mangapicgallery.com/r/newpiclink/jinx/1.jpg", &k).is_none());
    assert!(
        tile_key_for("https://iweb_7.mangapicgallery.com/r/cspiclink/jinx/1.jpg", &k)
            .unwrap()
            .starts_with("9:")
    );
}
