//! macOS VideoToolbox H.264 donanım kodlayıcı/çözücü.
//!
//! - \`videotoolbox\` crate'i (güvenli sarmalayıcı) + \`apple-cf\` (CoreMedia/CoreVideo/IOSurface).
//! - Çıktı, openh264 ile uyumlu olsun diye **Annex-B** biçimine çevrilir (AVCC -> 00 00 00 01) ve
//!   her anahtar kareye (IDR) SPS/PPS eklenir; böylece Windows'taki openh264 çözücü de okuyabilir.
//! - Düşük gecikme: real-time açık, kare yeniden sıralama (B-frame) kapalı, kısa GOP.

use anyhow::{Context, Result, anyhow, bail};
use apple_cf::cm::{CMFormatDescription, CMSampleBuffer, CMTime};
use apple_cf::iosurface::{IOSurface, IOSurfaceLockOptions};
use apple_cf::raw;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc;
use std::time::Duration;
use videotoolbox::{
    Codec, CompressionSession, DecompressionSession, HardwareAcceleration,
};

use crate::video::VideoFrame;

const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Simulcast profil ayarları (openh264 ile aynı bitrate/fps/GOP).
fn profile(layer_thumb: bool, is_screen: bool) -> (i32, f64, i32) {
    match (layer_thumb, is_screen) {
        (true, _) => (45_000, 3.0, 15),
        (false, false) => (350_000, 15.0, 30),
        (false, true) => (600_000, 8.0, 24),
    }
}

struct EncoderSlot {
    session: CompressionSession,
    surface: IOSurface,
    frames: i64,
    fps: f64,
}

/// VideoToolbox donanım kodlayıcısı (her simulcast profili için ayrı oturum).
pub struct VtEncoder {
    slots: HashMap<(u32, u32, bool), EncoderSlot>,
}

impl VtEncoder {
    pub fn new() -> Self {
        Self {
            slots: HashMap::new(),
        }
    }

    fn slot(&mut self, w: u32, h: u32, thumb: bool, is_screen: bool) -> Result<&mut EncoderSlot> {
        let key = (w, h, is_screen);
        if !self.slots.contains_key(&key) {
            let (bps, fps, gop) = profile(thumb, is_screen);
            let session = CompressionSession::builder(w as i32, h as i32, Codec::H264)
                .with_real_time(true)
                .with_allow_frame_reordering(false)
                .with_average_bit_rate(bps)
                .with_expected_frame_rate(fps)
                .with_max_keyframe_interval(gop)
                .with_hardware_acceleration(HardwareAcceleration::Preferred)
                .build()
                .map_err(|e| anyhow!("VideoToolbox kodlayıcı oturumu açılamadı: {e:?}"))?;
            let surface = IOSurface::create(w as usize, h as usize, BGRA, 4)
                .ok_or_else(|| anyhow!("IOSurface ayrılamadı"))?;
            self.slots.insert(
                key,
                EncoderSlot {
                    session,
                    surface,
                    frames: 0,
                    fps,
                },
            );
        }
        Ok(self.slots.get_mut(&key).expect("slot az önce eklendi"))
    }

    /// RGBA kareyi (zaten hedef boyuta getirilmiş, çift boyutlu) H.264 Annex-B'ye kodlar.
    pub fn encode_rgba(&mut self, rgba: &[u8], w: u32, h: u32, thumb: bool, is_screen: bool) -> Result<Vec<u8>> {
        if rgba.len() != (w * h * 4) as usize {
            bail!("RGBA boyutu uyuşmuyor");
        }
        let slot = self.slot(w, h, thumb, is_screen)?;

        // RGBA -> BGRA, satır adımına (bytes_per_row) dikkat ederek kopyala
        {
            let mut guard = slot
                .surface
                .lock(IOSurfaceLockOptions::NONE)
                .map_err(|c| anyhow!("IOSurface kilitlenemedi: {c}"))?;
            let stride = guard.bytes_per_row();
            // SAFETY: Yüzey kilitli ve bu kapsamda tek yazıcı biziz.
            let dst = unsafe { guard.as_slice_mut() }.ok_or_else(|| anyhow!("IOSurface yazılabilir değil"))?;
            for y in 0..h as usize {
                let src_row = &rgba[y * w as usize * 4..(y + 1) * w as usize * 4];
                let dst_row = &mut dst[y * stride..y * stride + w as usize * 4];
                for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = s[3];
                }
            }
        }

