//! Port of tests/Kea.Core.Tests/PackagingTests.cs.

use std::io::Read;

use image::{ImageFormat, Rgba, RgbaImage};
use kea_core::downloader::image_extension;
use kea_core::{jpeg, naming, packaging, pdf};

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        Dir(tempfile::tempdir().unwrap())
    }
    fn path(&self, name: &str) -> String {
        self.0.path().join(name).to_string_lossy().into_owned()
    }
    fn jpeg(&self, name: &str, w: u32, h: u32, c: [u8; 4]) -> String {
        let p = self.path(name);
        let img = image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(w, h, Rgba(c)));
        std::fs::write(&p, pdf::encode_jpeg(&img, 90).unwrap()).unwrap();
        p
    }
    fn png(&self, name: &str, w: u32, h: u32, c: [u8; 4]) -> String {
        let p = self.path(name);
        RgbaImage::from_pixel(w, h, Rgba(c))
            .save_with_format(&p, ImageFormat::Png)
            .unwrap();
        p
    }
}

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 128, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

fn latin1(path: &str) -> String {
    std::fs::read(path).unwrap().into_iter().map(char::from).collect()
}

#[test]
fn jpeg_reader_reads_dimensions_and_colour_layout() {
    let d = Dir::new();
    let info = jpeg::read(&std::fs::read(d.jpeg("a.jpg", 120, 340, RED)).unwrap()).unwrap();
    assert_eq!((info.width, info.height, info.components), (120, 340, 3));
    assert!(!info.progressive);
    assert!(info.can_embed_directly());
    assert_eq!(info.pdf_color_space(), Some("/DeviceRGB"));
}

#[test]
fn jpeg_reader_rejects_non_jpeg_data() {
    let d = Dir::new();
    assert!(jpeg::read(&std::fs::read(d.png("a.png", 10, 10, BLUE)).unwrap()).is_none());
    assert!(jpeg::read(b"not an image").is_none());
    assert!(jpeg::read(&[]).is_none());
}

#[test]
fn pdf_has_one_page_per_image_sized_to_that_image() {
    let d = Dir::new();
    let images = vec![
        d.jpeg("1.jpg", 100, 200, RED),
        d.jpeg("2.jpg", 100, 250, GREEN),
        d.jpeg("3.jpg", 100, 300, BLUE),
    ];
    let out = d.path("chapter.pdf");
    pdf::write_files(&images, &out).unwrap();
    let text = latin1(&out);
    assert!(text.starts_with("%PDF-1.4"));
    assert!(text.ends_with("%%EOF\n"));
    assert!(text.contains("/Count 3"));
    for h in [200, 250, 300] {
        assert!(text.contains(&format!("/MediaBox [0 0 100 {h}]")));
    }
    assert_eq!(text.matches("/Filter /DCTDecode").count(), 3);
}

#[test]
fn pdf_embeds_jpeg_bytes_without_re_encoding_them() {
    let d = Dir::new();
    let image = d.jpeg("only.jpg", 64, 64, [255, 165, 0, 255]);
    let original = std::fs::read(&image).unwrap();
    let out = d.path("one.pdf");
    pdf::write_files(&[image], &out).unwrap();
    let produced = std::fs::read(&out).unwrap();
    assert!(produced.windows(original.len()).any(|w| w == original.as_slice()));
}

#[test]
fn pdf_converts_formats_that_cannot_be_embedded_directly() {
    let d = Dir::new();
    let png = d.png("p.png", 80, 90, [128, 0, 128, 255]);
    let out = d.path("png.pdf");
    pdf::write_files(&[png], &out).unwrap();
    let text = latin1(&out);
    assert!(text.contains("/MediaBox [0 0 80 90]"));
    assert!(text.contains("/Filter /DCTDecode"));
}

#[test]
fn pdf_xref_offsets_point_at_their_objects() {
    let d = Dir::new();
    let images = vec![d.jpeg("1.jpg", 10, 10, RED), d.jpeg("2.jpg", 10, 10, BLUE)];
    let out = d.path("xref.pdf");
    pdf::write_files(&images, &out).unwrap();
    // Work on raw bytes: offsets are byte offsets.
    let bytes = std::fs::read(&out).unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let find_last = |needle: &[u8]| bytes.windows(needle.len()).rposition(|w| w == needle).unwrap();
    let startxref = find_last(b"startxref");
    let tail = String::from_utf8_lossy(&bytes[startxref + 9..]).into_owned();
    let xref: usize = tail.trim().lines().next().unwrap().trim().parse().unwrap();
    assert_eq!(&bytes[xref..xref + 4], b"xref");
    let section = String::from_utf8_lossy(&bytes[xref..find_last(b"trailer")]).into_owned();
    let lines: Vec<&str> = section.split('\n').filter(|l| !l.is_empty()).collect();
    for (i, line) in lines.iter().enumerate().skip(3) {
        let object = i - 2;
        let offset: usize = line[..10].parse().unwrap();
        let header = format!("{object} 0 obj");
        assert_eq!(&bytes[offset..offset + header.len()], header.as_bytes());
    }
    assert!(text.ends_with("%%EOF\n"));
}

