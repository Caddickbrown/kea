//! Port of tests/Kea.Core.Tests/FileNamingTests.cs.

use kea_core::naming::{chapter_label, ensure_unique, image_file_name, sanitize, MAX_LENGTH};

#[test]
fn sanitize_removes_characters_illegal_on_any_supported_platform() {
    for (input, expected) in [
        ("Ep 3: The Fall?", "Ep 3 The Fall"),
        ("a/b\\c", "a b c"),
        ("star*name", "star name"),
        ("pipe|name", "pipe name"),
        ("quote\"name", "quote name"),
        ("<angle>", "angle"),
    ] {
        assert_eq!(sanitize(Some(input), "untitled"), expected);
    }
}

#[test]
fn sanitize_strips_trailing_dots_and_spaces() {
    assert_eq!(sanitize(Some("Chapter One.  "), "untitled"), "Chapter One");
}

#[test]
fn sanitize_escapes_windows_reserved_names() {
    for input in ["CON", "nul", "COM1"] {
        assert!(sanitize(Some(input), "untitled").starts_with('_'));
    }
}

#[test]
fn sanitize_falls_back_when_nothing_usable_remains() {
    assert_eq!(sanitize(Some("///"), "untitled"), "untitled");
}

#[test]
fn sanitize_removes_control_characters() {
    assert_eq!(sanitize(Some("a\u{1}b"), "untitled"), "ab");
}

#[test]
fn sanitize_truncates_long_names() {
    assert!(sanitize(Some(&"x".repeat(500)), "untitled").len() <= MAX_LENGTH);
}

#[test]
fn image_file_name_zero_pads_so_lexical_order_matches_page_order() {
    let names: Vec<String> = (0..12).map(|i| image_file_name("comic", 1, i, ".jpg")).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
}

#[test]
fn chapter_label_matches_the_original_layout() {
    assert_eq!(chapter_label(7, Some("The Big Fight")), "(7) The Big Fight");
}

#[test]
fn ensure_unique_does_not_overwrite_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let taken = dir.path().join("a.pdf");
    std::fs::write(&taken, "x").unwrap();
    let free = ensure_unique(taken.to_str().unwrap()).unwrap();
    assert_ne!(free, taken.to_str().unwrap());
    assert!(!std::path::Path::new(&free).exists());
    assert!(free.ends_with("/a (2).pdf"));
}
