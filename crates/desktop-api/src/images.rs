//! Bounded, metadata-free raster transformations for native hosts.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, ImageDecoder, ImageFormat, Limits, codecs::jpeg::JpegEncoder,
    imageops::FilterType,
};
use std::io::Cursor;

pub const MAX_IMAGE_SOURCE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_PUBLIC_COPY_BYTES: usize = 10 * 1024 * 1024;
const MAX_DECODE_EDGE: u32 = 8192;
const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;
const PREVIEW_EDGE: u32 = 320;
const PUBLIC_EDGE: u32 = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedImageError {
    Unsupported,
    TooLarge,
}

pub struct PublicImage {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
    pub width: u32,
    pub height: u32,
}

/// Media type from magic bytes, never from the file name.
pub fn sniff_media_type(prefix: &[u8]) -> &'static str {
    match image::guess_format(prefix) {
        Ok(ImageFormat::Png) => "image/png",
        Ok(ImageFormat::Jpeg) => "image/jpeg",
        Ok(ImageFormat::WebP) => "image/webp",
        Ok(ImageFormat::Gif) => "image/gif",
        _ if prefix.starts_with(b"%PDF-") => "application/pdf",
        _ => "application/octet-stream",
    }
}

pub fn is_previewable(media_type: &str) -> bool {
    matches!(
        media_type,
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    )
}

fn decode_limited(bytes: &[u8]) -> Option<(DynamicImage, ImageFormat)> {
    if bytes.len() as u64 > MAX_IMAGE_SOURCE_BYTES {
        return None;
    }
    let format = image::guess_format(bytes).ok()?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        return None;
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_EDGE);
    limits.max_image_height = Some(MAX_DECODE_EDGE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Some((image, format))
}

fn encode_png(image: &DynamicImage) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .ok()?;
    Some(out)
}

/// A small re-encoded PNG thumbnail as a data URL, or `None` for anything not safely decodable.
pub fn preview_data_url(bytes: &[u8]) -> Option<String> {
    thumbnail_data_url(bytes, PREVIEW_EDGE).map(|(url, _, _)| url)
}

/// Re-encoded PNG data URL fitting in `edge`×`edge`, with its pixel size.
pub fn thumbnail_data_url(bytes: &[u8], edge: u32) -> Option<(String, u32, u32)> {
    let (image, _) = decode_limited(bytes)?;
    let thumbnail = image.thumbnail(edge, edge);
    let png = encode_png(&thumbnail)?;
    Some((
        format!("data:image/png;base64,{}", STANDARD.encode(png)),
        thumbnail.width(),
        thumbnail.height(),
    ))
}

/// Small re-encoded JPEG avatar data URL fitting in `edge`×`edge` and at most `max_bytes`.
pub fn avatar_data_url(bytes: &[u8], edge: u32, max_bytes: usize) -> Option<String> {
    let (image, _) = decode_limited(bytes)?;
    let rgb = DynamicImage::ImageRgb8(image.thumbnail(edge, edge).to_rgb8());
    for quality in [80, 65, 50, 35] {
        let mut out = Vec::new();
        rgb.write_with_encoder(JpegEncoder::new_with_quality(&mut out, quality))
            .ok()?;
        if out.len() <= max_bytes {
            return Some(format!("data:image/jpeg;base64,{}", STANDARD.encode(out)));
        }
    }
    None
}

/// Decodes, center-crops, and resizes an image to opaque RGBA pixels for a native avatar.
/// Transparent pixels retain their RGB values with alpha forced to 255.
pub fn avatar_rgba(bytes: &[u8], edge: u32) -> Option<(u32, Vec<u8>)> {
    let (image, _) = decode_limited(bytes)?;
    if edge == 0 {
        return Some((edge, Vec::new()));
    }

    let crop_edge = image.width().min(image.height());
    let cropped = image.crop_imm(
        (image.width() - crop_edge) / 2,
        (image.height() - crop_edge) / 2,
        crop_edge,
        crop_edge,
    );
    let mut rgba = cropped
        .resize_exact(edge, edge, FilterType::Triangle)
        .to_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel[3] = 255;
    }
    Some((edge, rgba.into_raw()))
}

/// Decodes and re-encodes an image into a new, metadata-free derivative.
pub fn reencode_public(bytes: &[u8]) -> Result<PublicImage, SharedImageError> {
    if bytes.len() as u64 > MAX_IMAGE_SOURCE_BYTES {
        return Err(SharedImageError::TooLarge);
    }
    let (image, format) = decode_limited(bytes).ok_or(SharedImageError::Unsupported)?;
    for edge in [PUBLIC_EDGE, 1024, 512] {
        let scaled = if image.width() > edge || image.height() > edge {
            image.resize(edge, edge, FilterType::Triangle)
        } else {
            image.clone()
        };
        let (bytes, extension) = if format == ImageFormat::Jpeg {
            let mut out = Vec::new();
            DynamicImage::ImageRgb8(scaled.to_rgb8())
                .write_with_encoder(JpegEncoder::new_with_quality(&mut out, 85))
                .map_err(|_| SharedImageError::Unsupported)?;
            (out, "jpg")
        } else {
            (
                encode_png(&scaled).ok_or(SharedImageError::Unsupported)?,
                "png",
            )
        };
        if bytes.len() <= MAX_PUBLIC_COPY_BYTES {
            return Ok(PublicImage {
                bytes,
                extension,
                width: scaled.width(),
                height: scaled.height(),
            });
        }
    }
    Err(SharedImageError::TooLarge)
}

