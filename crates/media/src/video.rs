//! Video karesi ve Simulcast (Thumbnail / Active) kodlayıcı.

use anyhow::{Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ImageBuffer, Rgba, RgbaImage};
use p2p_oda_core::protocol::VideoLayer;
use std::io::Cursor;

/// Bellek içi RGBA8 video karesi (egui dokusuna doğrudan çizilebilir).
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Video kodlama/çözme arayüzü (trait).
/// İleride donanım hızlandırmalı VideoToolbox / Media Foundation veya OpenH264 aynı trait'e takılabilir.
pub trait VideoCodec: Send + Sync {
    fn encode(&self, frame: &VideoFrame, layer: VideoLayer, is_screen: bool) -> Result<(Vec<u8>, u16, u16)>;
    fn decode(&self, encoded: &[u8]) -> Result<VideoFrame>;
}

/// Düşük CPU'lu, iki katmanlı (Simulcast) saf Rust JPEG video codec'i.
#[derive(Debug, Default, Clone, Copy)]
pub struct SimulcastJpegCodec;

impl VideoCodec for SimulcastJpegCodec {
    fn encode(
        &self,
        frame: &VideoFrame,
        layer: VideoLayer,
        is_screen: bool,
    ) -> Result<(Vec<u8>, u16, u16)> {
        let img: RgbaImage = ImageBuffer::from_raw(frame.width, frame.height, frame.rgba.clone())
            .context("Geçersiz RGBA kare boyutu")?;

        let (max_w, max_h, quality) = match (layer, is_screen) {
            (VideoLayer::Thumbnail, _) => (160u32, 90u32, 45u8),
            (VideoLayer::Active, false) => (640u32, 360u32, 65u8),
            (VideoLayer::Active, true) => (1280u32, 720u32, 60u8),
        };

        let resized = if frame.width > max_w || frame.height > max_h {
            image::imageops::resize(&img, max_w, max_h, FilterType::Triangle)
        } else {
            img
        };

        let rgb = image::DynamicImage::ImageRgba8(resized).to_rgb8();
        let (w, h) = rgb.dimensions();

        let mut out = Vec::with_capacity(16 * 1024);
        let mut enc = JpegEncoder::new_with_quality(&mut out, quality);
        enc.encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
            .context("JPEG kodlama hatası")?;

        Ok((out, w as u16, h as u16))
    }

    fn decode(&self, encoded: &[u8]) -> Result<VideoFrame> {
        let img = image::load(Cursor::new(encoded), image::ImageFormat::Jpeg)
            .context("JPEG çözme hatası")?
            .to_rgba8();
        let (width, height) = img.dimensions();
        Ok(VideoFrame {
            width,
            height,
            rgba: img.into_raw(),
        })
    }
}

/// Donanım olmadan test etmek için hafif hareketli test deseni üretir.
pub fn generate_test_pattern(width: u32, height: u32, seq: u32) -> VideoFrame {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let r = ((x + seq * 5) % 256) as u8;
        let g = ((y + seq * 3) % 256) as u8;
        let b = (((x ^ y) + seq * 7) % 256) as u8;
        *px = Rgba([r, g, b, 255]);
    }
    VideoFrame {
        width,
        height,
        rgba: img.into_raw(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulcast_thumbnail_and_active_roundtrip() {
        let codec = SimulcastJpegCodec;
        let src = generate_test_pattern(640, 360, 1);

        let (thumb_bytes, tw, th) = codec.encode(&src, VideoLayer::Thumbnail, false).unwrap();
        assert_eq!((tw, th), (160, 90));
        assert!(thumb_bytes.len() < 12_000);

        let (act_bytes, aw, ah) = codec.encode(&src, VideoLayer::Active, false).unwrap();
        assert_eq!((aw, ah), (640, 360));

        let decoded = codec.decode(&act_bytes).unwrap();
        assert_eq!((decoded.width, decoded.height), (640, 360));
        assert_eq!(decoded.rgba.len(), (640 * 360 * 4) as usize);
    }
}
