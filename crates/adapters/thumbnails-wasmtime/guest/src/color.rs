//! Conversion to sRGB from an embedded ICC profile.

use image::RgbImage;
use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};

/// `image` converted from the RGB colour space `icc` describes to sRGB. Without a profile, with
/// one that does not parse or that is not RGB (a CMYK JPEG is already RGB once decoded), the
/// pixels are taken as sRGB, as browsers do.
pub fn to_srgb(image: RgbImage, icc: Option<&[u8]>) -> RgbImage {
    let Some(source) = icc.and_then(|icc| ColorProfile::new_from_slice(icc).ok()) else {
        return image;
    };
    if source.color_space != DataColorSpace::Rgb {
        return image;
    }
    let srgb = ColorProfile::new_srgb();
    let Ok(transform) =
        source.create_transform_8bit(Layout::Rgb, &srgb, Layout::Rgb, TransformOptions::default())
    else {
        return image;
    };
    let (width, height) = image.dimensions();
    let mut converted = vec![0; image.as_raw().len()];
    if transform.transform(image.as_raw(), &mut converted).is_err() {
        return image;
    }
    RgbImage::from_raw(width, height, converted).unwrap_or(image)
}
