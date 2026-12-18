//! From a file's bytes to a thumbnail.

use std::io::Cursor;

use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::{JpegDecoder, JpegEncoder};
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::error::ImageError;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, RgbImage, RgbaImage, imageops};

use crate::format::{Format, sniff};
use crate::{Output, QUALITY, Refusal, color};

type Decoder<'a> = Box<dyn ImageDecoder + 'a>;

/// A JPEG of `input` whose longer side is at most `max_side` pixels, or why there is none.
/// A picture of more than `max_pixels` pixels is refused from its header.
pub fn render(input: &[u8], max_side: u32, max_pixels: u64) -> Result<Output, Refusal> {
    let format = sniff(input).ok_or(Refusal::Unsupported)?;
    let mut decoder = decoder(format, input).map_err(refusal)?;
    check_header(decoder.dimensions(), max_pixels)?;
    // A damaged EXIF or ICC block costs its information, not the thumbnail.
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let icc = decoder.icc_profile().ok().flatten();
    let image = DynamicImage::from_decoder(decoder).map_err(refusal)?;
    let small = shrink(image, max_side.max(1));
    let mut upright = DynamicImage::ImageRgb8(color::to_srgb(small, icc.as_deref()));
    upright.apply_orientation(orientation);
    encode(&upright.into_rgb8())
}

fn decoder(format: Format, input: &[u8]) -> Result<Decoder<'_>, ImageError> {
    let reader = Cursor::new(input);
    Ok(match format {
        Format::Jpeg => Box::new(JpegDecoder::new(reader)?),
        Format::Png => Box::new(PngDecoder::new(reader)?),
        Format::Gif => Box::new(GifDecoder::new(reader)?),
        Format::WebP => Box::new(WebPDecoder::new(reader)?),
    })
}

fn check_header((width, height): (u32, u32), max_pixels: u64) -> Result<(), Refusal> {
    if width == 0 || height == 0 {
        return Err(Refusal::Damaged);
    }
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err(Refusal::TooLarge);
    }
    Ok(())
}

#[allow(clippy::needless_pass_by_value)] // the shape `map_err` takes
fn refusal(err: ImageError) -> Refusal {
    match err {
        ImageError::Limits(_) => Refusal::TooLarge,
        ImageError::Unsupported(_) => Refusal::Unsupported,
        _ => Refusal::Damaged,
    }
}

/// `image` on white, at most `max_side` pixels on its longer side.
fn shrink(image: DynamicImage, max_side: u32) -> RgbImage {
    let (width, height) = target((image.width(), image.height()), max_side);
    if image.color().has_alpha() {
        let mut rgba = image.into_rgba8();
        flatten(&mut rgba);
        let small = resize(&rgba, width, height);
        DynamicImage::ImageRgba8(small).into_rgb8()
    } else {
        resize(&image.into_rgb8(), width, height)
    }
}

fn resize<P: image::Pixel<Subpixel = u8> + 'static>(
    image: &image::ImageBuffer<P, Vec<u8>>,
    width: u32,
    height: u32,
) -> image::ImageBuffer<P, Vec<u8>> {
    if image.dimensions() == (width, height) {
        image.clone()
    } else {
        imageops::thumbnail(image, width, height)
    }
}

/// The size of a picture of `size` shrunk to at most `max_side` on its longer side, keeping
/// its proportions; never enlarged, never zero.
pub fn target((width, height): (u32, u32), max_side: u32) -> (u32, u32) {
    let longer = width.max(height);
    if longer <= max_side {
        return (width, height);
    }
    let scale = |side: u32| {
        let scaled =
            (u64::from(side) * u64::from(max_side) + u64::from(longer) / 2) / u64::from(longer);
        u32::try_from(scaled).unwrap_or(max_side).clamp(1, max_side)
    };
    (scale(width), scale(height))
}

/// Puts every pixel on white, in place, and makes it opaque.
fn flatten(image: &mut RgbaImage) {
    for pixel in image.pixels_mut() {
        let [red, green, blue, alpha] = pixel.0;
        let over = |channel: u8| {
            let mixed = u32::from(channel) * u32::from(alpha) + 255 * (255 - u32::from(alpha));
            u8::try_from((mixed + 127) / 255).unwrap_or(u8::MAX)
        };
        pixel.0 = [over(red), over(green), over(blue), 255];
    }
}

fn encode(image: &RgbImage) -> Result<Output, Refusal> {
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, QUALITY)
        .encode_image(image)
        .map_err(|_| Refusal::Damaged)?;
    Ok(Output {
        jpeg,
        width: image.width(),
        height: image.height(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_target_keeps_proportions_and_never_enlarges() {
        let cases = [
            ((4032, 3024), 512, (512, 384)),
            ((3024, 4032), 512, (384, 512)),
            ((100, 50), 512, (100, 50)),
            ((512, 512), 512, (512, 512)),
            ((30_000, 1), 512, (512, 1)),
            ((1, 30_000), 512, (1, 512)),
            ((1000, 999), 512, (512, 511)),
        ];
        for (size, max, expected) in cases {
            assert_eq!(target(size, max), expected, "{size:?}");
        }
    }

    #[test]
    fn flattening_puts_transparency_on_white() {
        let mut image =
            RgbaImage::from_raw(3, 1, vec![0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 128]).unwrap();
        flatten(&mut image);
        assert_eq!(
            image.as_raw(),
            &[255, 255, 255, 255, 0, 0, 0, 255, 127, 127, 127, 255]
        );
    }

    #[test]
    fn the_header_is_checked_before_decoding() {
        assert_eq!(
            check_header((30_000, 30_000), 50_000_000),
            Err(Refusal::TooLarge)
        );
        assert_eq!(check_header((0, 10), 50_000_000), Err(Refusal::Damaged));
        assert_eq!(check_header((5000, 10_000), 50_000_000), Ok(()));
    }
}
