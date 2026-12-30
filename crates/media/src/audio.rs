//! Ses motoru: cpal + nnnoiseless (RNNoise gürültü engelleme) + VAD + Opus (48 kHz mono, 20 kbps, 20 ms).
//!
//! Akış (mikrofon):
//!   cpal -> 48 kHz mono -> RNNoise (480 örnek = 10 ms, aç/kapa) -> VAD -> Opus (960 örnek = 20 ms, ~20 kbps, DTX+FEC)
//!
//! IMA-ADPCM, AudioCodec trait arkasında yedek olarak tutulur.

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use nnnoiseless::DenoiseState;
use opus2::{Application, Bitrate, Channels, Decoder as OpusDecoder, Encoder as OpusEncoder};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

/// Opus ve RNNoise için ortak örnekleme hızı (48 kHz).
pub const TARGET_SAMPLE_RATE: u32 = 48_000;
/// RNNoise 10 ms kare boyutu (48 kHz * 0.010s = 480 örnek).
pub const RNNOISE_FRAME_SAMPLES: usize = DenoiseState::FRAME_SIZE; // 480
/// Opus 20 ms kare boyutu (48 kHz * 0.020s = 960 örnek = 2 x RNNoise karesi).
pub const FRAME_SAMPLES: usize = 960;
/// Varsayılan Opus konuşma bitrate'i (20 kbps — 16–24 kbps hedef aralığı).
pub const DEFAULT_OPUS_BITRATE_BPS: i32 = 20_000;

/// Ses kodlayıcı/çözücü ortak arayüzü (trait).
/// Hem Opus (birincil) hem IMA-ADPCM (yedek) bu trait'i uygular.
pub trait AudioCodec: Send {
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>>;
    fn decode(&mut self, encoded: &[u8]) -> Result<Vec<i16>>;
}

/// Saf Rust (opus2 backend-mousiki) 48 kHz mono Opus codec'i.
/// Sıfır C bağımlılığı: hem macOS arm64 hem Windows MSVC üzerinde ek kurulumsuz derlenir.
pub struct OpusCodec {
    encoder: OpusEncoder,
    decoder: OpusDecoder,
}

impl OpusCodec {
    pub fn new(bitrate_bps: i32) -> Result<Self> {
        let mut encoder = OpusEncoder::new(TARGET_SAMPLE_RATE, Channels::Mono, Application::Voip)
            .context("Opus kodlayıcı oluşturulamadı")?;
        encoder
            .set_bitrate(Bitrate::Bits(bitrate_bps))
            .context("Opus bitrate ayarlanamadı")?;
        let _ = encoder.set_vbr(true);
        let _ = encoder.set_dtx(true);
        let _ = encoder.set_inband_fec(true);
        let _ = encoder.set_complexity(5);

        let decoder = OpusDecoder::new(TARGET_SAMPLE_RATE, Channels::Mono)
            .context("Opus çözücü oluşturulamadı")?;

        Ok(Self { encoder, decoder })
    }
}

impl AudioCodec for OpusCodec {
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>> {
        self.encoder
            .encode_vec(pcm, 512)
            .context("Opus kodlama hatası")
    }

    fn decode(&mut self, encoded: &[u8]) -> Result<Vec<i16>> {
        let mut out = vec![0i16; FRAME_SAMPLES];
        let n = self
            .decoder
            .decode(encoded, &mut out, false)
            .context("Opus çözme hatası")?;
        out.truncate(n);
        Ok(out)
    }
}

/// Saf Rust RNNoise (nnnoiseless) gürültü bastırıcı.
/// 48 kHz, 480 örnek (10 ms) karelerle çalışır ve her kare için RNNoise VAD olasılığı (0..1) döndürür.
pub struct NoiseSuppressor {
    state: Box<DenoiseState<'static>>,
}

impl Default for NoiseSuppressor {
    fn default() -> Self {
        Self::new()
    }
}

impl NoiseSuppressor {
    pub fn new() -> Self {
        Self {
            state: DenoiseState::new(),
        }
    }

