//! Oda protokolleri ve mesaj tipleri:
//! - Gossip kontrol/yazışma mesajları
//! - Doğrudan QUIC dosya aktarımı (/p2p-oda/file/1)
//! - Doğrudan QUIC medya aktarımı (/p2p-oda/media/1)

use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// Doğrudan dosya aktarımı için QUIC ALPN protokol adı.
pub const FILE_ALPN: &[u8] = b"/p2p-oda/file/1";

/// Doğrudan ses/video/ekran aktarımı için QUIC ALPN protokol adı.
pub const MEDIA_ALPN: &[u8] = b"/p2p-oda/media/1";

/// Video / ekran paylaşımı için simulcast katmanları.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VideoLayer {
    /// Katılımcı ızgarası için düşük çözünürlük (160x90, ~2-3 fps).
    Thumbnail,
    /// Odaklanan kamera veya ekran için tam katman (640x360 veya 1280x720).
    Active,
}

/// Medya paket tipi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    /// 48 kHz mono Opus ses karesi (~20 kbps, 20 ms, RNNoise + VAD/DTX).
    AudioOpus,
    /// Yedek 16 kHz mono IMA-ADPCM ses karesi.
    AudioAdpcm,
    /// Kamera H.264 Annex-B karesi.
    CameraH264(VideoLayer),
    /// Ekran paylaşımı H.264 Annex-B karesi.
    ScreenH264(VideoLayer),
    /// Yedek kamera JPEG karesi.
    CameraFrame(VideoLayer),
    /// Yedek ekran JPEG karesi.
    ScreenFrame(VideoLayer),
}

/// QUIC /p2p-oda/media/1 üzerinden akan tek bir medya paketi.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaPacket {
    pub sender_id: String,
    pub sender_name: String,
    pub kind: MediaKind,
    pub seq: u32,
    pub width: u16,
    pub height: u16,
    pub payload: Vec<u8>,
}

/// Dosya ilanı (Gossip üzerinden yayınlanır, içerik doğrudan QUIC ile çekilir).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileOffer {
    pub file_id: String,
    pub name: String,
    pub size: u64,
    pub blake3_hex: String,
    pub seeder_id: String,
    pub seeder_name: String,
}

/// Gossip (iroh-gossip) üzerinden tüm odaya yayılan kontrol ve yazışma mesajları.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GossipMessage {
    /// Metin yazışma mesajı.
    Chat {
        sender_id: String,
        sender_name: String,
        text: String,
        timestamp_ms: u64,
    },
    /// Katılımcı varlık ve doğrudan adres duyurusu (diğer peer'ların keşfi için).
    PeerAnnounce {
        peer_id: String,
        peer_name: String,
        addrs: Vec<SocketAddr>,
        can_forward: bool,
        audio_on: bool,
        camera_on: bool,
        screen_on: bool,
    },
    /// Paylaşılan dosya ilanı.
    FileOffer(FileOffer),
    /// Bir yayıncının video/ekran katmanına abonelik isteği (50 kişi optimizasyonu).
    Subscribe {
        subscriber_id: String,
        publisher_id: String,
        layer: Option<VideoLayer>,
    },
    /// Erişilemeyen bir peer için odadaki bir forwarder üzerinden aktarılan şifreli mesaj.
    PeerRelay {
        via_peer_id: String,
        target_peer_id: String,
        from_peer_id: String,
        from_name: String,
        text: String,
    },
    /// Konuşma durumu; yalnızca değiştiğinde gönderilir.
    Speaking { peer_id: String, speaking: bool },
    /// Oda sahibinin imzaladığı moderasyon kararı (kick / ban / unban / ban listesi).
    Moderation(crate::moderation::SignedModeration),
}

/// Dosya indirme isteği (alıcı -> gönderici, /p2p-oda/file/1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRequest {
    pub file_id: String,
}

/// Dosya indirme yanıt başlığı.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileResponseHeader {
    pub found: bool,
    pub size: u64,
    pub blake3_hex: String,
}
