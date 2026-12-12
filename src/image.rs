use std::io::Cursor;

use ::image::{error::LimitErrorKind, ImageDecoder, ImageError};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Deserialize;

use crate::{api::TokenUsage, cli::OutputFormat, report::AppError};

/// Cap each decoded artifact so a malicious or misconfigured endpoint cannot
/// exhaust local memory/disk. Users needing larger assets can choose JPEG/WebP
/// or lower resolution; the cap is intentionally documented.
pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_IMAGE_DIMENSION: u32 = 3_840;
pub(crate) const MAX_IMAGE_PIXELS: u64 = 8_294_400;
const MAX_DECODED_IMAGE_BYTES: u64 = 128 * 1024 * 1024;
// A PNG decoder can finish the pixel stream before consuming the IEND CRC.
const PNG_END: &[u8] = b"\0\0\0\0IEND\xae\x42\x60\x82";

#[derive(Debug, Deserialize)]
struct ImageResponse {
    data: Vec<ImageData>,
}

#[derive(Debug, Deserialize)]
struct ImageData {
    b64_json: Option<String>,
}

pub fn decode_images(
    body: &[u8],
    expected_count: u8,
    format: OutputFormat,
) -> Result<Vec<Vec<u8>>, AppError> {
    let response: ImageResponse = serde_json::from_slice(body).map_err(|_| {
        AppError::invalid_response(
            "invalid_json_response",
            "The successful API response was not valid image JSON. The request may have been billed; do not retry automatically.",
        )
    })?;
    if response.data.len() != usize::from(expected_count) {
        return Err(AppError::invalid_response(
            "unexpected_image_count",
            format!(
                "The API returned {} image records but {} were requested. No files were published; the request may have been billed.",
                response.data.len(),
                expected_count
            ),
        ));
    }

    response
        .data
        .into_iter()
        .map(|image| decode_one(image.b64_json, format))
        .collect()
}

/// Extract response usage without making image decoding depend on the
/// optional accounting metadata. A malformed or usage-less response simply
/// returns no usage and is handled by the caller's normal response path.
pub fn extract_usage(body: &[u8]) -> Option<TokenUsage> {
    #[derive(Deserialize)]
    struct UsageEnvelope {
        usage: Option<TokenUsage>,
    }

    serde_json::from_slice::<UsageEnvelope>(body)
        .ok()
        .and_then(|response| response.usage)
}

fn decode_one(encoded: Option<String>, format: OutputFormat) -> Result<Vec<u8>, AppError> {
    let encoded = encoded.ok_or_else(|| {
        AppError::invalid_response(
            "missing_base64_image",
            "The API did not return base64 image data. URL-only artifacts are intentionally refused; the request may have been billed.",
        )
    })?;
    // A base64 string is at least 4/3 of its decoded payload. Check the input
    // first to avoid allocating a massive decoded buffer.
    if encoded.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        return Err(image_too_large());
    }
    let decoded = STANDARD.decode(encoded.as_bytes()).map_err(|_| {
        AppError::invalid_response(
            "invalid_base64_image",
            "A returned image was not valid base64. No files were published; the request may have been billed.",
        )
    })?;
    validate_image_bytes(decoded, format)
}

/// Decode one already-parsed image record without reserializing its JSON body.
pub fn decode_base64_image(
    encoded: Option<String>,
    format: OutputFormat,
) -> Result<Vec<u8>, AppError> {
    decode_one(encoded, format)
}

pub(crate) fn image_too_large() -> AppError {
    AppError::invalid_response(
        "image_too_large",
        "A returned image exceeded the local 32 MiB safety limit. No files were published; do not retry automatically.",
    )
}

pub fn validate_image_bytes(bytes: Vec<u8>, format: OutputFormat) -> Result<Vec<u8>, AppError> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(image_too_large());
    }
    if !matches_format(&bytes, format) {
        return Err(AppError::invalid_response(
            "image_format_mismatch",
            "A returned image did not match the requested container format. No files were published; the request may have been billed.",
        ));
    }
    decode_image(&bytes, format)?;
    Ok(bytes)
}

fn corrupt_image() -> AppError {
    AppError::invalid_response(
        "corrupt_image",
        "A returned image could not be fully decoded. No files were published; do not retry automatically.",
    )
}

fn dimensions_too_large() -> AppError {
    AppError::invalid_response(
        "image_dimensions_too_large",
        "A returned image exceeded the local 3,840-pixel edge or 8,294,400-pixel area limit. No files were published; do not retry automatically.",
    )
}

