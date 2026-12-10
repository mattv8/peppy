//! Image handling for previews and public copies. Decoding is bounded (dimensions and
//! allocation), only raster PNG/JPEG/WebP/GIF are accepted, and every output is a fresh
//! re-encode, so EXIF/XMP/ICC/text metadata from the source is never carried over. SVG/HTML and
//! other formats are never decoded or rendered.
use crate::error::{BridgeError, BridgeResult};
pub use peppy_desktop_api::images::{
    avatar_data_url, is_previewable, preview_data_url, public_name, sniff_media_type,
    thumbnail_data_url, PublicImage, MAX_IMAGE_SOURCE_BYTES,
};
use std::{fs, io::Read, path::Path};

/// Reads the first bytes of a file for sniffing.
pub fn read_prefix(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut prefix = Vec::with_capacity(32);
    fs::File::open(path)?.take(32).read_to_end(&mut prefix)?;
    Ok(prefix)
}

/// Reads a native plaintext file with a hard cap.
pub fn read_capped(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_IMAGE_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_IMAGE_SOURCE_BYTES).then_some(bytes)
}

fn unsupported() -> BridgeError {
    BridgeError::new(
        "public-copy-unsupported",
        "Only PNG, JPEG, WebP or GIF images can be shared as a public copy.",
    )
}

/// Decodes and re-encodes an image into a new, metadata-free derivative (JPEG for JPEG sources,
/// PNG otherwise), downscaled to at most 2048 px and within the server's size limit.
pub fn reencode_public(bytes: &[u8]) -> BridgeResult<PublicImage> {
    peppy_desktop_api::images::reencode_public(bytes).map_err(|error| match error {
        peppy_desktop_api::images::SharedImageError::Unsupported => unsupported(),
        peppy_desktop_api::images::SharedImageError::TooLarge => BridgeError::new(
            "public-copy-too-large",
            "The image is too large for a public copy even after downscaling.",
        ),
    })
}

#[cfg(test)]
pub mod tests {
    use image::{DynamicImage, ImageFormat};
    use std::io::Cursor;

    pub fn sample_png(width: u32, height: u32) -> Vec<u8> {
        let image = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([(x % 255) as u8, (y % 255) as u8, 90, 255])
        }));
        let mut bytes = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn svg_public_copy_reports_unsupported() {
        let error = super::reencode_public(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>")
            .err()
            .unwrap();
        assert_eq!(error.code, "public-copy-unsupported");
    }
}
