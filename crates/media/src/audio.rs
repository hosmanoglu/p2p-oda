//! Ses yakalama, çalma, VAD (konuşan algılama) ve düşük bitrate IMA-ADPCM kodlayıcı.
//!
//! 16 kHz mono 20 ms'lik kareler (320 örnek):
//! - Ham PCM: 640 byte/kare (256 kbps)
//! - IMA-ADPCM: 164 byte/kare (~65 kbps) — saf Rust, sıfır C bağımlılığı, çok düşük CPU.

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, mpsc};

/// Hedef örnekleme hızı (16 kHz, konuşma için ideal düşük bant genişliği).
pub const TARGET_SAMPLE_RATE: u32 = 16_000;
/// 20 ms'lik kare başına örnek sayısı.
pub const FRAME_SAMPLES: usize = 320;

/// Ses kodlayıcı/çözücü için ortak arayüz (trait).
/// İleride Opus gibi başka bir codec aynı trait arkasından takılabilir.
pub trait AudioCodec: Send + Sync {
    fn encode(&self, pcm: &[i16]) -> Vec<u8>;
    fn decode(&self, encoded: &[u8]) -> Vec<i16>;
}

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

/// Saf Rust IMA-ADPCM (4:1 sıkıştırma) ses codec'i.
/// Paket kaybında ses bozulmaması için her kare kendi başlangıç durumunu (predictor + index) taşır.
#[derive(Debug, Default, Clone, Copy)]
pub struct ImaAdpcmCodec;

impl AudioCodec for ImaAdpcmCodec {
    fn encode(&self, pcm: &[i16]) -> Vec<u8> {
        if pcm.is_empty() {
            return vec![];
        }
        let mut predictor = pcm[0] as i32;
        let mut index: i32 = 0;

        // 4-byte başlık: başlangıç predictor (i16 LE) + index (u8) + örnek sayısı yüksek/düşük değil: uzunluktan hesaplanır
        let mut out = Vec::with_capacity(4 + (pcm.len() + 1) / 2);
        out.extend_from_slice(&(predictor as i16).to_le_bytes());
        out.push(index as u8);
        out.push((pcm.len() & 1) as u8); // tek/çift örnek işareti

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
        out
    }

    fn decode(&self, encoded: &[u8]) -> Vec<i16> {
        if encoded.len() < 4 {
            return vec![];
        }
        let mut predictor = i16::from_le_bytes([encoded[0], encoded[1]]) as i32;
        let mut index = (encoded[2] as i32).clamp(0, 88);
        let is_odd = encoded[3] == 1;

        let payload = &encoded[4..];
        let mut out = Vec::with_capacity(1 + payload.len() * 2);
        out.push(predictor as i16);

        let total_nibbles = payload.len() * 2;
        let target_nibbles = if is_odd {
            total_nibbles.saturating_sub(0)
        } else {
            total_nibbles.saturating_sub(1)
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
        out
    }
}

/// Enerji (RMS) tabanlı konuşan algılayıcı (VAD).
/// Sessizlikte sıfır paket göndererek 50 kişilik odada bant genişliğini korur.
#[derive(Debug, Clone)]
pub struct VoiceActivityDetector {
    /// RMS eşik değeri (0.0..1.0, varsayılan 0.015).
    pub threshold: f32,
    /// Konuşma bittikten sonra kelimelerin kesilmemesi için tutulacak kare sayısı (~10 kare = 200 ms).
    pub hangover_frames: u32,
    remaining_hangover: u32,
}

impl Default for VoiceActivityDetector {
    fn default() -> Self {
        Self {
            threshold: 0.015,
            hangover_frames: 10,
            remaining_hangover: 0,
        }
    }
}

impl VoiceActivityDetector {
    /// Verilen PCM karesinde konuşma olup olmadığını ve RMS seviyesini (0.0..1.0) döndürür.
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

/// Yakalanmış ve sıkıştırılmış tek bir ses karesi.
#[derive(Debug, Clone)]
pub struct EncodedAudioFrame {
    pub payload: Vec<u8>,
    pub rms: f32,
    pub speaking: bool,
}

/// Mikrofondan cpal ile canlı ses yakalayan motor.
/// Drop edildiğinde mikrofon akışını otomatik kapatır.
pub struct AudioInput {
    _stream: cpal::Stream,
}

impl AudioInput {
    /// Varsayılan mikrofondan ses yakalamayı başlatır; yalnızca konuşma (VAD) algılandığında kare üretir.
    pub fn start(tx: mpsc::SyncSender<EncodedAudioFrame>) -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .context("Varsayılan mikrofon bulunamadı")?;
        let config = device
            .default_input_config()
            .context("Mikrofon yapılandırması okunamadı")?;

