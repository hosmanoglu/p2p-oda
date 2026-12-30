//! Video karesi ve Simulcast (Thumbnail / Active) H.264 (OpenH264) + yedek JPEG kodlayıcı.
//!
//! Birincil codec: Cisco OpenH264 (BSD, saf cc derlemesi, macOS arm64 ve Windows MSVC uyumlu).
//! - Thumbnail: 160x90, ~45 kbps (katılımcı ızgarası)
//! - Active Kamera: 640x360, ~350 kbps
//! - Active Ekran: 1280x720, ~600 kbps

use anyhow::{Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ImageBuffer, Rgba, RgbaImage};
use openh264::OpenH264API;
use openh264::decoder::Decoder as H264Decoder;
use openh264::encoder::{
    BitRate, Encoder as H264Encoder, EncoderConfig, FrameRate, IntraFramePeriod,
};
use openh264::formats::{RgbaSliceU8, YUVBuffer, YUVSource};
use p2p_oda_core::protocol::VideoLayer;
use std::collections::HashMap;
use std::io::Cursor;

/// Bellek içi RGBA8 video karesi (egui dokusuna doğrudan çizilebilir).
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Video kodlama/çözme ortak arayüzü (trait).
/// İleride donanım hızlandırmalı VideoToolbox / Media Foundation aynı trait'e takılabilir.
pub trait VideoCodec: Send {
    fn encode(
        &mut self,
        frame: &VideoFrame,
        layer: VideoLayer,
        is_screen: bool,
    ) -> Result<(Vec<u8>, u16, u16)>;
    fn decode(&mut self, encoded: &[u8]) -> Result<Option<VideoFrame>>;
}

/// İki katmanlı (Simulcast) Cisco OpenH264 kodlayıcı/çözücü.
pub struct SimulcastH264Codec {
    /// Her (genişlik, yükseklik, is_screen) profili için ayrı H.264 kodlayıcı durumu.
    encoders: HashMap<(u32, u32, bool), H264Encoder>,
    decoder: H264Decoder,
}

impl SimulcastH264Codec {
    pub fn new() -> Result<Self> {
        let decoder = H264Decoder::new().context("OpenH264 çözücü oluşturulamadı")?;
        Ok(Self {
            encoders: HashMap::new(),
            decoder,
        })
    }

    fn get_or_create_encoder(
        &mut self,
        w: u32,
        h: u32,
        layer: VideoLayer,
        is_screen: bool,
    ) -> Result<&mut H264Encoder> {
        let key = (w, h, is_screen);
        if !self.encoders.contains_key(&key) {
            let (bps, fps, gop) = match (layer, is_screen) {
                (VideoLayer::Thumbnail, _) => (45_000, 3.0, 15),
                (VideoLayer::Active, false) => (350_000, 15.0, 30),
                (VideoLayer::Active, true) => (600_000, 8.0, 24),
            };
            let cfg = EncoderConfig::new()
                .bitrate(BitRate::from_bps(bps))
                .max_frame_rate(FrameRate::from_hz(fps))
                .intra_frame_period(IntraFramePeriod::from_num_frames(gop))
                .skip_frames(false);
            let enc = H264Encoder::with_api_config(OpenH264API::from_source(), cfg)
                .context("OpenH264 kodlayıcı oluşturulamadı")?;
            self.encoders.insert(key, enc);
        }
        Ok(self.encoders.get_mut(&key).expect("encoder az önce eklendi"))
    }
}

impl VideoCodec for SimulcastH264Codec {
    fn encode(
        &mut self,
        frame: &VideoFrame,
        layer: VideoLayer,
        is_screen: bool,
    ) -> Result<(Vec<u8>, u16, u16)> {
        let img: RgbaImage = ImageBuffer::from_raw(frame.width, frame.height, frame.rgba.clone())
            .context("Geçersiz RGBA kare boyutu")?;

        let (max_w, max_h) = match (layer, is_screen) {
            (VideoLayer::Thumbnail, _) => (160u32, 90u32),
            (VideoLayer::Active, false) => (640u32, 360u32),
            (VideoLayer::Active, true) => (1280u32, 720u32),
        };

        // H.264 YUV420p için genişlik ve yükseklik çift sayı olmalıdır
        let target_w = frame.width.min(max_w) & !1;
        let target_h = frame.height.min(max_h) & !1;
        let target_w = target_w.max(16);
        let target_h = target_h.max(16);

        let resized = if frame.width != target_w || frame.height != target_h {
            image::imageops::resize(&img, target_w, target_h, FilterType::Triangle)
        } else {
            img
        };

        let rgba_raw = resized.into_raw();
        let yuv = YUVBuffer::from_rgba8_source(RgbaSliceU8::new(
            &rgba_raw,
            (target_w as usize, target_h as usize),
        ));

        let enc = self.get_or_create_encoder(target_w, target_h, layer, is_screen)?;
        let bitstream = enc.encode(&yuv).context("OpenH264 kodlama hatası")?;
        Ok((bitstream.to_vec(), target_w as u16, target_h as u16))
    }