fn decode_image(bytes: &[u8], format: OutputFormat) -> Result<(), AppError> {
    let image_format = match format {
        OutputFormat::Png if !bytes.ends_with(PNG_END) => return Err(corrupt_image()),
        OutputFormat::Png => ::image::ImageFormat::Png,
        OutputFormat::Jpeg => ::image::ImageFormat::Jpeg,
        OutputFormat::Webp => ::image::ImageFormat::WebP,
    };
    let mut limits = ::image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODED_IMAGE_BYTES);

    // Apply limits while parsing headers too, then reuse the decoder for pixels.
    let mut reader = ::image::ImageReader::with_format(Cursor::new(bytes), image_format);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(|error| match error {
        ImageError::Limits(limit) if matches!(limit.kind(), LimitErrorKind::DimensionError) => {
            dimensions_too_large()
        }
        _ => corrupt_image(),
    })?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err(dimensions_too_large());
    }
    // As in ImageReader::decode, count the pixel buffer against the allocation limit.
    limits
        .reserve(decoder.total_bytes())
        .and_then(|()| decoder.set_limits(limits))
        .and_then(|()| ::image::DynamicImage::from_decoder(decoder))
        .map(|_| ())
        .map_err(|_| corrupt_image())
}

fn matches_format(bytes: &[u8], format: OutputFormat) -> bool {
    match format {
        OutputFormat::Png => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        OutputFormat::Jpeg => {
            bytes.len() >= 4
                && bytes.starts_with(&[0xff, 0xd8, 0xff])
                && bytes.ends_with(&[0xff, 0xd9])
        }
        OutputFormat::Webp => {
            if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
                return false;
            }
            let declared = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
            declared == bytes.len() - 8
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded_fixture(format: ::image::ImageFormat) -> Vec<u8> {
        encoded_fixture_dimensions(format, 2, 2)
    }

    fn encoded_fixture_dimensions(
        format: ::image::ImageFormat,
        width: u32,
        height: u32,
    ) -> Vec<u8> {
        let image = ::image::DynamicImage::ImageRgba8(::image::RgbaImage::from_pixel(
            width,
            height,
            ::image::Rgba([40, 80, 120, 255]),
        ));
        let mut cursor = Cursor::new(Vec::new());
        image.write_to(&mut cursor, format).unwrap();
        cursor.into_inner()
    }

    #[test]
    fn validates_png_payloads() {
        let png = encoded_fixture(::image::ImageFormat::Png);
        let body = serde_json::json!({
            "data": [{"b64_json": STANDARD.encode(&png)}]
        });
        let images =
            decode_images(&serde_json::to_vec(&body).unwrap(), 1, OutputFormat::Png).unwrap();
        assert_eq!(images, vec![png]);
    }

    #[test]
    fn rejects_mismatched_magic_bytes_before_writing() {
        let body = serde_json::json!({
            "data": [{"b64_json": STANDARD.encode(b"not a PNG")}]
        });
        let error =
            decode_images(&serde_json::to_vec(&body).unwrap(), 1, OutputFormat::Png).unwrap_err();
        assert_eq!(error.code, "image_format_mismatch");
    }

    #[test]
    fn rejects_truncated_image_with_valid_png_signature() {
        let png = encoded_fixture(::image::ImageFormat::Png);
        for missing in [1, 4, 12] {
            let truncated = png[..png.len() - missing].to_vec();
            let error = validate_image_bytes(truncated, OutputFormat::Png).unwrap_err();
            assert_eq!(error.code, "corrupt_image");
        }
    }

    #[test]
    fn rejects_bytes_outside_the_webp_container() {
        let mut webp = encoded_fixture(::image::ImageFormat::WebP);
        webp.extend_from_slice(b"unrelated data");
        let error = validate_image_bytes(webp, OutputFormat::Webp).unwrap_err();
        assert_eq!(error.code, "image_format_mismatch");
    }

    #[test]
    fn rejects_corrupt_compressed_image_data() {
        let mut png = encoded_fixture(::image::ImageFormat::Png);
        let idat = png
            .windows(4)
            .position(|window| window == b"IDAT")
            .expect("PNG fixture has IDAT");
        png[idat + 5] ^= 0xff;

        let error = validate_image_bytes(png, OutputFormat::Png).unwrap_err();
        assert_eq!(error.code, "corrupt_image");
    }

    #[test]
    fn rejects_dimensions_above_the_decode_limit() {
        let png = encoded_fixture_dimensions(::image::ImageFormat::Png, MAX_IMAGE_DIMENSION + 1, 1);

        let error = validate_image_bytes(png, OutputFormat::Png).unwrap_err();
        assert_eq!(error.code, "image_dimensions_too_large");
    }

    #[test]
    fn fully_decodes_png_jpeg_and_webp() {
        for (format, output_format) in [
            (::image::ImageFormat::Png, OutputFormat::Png),
            (::image::ImageFormat::Jpeg, OutputFormat::Jpeg),
            (::image::ImageFormat::WebP, OutputFormat::Webp),
        ] {
            let bytes = encoded_fixture(format);
            assert!(matches_format(&bytes, output_format));
            assert_eq!(
                validate_image_bytes(bytes.clone(), output_format).unwrap(),
                bytes
            );
        }
    }
}