        let pts = CMTime::new(slot.frames, slot.fps.round().max(1.0) as i32);
        slot.frames += 1;
        let encoded = slot
            .session
            .encode(&slot.surface, pts)
            .map_err(|e| anyhow!("VideoToolbox kodlama hatası: {e:?}"))?;
        if encoded.data.is_empty() {
            bail!("VideoToolbox kareyi düşürdü (boş çıktı)");
        }

        let (nals, is_idr) = avcc_to_annexb(&encoded.data)?;
        let mut out = Vec::with_capacity(nals.len() + 64);
        if is_idr {
            // Anahtar kareye SPS/PPS ekle (geç katılan veya Windows peer'lar için)
            let sample = encoded
                .cm_sample_buffer()
                .ok_or_else(|| anyhow!("Kodlanmış karede örnek tamponu yok"))?;
            let fmt = sample
                .format_description()
                .ok_or_else(|| anyhow!("Kodlanmış karede format tanımı yok"))?;
            let ps = fmt
                .video_parameter_sets()
                .map_err(|c| anyhow!("SPS/PPS okunamadı: {c}"))?;
            for p in &ps.parameter_sets {
                out.extend_from_slice(&START_CODE);
                out.extend_from_slice(p);
            }
        }
        out.extend_from_slice(&nals);
        Ok(out)
    }
}

/// AVCC (4 bayt uzunluk önekli) NAL'ları Annex-B'ye çevirir; IDR içerip içermediğini döndürür.
fn avcc_to_annexb(data: &[u8]) -> Result<(Vec<u8>, bool)> {
    let mut out = Vec::with_capacity(data.len() + 16);
    let mut is_idr = false;
    let mut pos = 0usize;
    while pos + 4 <= data.len() {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        if len == 0 || pos + len > data.len() {
            bail!("Geçersiz AVCC NAL uzunluğu");
        }
        let nal = &data[pos..pos + len];
        if nal[0] & 0x1f == 5 {
            is_idr = true;
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(nal);
        pos += len;
    }
    Ok((out, is_idr))
}

/// Annex-B akışını NAL birimlerine böler.
fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::new();
    for (idx, &(_, begin)) in starts.iter().enumerate() {
        let mut end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        // 4 baytlık başlangıç kodunda önceki 0'ı at
        if idx + 1 < starts.len() && end > begin && data[end - 1] == 0 {
            end -= 1;
        }
        if end > begin {
            nals.push(&data[begin..end]);
        }
    }
    nals
}

struct DecoderState {
    session: DecompressionSession,
    format: CMFormatDescription,
    rx: mpsc::Receiver<videotoolbox::DecodedFrame>,
    sps: Vec<u8>,
    pps: Vec<u8>,
}

/// VideoToolbox donanım çözücüsü.
pub struct VtDecoder {
    state: Option<DecoderState>,
    last_sps: Option<Vec<u8>>,
    last_pps: Option<Vec<u8>>,
    counter: i64,
}

impl VtDecoder {
    pub fn new() -> Self {
        Self {
            state: None,
            last_sps: None,
            last_pps: None,
            counter: 0,
        }
    }

    fn build_state(sps: &[u8], pps: &[u8]) -> Result<DecoderState> {
        let ptrs: [*const u8; 2] = [sps.as_ptr(), pps.as_ptr()];
        let sizes: [usize; 2] = [sps.len(), pps.len()];
        let mut fmt_ref: raw::CMFormatDescriptionRef = ptr::null();
        // SAFETY: İşaretçiler geçerli SPS/PPS dilimlerini gösterir; çıktı sahipliği bize geçer.
        let status = unsafe {
            raw::CMVideoFormatDescriptionCreateFromH264ParameterSets(
                raw::kCFAllocatorDefault,
                2,
                ptrs.as_ptr(),
                sizes.as_ptr(),
                4,
                &mut fmt_ref,
            )
        };
        if status != 0 || fmt_ref.is_null() {
            bail!("H.264 format tanımı oluşturulamadı: {status}");
        }
        // SAFETY: Create kuralı gereği +1 sahiplik bizde.
        let format = unsafe { CMFormatDescription::from_raw(fmt_ref as *mut c_void) }
            .ok_or_else(|| anyhow!("Format tanımı boş"))?;

        let (tx, rx) = mpsc::channel();
        let session = DecompressionSession::new(&format, move |frame| {
            let _ = tx.send(frame);
        })
        .map_err(|e| anyhow!("VideoToolbox çözücü oturumu açılamadı: {e:?}"))?;
        let _ = session.set_real_time(true);
        Ok(DecoderState {
            session,
            format,
            rx,
            sps: sps.to_vec(),
            pps: pps.to_vec(),
        })
    }