        let channels = config.channels() as usize;
        let in_rate = config.sample_rate();
        let step = (in_rate as f32 / TARGET_SAMPLE_RATE as f32).max(1.0);

        let mut vad = VoiceActivityDetector::default();
        let codec = ImaAdpcmCodec;
        let mut buf: Vec<i16> = Vec::with_capacity(FRAME_SAMPLES * 2);
        let mut accum: f32 = 0.0;

        let stream = device
            .build_input_stream(
                config.into(),
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    for frame in data.chunks(channels) {
                        // Stereo ise mono'ya indir
                        let mono = frame.iter().copied().sum::<f32>() / channels as f32;
                        accum += 1.0;
                        if accum >= step {
                            accum -= step;
                            let sample = (mono.clamp(-1.0, 1.0) * 32767.0) as i16;
                            buf.push(sample);
                            if buf.len() >= FRAME_SAMPLES {
                                let (speaking, rms) = vad.process(&buf[..FRAME_SAMPLES]);
                                if speaking {
                                    let payload = codec.encode(&buf[..FRAME_SAMPLES]);
                                    let _ = tx.try_send(EncodedAudioFrame {
                                        payload,
                                        rms,
                                        speaking: true,
                                    });
                                } else {
                                    // Arayüzde seviye çubuğu için boş payload ile sessizlik bildir
                                    let _ = tx.try_send(EncodedAudioFrame {
                                        payload: Vec::new(),
                                        rms,
                                        speaking: false,
                                    });
                                }
                                buf.drain(..FRAME_SAMPLES);
                            }
                        }
                    }
                },
                |err| {
                    eprintln!("Mikrofon akış hatası: {err}");
                },
                None,
            )
            .context("Mikrofon akışı oluşturulamadı")?;

        stream.play().context("Mikrofon başlatılamadı")?;
        Ok(Self { _stream: stream })
    }
}

/// Hoparlörden gelen ADPCM ses karelerini çalan motor.
pub struct AudioOutput {
    _stream: cpal::Stream,
    queue: Arc<Mutex<VecDeque<f32>>>,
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
        let queue: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::with_capacity(16000)));
        let q_clone = Arc::clone(&queue);

        let stream = device
            .build_output_stream(
                config.into(),
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    let mut q = match q_clone.lock() {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                    for frame in data.chunks_mut(channels) {
                        let sample = q.pop_front().unwrap_or(0.0);
                        for ch in frame.iter_mut() {
                            *ch = sample;
                        }
                    }
                },
                |err| {
                    eprintln!("Hoparlör akış hatası: {err}");
                },
                None,
            )
            .context("Hoparlör akışı oluşturulamadı")?;

        stream.play().context("Hoparlör başlatılamadı")?;
        Ok(Self {
            _stream: stream,
            queue,
            out_rate,
        })
    }

    /// Gelen ADPCM paketini çözüp hoparlör kuyruğuna ekler.
    pub fn push_adpcm(&self, encoded: &[u8]) {
        let codec = ImaAdpcmCodec;
        let pcm = codec.decode(encoded);
        if pcm.is_empty() {
            return;
        }
        let ratio = (self.out_rate as f32 / TARGET_SAMPLE_RATE as f32).max(1.0);
        if let Ok(mut q) = self.queue.lock() {
            // Gecikme birikmesini önle (en fazla ~250 ms tampon)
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
    fn adpcm_encode_decode_preserves_sine_wave_and_compresses() {
        let codec = ImaAdpcmCodec;
        let pcm: Vec<i16> = (0..FRAME_SAMPLES)
            .map(|i| {
                let t = i as f32 / TARGET_SAMPLE_RATE as f32;
                ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 12000.0) as i16
            })
            .collect();

        let encoded = codec.encode(&pcm);
        // 640 byte PCM -> ~164 byte ADPCM (yaklaşık 4:1 sıkıştırma)
        assert!(encoded.len() < pcm.len());
        let decoded = codec.decode(&encoded);
        assert_eq!(decoded.len(), pcm.len());

        // Ortalama hata düşük olmalı
        let avg_err: f64 = pcm
            .iter()
            .zip(decoded.iter())
            .map(|(&a, &b)| (a as f64 - b as f64).abs())
            .sum::<f64>()
            / pcm.len() as f64;
        assert!(avg_err < 1200.0, "ADPCM hatası yüksek: {avg_err}");
    }

    #[test]
    fn vad_rejects_silence_and_detects_speech() {
        let mut vad = VoiceActivityDetector::default();
        let silence = vec![0i16; FRAME_SAMPLES];
        let (sp, rms) = vad.process(&silence);
        assert!(!sp);
        assert!(rms < 0.001);

        let loud = vec![8000i16; FRAME_SAMPLES];
        let (sp2, rms2) = vad.process(&loud);
        assert!(sp2);
        assert!(rms2 > 0.2);
    }
}