    fn decode(&mut self, encoded: &[u8]) -> Result<Option<VideoFrame>> {
        let maybe_yuv = self
            .decoder
            .decode(encoded)
            .context("OpenH264 çözme hatası")?;
        let Some(yuv) = maybe_yuv else {
            return Ok(None);
        };
        let (w, h) = yuv.dimensions();
        // Bozuk/kötü niyetli akışın dev kare ayırmasını engelle.
        if w == 0 || h == 0 || w > 1920 || h > 1920 {
            anyhow::bail!("Video karesi boyut sınırını aşıyor: {w}x{h}");
        }
        let mut rgba = vec![0u8; w * h * 4];
        yuv.write_rgba8(&mut rgba);
        Ok(Some(VideoFrame {
            width: w as u32,
            height: h as u32,
            rgba,
        }))
    }
}


/// Simulcast katmanına göre hedef boyut (çift sayı, en az 16).
pub fn layer_target_size(frame: &VideoFrame, layer: VideoLayer, is_screen: bool) -> (u32, u32) {
    let (max_w, max_h) = match (layer, is_screen) {
        (VideoLayer::Thumbnail, _) => (160u32, 90u32),
        (VideoLayer::Active, false) => (640u32, 360u32),
        (VideoLayer::Active, true) => (1280u32, 720u32),
    };
    let w = (frame.width.min(max_w) & !1).max(16);
    let h = (frame.height.min(max_h) & !1).max(16);
    (w, h)
}

/// Kareyi hedef boyuta getirip RGBA döndürür.
pub fn resize_rgba(frame: &VideoFrame, w: u32, h: u32) -> Result<Vec<u8>> {
    if frame.width == w && frame.height == h {
        if frame.rgba.len() != (w * h * 4) as usize {
            anyhow::bail!("Geçersiz RGBA kare boyutu");
        }
        return Ok(frame.rgba.clone());
    }
    let img: RgbaImage = ImageBuffer::from_raw(frame.width, frame.height, frame.rgba.clone())
        .context("Geçersiz RGBA kare boyutu")?;
    Ok(image::imageops::resize(&img, w, h, FilterType::Triangle).into_raw())
}

/// Uyarlanabilir H.264 codec: macOS'ta önce VideoToolbox (donanım), hata olursa
/// veya diğer platformlarda openh264 (yazılım). Çözücü tarafında da aynı mantık.
pub struct AdaptiveH264Codec {
    software: SimulcastH264Codec,
    #[cfg(target_os = "macos")]
    vt_encoder: Option<crate::videotoolbox::VtEncoder>,
    #[cfg(target_os = "macos")]
    vt_decoder: Option<crate::videotoolbox::VtDecoder>,
    hardware_encode_active: bool,
}

impl AdaptiveH264Codec {
    pub fn new() -> Result<Self> {
        let software = SimulcastH264Codec::new()?;
        #[cfg(target_os = "macos")]
        {
            Ok(Self {
                software,
                vt_encoder: Some(crate::videotoolbox::VtEncoder::new()),
                vt_decoder: Some(crate::videotoolbox::VtDecoder::new()),
                hardware_encode_active: true,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(Self {
                software,
                hardware_encode_active: false,
            })
        }
    }

    /// Kodlama şu an donanım (VideoToolbox) ile mi yapılıyor?
    pub fn is_hardware_encode(&self) -> bool {
        self.hardware_encode_active
    }

    /// Arayüzde gösterilecek kısa codec adı.
    pub fn backend_label(&self) -> &'static str {
        if self.hardware_encode_active {
            "H.264 (VideoToolbox donanım)"
        } else {
            "H.264 (openh264 yazılım)"
        }
    }
}

impl VideoCodec for AdaptiveH264Codec {
    fn encode(
        &mut self,
        frame: &VideoFrame,
        layer: VideoLayer,
        is_screen: bool,
    ) -> Result<(Vec<u8>, u16, u16)> {
        #[cfg(target_os = "macos")]
        if let Some(vt) = self.vt_encoder.as_mut() {
            let (w, h) = layer_target_size(frame, layer, is_screen);
            let thumb = layer == VideoLayer::Thumbnail;
            let result = resize_rgba(frame, w, h)
                .and_then(|rgba| vt.encode_rgba(&rgba, w, h, thumb, is_screen));
            match result {
                Ok(bits) => return Ok((bits, w as u16, h as u16)),
                Err(e) => {
                    eprintln!("VideoToolbox kodlama başarısız, openh264'e geçiliyor: {e}");
                    self.vt_encoder = None;
                    self.hardware_encode_active = false;
                }
            }
        }
        self.software.encode(frame, layer, is_screen)
    }

