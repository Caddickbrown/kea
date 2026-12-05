//! Save formats, with the same labels and tokens as the C# build.

/// How a downloaded chapter is written to disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SaveFormat {
    /// One PDF per chapter, each image a page.
    Pdf,
    /// One comic book archive (zipped images) per chapter.
    Cbz,
    /// Every image kept as its own file.
    MultipleImages,
    /// All images of a chapter stitched vertically into one tall PNG.
    OneImage,
    /// All chapters merged into a single CBZ file.
    MergedCbz,
    /// All chapters merged into a single PDF file.
    MergedPdf,
}

impl SaveFormat {
    /// Every format, in the order the UI lists them.
    pub const ALL: [SaveFormat; 6] = [
        SaveFormat::Pdf,
        SaveFormat::Cbz,
        SaveFormat::MultipleImages,
        SaveFormat::OneImage,
        SaveFormat::MergedCbz,
        SaveFormat::MergedPdf,
    ];

    /// The label shown in the UI.
    pub fn display_name(self) -> &'static str {
        match self {
            SaveFormat::Pdf => "PDF file",
            SaveFormat::Cbz => "CBZ file",
            SaveFormat::MultipleImages => "multiple images",
            SaveFormat::OneImage => "one image (may be lower in quality)",
            SaveFormat::MergedCbz => "merged CBZ (whole comic)",
            SaveFormat::MergedPdf => "merged PDF (whole comic)",
        }
    }

    /// The short token used by the API and the saved job list.
    pub fn cli_name(self) -> &'static str {
        match self {
            SaveFormat::Pdf => "pdf",
            SaveFormat::Cbz => "cbz",
            SaveFormat::MultipleImages => "images",
            SaveFormat::OneImage => "one-image",
            SaveFormat::MergedCbz => "merged-cbz",
            SaveFormat::MergedPdf => "merged-pdf",
        }
    }

    /// The C# enum member name, which the old parser also accepted.
    fn enum_name(self) -> &'static str {
        match self {
            SaveFormat::Pdf => "Pdf",
            SaveFormat::Cbz => "Cbz",
            SaveFormat::MultipleImages => "MultipleImages",
            SaveFormat::OneImage => "OneImage",
            SaveFormat::MergedCbz => "MergedCbz",
            SaveFormat::MergedPdf => "MergedPdf",
        }
    }

    /// Reads a token, a label or the enum name, ignoring case.
    pub fn parse(value: Option<&str>) -> Option<SaveFormat> {
        let value = value?;
        if value.trim().is_empty() {
            return None;
        }
        let eq = |a: &str| a.to_lowercase() == value.to_lowercase();
        SaveFormat::ALL
            .into_iter()
            .find(|f| eq(f.cli_name()) || eq(f.display_name()) || eq(f.enum_name()))
    }

    pub fn is_merged(self) -> bool {
        matches!(self, SaveFormat::MergedCbz | SaveFormat::MergedPdf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tokens_labels_and_names() {
        assert_eq!(SaveFormat::parse(Some("PDF")), Some(SaveFormat::Pdf));
        assert_eq!(SaveFormat::parse(Some("one-image")), Some(SaveFormat::OneImage));
        assert_eq!(
            SaveFormat::parse(Some("merged CBZ (whole comic)")),
            Some(SaveFormat::MergedCbz)
        );
        assert_eq!(
            SaveFormat::parse(Some("multipleimages")),
            Some(SaveFormat::MultipleImages)
        );
        assert_eq!(SaveFormat::parse(Some(" ")), None);
        assert_eq!(SaveFormat::parse(None), None);
        assert_eq!(SaveFormat::parse(Some("tiff")), None);
    }
}
