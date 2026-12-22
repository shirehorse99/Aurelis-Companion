//! Makes a picture the size a television is going to draw it.
//!
//! A quarter of the pictures on one stick made up three quarters of what they weighed (177 of 699 were
//! 73 of 100 MB, `.246`, 22 Dec 2026): a 3840x2160 photograph and a 3.4 MB PNG, each on a card a few
//! hundred pixels wide. The television downloaded all of it and threw most away while decoding.
//!
//! Only ever smaller, never larger, and only when it is worth it: a picture that would not shrink by a
//! quarter, moves, or cannot be read here goes out as it came.

use fast_image_resize::{images::Image, FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::codecs::{jpeg::JpegEncoder, png::PngEncoder};
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits};
use serde_json::Value;
use std::io::Cursor;

/// The most one picture may take while it is decoded; [crate::picture_store] shrinks four at once, so 800 MB of the 8 GB at worst.
const MAX_DECODED_BYTES: u64 = 200 * 1024 * 1024;
const MAX_SIDE: u32 = 12_000;
const QUALITY: u8 = 85;
/// Shrinking by less than a tenth is not worth a second loss of quality.
const WORTH_SHRINKING: f64 = 0.9;
/// Bytes a pixel above which a picture already the right size is written again: a photograph kept as PNG.
const HEAVY: f64 = 0.5;
/// A picture lighter than this is not worth writing again at the same size, however dense.
const HEAVY_FROM_BYTES: usize = 120_000;

/// The box a television draws the picture in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Want {
    pub width: u32,
    pub height: u32,
    /// True when the picture fills the box and is cropped, false when all of it has to be seen.
    pub cover: bool,
}

impl Want {
    /// From a request's `width`, `height` and `fit`; `None` when it names no size, as an older television's does not.
    pub fn of(v: &Value) -> Result<Option<Want>, String> {
        let side = |name: &str| match v.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(n) => match n.as_u64() {
                Some(n) if (16..=4096).contains(&n) => Ok(Some(n as u32)),
                _ => Err(format!("'{name}' must be a whole number from 16 to 4096")),
            },
        };
        match (side("width")?, side("height")?) {
            (None, None) => Ok(None),
            (Some(width), Some(height)) => Ok(Some(Want { width, height, cover: v.get("fit").and_then(Value::as_str) != Some("inside") })),
            _ => Err("'width' and 'height' go together".to_string()),
        }
    }

    /// What tells this size's copy from another's in the store.
    pub fn tag(&self) -> String {
        format!("{}x{}{}", self.width, self.height, if self.cover { "c" } else { "i" })
    }

    fn scale(&self, w: u32, h: u32) -> f64 {
        let (x, y) = (f64::from(self.width) / f64::from(w), f64::from(self.height) / f64::from(h));
        if self.cover { x.max(y) } else { x.min(y) }
    }
}

