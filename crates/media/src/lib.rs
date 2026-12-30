//! p2p-oda-media: Ses (cpal + VAD + IMA-ADPCM), kamera (nokhwa), ekran paylaşımı (xcap) ve simulcast video.

pub mod audio;
pub mod camera;
pub mod screen;
pub mod video;
#[cfg(target_os = "macos")]
pub mod videotoolbox;