#[test]
fn pdf_rejects_an_empty_chapter() {
    let d = Dir::new();
    assert!(pdf::write_files(&[], &d.path("empty.pdf")).is_err());
}

#[test]
fn cbz_contains_every_image_in_page_order() {
    let d = Dir::new();
    std::fs::create_dir(d.path("chapter")).unwrap();
    let pages: Vec<String> = (0..12)
        .map(|i| {
            d.jpeg(
                &format!("chapter/{}", naming::image_file_name("c", 1, i, ".jpg")),
                10,
                10,
                [128, 128, 128, 255],
            )
        })
        .collect();
    let cbz = d.path("chapter.cbz");
    packaging::write_cbz(&pages, &cbz).unwrap();
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&cbz).unwrap()).unwrap();
    let names: Vec<String> = (0..archive.len())
        .map(|i| archive.by_index(i).unwrap().name().to_string())
        .collect();
    assert_eq!(names.len(), 12);
    let expected: Vec<String> = pages
        .iter()
        .map(|p| kea_core::netpath::file_name(p).to_string())
        .collect();
    assert_eq!(names, expected);
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
    assert!(names.iter().all(|n| !n.contains('/')));
    let mut first = Vec::new();
    archive.by_index(0).unwrap().read_to_end(&mut first).unwrap();
    assert_eq!(first, std::fs::read(&pages[0]).unwrap());
}

#[test]
fn stitched_image_stacks_images_vertically() {
    let d = Dir::new();
    let images = vec![d.jpeg("1.jpg", 100, 50, RED), d.jpeg("2.jpg", 100, 70, BLUE)];
    let out = d.path("stitched.png");
    packaging::write_stitched_image(&images, &out, 30_000).unwrap();
    let r = image::open(&out).unwrap();
    assert_eq!((r.width(), r.height()), (100, 120));
}

#[test]
fn stitched_image_sizes_the_canvas_to_the_widest_image() {
    let d = Dir::new();
    let images = vec![d.jpeg("narrow.jpg", 60, 40, RED), d.jpeg("wide.jpg", 140, 40, BLUE)];
    let out = d.path("mixed.png");
    packaging::write_stitched_image(&images, &out, 30_000).unwrap();
    let r = image::open(&out).unwrap();
    assert_eq!((r.width(), r.height()), (140, 80));
}

#[test]
fn stitched_image_scales_down_when_it_would_exceed_the_height_limit() {
    let d = Dir::new();
    let images = vec![d.jpeg("tall.jpg", 100, 400, RED)];
    let out = d.path("tall.png");
    packaging::write_stitched_image(&images, &out, 100).unwrap();
    let r = image::open(&out).unwrap();
    assert_eq!((r.width(), r.height()), (25, 100));
}

#[test]
fn image_extension_falls_back_to_the_content_type() {
    for (ct, expected) in [
        (Some("image/png"), ".png"),
        (Some("image/webp"), ".webp"),
        (None, ".jpg"),
    ] {
        assert_eq!(image_extension(&[0, 1, 2, 3], ct, "https://example.com/a"), expected);
    }
}

#[test]
fn image_extension_prefers_the_actual_bytes() {
    let d = Dir::new();
    let jpeg = std::fs::read(d.jpeg("x.jpg", 8, 8, RED)).unwrap();
    assert_eq!(
        image_extension(&jpeg, Some("image/png"), "https://example.com/a.png"),
        ".jpg"
    );
}

#[test]
fn merged_cbz_renames_entries_in_chapter_and_page_order() {
    let d = Dir::new();
    let a = vec![
        d.jpeg("a1.jpg", 4, 4, RED),
        d.jpeg("a10.jpg", 4, 4, RED),
        d.jpeg("a2.jpg", 4, 4, RED),
    ];
    let b = vec![d.png("b1.png", 4, 4, BLUE)];
    packaging::write_cbz(&a, &d.path("(1) a.cbz")).unwrap();
    packaging::write_cbz(&b, &d.path("(2) b.cbz")).unwrap();
    let buf = packaging::merge_cbz(
        &[d.path("(1) a.cbz"), d.path("(2) b.cbz")],
        std::io::Cursor::new(Vec::new()),
    )
    .unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(buf.into_inner())).unwrap();
    let names: Vec<String> = (0..archive.len())
        .map(|i| archive.by_index(i).unwrap().name().to_string())
        .collect();
    assert_eq!(
        names,
        vec![
            "00001_00000.jpg",
            "00001_00001.jpg",
            "00001_00002.jpg",
            "00002_00000.png"
        ]
    );
    let mut second = Vec::new();
    archive.by_index(1).unwrap().read_to_end(&mut second).unwrap();
    assert_eq!(second, std::fs::read(&a[2]).unwrap(), "a2 sorts before a10");
}