/// The smaller copy and its type. `Ok(None)`: the picture is as good as it gets.
pub fn fit(bytes: &[u8], want: Want) -> Result<Option<(Vec<u8>, &'static str)>, String> {
    let format = image::guess_format(bytes).map_err(|_| "not a kind of picture this can shrink".to_string())?;
    if format == ImageFormat::Gif || moves(bytes, format) {
        return Ok(None);
    }
    // One that stops half way still decodes, the rest of it grey, and that copy would be kept for months.
    if format == ImageFormat::Jpeg && !bytes[bytes.len().saturating_sub(4_096)..].windows(2).any(|w| w == [0xFF, 0xD9]) {
        return Err("the photograph is cut short".to_string());
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|e| format!("could not be read: {e}"))?;
    let turned = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let colours = decoder.icc_profile().ok().flatten();
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 {
        return Err("the picture has no size".to_string());
    }
    let sideways = matches!(
        turned,
        image::metadata::Orientation::Rotate90 | image::metadata::Orientation::Rotate270 | image::metadata::Orientation::Rotate90FlipH | image::metadata::Orientation::Rotate270FlipH
    );
    let scale = if sideways { want.scale(h, w) } else { want.scale(w, h) };
    let shrink = scale < WORTH_SHRINKING;
    if !shrink && (bytes.len() < HEAVY_FROM_BYTES || (bytes.len() as f64) < HEAVY * f64::from(w) * f64::from(h)) {
        return Ok(None);
    }
    let picture = DynamicImage::from_decoder(decoder).map_err(|e| format!("could not be decoded: {e}"))?;
    let see_through = picture.color().has_alpha() && picture.to_rgba8().pixels().any(|p| p.0[3] < 255);
    if !shrink && see_through {
        return Ok(None); // a logo already the right size stays exactly as drawn
    }
    let to = |side: u32| ((f64::from(side) * scale.min(1.0)).round() as u32).max(1);
    let (tw, th) = (to(w), to(h));
    let mut small = if see_through {
        let rgba = picture.into_rgba8().into_raw();
        let out = resized(rgba, (w, h), (tw, th), PixelType::U8x4)?;
        DynamicImage::ImageRgba8(image::RgbaImage::from_raw(tw, th, out).ok_or("the resized picture is the wrong length")?)
    } else {
        let rgb = picture.into_rgb8().into_raw();
        let out = resized(rgb, (w, h), (tw, th), PixelType::U8x3)?;
        DynamicImage::ImageRgb8(image::RgbImage::from_raw(tw, th, out).ok_or("the resized picture is the wrong length")?)
    };
    // The copy carries no note of which way up it goes, so it is turned here.
    small.apply_orientation(turned);
    let mut out = Vec::new();
    let content_type = if see_through {
        let mut enc = PngEncoder::new(&mut out);
        if let Some(icc) = colours {
            let _ = enc.set_icc_profile(icc);
        }
        enc.write_image(small.as_bytes(), small.width(), small.height(), ExtendedColorType::Rgba8).map_err(|e| format!("could not be written: {e}"))?;
        "image/png"
    } else {
        let mut enc = JpegEncoder::new_with_quality(&mut out, QUALITY);
        if let Some(icc) = colours {
            let _ = enc.set_icc_profile(icc);
        }
        enc.write_image(small.as_bytes(), small.width(), small.height(), ExtendedColorType::Rgb8).map_err(|e| format!("could not be written: {e}"))?;
        "image/jpeg"
    };
    Ok((out.len() * 4 < bytes.len() * 3).then_some((out, content_type)))
}

/// An animated picture would come out as its first frame.
fn moves(bytes: &[u8], format: ImageFormat) -> bool {
    match format {
        ImageFormat::WebP => bytes.get(12..16) == Some(b"VP8X") && bytes.get(20).is_some_and(|flags| flags & 0x02 != 0),
        ImageFormat::Png => bytes.get(..256.min(bytes.len())).is_some_and(|head| head.windows(4).any(|w| w == b"acTL")),
        _ => false,
    }
}