    /// 480 örneklik i16 kareyi gürültüden temizler ve RNNoise ses olasılığını döndürür.
    pub fn process_480(&mut self, input: &[i16], output: &mut [i16]) -> f32 {
        debug_assert_eq!(input.len(), RNNOISE_FRAME_SAMPLES);
        debug_assert_eq!(output.len(), RNNOISE_FRAME_SAMPLES);
        // RNNoise giriş/çıkış aralığı [-32768.0, 32767.0] bekler
        let mut in_f32 = [0.0f32; RNNOISE_FRAME_SAMPLES];
        let mut out_f32 = [0.0f32; RNNOISE_FRAME_SAMPLES];
        for i in 0..RNNOISE_FRAME_SAMPLES {
            in_f32[i] = input[i] as f32;
        }
        let vad_prob = self.state.process_frame(&mut out_f32, &in_f32);
        for i in 0..RNNOISE_FRAME_SAMPLES {
            output[i] = out_f32[i].clamp(-32768.0, 32767.0) as i16;
        }
        vad_prob
    }

    /// 960 örneklik (20 ms) kareyi iki 480'lik parça halinde temizler, ortalama VAD olasılığını döndürür.
    pub fn process_960(&mut self, pcm: &mut [i16]) -> f32 {
        if pcm.len() != FRAME_SAMPLES {
            return 0.0;
        }
        let mut tmp = [0i16; RNNOISE_FRAME_SAMPLES];
        let v1 = self.process_480(&pcm[..RNNOISE_FRAME_SAMPLES], &mut tmp);
        pcm[..RNNOISE_FRAME_SAMPLES].copy_from_slice(&tmp);
        let v2 = self.process_480(&pcm[RNNOISE_FRAME_SAMPLES..], &mut tmp);
        pcm[RNNOISE_FRAME_SAMPLES..].copy_from_slice(&tmp);
        (v1 + v2) * 0.5
    }
}

// --- YEDEK CODEC: IMA-ADPCM (AudioCodec trait arkasında korunur) ---

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

/// Yedek saf Rust IMA-ADPCM ses codec'i.
#[derive(Debug, Default, Clone, Copy)]
pub struct ImaAdpcmCodec;

impl AudioCodec for ImaAdpcmCodec {
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>> {
        if pcm.is_empty() {
            return Ok(vec![]);
        }
        let mut predictor = pcm[0] as i32;
        let mut index: i32 = 0;
        let mut out = Vec::with_capacity(4 + (pcm.len() + 1) / 2);
        out.extend_from_slice(&(predictor as i16).to_le_bytes());
        out.push(index as u8);
        out.push((pcm.len() & 1) as u8);

        let mut high_nibble = false;
        let mut current_byte = 0u8;
        for &sample in &pcm[1..] {
            let step = STEP_TABLE[index as usize];
            let mut diff = sample as i32 - predictor;
            let mut code = 0u8;
            if diff < 0 {
                code = 8;
                diff = -diff;
            }
            let mut vpdiff = step >> 3;
            if diff >= step {
                code |= 4;
                diff -= step;
                vpdiff += step;
            }
            if diff >= (step >> 1) {
                code |= 2;
                diff -= step >> 1;
                vpdiff += step >> 1;
            }
            if diff >= (step >> 2) {
                code |= 1;
                vpdiff += step >> 2;
            }
            if (code & 8) != 0 {
                predictor -= vpdiff;
            } else {
                predictor += vpdiff;
            }
            predictor = predictor.clamp(-32768, 32767);
            index = (index + INDEX_TABLE[code as usize]).clamp(0, 88);

            if !high_nibble {
                current_byte = code & 0x0f;
                high_nibble = true;
            } else {
                current_byte |= (code & 0x0f) << 4;
                out.push(current_byte);
                high_nibble = false;
            }
        }
        if high_nibble {
            out.push(current_byte);
        }
        Ok(out)
    }

