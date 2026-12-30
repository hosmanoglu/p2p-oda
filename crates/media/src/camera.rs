//! Kamera yakalama motoru (nokhwa: macOS AVFoundation, Windows Media Foundation).

use crate::video::VideoFrame;
use anyhow::{Context, Result};
use nokhwa::Camera;
use nokhwa::pixel_format::RgbFormat;
use nokhwa::utils::{CameraIndex, RequestedFormat, RequestedFormatType};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// Arka plan iş parçacığında çalışan canlı kamera yakalayıcı.
pub struct CameraCapture {
    stop: Arc<AtomicBool>,
}

impl CameraCapture {
    /// Varsayılan kamerayı (index 0) açar ve kareleri bounded kanala gönderir.
    /// --ÖNEMLİ-- macOS'ta ilk açılışta sistem Kamera izni ister.
    pub fn start(tx: mpsc::SyncSender<VideoFrame>, fps: u32) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let interval = Duration::from_millis((1000 / fps.max(1)) as u64);

        // Kameranın açılabildiğini ilk elde doğrulamak için başlangıç kanalı
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<()>>(1);

        std::thread::Builder::new()
            .name("p2p-oda-camera".into())
            .spawn(move || {
                let requested = RequestedFormat::new::<RgbFormat>(
                    RequestedFormatType::AbsoluteHighestFrameRate,
                );
                let mut cam = match Camera::new(CameraIndex::Index(0), requested)
                    .context("Kamera açılamadı (macOS/Windows kamera iznini kontrol edin)")
                {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };
                if let Err(e) = cam.open_stream().context("Kamera akışı başlatılamadı") {
                    let _ = init_tx.send(Err(e));
                    return;
                }
                let _ = init_tx.send(Ok(()));

                while !stop_flag.load(Ordering::Relaxed) {
                    if let Ok(frame) = cam.frame() {
                        if let Ok(rgb) = frame.decode_image::<RgbFormat>() {
                            let (w, h) = rgb.dimensions();
                            let rgba = image::DynamicImage::ImageRgb8(rgb).to_rgba8().into_raw();
                            let _ = tx.try_send(VideoFrame {
                                width: w,
                                height: h,
                                rgba,
                            });
                        }
                    }
                    std::thread::sleep(interval);
                }
                let _ = cam.stop_stream();
            })
            .context("Kamera iş parçacığı başlatılamadı")?;

        init_rx
            .recv()
            .context("Kamera başlatma yanıtı alınamadı")??;

        Ok(Self { stop })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for CameraCapture {
    fn drop(&mut self) {
        self.stop();
    }
}
