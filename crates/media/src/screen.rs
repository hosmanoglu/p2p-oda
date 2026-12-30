//! Ekran paylaşımı motoru (xcap: macOS ScreenCaptureKit/CoreGraphics, Windows DXGI).

use crate::video::VideoFrame;
use anyhow::{Context, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// Arka plan iş parçacığında birincil ekranı yakalayan motor.
pub struct ScreenCapture {
    stop: Arc<AtomicBool>,
}

impl ScreenCapture {
    /// Birincil monitörü belirtilen FPS'te (ör. 8 FPS) yakalar.
    /// --ÖNEMLİ-- macOS'ta ilk açılışta Ekran Kaydı (Screen Recording) izni ister.
    pub fn start(tx: mpsc::SyncSender<VideoFrame>, fps: u32) -> Result<Self> {
        let monitors = xcap::Monitor::all().context("Ekran listesi alınamadı")?;
        if monitors.is_empty() {
            anyhow::bail!("Paylaşılacak ekran bulunamadı");
        }

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let interval = Duration::from_millis((1000 / fps.max(1)) as u64);

        std::thread::Builder::new()
            .name("p2p-oda-screen".into())
            .spawn(move || {
                let Ok(monitors) = xcap::Monitor::all() else {
                    return;
                };
                let Some(monitor) = monitors
                    .into_iter()
                    .find(|m| m.is_primary().unwrap_or(false))
                    .or_else(|| xcap::Monitor::all().ok().and_then(|mut v| v.pop()))
                else {
                    return;
                };

                while !stop_flag.load(Ordering::Relaxed) {
                    if let Ok(img) = monitor.capture_image() {
                        let (w, h) = img.dimensions();
                        let _ = tx.try_send(VideoFrame {
                            width: w,
                            height: h,
                            rgba: img.into_raw(),
                        });
                    }
                    std::thread::sleep(interval);
                }
            })
            .context("Ekran paylaşımı iş parçacığı başlatılamadı")?;

        Ok(Self { stop })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.stop();
    }
}