    fn decode(&mut self, encoded: &[u8]) -> Result<Vec<i16>> {
        if encoded.len() < 4 {
            return Ok(vec![]);
        }
        let mut predictor = i16::from_le_bytes([encoded[0], encoded[1]]) as i32;
        let mut index = (encoded[2] as i32).clamp(0, 88);
        let is_odd = encoded[3] == 1;
        let payload = &encoded[4..];
        let mut out = Vec::with_capacity(1 + payload.len() * 2);
        out.push(predictor as i16);
        let target_nibbles = if is_odd {
            payload.len() * 2
        } else {
            (payload.len() * 2).saturating_sub(1)
        };
        let mut produced = 0;
        for &byte in payload {
            for shift in [0u8, 4u8] {
                if produced >= target_nibbles {
                    break;
                }
                let code = ((byte >> shift) & 0x0f) as usize;
                let step = STEP_TABLE[index as usize];
                let mut vpdiff = step >> 3;
                if (code & 4) != 0 {
                    vpdiff += step;
                }
                if (code & 2) != 0 {
                    vpdiff += step >> 1;
                }
                if (code & 1) != 0 {
                    vpdiff += step >> 2;
                }
                if (code & 8) != 0 {
                    predictor -= vpdiff;
                } else {
                    predictor += vpdiff;
                }
                predictor = predictor.clamp(-32768, 32767);
                index = (index + INDEX_TABLE[code]).clamp(0, 88);
                out.push(predictor as i16);
                produced += 1;
            }
        }
        Ok(out)
    }
}

/// Enerji (RMS) + RNNoise olasılık destekli konuşan algılayıcı (VAD).
#[derive(Debug, Clone)]
pub struct VoiceActivityDetector {
    pub threshold: f32,
    pub hangover_frames: u32,
    remaining_hangover: u32,
}

impl Default for VoiceActivityDetector {
    fn default() -> Self {
        Self {
            threshold: 0.012,
            hangover_frames: 10,
            remaining_hangover: 0,
        }
    }
}

impl VoiceActivityDetector {
    /// Gürültü bastırılmış PCM karesi üzerinde RMS tabanlı konuşma algılar.
    pub fn process(&mut self, pcm: &[i16]) -> (bool, f32) {
        if pcm.is_empty() {
            return (false, 0.0);
        }
        let sum_sq: f64 = pcm
            .iter()
            .map(|&s| {
                let f = s as f64 / 32768.0;
                f * f
            })
            .sum();
        let rms = (sum_sq / pcm.len() as f64).sqrt() as f32;
        if rms >= self.threshold {
            self.remaining_hangover = self.hangover_frames;
            (true, rms)
        } else if self.remaining_hangover > 0 {
            self.remaining_hangover -= 1;
            (true, rms)
        } else {
            (false, rms)
        }
    }
}

/// Yakalanmış ve Opus ile sıkıştırılmış tek bir ses karesi.
#[derive(Debug, Clone)]
pub struct EncodedAudioFrame {
    pub payload: Vec<u8>,
    pub rms: f32,
    pub speaking: bool,
}

/// Mikrofondan cpal + RNNoise + VAD + Opus (48 kHz mono, 20 kbps) canlı ses yakalayıcı.
pub struct AudioInput {
    _stream: cpal::Stream,
}

impl AudioInput {
    pub fn start(
        tx: mpsc::SyncSender<EncodedAudioFrame>,
        denoise_enabled: Arc<AtomicBool>,
    ) -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .context("Varsayılan mikrofon bulunamadı")?;
        let config = device
            .default_input_config()
            .context("Mikrofon yapılandırması okunamadı")?;

        let channels = config.channels() as usize;
        let in_rate = config.sample_rate();
        let ratio = in_rate as f32 / TARGET_SAMPLE_RATE as f32;

        let mut denoiser = NoiseSuppressor::new();
        let mut vad = VoiceActivityDetector::default();
        let mut codec = OpusCodec::new(DEFAULT_OPUS_BITRATE_BPS)?;
        let mut buf: Vec<i16> = Vec::with_capacity(FRAME_SAMPLES * 2);
        let mut phase: f32 = 0.0;