    /// Annex-B H.264 karesini çözer. SPS/PPS henüz gelmediyse Ok(None) döner.
    pub fn decode_annexb(&mut self, data: &[u8]) -> Result<Option<VideoFrame>> {
        let nals = split_annexb(data);
        if nals.is_empty() {
            bail!("Annex-B NAL bulunamadı");
        }
        for nal in &nals {
            match nal[0] & 0x1f {
                7 => self.last_sps = Some(nal.to_vec()),
                8 => self.last_pps = Some(nal.to_vec()),
                _ => {}
            }
        }
        let needs_rebuild = match (&self.state, &self.last_sps, &self.last_pps) {
            (_, None, _) | (_, _, None) => return Ok(None),
            (None, _, _) => true,
            (Some(s), Some(sps), Some(pps)) => s.sps != *sps || s.pps != *pps,
        };
        if needs_rebuild {
            let sps = self.last_sps.clone().unwrap();
            let pps = self.last_pps.clone().unwrap();
            self.state = Some(Self::build_state(&sps, &pps)?);
        }
        let state = self.state.as_ref().expect("durum kuruldu");

        // VCL NAL'larını (1..=5) AVCC'ye çevir
        let mut avcc = Vec::with_capacity(data.len());
        for nal in &nals {
            let t = nal[0] & 0x1f;
            if (1..=5).contains(&t) {
                avcc.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                avcc.extend_from_slice(nal);
            }
        }
        if avcc.is_empty() {
            return Ok(None);
        }

        // SAFETY: kCFAllocatorNull, CoreMedia'nın belleğimizi serbest bırakmamasını sağlar;
        // avcc, sample buffer düşürülene kadar canlı kalır.
        let mut block: raw::CMBlockBufferRef = ptr::null_mut();
        let st = unsafe {
            raw::CMBlockBufferCreateWithMemoryBlock(
                raw::kCFAllocatorDefault,
                avcc.as_mut_ptr() as *mut c_void,
                avcc.len(),
                raw::kCFAllocatorNull,
                ptr::null(),
                0,
                avcc.len(),
                0,
                &mut block,
            )
        };
        if st != 0 || block.is_null() {
            bail!("CMBlockBuffer oluşturulamadı: {st}");
        }
        let size = avcc.len();
        let mut sample_ref: raw::CMSampleBufferRef = ptr::null_mut();
        // SAFETY: block ve format geçerli; çıktı sahipliği bize geçer.
        let st = unsafe {
            raw::CMSampleBufferCreateReady(
                raw::kCFAllocatorDefault,
                block,
                state.format.as_ptr() as raw::CMFormatDescriptionRef,
                1,
                0,
                ptr::null(),
                1,
                &size,
                &mut sample_ref,
            )
        };
        // SAFETY: Sample buffer block'u retain eder; kendi referansımızı bırakıyoruz.
        unsafe { raw::CFRelease(block as *const c_void) };
        if st != 0 || sample_ref.is_null() {
            bail!("CMSampleBuffer oluşturulamadı: {st}");
        }
        // SAFETY: Create kuralı gereği +1 sahiplik bizde.
        let sample = unsafe { CMSampleBuffer::from_raw(sample_ref as *mut c_void) }
            .ok_or_else(|| anyhow!("Örnek tamponu boş"))?;

        self.counter += 1;
        state
            .session
            .decode(&sample)
            .map_err(|e| anyhow!("VideoToolbox çözme hatası: {e:?}"))?;
        let _ = state.session.wait_for_async_frames();
        let frame = state
            .rx
            .recv_timeout(Duration::from_secs(2))
            .context("VideoToolbox çözücü yanıt vermedi")?;
        if frame.status != 0 {
            bail!("VideoToolbox çözücü durumu: {}", frame.status);
        }
        let Some(pb) = frame.image_buffer else {
            return Ok(None);
        };
        pixel_buffer_to_rgba(&pb).map(Some)
    }
}

