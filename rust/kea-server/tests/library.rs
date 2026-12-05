//! Port of tests/Kea.Web.Tests/LibraryServiceTests.cs: everything here tries to get outside
//! the library root.

use kea_core::netpath;
use kea_server::library::{content_type_for, Library};

struct Fixture {
    _base: tempfile::TempDir,
    root: String,
    secret: String,
    lib: Library,
}

fn fixture() -> Fixture {
    let base = tempfile::tempdir().unwrap();
    // Canonical path, as GetFullPath would give (macOS /var -> /private/var is a symlink).
    let base_path = std::fs::canonicalize(base.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let root = format!("{base_path}/library");
    std::fs::create_dir_all(format!("{root}/Some Comic")).unwrap();
    std::fs::write(format!("{root}/Some Comic/(1) First.pdf"), "pdf").unwrap();
    let secret = format!("{base_path}/secret.txt");
    std::fs::write(&secret, "do not serve this").unwrap();
    let lib = Library::new(&root).unwrap();
    Fixture {
        _base: base,
        root,
        secret,
        lib,
    }
}

#[test]
fn try_resolve_refuses_traversal_out_of_the_root() {
    let f = fixture();
    for p in [
        "../secret.txt",
        "../../secret.txt",
        "Some Comic/../../secret.txt",
        "./../secret.txt",
        "..",
        "../",
        "\\..\\secret.txt",
        "Some Comic/../../",
    ] {
        assert!(f.lib.resolve(Some(p)).is_none(), "{p}");
    }
}

#[test]
fn try_resolve_treats_a_leading_slash_as_root_relative() {
    let f = fixture();
    for p in ["/etc/passwd", "//etc/passwd", "/secret.txt"] {
        let r = f.lib.resolve(Some(p)).unwrap();
        assert!(r.starts_with(&format!("{}/", f.root)), "{p} -> {r}");
        assert!(!std::path::Path::new(&r).exists());
    }
}

#[test]
fn try_resolve_never_yields_a_path_outside_the_root() {
    let f = fixture();
    for p in [
        "../secret.txt",
        "/etc/passwd",
        "..%2f..%2fsecret.txt",
        "....//....//secret.txt",
        "Some Comic/../../secret.txt",
        "./././../secret.txt",
        "~/secret.txt",
        "C:\\Windows\\system32\\config\\sam",
        "\\\\server\\share\\file",
        ".",
        "Some Comic/.",
    ] {
        if let Some(r) = f.lib.resolve(Some(p)) {
            assert!(
                r == f.root || r.starts_with(&format!("{}/", f.root)),
                "'{p}' resolved to '{r}'"
            );
        }
    }
}

#[test]
fn try_resolve_refuses_embedded_nulls() {
    assert!(fixture().lib.resolve(Some("Some Comic/(1) First.pdf\0.png")).is_none());
}

#[test]
fn try_resolve_treats_empty_path_as_the_root() {
    let f = fixture();
    for p in [Some(""), Some("/"), None] {
        assert_eq!(f.lib.resolve(p).unwrap(), netpath::full_path(&f.root));
    }
}

#[test]
fn try_resolve_allows_paths_inside_the_root() {
    let f = fixture();
    assert!(f
        .lib
        .resolve(Some("Some Comic/(1) First.pdf"))
        .unwrap()
        .starts_with(&f.root));
}

#[test]
fn try_resolve_refuses_a_path_that_crosses_a_symlink() {
    let f = fixture();
    let base = netpath::directory_name(&f.root).unwrap();
    std::os::unix::fs::symlink(&base, format!("{}/escape", f.root)).unwrap();
    assert!(f.lib.resolve(Some("escape/secret.txt")).is_none());
    assert!(f.lib.resolve(Some("escape")).is_none());
}

#[test]
fn list_hides_symlinks() {
    let f = fixture();
    std::os::unix::fs::symlink(&f.secret, format!("{}/linked.txt", f.root)).unwrap();
    let listing = f.lib.list(Some("")).unwrap();
    assert!(listing.entries.iter().all(|e| e.name != "linked.txt"));
}

#[test]
fn list_shows_folders_before_files() {
    let f = fixture();
    std::fs::write(format!("{}/aaa.pdf", f.root), "x").unwrap();
    let listing = f.lib.list(Some("")).unwrap();
    assert!(listing.entries[0].is_directory);
    assert_eq!(listing.entries[0].name, "Some Comic");
}

#[test]
fn list_returns_none_for_a_path_outside_the_root() {
    assert!(fixture().lib.list(Some("../")).is_none());
}

#[test]
fn list_builds_a_breadcrumb_trail() {
    let f = fixture();
    let listing = f.lib.list(Some("Some Comic")).unwrap();
    let names: Vec<&str> = listing.breadcrumbs.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, vec!["library", "Some Comic"]);
    assert_eq!(listing.path, "Some Comic");
}