        let stream = device
            .build_input_stream(
                config.into(),
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    for frame in data.chunks(channels) {
                        let mono = frame.iter().copied().sum::<f32>() / channels as f32;
                        let sample = (mono.clamp(-1.0, 1.0) * 32767.0) as i16;
                        // 48 kHz hedefe basit örnekleme uyarlaması (48 kHz'de birebir geçer)
                        phase += 1.0;
                        while phase >= ratio {
                            phase -= ratio;
                            buf.push(sample);
                            if buf.len() >= FRAME_SAMPLES {
                                let mut frame_pcm: Vec<i16> = buf.drain(..FRAME_SAMPLES).collect();
                                if denoise_enabled.load(Ordering::Relaxed) {
                                    let _ = denoiser.process_960(&mut frame_pcm);
                                }
                                // VAD her zaman gürültü bastırılmış sinyal üzerinde çalışır
                                let (speaking, rms) = vad.process(&frame_pcm);
                                if speaking {
                                    if let Ok(payload) = codec.encode(&frame_pcm) {
                                        let _ = tx.try_send(EncodedAudioFrame {
                                            payload,
                                            rms,
                                            speaking: true,
                                        });
                                    }
                                } else {
                                    let _ = tx.try_send(EncodedAudioFrame {
                                        payload: Vec::new(),
                                        rms,
                                        speaking: false,
                                    });
                                }
                            }
                        }
                    }
                },
                |err| eprintln!("Mikrofon akış hatası: {err}"),
                None,
            )
            .context("Mikrofon akışı oluşturulamadı")?;

        stream.play().context("Mikrofon başlatılamadı")?;
        Ok(Self { _stream: stream })
    }
}

/// Hoparlörden gelen Opus (veya yedek ADPCM) ses karelerini çalan motor.
pub struct AudioOutput {
    _stream: cpal::Stream,
    queue: Arc<Mutex<VecDeque<f32>>>,
    opus_dec: Mutex<OpusDecoder>,
    out_rate: u32,
}

impl AudioOutput {
    pub fn start() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .context("Varsayılan hoparlör bulunamadı")?;
        let config = device
            .default_output_config()
            .context("Hoparlör yapılandırması okunamadı")?;