    fn decode(&mut self, encoded: &[u8]) -> Result<Option<VideoFrame>> {
        #[cfg(target_os = "macos")]
        if let Some(vt) = self.vt_decoder.as_mut() {
            match vt.decode_annexb(encoded) {
                Ok(frame) => return Ok(frame),
                Err(e) => {
                    eprintln!("VideoToolbox çözme başarısız, openh264'e geçiliyor: {e}");
                    self.vt_decoder = None;
                }
            }
        }
        self.software.decode(encoded)
    }
}

/// Yedek saf Rust JPEG video codec'i (eski paket uyumluluğu için korunur).
#[derive(Debug, Default, Clone, Copy)]
pub struct SimulcastJpegCodec;

impl VideoCodec for SimulcastJpegCodec {
    fn encode(
        &mut self,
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

    fn decode(&mut self, encoded: &[u8]) -> Result<Option<VideoFrame>> {
        let img = image::load(Cursor::new(encoded), image::ImageFormat::Jpeg)
            .context("JPEG çözme hatası")?
            .to_rgba8();
        let (width, height) = img.dimensions();
        if width == 0 || height == 0 || width > 1920 || height > 1920 {
            anyhow::bail!("JPEG karesi boyut sınırını aşıyor: {width}x{height}");
        }
        Ok(Some(VideoFrame {
            width,
            height,
            rgba: img.into_raw(),
        }))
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
    fn h264_simulcast_thumbnail_and_active_roundtrip() {
        let mut codec = SimulcastH264Codec::new().unwrap();
        let src = generate_test_pattern(640, 360, 1);

        let (thumb_h264, tw, th) = codec.encode(&src, VideoLayer::Thumbnail, false).unwrap();
        assert_eq!((tw, th), (160, 90));
        assert!(!thumb_h264.is_empty());

        let (act_h264, aw, ah) = codec.encode(&src, VideoLayer::Active, false).unwrap();
        assert_eq!((aw, ah), (640, 360));
        assert!(!act_h264.is_empty());

        // İlk kare IDR anahtar karesi olduğu için tek pakette çözülebilmeli
        let decoded = codec.decode(&act_h264).unwrap().expect("H.264 kare çözülemedi");
        assert_eq!((decoded.width, decoded.height), (640, 360));
        assert_eq!(decoded.rgba.len(), (640 * 360 * 4) as usize);
    }

    #[test]
    fn jpeg_fallback_roundtrip() {
        let mut codec = SimulcastJpegCodec;
        let src = generate_test_pattern(320, 180, 2);
        let (bytes, w, h) = codec.encode(&src, VideoLayer::Thumbnail, false).unwrap();
        assert_eq!((w, h), (160, 90));
        let dec = codec.decode(&bytes).unwrap().unwrap();
        assert_eq!((dec.width, dec.height), (160, 90));
    }
}

#[cfg(test)]
mod garbage_tests {
    use super::*;

    #[test]
    fn h264_decoder_rejects_garbage_without_panic() {
        let mut codec = SimulcastH264Codec::new().unwrap();
        for junk in [b"".as_slice(), &[0x00, 0x00, 0x00, 0x01, 0xff], &[0x55; 128], &[0xff; 512]] {
            let _ = codec.decode(junk);
        }
        let mut jpeg = SimulcastJpegCodec;
        let _ = jpeg.decode(&[0xff, 0xd8, 0xff, 0x00, 1, 2, 3]);
    }
}