fn pixel_buffer_to_rgba(pb: &apple_cf::cv::CVPixelBuffer) -> Result<VideoFrame> {
    let w = pb.width();
    let h = pb.height();
    if w == 0 || h == 0 || w > 1920 || h > 1920 {
        bail!("VideoToolbox karesi boyut sınırını aşıyor: {w}x{h}");
    }
    let fmt = pb.pixel_format();
    let mut rgba = vec![0u8; w * h * 4];

    if fmt == BGRA {
        let stride = pb.bytes_per_row();
        let guard = pb.lock_read_only().map_err(|c| anyhow!("Pixel buffer kilitlenemedi: {c}"))?;
        // SAFETY: Kilit süresince salt okunur erişim.
        let src = unsafe { guard.as_slice() }.ok_or_else(|| anyhow!("BGRA verisi okunamadı"))?;
        for y in 0..h {
            for x in 0..w {
                let s = y * stride + x * 4;
                if s + 3 >= src.len() {
                    bail!("BGRA satır uzunluğu geçersiz");
                }
                let d = (y * w + x) * 4;
                rgba[d] = src[s + 2];
                rgba[d + 1] = src[s + 1];
                rgba[d + 2] = src[s];
                rgba[d + 3] = 255;
            }
        }
    } else if pb.is_planar() && pb.plane_count() >= 2 {
        // NV12 (420v video aralığı / 420f tam aralık)
        let full_range = fmt == u32::from_be_bytes(*b"420f");
        let ys = pb.bytes_per_row_of_plane(0);
        let cs = pb.bytes_per_row_of_plane(1);
        let guard = pb.lock_read_only().map_err(|c| anyhow!("Pixel buffer kilitlenemedi: {c}"))?;
        // SAFETY: Kilit süresince salt okunur erişim.
        let yp = unsafe { guard.plane_data(0) }.ok_or_else(|| anyhow!("Y düzlemi okunamadı"))?;
        // SAFETY: aynı kilit.
        let cp = unsafe { guard.plane_data(1) }.ok_or_else(|| anyhow!("UV düzlemi okunamadı"))?;
        for y in 0..h {
            for x in 0..w {
                let yi = y * ys + x;
                let ci = (y / 2) * cs + (x / 2) * 2;
                if yi >= yp.len() || ci + 1 >= cp.len() {
                    bail!("NV12 düzlem boyutu geçersiz");
                }
                let yv = yp[yi] as i32;
                let u = cp[ci] as i32 - 128;
                let v = cp[ci + 1] as i32 - 128;
                let (r, g, b) = if full_range {
                    (
                        yv + ((359 * v) >> 8),
                        yv - ((88 * u + 183 * v) >> 8),
                        yv + ((454 * u) >> 8),
                    )
                } else {
                    let c = yv - 16;
                    (
                        (298 * c + 409 * v + 128) >> 8,
                        (298 * c - 100 * u - 208 * v + 128) >> 8,
                        (298 * c + 516 * u + 128) >> 8,
                    )
                };
                let d = (y * w + x) * 4;
                rgba[d] = r.clamp(0, 255) as u8;
                rgba[d + 1] = g.clamp(0, 255) as u8;
                rgba[d + 2] = b.clamp(0, 255) as u8;
                rgba[d + 3] = 255;
            }
        }
    } else {
        bail!("Desteklenmeyen piksel biçimi: {fmt:#x}");
    }

    Ok(VideoFrame {
        width: w as u32,
        height: h as u32,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::generate_test_pattern;

    fn avg_abs_diff(a: &[u8], b: &[u8]) -> f64 {
        a.iter()
            .zip(b.iter())
            .map(|(&x, &y)| (x as f64 - y as f64).abs())
            .sum::<f64>()
            / a.len().max(1) as f64
    }

    #[test]
    fn videotoolbox_encode_decode_roundtrip() {
        let mut enc = VtEncoder::new();
        let mut dec = VtDecoder::new();
        let mut decoded_count = 0;
        for seq in 0..6u32 {
            let src = generate_test_pattern(640, 360, seq);
            let bits = enc.encode_rgba(&src.rgba, 640, 360, false, false).unwrap();
            assert!(bits.starts_with(&START_CODE), "Annex-B başlangıç kodu yok");
            if seq == 0 {
                // İlk kare anahtar kare: SPS (7) içermeli
                let nals = split_annexb(&bits);
                assert!(nals.iter().any(|n| n[0] & 0x1f == 7), "SPS yok");
                assert!(nals.iter().any(|n| n[0] & 0x1f == 8), "PPS yok");
            }
            if let Some(frame) = dec.decode_annexb(&bits).unwrap() {
                assert_eq!((frame.width, frame.height), (640, 360));
                let diff = avg_abs_diff(&src.rgba, &frame.rgba);
                assert!(diff < 25.0, "Çözülen kare kaynağa benzemiyor, fark={diff}");
                decoded_count += 1;
            }
        }
        assert!(decoded_count >= 4, "Yeterli kare çözülemedi: {decoded_count}");
    }

    #[test]
    fn annexb_split_handles_3_and_4_byte_start_codes() {
        let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9];
        let nals = split_annexb(&data);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 1, 2]);
        assert_eq!(nals[1], &[0x68, 3]);
        assert_eq!(nals[2], &[0x65, 9]);
    }

    #[test]
    fn videotoolbox_and_openh264_interoperate_both_directions() {
        use crate::video::{SimulcastH264Codec, VideoCodec};
        use p2p_oda_core::protocol::VideoLayer;

        // 1) VideoToolbox kodlar -> openh264 (Windows peer) çözer
        let mut vt_enc = VtEncoder::new();
        let mut sw_dec = SimulcastH264Codec::new().unwrap();
        let mut sw_ok = 0;
        for seq in 0..5u32 {
            let src = generate_test_pattern(640, 360, seq);
            let bits = vt_enc.encode_rgba(&src.rgba, 640, 360, false, false).unwrap();
            if let Some(f) = sw_dec.decode(&bits).unwrap() {
                assert_eq!((f.width, f.height), (640, 360));
                sw_ok += 1;
            }
        }
        assert!(sw_ok >= 3, "openh264, VideoToolbox akışını çözemedi: {sw_ok}");

        // 2) openh264 (Windows peer) kodlar -> VideoToolbox çözer
        let mut sw_enc = SimulcastH264Codec::new().unwrap();
        let mut vt_dec = VtDecoder::new();
        let mut vt_ok = 0;
        for seq in 0..5u32 {
            let src = generate_test_pattern(640, 360, seq);
            let (bits, _, _) = sw_enc.encode(&src, VideoLayer::Active, false).unwrap();
            if let Some(f) = vt_dec.decode_annexb(&bits).unwrap() {
                assert_eq!((f.width, f.height), (640, 360));
                vt_ok += 1;
            }
        }
        assert!(vt_ok >= 3, "VideoToolbox, openh264 akışını çözemedi: {vt_ok}");
    }

    /// İşlemci zamanı (kullanıcı + sistem, saniye). macOS/Unix getrusage.
    fn cpu_seconds() -> f64 {
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Timeval {
            sec: i64,
            usec: i32,
            _pad: i32,
        }
        #[repr(C)]
        struct Rusage {
            utime: Timeval,
            stime: Timeval,
            rest: [i64; 14],
        }
        unsafe extern "C" {
            fn getrusage(who: i32, usage: *mut Rusage) -> i32;
        }
        let mut ru = Rusage {
            utime: Timeval { sec: 0, usec: 0, _pad: 0 },
            stime: Timeval { sec: 0, usec: 0, _pad: 0 },
            rest: [0; 14],
        };
        // SAFETY: ru geçerli bir rusage tamponudur.
        unsafe { getrusage(0, &mut ru) };
        let tv = |t: Timeval| t.sec as f64 + t.usec as f64 / 1e6;
        tv(ru.utime) + tv(ru.stime)
    }

    /// Karşılaştırma ölçümü: 640x360, 120 kare. Sonuçları yazdırır (başarı/başarısızlık ölçütü değil).
    #[test]
    fn cpu_compare_videotoolbox_vs_openh264() {
        use crate::video::{SimulcastH264Codec, VideoCodec};
        use p2p_oda_core::protocol::VideoLayer;
        use std::time::Instant;

        let frames: Vec<_> = (0..120u32).map(|s| generate_test_pattern(640, 360, s)).collect();

        let mut vt = VtEncoder::new();
        let _ = vt.encode_rgba(&frames[0].rgba, 640, 360, false, false).unwrap();
        let c0 = cpu_seconds();
        let w0 = Instant::now();
        let mut vt_bytes = 0usize;
        for f in &frames {
            vt_bytes += vt.encode_rgba(&f.rgba, 640, 360, false, false).unwrap().len();
        }
        let vt_cpu = cpu_seconds() - c0;
        let vt_wall = w0.elapsed().as_secs_f64();

        let mut sw = SimulcastH264Codec::new().unwrap();
        let _ = sw.encode(&frames[0], VideoLayer::Active, false).unwrap();
        let c1 = cpu_seconds();
        let w1 = Instant::now();
        let mut sw_bytes = 0usize;
        for f in &frames {
            sw_bytes += sw.encode(f, VideoLayer::Active, false).unwrap().0.len();
        }
        let sw_cpu = cpu_seconds() - c1;
        let sw_wall = w1.elapsed().as_secs_f64();

        println!(
            "CPU_COMPARE frames=120 640x360 | VideoToolbox: cpu={vt_cpu:.3}s wall={vt_wall:.3}s bytes={vt_bytes} | openh264: cpu={sw_cpu:.3}s wall={sw_wall:.3}s bytes={sw_bytes}"
        );
    }
}