#[test]
fn try_resolve_file_requires_an_existing_file() {
    let f = fixture();
    assert!(f.lib.resolve_file(Some("Some Comic/(1) First.pdf")).is_some());
    assert!(f.lib.resolve_file(Some("Some Comic")).is_none());
    assert!(f.lib.resolve_file(Some("Some Comic/nope.pdf")).is_none());
    assert!(f.lib.resolve_file(Some("../secret.txt")).is_none());
}

#[test]
fn delete_refuses_to_delete_the_root_itself() {
    let f = fixture();
    assert!(!f.lib.delete(Some("")));
    assert!(!f.lib.delete(Some("/")));
    assert!(!f.lib.delete(Some("Some Comic/..")));
    assert!(!f.lib.delete(Some(".")));
    assert!(std::path::Path::new(&f.root).is_dir());
}

#[test]
fn delete_refuses_anything_outside_the_root() {
    let f = fixture();
    assert!(!f.lib.delete(Some("../secret.txt")));
    assert!(std::path::Path::new(&f.secret).exists());
}

#[test]
fn delete_removes_files_and_folders_inside_the_root() {
    let f = fixture();
    assert!(f.lib.delete(Some("Some Comic/(1) First.pdf")));
    assert!(f.lib.delete(Some("Some Comic")));
    assert!(!std::path::Path::new(&format!("{}/Some Comic", f.root)).exists());
}

#[test]
fn content_type_for_maps_the_formats_kea_produces() {
    for (n, t) in [
        ("a.pdf", "application/pdf"),
        ("a.cbz", "application/vnd.comicbook+zip"),
        ("a.png", "image/png"),
        ("a.unknown", "application/octet-stream"),
    ] {
        assert_eq!(content_type_for(n), t);
    }
}

#[test]
fn listing_sorts_naturally() {
    let f = fixture();
    for n in ["(10) b.pdf", "(2) a.pdf", "(1) c.pdf"] {
        std::fs::write(format!("{}/Some Comic/{n}", f.root), "x").unwrap();
    }
    let names: Vec<String> = f
        .lib
        .list(Some("Some Comic"))
        .unwrap()
        .entries
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, vec!["(1) c.pdf", "(1) First.pdf", "(2) a.pdf", "(10) b.pdf"]);
}

#[test]
fn link_preview_reads_the_format_and_last_chapter_from_the_files() {
    let f = fixture();
    // Some Comic has "(1) First.pdf"; add more PDFs and one stray CBZ.
    for n in [2, 3, 5] {
        std::fs::write(format!("{}/Some Comic/({n}) Ch.pdf", f.root), "x").unwrap();
    }
    std::fs::write(format!("{}/Some Comic/(9) Odd.cbz", f.root), "x").unwrap();
    std::fs::write(format!("{}/Some Comic/Some Comic.cbz", f.root), "x").unwrap();
    let p = f.lib.link_preview(Some("Some Comic")).unwrap();
    assert_eq!(
        (p.format.as_str(), p.chapters, p.last_chapter, p.chapter_folders),
        ("pdf", 4, 5, false)
    );

    // Folders of images, one per chapter.
    std::fs::create_dir_all(format!("{}/Pics/(1) A", f.root)).unwrap();
    std::fs::create_dir_all(format!("{}/Pics/(2) B", f.root)).unwrap();
    let p = f.lib.link_preview(Some("Pics")).unwrap();
    assert_eq!(
        (p.format.as_str(), p.last_chapter, p.chapter_folders),
        ("images", 2, true)
    );

    // Not a top-level folder, no chapters, or already linked: refused.
    assert!(f.lib.link_preview(Some("Pics/(1) A")).is_err());
    assert!(f.lib.link_preview(Some("")).is_err());
    std::fs::create_dir_all(format!("{}/Empty", f.root)).unwrap();
    assert!(f.lib.link_preview(Some("Empty")).is_err());
    std::fs::write(format!("{}/Pics/.kea-meta.json", f.root), "{}").unwrap();
    assert_eq!(
        f.lib.link_preview(Some("Pics")).unwrap_err(),
        "This folder already knows its link."
    );
}
