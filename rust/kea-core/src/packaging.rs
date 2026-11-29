//! CBZ archives, merged books and stitched images (a port of `ChapterPackager.cs`).

use std::io::{Read, Seek, Write};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

use crate::{natural, netpath, pdf, Error};

/// Deflate at the fastest level, like .NET's `CompressionLevel.Fastest`.
fn entry_options() -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(1))
        .large_file(false)
}

fn zip_time(meta: &std::fs::Metadata) -> Option<DateTime> {
    use chrono::{Datelike, Local, Timelike};
    let modified: chrono::DateTime<Local> = meta.modified().ok()?.into();
    DateTime::from_date_and_time(
        modified.year().clamp(1980, 2107) as u16,
        modified.month() as u8,
        modified.day() as u8,
        modified.hour() as u8,
        modified.minute() as u8,
        modified.second() as u8,
    )
    .ok()
}

/// Zips a chapter's images into a comic book archive, in the order given, flat.
pub fn write_cbz(image_paths: &[String], output: &str) -> Result<(), Error> {
    if image_paths.is_empty() {
        return Err(Error::msg("Nothing to archive. (Parameter 'imagePaths')"));
    }
    let file = std::fs::File::create(output)?;
    let mut zip = ZipWriter::new(std::io::BufWriter::new(file));
    for path in image_paths {
        let meta = std::fs::metadata(path)?;
        let mut options = entry_options();
        if let Some(t) = zip_time(&meta) {
            options = options.last_modified_time(t);
        }
        zip.start_file(netpath::file_name(path), options)?;
        let mut f = std::fs::File::open(path)?;
        std::io::copy(&mut f, &mut zip)?;
    }
    zip.finish()?.flush()?;
    Ok(())
}

/// The entries of one archive in natural name order, as (file name, bytes).
fn sorted_entries(path: &str) -> Result<Vec<(String, Vec<u8>)>, Error> {
    let file = std::fs::File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut entries = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        // ZipArchiveEntry.Name is the part after the last slash.
        let full = entry.name().to_string();
        let name = full.rsplit('/').next().unwrap_or("").to_string();
        let mut data = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut data)?;
        entries.push((name, data));
    }
    entries.sort_by(|a, b| natural::compare_files(&a.0, &b.0));
    Ok(entries)
}

/// Merges several CBZ files into one archive. Entries are renamed `CCCCC_PPPPP.ext` so the
/// chapter and page order survive.
pub fn merge_cbz<W: Write + Seek>(cbz_paths: &[String], output: W) -> Result<W, Error> {
    if cbz_paths.is_empty() {
        return Err(Error::msg("Nothing to merge. (Parameter 'cbzPaths')"));
    }
    let mut zip = ZipWriter::new(output);
    for (c, path) in cbz_paths.iter().enumerate() {
        for (page, (name, data)) in sorted_entries(path)?.into_iter().enumerate() {
            let ext = netpath::extension(&name);
            zip.start_file(format!("{:05}_{:05}{}", c + 1, page, ext), entry_options())?;
            zip.write_all(&data)?;
        }
    }
    Ok(zip.finish()?)
}

/// Entry indexes of one archive in natural name order, without reading their contents.
fn sorted_indexes(archive: &mut ZipArchive<std::fs::File>) -> Result<Vec<usize>, Error> {
    let mut names = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let full = archive.by_index_raw(i)?.name().to_string();
        names.push((full.rsplit('/').next().unwrap_or("").to_string(), i));
    }
    names.sort_by(|a, b| natural::compare_files(&a.0, &b.0));
    Ok(names.into_iter().map(|(_, i)| i).collect())
}

/// Merges several CBZ files into one PDF, one page per image. Pages are read one at a time.
pub fn merge_cbz_to_pdf<W: Write>(cbz_paths: &[String], output: &mut W) -> Result<(), Error> {
    if cbz_paths.is_empty() {
        return Err(Error::msg("Nothing to merge. (Parameter 'cbzPaths')"));
    }
    let mut archives = Vec::with_capacity(cbz_paths.len());
    let mut pages = Vec::new();
    for (a, path) in cbz_paths.iter().enumerate() {
        let mut archive = ZipArchive::new(std::fs::File::open(path)?)?;
        pages.extend(sorted_indexes(&mut archive)?.into_iter().map(|i| (a, i)));
        archives.push(archive);
    }
    pdf::write_pdf_with(
        pages.len(),
        |n| {
            let (a, i) = pages[n];
            let mut entry = archives[a].by_index(i)?;
            let mut data = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut data)?;
            pdf::prepare_for_embedding(data)
        },
        output,
    )
}

/// Stitches a chapter's images into one tall PNG, scaling down past `max_height`.
pub fn write_stitched_image(image_paths: &[String], output: &str, max_height: u32) -> Result<(), Error> {
    use image::{imageops, RgbaImage};
    if image_paths.is_empty() {
        return Err(Error::msg("Nothing to stitch. (Parameter 'imagePaths')"));
    }
    let mut images = Vec::with_capacity(image_paths.len());
    let (mut total_height, mut width) = (0u32, 0u32);
    for path in image_paths {
        let img = image::open(path)
            .map_err(|e| Error::msg(format!("Could not read an image: {e}")))?
            .to_rgba8();
        total_height += img.height();
        width = width.max(img.width());
        images.push(img);
    }
    let mut canvas = RgbaImage::new(width, total_height);
    let mut y = 0i64;
    for img in &images {
        imageops::overlay(&mut canvas, img, 0, y);
        y += img.height() as i64;
    }
    drop(images);
    if total_height > max_height {
        let scale = max_height as f64 / total_height as f64;
        let scaled_width = ((width as f64 * scale).round_ties_even() as u32).max(1);
        canvas = imageops::resize(&canvas, scaled_width, max_height, imageops::FilterType::CatmullRom);
    }
    canvas
        .save_with_format(output, image::ImageFormat::Png)
        .map_err(|e| Error::msg(format!("Could not write the image: {e}")))?;
    Ok(())
}