/// Server-safe public filename (`[A-Za-z0-9._-]`, at most 100 bytes) with the derivative's extension.
pub fn public_name(display_name: &str, extension: &str) -> String {
    let stem = display_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .rsplit_once('.')
        .map_or(display_name, |(stem, _)| stem);
    let cleaned: String = stem
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(60)
        .collect();
    format!(
        "{}.{extension}",
        if cleaned.is_empty() {
            "image"
        } else {
            &cleaned
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    fn sample_png(width: u32, height: u32) -> Vec<u8> {
        let image = DynamicImage::ImageRgba8(RgbaImage::from_fn(width, height, |x, y| {
            Rgba([(x % 255) as u8, (y % 255) as u8, 90, 255])
        }));
        let mut bytes = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    fn jpeg_with_exif() -> Vec<u8> {
        let mut jpeg = Vec::new();
        DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            40,
            30,
            image::Rgb([200, 10, 10]),
        ))
        .write_with_encoder(JpegEncoder::new_with_quality(&mut jpeg, 90))
        .unwrap();
        let payload = b"Exif\0\0GPS-SECRET-LOCATION-MARKER";
        let mut segment = vec![0xff, 0xe1];
        segment.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        segment.extend_from_slice(payload);
        let mut out = jpeg[..2].to_vec();
        out.extend_from_slice(&segment);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn public_copy_is_reencoded_without_source_metadata() {
        let source = jpeg_with_exif();
        assert!(
            source
                .windows(b"GPS-SECRET".len())
                .any(|w| w == b"GPS-SECRET")
        );
        assert!(preview_data_url(&source).is_some());
        let public = reencode_public(&source).unwrap();
        assert_eq!(public.extension, "jpg");
        assert!(
            !public
                .bytes
                .windows(b"GPS-SECRET".len())
                .any(|w| w == b"GPS-SECRET")
        );
        assert!(!public.bytes.windows(b"Exif".len()).any(|w| w == b"Exif"));
        assert_eq!(
            image::guess_format(&public.bytes).unwrap(),
            ImageFormat::Jpeg
        );
        let png = reencode_public(&sample_png(3000, 20)).unwrap();
        assert_eq!(png.extension, "png");
        assert_eq!(image::load_from_memory(&png.bytes).unwrap().width(), 2048);
    }

    #[test]
    fn non_raster_and_oversized_inputs_are_refused() {
        assert!(matches!(
            reencode_public(
                b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>"
            ),
            Err(SharedImageError::Unsupported)
        ));
        assert!(reencode_public(b"<html><body>x</body></html>").is_err());
        assert!(preview_data_url(b"%PDF-1.7 not an image").is_none());
        assert!(preview_data_url(&sample_png(8193, 2)).is_none());
    }

    #[test]
    fn avatars_are_bounded_jpeg_data_urls() {
        let url = avatar_data_url(&sample_png(256, 256), 128, 16 * 1024).unwrap();
        let bytes = STANDARD
            .decode(url.strip_prefix("data:image/jpeg;base64,").unwrap())
            .unwrap();
        assert!(bytes.len() <= 16 * 1024);
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (128, 128));
        assert!(avatar_data_url(b"<svg/>", 128, 16 * 1024).is_none());
    }

    #[test]
    fn previews_are_png_data_urls_and_names_are_sanitized() {
        let preview = preview_data_url(&sample_png(900, 600)).unwrap();
        let encoded = preview.strip_prefix("data:image/png;base64,").unwrap();
        let decoded = image::load_from_memory(&STANDARD.decode(encoded).unwrap()).unwrap();
        assert!(decoded.width() <= 320 && decoded.height() <= 320);
        assert_eq!(sniff_media_type(&sample_png(2, 2)), "image/png");
        assert_eq!(sniff_media_type(b"<svg"), "application/octet-stream");
        assert_eq!(public_name("../My Photo (1).HEIC", "jpg"), "MyPhoto1.jpg");
        assert_eq!(public_name("???", "png"), "image.png");
    }

    fn transparent_non_square_png() -> Vec<u8> {
        let image = RgbaImage::from_pixel(160, 96, Rgba([12, 34, 56, 0]));
        let mut bytes = Vec::new();
        DynamicImage::ImageRgba8(image)
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn avatar_rgba_center_crops_resizes_and_makes_pixels_opaque() {
        let (edge, pixels) = avatar_rgba(&transparent_non_square_png(), 96).unwrap();

        assert_eq!(edge, 96);
        assert_eq!(pixels.len(), 96 * 96 * 4);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 255)
        );
    }

    #[test]
    fn avatar_rgba_rejects_invalid_images() {
        assert_eq!(avatar_rgba(b"not an image", 96), None);
    }
}
