//! Writes a PDF in which every page is one image, sized to that image.
//!
//! A byte-for-byte port of `ImagePdfWriter.cs`: JPEG bytes are embedded as they are through the
//! DCTDecode filter, and anything else is re-encoded to a baseline 4:4:4 JPEG first.

use std::io::Write;

use crate::jpeg::{self, JpegInfo};
use crate::Error;

/// Quality used when an image has to be re-encoded before embedding.
pub const RECODE_QUALITY: u8 = 92;

/// Returns JPEG bytes the DCTDecode filter can take as they are.
pub fn prepare_for_embedding(bytes: Vec<u8>) -> Result<(Vec<u8>, JpegInfo), Error> {
    if let Some(info) = jpeg::read(&bytes) {
        if info.can_embed_directly() {
            return Ok((bytes, info));
        }
    }
    let image = image::load_from_memory(&bytes).map_err(|e| Error::msg(format!("Could not read an image: {e}")))?;
    let recoded = encode_jpeg(&image, RECODE_QUALITY)?;
    let info = jpeg::read(&recoded).ok_or_else(|| Error::msg("Re-encoded image is not a readable JPEG."))?;
    Ok((recoded, info))
}

/// Encodes a baseline JPEG with no chroma subsampling.
pub fn encode_jpeg(image: &image::DynamicImage, quality: u8) -> Result<Vec<u8>, Error> {
    let rgb = image.to_rgb8();
    let (w, h) = rgb.dimensions();
    if w > u16::MAX as u32 || h > u16::MAX as u32 {
        return Err(Error::msg("The image is too large to save as a JPEG."));
    }
    let mut out = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut out, quality);
    encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
    encoder
        .encode(rgb.as_raw(), w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| Error::msg(format!("Could not encode a JPEG: {e}")))?;
    Ok(out)
}

/// Builds a PDF from image files on disk.
pub fn write_files(paths: &[String], output: &str) -> Result<(), Error> {
    if paths.is_empty() {
        return Err(Error::msg("A PDF needs at least one image. (Parameter 'imagePaths')"));
    }
    let file = std::fs::File::create(output)?;
    let mut w = std::io::BufWriter::new(file);
    write_pdf_with(
        paths.len(),
        |i| prepare_for_embedding(std::fs::read(&paths[i])?),
        &mut w,
    )?;
    w.flush()?;
    Ok(())
}

/// Builds a PDF from images already in memory.
pub fn write_bytes<W: Write>(images: Vec<Vec<u8>>, out: &mut W) -> Result<(), Error> {
    let mut pages = Vec::with_capacity(images.len());
    for b in images {
        pages.push(prepare_for_embedding(b)?);
    }
    write_pdf(&pages, out)
}

struct Counting<'a, W: Write> {
    inner: &'a mut W,
    pos: u64,
}

impl<W: Write> Counting<'_, W> {
    fn put(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.inner.write_all(bytes)?;
        self.pos += bytes.len() as u64;
        Ok(())
    }
    fn text(&mut self, s: &str) -> std::io::Result<()> {
        self.put(s.as_bytes())
    }
}

/// Writes the PDF structure: catalog, page tree, then page / content / image per page.
pub fn write_pdf<W: Write>(pages: &[(Vec<u8>, JpegInfo)], out: &mut W) -> Result<(), Error> {
    write_pdf_with(pages.len(), |i| Ok(pages[i].clone()), out)
}

/// Writes the PDF, asking for each page only when it is needed, so a long book never has to
/// be held in memory at once.
pub fn write_pdf_with<W: Write>(
    count: usize,
    mut page: impl FnMut(usize) -> Result<(Vec<u8>, JpegInfo), Error>,
    out: &mut W,
) -> Result<(), Error> {
    const FIRST_PAGE: usize = 3;
    let object_count = 2 + count * 3;
    let mut offsets = vec![0u64; object_count + 1];
    let mut s = Counting { inner: out, pos: 0 };

    s.text("%PDF-1.4\n")?;
    s.put(&[0x25, 0xE2, 0xE3, 0xCF, 0xD3])?;
    s.put(b"\n")?;

    offsets[1] = s.pos;
    s.text("1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n")?;

    offsets[2] = s.pos;
    let kids: Vec<String> = (0..count).map(|i| format!("{} 0 R", FIRST_PAGE + i * 3)).collect();
    s.text(&format!(
        "2 0 obj\n<< /Type /Pages /Kids [{}] /Count {} >>\nendobj\n",
        kids.join(" "),
        count
    ))?;

    for i in 0..count {
        let (data, info) = page(i)?;
        let page_obj = FIRST_PAGE + i * 3;
        let content_obj = page_obj + 1;
        let image_obj = page_obj + 2;
        let (w, h) = (info.width, info.height);

        offsets[page_obj] = s.pos;
        s.text(&format!(
            "{page_obj} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] \
             /Resources << /XObject << /Im0 {image_obj} 0 R >> >> /Contents {content_obj} 0 R >>\nendobj\n"
        ))?;

        let content = format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q\n");
        offsets[content_obj] = s.pos;
        s.text(&format!(
            "{content_obj} 0 obj\n<< /Length {} >>\nstream\n",
            content.len()
        ))?;
        s.text(&content)?;
        s.text("endstream\nendobj\n")?;

        offsets[image_obj] = s.pos;
        s.text(&format!(
            "{image_obj} 0 obj\n<< /Type /XObject /Subtype /Image /Width {w} /Height {h} \
             /ColorSpace {} /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            info.pdf_color_space().unwrap_or(""),
            data.len()
        ))?;
        s.put(&data)?;
        s.text("\nendstream\nendobj\n")?;
    }

    let xref = s.pos;
    s.text(&format!("xref\n0 {}\n", object_count + 1))?;
    s.text("0000000000 65535 f \n")?;
    for off in offsets.iter().skip(1) {
        s.text(&format!("{off:010} 00000 n \n"))?;
    }
    s.text(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        object_count + 1
    ))?;
    s.inner.flush()?;
    Ok(())
}
