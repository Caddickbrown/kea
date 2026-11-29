//! Minimal JPEG header reader: enough to size a PDF page and pick a colour space.

/// Dimensions and colour layout read from a JPEG frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JpegInfo {
    pub width: u32,
    pub height: u32,
    pub components: u8,
    pub progressive: bool,
}

impl JpegInfo {
    /// The PDF colour space matching the component count.
    pub fn pdf_color_space(&self) -> Option<&'static str> {
        match self.components {
            1 => Some("/DeviceGray"),
            3 => Some("/DeviceRGB"),
            4 => Some("/DeviceCMYK"),
            _ => None,
        }
    }

    /// Whether the raw bytes can go into a PDF as they are: baseline grey or RGB only.
    pub fn can_embed_directly(&self) -> bool {
        !self.progressive && matches!(self.components, 1 | 3)
    }
}

/// Reads the frame header, or `None` if this is not a JPEG.
pub fn read(data: &[u8]) -> Option<JpegInfo> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 3 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        i += 2;
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xD9 {
            break;
        }
        if i + 1 >= data.len() {
            break;
        }
        let len = ((data[i] as usize) << 8) | data[i + 1] as usize;
        if len < 2 || i + len > data.len() {
            break;
        }
        let sof = (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC;
        if sof {
            if len < 8 {
                return None;
            }
            let height = ((data[i + 3] as u32) << 8) | data[i + 4] as u32;
            let width = ((data[i + 5] as u32) << 8) | data[i + 6] as u32;
            let components = data[i + 7];
            let progressive = matches!(marker, 0xC2 | 0xC6 | 0xCA | 0xCE);
            if width == 0 || height == 0 || components == 0 {
                return None;
            }
            return Some(JpegInfo {
                width,
                height,
                components,
                progressive,
            });
        }
        if marker == 0xDA {
            break;
        }
        i += len;
    }
    None
}