        let channels = config.channels() as usize;
        let out_rate = config.sample_rate();
        let queue: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::with_capacity(24000)));
        let q_clone = Arc::clone(&queue);
        let opus_dec = OpusDecoder::new(TARGET_SAMPLE_RATE, Channels::Mono)
            .context("Opus çözücü oluşturulamadı")?;

        let stream = device
            .build_output_stream(
                config.into(),
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    let Ok(mut q) = q_clone.lock() else { return };
                    for frame in data.chunks_mut(channels) {
                        let sample = q.pop_front().unwrap_or(0.0);
                        for ch in frame.iter_mut() {
                            *ch = sample;
                        }
                    }
                },
                |err| eprintln!("Hoparlör akış hatası: {err}"),
                None,
            )
            .context("Hoparlör akışı oluşturulamadı")?;

        stream.play().context("Hoparlör başlatılamadı")?;
        Ok(Self {
            _stream: stream,
            queue,
            opus_dec: Mutex::new(opus_dec),
            out_rate,
        })
    }

    /// Gelen Opus (48 kHz mono) paketini çözüp hoparlör kuyruğuna ekler.
    pub fn push_opus(&self, encoded: &[u8]) {
        let mut pcm = vec![0i16; FRAME_SAMPLES];
        let decoded_len = match self.opus_dec.lock() {
            Ok(mut dec) => dec.decode(encoded, &mut pcm, false).unwrap_or(0),
            Err(_) => 0,
        };
        if decoded_len == 0 {
            return;
        }
        pcm.truncate(decoded_len);
        self.push_pcm(&pcm, TARGET_SAMPLE_RATE);
    }

    /// Yedek ADPCM (16 kHz) paketini çözüp hoparlör kuyruğuna ekler.
    pub fn push_adpcm(&self, encoded: &[u8]) {
        let mut codec = ImaAdpcmCodec;
        if let Ok(pcm) = codec.decode(encoded) {
            self.push_pcm(&pcm, 16_000);
        }
    }

    fn push_pcm(&self, pcm: &[i16], src_rate: u32) {
        if pcm.is_empty() {
            return;
        }
        let ratio = (self.out_rate as f32 / src_rate as f32).max(0.25);
        if let Ok(mut q) = self.queue.lock() {
            let max_len = (self.out_rate / 4) as usize;
            if q.len() > max_len {
                let drop_n = q.len() - max_len;
                q.drain(..drop_n);
            }
            let out_len = (pcm.len() as f32 * ratio) as usize;
            for i in 0..out_len {
                let src_idx = ((i as f32 / ratio) as usize).min(pcm.len() - 1);
                q.push_back(pcm[src_idx] as f32 / 32768.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_48khz_20kbps_roundtrip_and_compression() {
        let mut codec = OpusCodec::new(DEFAULT_OPUS_BITRATE_BPS).unwrap();
        let pcm: Vec<i16> = (0..FRAME_SAMPLES)
            .map(|i| {
                let t = i as f32 / TARGET_SAMPLE_RATE as f32;
                ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 10000.0) as i16
            })
            .collect();

        // 1920 byte ham PCM -> 20 kbps Opus (~50 byte civarı!)
        let encoded = codec.encode(&pcm).unwrap();
        assert!(!encoded.is_empty());
        assert!(encoded.len() < 120, "Opus paketi beklenenden büyük: {}", encoded.len());

        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded.len(), FRAME_SAMPLES);
    }

    #[test]
    fn rnnoise_suppresses_stationary_background_noise() {
        let mut ns = NoiseSuppressor::new();
        // Sabit düşük seviyeli arka plan uğultusu (sözde beyaz gürültü)
        let mut state: u32 = 12345;
        let mut noisy = vec![0i16; FRAME_SAMPLES];
        for s in &mut noisy {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            *s = ((state >> 16) as i16) / 16;
        }
        // RNNoise'ın ısınması için birkaç kare çalıştır
        let mut last_frame = noisy.clone();
        for _ in 0..25 {
            last_frame.copy_from_slice(&noisy);
            let _ = ns.process_960(&mut last_frame);
        }
        let in_energy: f64 = noisy.iter().map(|&x| (x as f64).powi(2)).sum();
        let out_energy: f64 = last_frame.iter().map(|&x| (x as f64).powi(2)).sum();
        assert!(
            out_energy < in_energy * 0.5,
            "RNNoise gürültüyü yeterince bastırmadı: in={in_energy}, out={out_energy}"
        );
    }

    #[test]
    fn adpcm_fallback_roundtrip() {
        let mut codec = ImaAdpcmCodec;
        let pcm: Vec<i16> = (0..320).map(|i| ((i as f32 * 0.1).sin() * 10000.0) as i16).collect();
        let enc = codec.encode(&pcm).unwrap();
        let dec = codec.decode(&enc).unwrap();
        assert_eq!(dec.len(), pcm.len());
    }

    #[test]
    fn vad_rejects_silence_and_detects_speech() {
        let mut vad = VoiceActivityDetector::default();
        let (sp, rms) = vad.process(&vec![0i16; FRAME_SAMPLES]);
        assert!(!sp && rms < 0.001);
        let (sp2, rms2) = vad.process(&vec![8000i16; FRAME_SAMPLES]);
        assert!(sp2 && rms2 > 0.2);
    }
}

#[cfg(test)]
mod garbage_tests {
    use super::*;

    #[test]
    fn opus_decoder_rejects_garbage_without_panic() {
        let mut codec = OpusCodec::new(DEFAULT_OPUS_BITRATE_BPS).unwrap();
        for junk in [b"".as_slice(), &[0xff, 0xff, 0xff], &[0u8; 64], &[0x7f; 200]] {
            let _ = codec.decode(junk);
        }
    }
}