fn resized(pixels: Vec<u8>, from: (u32, u32), to: (u32, u32), kind: PixelType) -> Result<Vec<u8>, String> {
    if from == to {
        return Ok(pixels);
    }
    let source = Image::from_vec_u8(from.0, from.1, pixels, kind).map_err(|e| format!("could not be resized: {e}"))?;
    let mut target = Image::new(to.0, to.1, kind);
    let how = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    Resizer::new().resize(&source, &mut target, &how).map_err(|e| format!("could not be resized: {e}"))?;
    Ok(target.into_vec())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;

    /// A photograph's worth of detail, so its size in bytes behaves like one.
    pub fn photo(w: u32, h: u32) -> image::RgbImage {
        let mut n = 7u32;
        image::RgbImage::from_fn(w, h, |x, y| {
            n = n.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let grain = (n >> 16) as u8 % 24;
            image::Rgb([((x * 255 / w) as u8).saturating_add(grain), ((y * 255 / h) as u8).saturating_add(grain), 90 + grain])
        })
    }

    pub fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 95).encode_image(&photo(w, h)).unwrap();
        out
    }

    fn png(img: &DynamicImage) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    const CARD: Want = Want { width: 640, height: 360, cover: true };

    #[test]
    fn a_wide_photograph_becomes_the_size_of_the_card() {
        let big = jpeg(1920, 1080);
        let (small, kind) = fit(&big, CARD).unwrap().expect("it shrinks");
        let seen = image::load_from_memory(&small).unwrap();
        assert_eq!((seen.width(), seen.height(), kind), (640, 360, "image/jpeg"));
        assert!(small.len() * 6 < big.len(), "{} of {}", small.len(), big.len());
    }

    #[test]
    fn a_picture_that_fills_its_box_covers_it_both_ways_and_one_that_sits_inside_does_not_leave_it() {
        let poster = jpeg(1000, 1500);
        let covering = image::load_from_memory(&fit(&poster, CARD).unwrap().unwrap().0).unwrap();
        assert_eq!((covering.width(), covering.height()), (640, 960), "no gap at either side of the card");
        let inside = image::load_from_memory(&fit(&poster, Want { cover: false, ..CARD }).unwrap().unwrap().0).unwrap();
        assert_eq!((inside.width(), inside.height()), (240, 360));
    }

    #[test]
    fn a_photograph_kept_as_png_is_written_as_a_photograph_and_a_logo_keeps_its_clear_edges() {
        let heavy = png(&DynamicImage::ImageRgb8(photo(640, 360)));
        let (small, kind) = fit(&heavy, CARD).unwrap().expect("already the right size, but heavy");
        assert_eq!(kind, "image/jpeg");
        assert!(small.len() * 2 < heavy.len());

        let logo = image::RgbaImage::from_fn(1200, 1200, |x, y| if (x / 40 + y / 40) % 2 == 0 { image::Rgba([200, 10, 10, 255]) } else { image::Rgba([0, 0, 0, 0]) });
        let mut noisy = logo.clone();
        noisy.pixels_mut().enumerate().for_each(|(i, p)| p.0[1] = (i * 31 % 251) as u8);
        let (small, kind) = fit(&png(&DynamicImage::ImageRgba8(noisy)), Want { width: 240, height: 240, cover: false }).unwrap().unwrap();
        assert_eq!(kind, "image/png");
        let seen = image::load_from_memory(&small).unwrap().to_rgba8();
        assert_eq!(seen.dimensions(), (240, 240));
        assert_eq!(seen.get_pixel(12, 4).0[3], 0, "still clear where it was clear");
        assert_eq!(seen.get_pixel(4, 4).0[3], 255);
    }

    #[test]
    fn nothing_is_made_larger_or_written_again_for_nothing() {
        assert!(fit(&jpeg(320, 180), CARD).unwrap().is_none(), "smaller than the card already");
        let tidy = {
            let mut out = Vec::new();
            JpegEncoder::new_with_quality(&mut out, 60).encode_image(&photo(660, 372)).unwrap();
            out
        };
        assert!(fit(&tidy, CARD).unwrap().is_none(), "near enough the right size");
        assert!(fit(b"GIF89a\x01\x00\x01\x00\x00\x00\x00;", CARD).unwrap().is_none(), "one that may move is left alone");
        assert!(fit(b"<svg xmlns='http://www.w3.org/2000/svg'/>", CARD).is_err());
        assert!(fit(&jpeg(1280, 720)[..4000], CARD).is_err(), "a picture cut short is not passed off as a small one");
    }

    #[test]
    fn the_size_is_read_from_the_request_and_an_older_television_names_none() {
        assert_eq!(Want::of(&json!({"url": "x"})), Ok(None));
        assert_eq!(Want::of(&json!({"width": 640, "height": 360})), Ok(Some(CARD)));
        assert_eq!(Want::of(&json!({"width": 640, "height": 360, "fit": "inside"})), Ok(Some(Want { cover: false, ..CARD })));
        assert!(Want::of(&json!({"width": 640})).is_err());
        assert!(Want::of(&json!({"width": 0, "height": 360})).is_err());
        assert!(Want::of(&json!({"width": 640, "height": 99999})).is_err());
        assert_ne!(CARD.tag(), Want { cover: false, ..CARD }.tag());
    }
}
