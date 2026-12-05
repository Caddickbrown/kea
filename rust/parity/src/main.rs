//! Runs the Rust port over `cases.json` and writes what it produced, in the same shape as the
//! C# probe in `dotnet/`, so `run.py` can compare the two.
//! usage: kea-parity <cases.json> <out.json> <work dir> <library dir> <fixtures dir>

use kea_core::sources::webtoons::{self, WebtoonUrl};
use kea_core::{downloader, jpeg, naming, natural, netpath, packaging, pdf, SaveFormat};
use kea_server::json::{self, NetTime};
use kea_server::library::{KeaMeta, Library};
use serde_json::{json, Value};

fn strs(v: &Value) -> Vec<Option<String>> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().map(str::to_string))
        .collect()
}

fn text(v: &impl serde::Serialize) -> String {
    String::from_utf8(json::to_vec(v)).unwrap()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (cases_path, out_path, work, lib_dir, fixtures) = (&args[1], &args[2], &args[3], &args[4], &args[5]);
    let cases: Value = serde_json::from_str(&std::fs::read_to_string(cases_path).unwrap()).unwrap();
    let mut out = serde_json::Map::new();

    out.insert(
        "urls".into(),
        strs(&cases["urls"])
            .iter()
            .map(|i| match WebtoonUrl::parse(i.as_deref()) {
                Ok(u) => json!({"ok": true, "lang": u.language, "genre": u.genre, "slug": u.slug, "titleNo": u.title_no, "listUrl": u.list_url(), "page2": u.page_url(2)}),
                Err(e) => json!({"ok": false, "error": e}),
            })
            .collect(),
    );

    out.insert(
        "sanitize".into(),
        cases["sanitize"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| json!(naming::sanitize(c[0].as_str(), c[1].as_str().unwrap())))
            .collect(),
    );
    out.insert(
        "chapterLabel".into(),
        cases["chapterLabel"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| json!(naming::chapter_label(c[0].as_i64().unwrap() as i32, c[1].as_str())))
            .collect(),
    );
    out.insert(
        "imageFileName".into(),
        cases["imageFileName"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                json!(naming::image_file_name(
                    c[0].as_str().unwrap(),
                    c[1].as_i64().unwrap() as i32,
                    c[2].as_u64().unwrap() as usize,
                    c[3].as_str().unwrap()
                ))
            })
            .collect(),
    );
    let unique_dir = netpath::combine(work, "unique");
    out.insert(
        "ensureUnique".into(),
        strs(&cases["ensureUnique"])
            .iter()
            .map(|n| {
                json!(netpath::file_name(
                    &naming::ensure_unique(&netpath::combine(&unique_dir, n.as_deref().unwrap())).unwrap()
                )
                .to_string())
            })
            .collect(),
    );
    out.insert(
        "formats".into(),
        strs(&cases["formats"])
            .iter()
            .map(|f| json!(SaveFormat::parse(f.as_deref()).map(|f| f.cli_name())))
            .collect(),
    );

    let mut sort_files = Vec::new();
    let mut sort_listing = Vec::new();
    for list in cases["sort"].as_array().unwrap() {
        let names: Vec<String> = strs(list).into_iter().map(Option::unwrap).collect();
        let mut a = names.clone();
        a.sort_by(|x, y| natural::compare_files(x, y));
        let mut b = names.clone();
        b.sort_by(|x, y| natural::compare_listing(x, y));
        sort_files.push(json!(a));
        sort_listing.push(json!(b));
    }
    out.insert("sortFiles".into(), sort_files.into());
    out.insert("sortListing".into(), sort_listing.into());

    let mut lists = serde_json::Map::new();
    for f in strs(&cases["listHtml"]).into_iter().flatten() {
        let html = std::fs::read_to_string(netpath::combine(fixtures, &f)).unwrap();
        let parsed: Vec<Value> = webtoons::parse_chapter_list(&html)
            .into_iter()
            .map(|(no, url, name)| json!({"episodeNo": no, "url": url, "name": name}))
            .collect();
        lists.insert(f, parsed.into());
    }
    out.insert("listHtml".into(), lists.into());
    let mut images = serde_json::Map::new();
    for f in strs(&cases["imageHtml"]).into_iter().flatten() {
        let html = std::fs::read_to_string(netpath::combine(fixtures, &f)).unwrap();
        images.insert(f, json!(webtoons::parse_chapter_images(&html)));
    }
    out.insert("imageHtml".into(), images.into());

    out.insert(
        "jsonStrings".into(),
        strs(&cases["jsonStrings"]).iter().map(|s| json!(text(s))).collect(),
    );
    out.insert(
        "jsonDoubles".into(),
        cases["jsonDoubles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| json!(text(&d.as_f64().unwrap())))
            .collect(),
    );
    out.insert(
        "jsonDates".into(),
        strs(&cases["jsonDates"])
            .iter()
            .map(|d| json!(text(&NetTime::parse(d.as_deref().unwrap()).unwrap())))
            .collect(),
    );

    out.insert(
        "fullPath".into(),
        strs(&cases["fullPath"])
            .iter()
            .map(|p| json!(netpath::full_path(p.as_deref().unwrap())))
            .collect(),
    );
    out.insert(
        "relativePath".into(),
        cases["relativePath"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| json!(netpath::relative_path(c[0].as_str().unwrap(), c[1].as_str().unwrap())))
            .collect(),
    );
    let dirs = strs(&cases["directoryName"]);
    out.insert(
        "directoryName".into(),
        dirs.iter()
            .map(|p| json!(netpath::directory_name(p.as_deref().unwrap())))
            .collect(),
    );
    out.insert(
        "extension".into(),
        dirs.iter()
            .map(|p| json!(netpath::extension(p.as_deref().unwrap())))
            .collect(),
    );
    out.insert(
        "stem".into(),
        dirs.iter()
            .map(|p| json!(netpath::file_stem(p.as_deref().unwrap())))
            .collect(),
    );

    let library = Library::new(&netpath::full_path(lib_dir)).unwrap();
    let root = netpath::full_path(lib_dir);
    let rel = |full: Option<String>| -> Value {
        match full {
            None => Value::Null,
            Some(f) if f == root => json!("<root>"),
            Some(f) if f.starts_with(&format!("{root}/")) => json!(format!("<root>/{}", &f[root.len() + 1..])),
            Some(f) => json!(format!("OUTSIDE:{f}")),
        }
    };
    let resolve = strs(&cases["resolve"]);
    out.insert(
        "resolve".into(),
        resolve.iter().map(|p| rel(library.resolve(p.as_deref()))).collect(),
    );
    out.insert(
        "resolveFile".into(),
        resolve
            .iter()
            .map(|p| rel(library.resolve_file(p.as_deref())))
            .collect(),
    );
    out.insert(
        "listing".into(),
        strs(&cases["listing"])
            .iter()
            .map(|p| {
                library
                    .list(p.as_deref())
                    .map(|l| json!(text(&l)))
                    .unwrap_or(Value::Null)
            })
            .collect(),
    );
    let mut scheduled: Vec<String> = library
        .scheduled_comics()
        .into_iter()
        .map(|(p, m)| format!("{p} {}", m.recheck_interval_days))
        .collect();
    scheduled.sort();
    out.insert("scheduled".into(), json!(scheduled));

    out.insert(
        "meta".into(),
        strs(&cases["meta"])
            .iter()
            .map(|t| {
                KeaMeta::parse(t.as_deref().unwrap())
                    .map(|m| json!(String::from_utf8(m.to_json()).unwrap()))
                    .unwrap_or(Value::Null)
            })
            .collect(),
    );

    out.insert(
        "imageExtension".into(),
        cases["imageExtension"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                let hex = c[0].as_str().unwrap();
                let bytes: Vec<u8> = (0..hex.len() / 2)
                    .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
                    .collect();
                json!(downloader::image_extension(
                    &bytes,
                    c[1].as_str(),
                    c[2].as_str().unwrap()
                ))
            })
            .collect(),
    );

    let img_dir = netpath::combine(fixtures, "images");
    let mut all_images: Vec<String> = std::fs::read_dir(&img_dir)
        .unwrap()
        .flatten()
        .map(|e| netpath::combine(&img_dir, &e.file_name().to_string_lossy()))
        .collect();
    all_images.sort();
    out.insert(
        "jpegInfo".into(),
        all_images
            .iter()
            .map(|f| {
                let name = netpath::file_name(f).to_string();
                match jpeg::read(&std::fs::read(f).unwrap()) {
                    Some(i) => json!({"file": name, "w": i.width, "h": i.height, "c": i.components, "progressive": i.progressive}),
                    None => json!({"file": name}),
                }
            })
            .collect(),
    );

    let pack = netpath::combine(work, "rs");
    std::fs::create_dir_all(&pack).unwrap();
    let p = |n: &str| netpath::combine(&pack, n);
    let jpegs: Vec<String> = all_images
        .iter()
        .filter(|f| f.contains("baseline") || f.contains("wide"))
        .cloned()
        .collect();
    pdf::write_files(&jpegs, &p("jpeg-only.pdf")).unwrap();
    pdf::write_files(&all_images, &p("mixed.pdf")).unwrap();
    packaging::write_cbz(&all_images, &p("(1) all.cbz")).unwrap();
    packaging::write_cbz(&jpegs, &p("(2) jpegs.cbz")).unwrap();
    let merged = packaging::merge_cbz(
        &[p("(1) all.cbz"), p("(2) jpegs.cbz")],
        std::fs::File::create(p("merged.cbz")).unwrap(),
    )
    .unwrap();
    drop(merged);
    packaging::merge_cbz_to_pdf(
        &[p("(2) jpegs.cbz"), p("(2) jpegs.cbz")],
        &mut std::fs::File::create(p("merged-jpegs.pdf")).unwrap(),
    )
    .unwrap();
    packaging::merge_cbz_to_pdf(
        &[p("(1) all.cbz")],
        &mut std::fs::File::create(p("merged-all.pdf")).unwrap(),
    )
    .unwrap();
    packaging::write_stitched_image(&jpegs, &p("stitched.png"), 30_000).unwrap();
    packaging::write_stitched_image(&jpegs, &p("stitched-small.png"), 1000).unwrap();
    let lossless: Vec<String> = all_images
        .iter()
        .filter(|f| f.ends_with(".png") || f.ends_with(".gif") || f.ends_with(".webp"))
        .cloned()
        .collect();
    packaging::write_stitched_image(&lossless, &p("stitched-lossless.png"), 30_000).unwrap();

    // How far the stitched images are from the C# ones, pixel by pixel.
    let cs = netpath::combine(work, "cs");
    let mut stitched = serde_json::Map::new();
    for name in ["stitched.png", "stitched-small.png", "stitched-lossless.png"] {
        let a = image::open(p(name)).unwrap().to_rgba8();
        let b = image::open(netpath::combine(&cs, name)).map(|i| i.to_rgba8());
        let v = match b {
            Ok(b) if a.dimensions() == b.dimensions() => {
                let mut max = 0u8;
                let mut sum = 0u64;
                for (x, y) in a.as_raw().iter().zip(b.as_raw()) {
                    let d = x.abs_diff(*y);
                    max = max.max(d);
                    sum += d as u64;
                }
                json!({"size": [a.width(), a.height()], "maxDiff": max, "meanDiff": sum as f64 / a.as_raw().len() as f64})
            }
            Ok(b) => json!({"size": [a.width(), a.height()], "otherSize": [b.width(), b.height()]}),
            Err(_) => json!({"size": [a.width(), a.height()]}),
        };
        stitched.insert(name.into(), v);
    }
    out.insert("stitchedVsCs".into(), stitched.into());

    std::fs::write(out_path, serde_json::to_string_pretty(&Value::Object(out)).unwrap()).unwrap();
}
