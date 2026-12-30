//! Ana P2P Oda Düğümü (RoomNode).
//!
//! - iroh 1.7.0 üzerinde RelayMode::Disabled ve sıfır n0 DNS ile çalışır.
//! - MemoryLookup ile doğrudan IPv6 / UPnP / STUN / LAN adreslerini yönetir.
//! - iroh-gossip ile yazışma, varlık ve dosya ilanlarını dağıtır.
//! - Doğrudan QUIC ALPN'leri ile BLAKE3 doğrulamalı dosya ve düşük gecikmeli medya taşır.

use crate::auth::{
    AUTH_ALPN, AUTH_TIMEOUT, client_handshake, generate_room_secret, open_gossip, seal_gossip,
    server_handshake,
};
use crate::discovery::{
    ConnectionKind, DiscoveryReport, LanBeacon, classify_socket_addr, discover_local_addresses,
    remove_upnp_map, renew_upnp_map, send_lan_beacon,
};
use crate::moderation::{ModAction, ModerationPayload, SignedModeration, is_fresh_version};
use crate::protocol::{
    FILE_ALPN, FileOffer, FileRequest, FileResponseHeader, GossipMessage, MEDIA_ALPN, MediaPacket,
    VideoLayer,
};
use crate::router::{PeerState, RoomRouter};
use crate::safe_path::{safe_file_name, unique_destination};
use crate::ticket::{AnswerTicket, PeerTicketInfo, RoomTicket};

use anyhow::{Context, Result, bail};
use futures_lite::StreamExt;
use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::{Connection, presets};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointId, RelayMode, TransportAddr};
use iroh_gossip::{Event as GossipEvent, GossipSender};
use iroh_gossip::{Gossip, TopicId};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, RwLock, broadcast};

/// İndirilebilecek en büyük dosya (2 GiB).
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Dosya yanıt başlığı için üst sınır.
const MAX_FILE_HEADER_BYTES: usize = 16 * 1024;
/// Tek bir medya paketi için üst sınır (2 MiB).
const MAX_MEDIA_PACKET_BYTES: usize = 2 * 1024 * 1024;
/// Peer başına saniyede kabul edilen en fazla medya paketi.
const MAX_MEDIA_PACKETS_PER_SEC: u32 = 200;
/// Sohbet mesajı karakter sınırı.
const MAX_CHAT_CHARS: usize = 4000;
/// Oda sırrı yenileme için doğrudan QUIC protokolü.
const ROTATE_ALPN: &[u8] = b"/p2p-oda/rotate/1";

/// Düğüm yapılandırması.
#[derive(Debug, Clone)]
pub struct NodeConfig {
    pub display_name: String,
    /// Ev router'ında UPnP port yönlendirme denensin mi?
    pub enable_upnp: bool,
    /// Kendi dış IPv4:port bilgimizi öğrenmek için halka açık STUN kullanılsın mı?
    /// Trafik STUN'dan akmaz; istenirse kapatılabilir.
    pub enable_stun: bool,
    /// Aynı Wi-Fi/LAN içinde otomatik UDP keşfi yapılsın mı?
    pub enable_lan_discovery: bool,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            display_name: "Kullanici".into(),
            enable_upnp: true,
            enable_stun: true,
            enable_lan_discovery: true,
        }
    }
}

/// Arayüz veya CLI'ın dinleyeceği oda olayları.
#[derive(Debug, Clone)]
pub enum RoomEvent {
    PeerConnected {
        peer_id: String,
        kind: ConnectionKind,
    },
    PeerDisconnected {
        peer_id: String,
    },
    ChatReceived {
        sender_id: String,
        sender_name: String,
        text: String,
        timestamp_ms: u64,
    },
    PeerAnnounced {
        peer_id: String,
        peer_name: String,
        audio_on: bool,
        camera_on: bool,
        screen_on: bool,
        kind: ConnectionKind,
    },
    FileOffered(FileOffer),
    FileDownloaded {
        file_id: String,
        saved_path: PathBuf,
        bytes: u64,
    },
    MediaReceived(MediaPacket),
    /// Bir katılımcının konuşma durumu değişti.
    SpeakingChanged {
        peer_id: String,
        speaking: bool,
    },
    SystemNotice(String),
    /// Sahip bizi odadan attı.
    Kicked,
    /// Sahip bizi banladı.
    Banned,
    /// Ban listesi değişti.
    BanListChanged,
}

/// Oda erişim denetimi: oda sırrı ve sırrı kanıtlamış (yetkili) peer'lar.
#[derive(Debug, Clone, Default)]
struct AccessControl {
    secret: Arc<RwLock<Option<[u8; 32]>>>,
    authorized: Arc<RwLock<HashSet<String>>>,
    /// Sahibin imzalı kararıyla banlanan uç nokta kimlikleri.
    banned: Arc<RwLock<HashSet<String>>>,
    /// Kapatabilmek için kabul edilen bağlantılar (peer -> bağlantılar).
    connections: Arc<StdMutex<HashMap<String, Vec<Connection>>>>,
}

impl AccessControl {
    async fn is_banned(&self, peer: &EndpointId) -> bool {
        self.banned.read().await.contains(&peer.to_string())
    }

    fn remember(&self, peer: &EndpointId, conn: &Connection) {
        if let Ok(mut map) = self.connections.lock() {
            let list = map.entry(peer.to_string()).or_default();
            if list.len() < 16 {
                list.push(conn.clone());
            }
        }
    }

    fn close_peer(&self, peer: &str, reason: &[u8]) {
        let list = self
            .connections
            .lock()
            .ok()
            .and_then(|mut m| m.remove(peer))
            .unwrap_or_default();
        for conn in list {
            conn.close(1u32.into(), reason);
        }
    }
}

impl AccessControl {
    async fn is_authorized(&self, peer: &EndpointId) -> bool {
        self.authorized.read().await.contains(&peer.to_string())
    }
}

/// Kimlik doğrulama el sıkışmasını (/p2p-oda/auth/1) karşılayan işleyici.
#[derive(Debug, Clone)]
struct AuthProtocolHandler {
    access: AccessControl,
    my_id: [u8; 32],
}

impl ProtocolHandler for AuthProtocolHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let remote = conn.remote_id();
        if self.access.is_banned(&remote).await {
            conn.close(1u32.into(), b"banned");
            return Ok(());
        }
        let Some(secret) = *self.access.secret.read().await else {
            conn.close(1u32.into(), b"no room");
            return Ok(());
        };
        let Ok((mut send, mut recv)) = conn.accept_bi().await else {
            return Ok(());
        };
        let res = tokio::time::timeout(
            AUTH_TIMEOUT,
            server_handshake(
                &mut send,
                &mut recv,
                &secret,
                remote.as_bytes(),
                &self.my_id,
            ),
        )
        .await;
        match res {
            Ok(Ok(())) => {
                self.access
                    .authorized
                    .write()
                    .await
                    .insert(remote.to_string());
                let _ = send.finish();
                let _ = send.stopped().await;
            }
            _ => {
                conn.close(1u32.into(), b"unauthorized");
            }
        }
        Ok(())
    }
}

/// Gossip bağlantılarını yalnızca oda sırrını kanıtlamış peer'lara açar.
/// Yetkisiz bağlantı kısa süre beklenir (el sıkışma yarışı), sonra kapatılır.
#[derive(Debug, Clone)]
struct GuardedGossip {
    inner: Gossip,
    access: AccessControl,
}

impl ProtocolHandler for GuardedGossip {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let remote = conn.remote_id();
        if self.access.is_banned(&remote).await {
            conn.close(1u32.into(), b"banned");
            return Ok(());
        }
        let deadline = std::time::Instant::now() + AUTH_TIMEOUT;
        while !self.access.is_authorized(&remote).await {
            if self.access.is_banned(&remote).await || std::time::Instant::now() >= deadline {
                conn.close(1u32.into(), b"unauthorized");
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        self.access.remember(&remote, &conn);
        self.inner.accept(conn).await
    }
}

/// Paylaşılan lokal dosyaların kaydı (file_id -> yerel dosya yolu + BLAKE3).
#[derive(Debug, Clone)]
struct SharedFile {
    path: PathBuf,
    size: u64,
    blake3_hex: String,
}

/// Gelen doğrudan dosya indirme isteklerini (/p2p-oda/file/1) karşılayan protokol işleyicisi.
#[derive(Debug, Clone)]
struct FileProtocolHandler {
    shared_files: Arc<RwLock<HashMap<String, SharedFile>>>,
    access: AccessControl,
}

impl ProtocolHandler for FileProtocolHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        // Yetkisiz peer (oda sırrını kanıtlamamış) dosya çekemez.
        if !self.access.is_authorized(&conn.remote_id()).await
            || self.access.is_banned(&conn.remote_id()).await
        {
            conn.close(1u32.into(), b"unauthorized");
            return Ok(());
        }
        self.access.remember(&conn.remote_id(), &conn);
        let shared = self.shared_files.clone();
        let (mut send, mut recv) = conn
            .accept_bi()
            .await
            .map_err(|e| AcceptError::from_err(e))?;

        let req_bytes = recv
            .read_to_end(16 * 1024)
            .await
            .map_err(|e| AcceptError::from_err(e))?;
        let req: FileRequest =
            serde_json::from_slice(&req_bytes).map_err(|e| AcceptError::from_err(e))?;

        let entry = shared.read().await.get(&req.file_id).cloned();
        match entry {
            Some(file) => {
                let header = FileResponseHeader {
                    found: true,
                    size: file.size,
                    blake3_hex: file.blake3_hex,
                };
                let header_bytes =
                    serde_json::to_vec(&header).map_err(|e| AcceptError::from_err(e))?;
                let len_prefix = (header_bytes.len() as u32).to_be_bytes();
                send.write_all(&len_prefix)
                    .await
                    .map_err(|e| AcceptError::from_err(e))?;
                send.write_all(&header_bytes)
                    .await
                    .map_err(|e| AcceptError::from_err(e))?;

                let mut f = tokio::fs::File::open(&file.path)
                    .await
                    .map_err(|e| AcceptError::from_err(e))?;
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = f
                        .read(&mut buf)
                        .await
                        .map_err(|e| AcceptError::from_err(e))?;
                    if n == 0 {
                        break;
                    }
                    send.write_all(&buf[..n])
                        .await
                        .map_err(|e| AcceptError::from_err(e))?;
                }
                let _ = send.finish();
                let _ = send.stopped().await;
            }
            None => {
                let header = FileResponseHeader {
                    found: false,
                    size: 0,
                    blake3_hex: String::new(),
                };
                let header_bytes =
                    serde_json::to_vec(&header).map_err(|e| AcceptError::from_err(e))?;
                let len_prefix = (header_bytes.len() as u32).to_be_bytes();
                let _ = send.write_all(&len_prefix).await;
                let _ = send.write_all(&header_bytes).await;
                let _ = send.finish();
                let _ = send.stopped().await;
            }
        }
        Ok(())
    }
}

/// Gelen doğrudan ses/video/ekran karelerini (/p2p-oda/media/1) karşılayan işleyici.
#[derive(Debug, Clone)]
struct MediaProtocolHandler {
    events_tx: broadcast::Sender<RoomEvent>,
    access: AccessControl,
}

impl ProtocolHandler for MediaProtocolHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let remote = conn.remote_id();
        // Yetkisiz veya banlı peer medya gönderemez.
        if !self.access.is_authorized(&remote).await || self.access.is_banned(&remote).await {
            conn.close(1u32.into(), b"unauthorized");
            return Ok(());
        }
        self.access.remember(&remote, &conn);
        let remote_str = remote.to_string();
        let mut window_start = std::time::Instant::now();
        let mut window_count = 0u32;
        loop {
            let Ok(mut recv) = conn.accept_uni().await else {
                break;
            };
            if !self.access.is_authorized(&remote).await {
                break;
            }
            if window_start.elapsed() >= std::time::Duration::from_secs(1) {
                window_start = std::time::Instant::now();
                window_count = 0;
            }
            window_count += 1;
            let Ok(bytes) = recv.read_to_end(MAX_MEDIA_PACKET_BYTES).await else {
                continue;
            };
            if window_count > MAX_MEDIA_PACKETS_PER_SEC {
                continue; // hız sınırı: fazla paketleri at
            }
            if let Ok(pkt) = serde_json::from_slice::<MediaPacket>(&bytes) {
                // Gönderen kimliği bağlantının doğrulanmış kimliğiyle aynı olmalı (taklit yok).
                if pkt.sender_id != remote_str {
                    continue;
                }
                let _ = self.events_tx.send(RoomEvent::MediaReceived(pkt));
            }
        }
        conn.close(0u32.into(), b"bye");
        Ok(())
    }
}

/// Düğüm oluşmadan önce router'a takılan, sonradan düğüme bağlanan yenileme işleyicisi.
#[derive(Clone, Default)]
struct RotateSlot {
    node: Arc<StdMutex<std::sync::Weak<RoomNode>>>,
}

impl std::fmt::Debug for RotateSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RotateSlot")
    }
}

impl ProtocolHandler for RotateSlot {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let weak = self.node.lock().ok().map(|g| g.clone()).unwrap_or_default();
        RotateProtocolHandler { node: weak }.accept(conn).await
    }
}

/// Oda sırrı yenilemesini alan işleyici. Yalnızca sahibin imzası kabul edilir.
#[derive(Clone)]
struct RotateProtocolHandler {
    node: std::sync::Weak<RoomNode>,
}

impl std::fmt::Debug for RotateProtocolHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RotateProtocolHandler")
    }
}

impl ProtocolHandler for RotateProtocolHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let Some(node) = self.node.upgrade() else {
            return Ok(());
        };
        let remote = conn.remote_id().to_string();
        let owner = node.owner_id.read().await.clone();
        // Yalnızca oda sahibinden gelen yenileme kabul edilir.
        if owner.as_deref() != Some(remote.as_str()) {
            conn.close(1u32.into(), b"not owner");
            return Ok(());
        }
        let Ok(mut recv) = conn.accept_uni().await else {
            return Ok(());
        };
        let Ok(bytes) = recv.read_to_end(20 * 1024).await else {
            return Ok(());
        };
        if bytes.len() < 36 {
            return Ok(());
        }
        let mut new_secret = [0u8; 32];
        new_secret.copy_from_slice(&bytes[..32]);
        let len = u32::from_be_bytes([bytes[32], bytes[33], bytes[34], bytes[35]]) as usize;
        if len > 16 * 1024 || bytes.len() < 36 + len {
            return Ok(());
        }
        let Ok(signed) = serde_json::from_slice::<SignedModeration>(&bytes[36..36 + len]) else {
            return Ok(());
        };
        let Some(owner) = owner else { return Ok(()) };
        let Ok(payload) = signed.verify(&owner) else {
            conn.close(1u32.into(), b"bad signature");
            return Ok(());
        };
        let last = *node.mod_version.read().await;
        if !is_fresh_version(payload.version, last) {
            return Ok(());
        }
        if node
            .banned
            .read()
            .await
            .contains(&node.endpoint.id().to_string())
        {
            return Ok(());
        }
        *node.mod_version.write().await = payload.version;
        *node.room_secret.write().await = Some(new_secret);
        let _ = node.events_tx.send(RoomEvent::SystemNotice(
            "Oda sahibi oda şifresini yeniledi.".into(),
        ));
        Ok(())
    }
}

/// Çalışan P2P oda düğümü.
pub struct RoomNode {
    pub config: NodeConfig,
    pub endpoint: Endpoint,
    pub memory_lookup: MemoryLookup,
    pub discovery: DiscoveryReport,
    router: Router,
    gossip: Gossip,
    gossip_sender: Arc<Mutex<Option<GossipSender>>>,
    topic_id: Arc<RwLock<Option<TopicId>>>,
    room_name: Arc<RwLock<String>>,
    shared_files: Arc<RwLock<HashMap<String, SharedFile>>>,
    pub room_router: Arc<RwLock<RoomRouter>>,
    peer_kinds: Arc<RwLock<HashMap<String, ConnectionKind>>>,
    events_tx: broadcast::Sender<RoomEvent>,
    access: AccessControl,
    room_secret: Arc<RwLock<Option<[u8; 32]>>>,
    /// UPnP ile eşlediğimiz kendi UDP portumuz (kapatırken kaldırılır).
    upnp_port: StdMutex<Option<u16>>,
    upnp_local: StdMutex<Option<SocketAddr>>,
    owner_id: Arc<RwLock<Option<String>>>,
    is_owner: Arc<RwLock<bool>>,
    mod_version: Arc<RwLock<u64>>,
    banned: Arc<RwLock<HashSet<String>>>,
    store: Option<Arc<crate::storage::LocalStore>>,
    known_peers: StdMutex<HashMap<String, PeerTicketInfo>>,
    persist_lock: Mutex<()>,
}

impl Drop for RoomNode {
    fn drop(&mut self) {
        // Uygulama kapanırken router'daki port eşlemesini kaldır.
        let port = self.upnp_port.lock().ok().and_then(|mut g| g.take());
        if let Some(port) = port {
            let _ = std::thread::spawn(move || remove_upnp_map(port)).join();
        }
    }
}

impl RoomNode {
    /// Sıfır sunucu, sıfır relay (RelayMode::Disabled) ile yeni bir P2P düğümü başlatır.
    /// Geçici kimlikle başlar (testler ve geçici oturumlar için).
    pub async fn start(config: NodeConfig) -> Result<Arc<Self>> {
        Self::start_with_store(config, None).await
    }

    /// Verilen klasördeki kalıcı kimlikle başlar; kurulan odaları da oraya kaydeder.
    pub async fn start_persistent(config: NodeConfig, dir: PathBuf) -> Result<Arc<Self>> {
        let store = tokio::task::spawn_blocking(move || crate::storage::LocalStore::open(dir))
            .await
            .context("Kalıcı veri klasörü açılamadı")??;
        Self::start_with_store(config, Some(Arc::new(store))).await
    }

    async fn start_with_store(
        config: NodeConfig,
        store: Option<Arc<crate::storage::LocalStore>>,
    ) -> Result<Arc<Self>> {
        let memory_lookup = MemoryLookup::new();
        let key = match &store {
            Some(st) => {
                let st = st.clone();
                tokio::task::spawn_blocking(move || st.load_or_create_key())
                    .await
                    .context("Kimlik anahtarı okunamadı")??
            }
            None => iroh::SecretKey::generate(),
        };

        // ÖNEMLİ: presets::Minimal + RelayMode::Disabled + clear_address_lookup()
        // Hiçbir n0 relay veya n0 DNS sunucusuna bağlanmaz!
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(key)
            .relay_mode(RelayMode::Disabled)
            .clear_address_lookup()
            .address_lookup(memory_lookup.clone())
            .bind()
            .await
            .context("iroh Endpoint (RelayMode::Disabled) başlatılamadı")?;

        // Yerel bağlı portları öğren (IPv4 ve IPv6)
        let bound_addrs = endpoint.addr();
        let mut v4_port = None;
        let mut v6_port = None;
        for ta in &bound_addrs.addrs {
            if let TransportAddr::Ip(sa) = ta {
                match sa {
                    SocketAddr::V4(_) => v4_port = Some(sa.port()),
                    SocketAddr::V6(_) => v6_port = Some(sa.port()),
                }
            }
        }

        let discovery =
            discover_local_addresses(v4_port, v6_port, config.enable_upnp, config.enable_stun)
                .await;

        let (events_tx, _) = broadcast::channel(256);
        let shared_files = Arc::new(RwLock::new(HashMap::new()));
        let access = AccessControl::default();
        let rotate_slot = RotateSlot::default();

        // Varsayılan 4 KiB yerine 64 KiB: şifreli sohbet/ilan sığar, sınırsız değildir.
        let gossip = Gossip::builder()
            .max_message_size(64 * 1024)
            .spawn(endpoint.clone());
        let file_handler = FileProtocolHandler {
            shared_files: shared_files.clone(),
            access: access.clone(),
        };
        let media_handler = MediaProtocolHandler {
            events_tx: events_tx.clone(),
            access: access.clone(),
        };
        let auth_handler = AuthProtocolHandler {
            access: access.clone(),
            my_id: *endpoint.id().as_bytes(),
        };

        let router = Router::builder(endpoint.clone())
            .accept(
                iroh_gossip::ALPN,
                GuardedGossip {
                    inner: gossip.clone(),
                    access: access.clone(),
                },
            )
            .accept(AUTH_ALPN, auth_handler)
            .accept(FILE_ALPN, file_handler)
            .accept(MEDIA_ALPN, media_handler)
            .accept(ROTATE_ALPN, rotate_slot.clone())
            .spawn();

        // UPnP eşlemesi yapıldıysa portu hatırla ve kira süresini yenile.
        let upnp_port = discovery.upnp_ipv4.map(|a| a.port());
        let upnp_local = match (upnp_port, v4_port) {
            (Some(_), Some(p)) => discovery
                .lan_addrs
                .iter()
                .find(|a| a.is_ipv4() && !a.ip().is_loopback())
                .map(|a| SocketAddr::new(a.ip(), p)),
            _ => None,
        };

        let node_arc = Arc::new(Self {
            config,
            endpoint,
            memory_lookup,
            discovery,
            router,
            gossip,
            gossip_sender: Arc::new(Mutex::new(None)),
            topic_id: Arc::new(RwLock::new(None)),
            room_name: Arc::new(RwLock::new(String::new())),
            shared_files,
            room_router: Arc::new(RwLock::new(RoomRouter::new())),
            peer_kinds: Arc::new(RwLock::new(HashMap::new())),
            events_tx,
            access: access.clone(),
            room_secret: access.secret.clone(),
            upnp_port: StdMutex::new(upnp_port),
            upnp_local: StdMutex::new(upnp_local),
            owner_id: Arc::new(RwLock::new(None)),
            is_owner: Arc::new(RwLock::new(false)),
            mod_version: Arc::new(RwLock::new(0)),
            banned: access.banned.clone(),
            store,
            known_peers: StdMutex::new(HashMap::new()),
            persist_lock: Mutex::new(()),
        });
        if let Ok(mut slot) = rotate_slot.node.lock() {
            *slot = Arc::downgrade(&node_arc);
        }
        if upnp_port.is_some() {
            let weak = Arc::downgrade(&node_arc);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(
                        (crate::discovery::UPNP_LEASE_SECS / 2) as u64,
                    ))
                    .await;
                    let Some(node) = weak.upgrade() else { break };
                    let local = node.upnp_local.lock().ok().and_then(|g| *g);
                    let active = node
                        .upnp_port
                        .lock()
                        .ok()
                        .map(|g| g.is_some())
                        .unwrap_or(false);
                    if let (Some(local), true) = (local, active) {
                        let _ = tokio::task::spawn_blocking(move || renew_upnp_map(local)).await;
                    }
                }
            });
        }
        Ok(node_arc)
    }

    pub fn endpoint_id(&self) -> EndpointId {
        self.endpoint.id()
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<RoomEvent> {
        self.events_tx.subscribe()
    }

    /// Bu düğümün öncelikli adresleriyle PeerTicketInfo oluşturur.
    pub fn local_peer_info(&self) -> PeerTicketInfo {
        let mut addrs = self.discovery.socket_addrs();
        // iroh'un kendi bildirdiği doğrudan IP'leri de yedek olarak ekle
        for ta in &self.endpoint.addr().addrs {
            if let TransportAddr::Ip(sa) = ta {
                if !addrs.contains(sa) {
                    addrs.push(*sa);
                }
            }
        }
        PeerTicketInfo {
            endpoint_id: self.endpoint.id().to_string(),
            name: self.config.display_name.clone(),
            addrs,
        }
    }

    /// Yeni bir oda kurar ve paylaşılabilir Oda Bileti (Offer) döndürür.
    pub async fn create_room(self: &Arc<Self>, room_name: String) -> Result<RoomTicket> {
        let mut topic_bytes = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut topic_bytes);
        let topic_id = TopicId::from_bytes(topic_bytes);
        let secret = generate_room_secret();
        *self.room_secret.write().await = Some(secret);

        *self.topic_id.write().await = Some(topic_id);
        *self.room_name.write().await = room_name.clone();

        let owner = self.endpoint.id().to_string();
        *self.owner_id.write().await = Some(owner.clone());
        *self.is_owner.write().await = true;
        *self.mod_version.write().await = 0;
        self.banned.write().await.clear();
        self.clear_known_peers();
        self.persist_room(true).await?;

        self.start_gossip_loop(topic_id, vec![]).await?;
        let ticket = RoomTicket::new(room_name, topic_id, self.local_peer_info(), secret, owner);
        if self.config.enable_lan_discovery {
            self.broadcast_lan_beacon(topic_id).await;
        }
        Ok(ticket)
    }

    /// Oda Bileti (Offer) ile mevcut bir odaya katılır ve eşzamanlı hole punch için
    /// karşıya gönderilebilecek Yanıt Bileti (Answer) döndürür.
    pub async fn join_room(self: &Arc<Self>, ticket: &RoomTicket) -> Result<AnswerTicket> {
        if ticket.room_secret == [0u8; 32] {
            bail!("Bilette oda sırrı yok");
        }
        // Sahip kendi kayıtlı odasının biletini yapıştırırsa kayıtlı banları ve güncel sırrı koru.
        if let Some(store) = &self.store {
            if store
                .load_rooms()?
                .iter()
                .any(|r| r.topic_bytes == ticket.topic_bytes)
            {
                let restored = self.reopen_room(ticket.topic_bytes).await?;
                return Ok(AnswerTicket::new(
                    restored.topic_id(),
                    self.local_peer_info(),
                    restored.room_secret,
                ));
            }
        }
        *self.room_secret.write().await = Some(ticket.room_secret);
        *self.owner_id.write().await = Some(ticket.owner_id.clone());
        *self.is_owner.write().await = ticket.owner_id == self.endpoint.id().to_string();
        *self.mod_version.write().await = 0;
        self.banned.write().await.clear();
        self.clear_known_peers();
        let topic_id = ticket.topic_id();
        *self.topic_id.write().await = Some(topic_id);
        *self.room_name.write().await = ticket.room_name.clone();

        let mut bootstrap_ids = Vec::new();
        for p in &ticket.peers {
            let addr = p.to_endpoint_addr()?;
            if addr.id == self.endpoint.id() {
                continue;
            }
            let kind = p
                .addrs
                .first()
                .map(|a| classify_socket_addr(*a))
                .unwrap_or(ConnectionKind::Unknown);
            self.peer_kinds
                .write()
                .await
                .insert(p.endpoint_id.clone(), kind);
            self.memory_lookup.add_endpoint_info(addr);
            bootstrap_ids.push(p.endpoint_id()?);
        }

        // Oda sırrını bildiğimizi kanıtla. Bağlantı henüz kurulamadıysa (yanıt bileti gerekebilir)
        // sonra tekrar denenir; yetkisizken dosya/medya zaten kabul edilmez.
        for id in &bootstrap_ids {
            let _ = self.ensure_authorized(*id).await;
        }

        self.start_gossip_loop(topic_id, bootstrap_ids).await?;
        let _ = self.announce_self(false, false, false).await;

        if self.config.enable_lan_discovery {
            self.broadcast_lan_beacon(topic_id).await;
        }

        Ok(AnswerTicket::new(
            topic_id,
            self.local_peer_info(),
            ticket.room_secret,
        ))
    }

    /// Karşı taraftan gelen Yanıt Biletini (Answer) ekleyerek eşzamanlı bağlantı / hole punch başlatır.
    pub async fn apply_answer_ticket(&self, answer: &AnswerTicket) -> Result<()> {
        // Yanıt bileti bu odaya ait olmalı (aynı oda sırrı).
        match *self.room_secret.read().await {
            Some(secret) if secret == answer.room_secret => {}
            _ => bail!("Yanıt bileti bu odaya ait değil (oda sırrı uyuşmuyor)"),
        }
        let addr = answer.peer.to_endpoint_addr()?;
        let peer_id = answer.peer.endpoint_id()?;
        let kind = answer
            .peer
            .addrs
            .first()
            .map(|a| classify_socket_addr(*a))
            .unwrap_or(ConnectionKind::HolePunchStun);
        self.peer_kinds
            .write()
            .await
            .insert(answer.peer.endpoint_id.clone(), kind);
        self.memory_lookup.add_endpoint_info(addr);

        // Önce oda sırrını kanıtla; aksi halde karşı taraf gossip bağlantısını kapatır.
        let _ = self.ensure_authorized(peer_id).await;
        if let Some(sender) = self.gossip_sender.lock().await.as_ref() {
            sender
                .join_peers(vec![peer_id])
                .await
                .context("Yanıt biletindeki peer'a bağlanılamadı")?;
        }
        let _ = self.announce_self(false, false, false).await;
        let _ = self.events_tx.send(RoomEvent::SystemNotice(format!(
            "Yanıt bileti eklendi: {} ({}) — eşzamanlı bağlantı deneniyor...",
            answer.peer.name,
            kind.label()
        )));
        Ok(())
    }

    async fn broadcast_lan_beacon(&self, topic_id: TopicId) {
        let info = self.local_peer_info();
        let beacon = LanBeacon {
            magic: "p2p-oda-lan-v1".into(),
            topic_hex: blake3::Hash::from(topic_id.as_bytes().to_owned())
                .to_hex()
                .to_string(),
            endpoint_id: info.endpoint_id,
            peer_name: info.name,
            addrs: info.addrs,
        };
        send_lan_beacon(&beacon).await;
    }

    async fn start_gossip_loop(
        self: &Arc<Self>,
        topic_id: TopicId,
        bootstrap: Vec<EndpointId>,
    ) -> Result<()> {
        let topic = self
            .gossip
            .subscribe(topic_id, bootstrap)
            .await
            .context("Gossip topic aboneliği başarısız")?;
        let (sender, mut receiver) = topic.split();
        *self.gossip_sender.lock().await = Some(sender);

        let node = Arc::clone(self);
        tokio::spawn(async move {
            while let Some(ev) = receiver.next().await {
                match ev {
                    Ok(GossipEvent::NeighborUp(peer_id)) => {
                        let pid = peer_id.to_string();
                        let kind = node
                            .peer_kinds
                            .read()
                            .await
                            .get(&pid)
                            .copied()
                            .unwrap_or(ConnectionKind::LanDirect);
                        let _ = node
                            .events_tx
                            .send(RoomEvent::PeerConnected { peer_id: pid, kind });
                        // Yeni komşu gelince kendi varlığımızı ve güncel ban listesini duyur
                        let _ = node.announce_self(false, false, false).await;
                        if *node.is_owner.read().await {
                            let _ = node.broadcast_ban_list().await;
                        }
                    }
                    Ok(GossipEvent::NeighborDown(peer_id)) => {
                        let _ = node.events_tx.send(RoomEvent::PeerDisconnected {
                            peer_id: peer_id.to_string(),
                        });
                    }
                    Ok(GossipEvent::Received(msg)) => {
                        // Yalnızca oda sırrıyla imzalanmış mesajlar kabul edilir.
                        let secret = *node.room_secret.read().await;
                        if let Some(secret) = secret {
                            if let Some(body) = open_gossip(&secret, &msg.content) {
                                if let Ok(gmsg) = serde_json::from_slice::<GossipMessage>(&body) {
                                    node.handle_gossip_message(gmsg).await;
                                }
                            }
                        }
                    }
                    Ok(GossipEvent::Lagged) => {
                        let _ = node.events_tx.send(RoomEvent::SystemNotice(
                            "Gossip mesaj kuyruğu gecikti".into(),
                        ));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let _ = node
                            .events_tx
                            .send(RoomEvent::SystemNotice(format!("Gossip hatası: {e}")));
                        break;
                    }
                }
            }
        });

        Ok(())
    }

    async fn handle_gossip_message(&self, msg: GossipMessage) {
        match msg {
            GossipMessage::Chat {
                sender_id,
                sender_name,
                text,
                timestamp_ms,
            } => {
                let _ = self.events_tx.send(RoomEvent::ChatReceived {
                    sender_id,
                    sender_name,
                    text,
                    timestamp_ms,
                });
            }
            GossipMessage::PeerAnnounce {
                peer_id,
                peer_name,
                addrs,
                can_forward,
                audio_on,
                camera_on,
                screen_on,
            } => {
                if let Ok(eid) = EndpointId::from_str(&peer_id) {
                    if eid != self.endpoint.id() {
                        let transport = addrs.iter().copied().map(TransportAddr::Ip);
                        self.memory_lookup
                            .add_endpoint_info(iroh::EndpointAddr::from_parts(eid, transport));
                    }
                }
                if addrs.len() <= 32
                    && peer_id != self.endpoint.id().to_string()
                    && EndpointId::from_str(&peer_id).is_ok()
                    && !self.banned.read().await.contains(&peer_id)
                    && *self.is_owner.read().await
                {
                    let info = PeerTicketInfo {
                        endpoint_id: peer_id.clone(),
                        name: peer_name.clone(),
                        addrs: addrs.clone(),
                    };
                    let changed = {
                        let mut map = self.known_peers.lock().unwrap_or_else(|e| e.into_inner());
                        if map.get(&peer_id) == Some(&info) {
                            false
                        } else if map.len() < 100 || map.contains_key(&peer_id) {
                            map.insert(peer_id.clone(), info);
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        self.persist_room_log().await;
                    }
                }
                let kind = addrs
                    .first()
                    .map(|a| classify_socket_addr(*a))
                    .unwrap_or(ConnectionKind::Unknown);
                self.peer_kinds.write().await.insert(peer_id.clone(), kind);
                self.room_router.write().await.upsert_peer(PeerState {
                    id: peer_id.clone(),
                    name: peer_name.clone(),
                    can_forward,
                    audio_on,
                    camera_on,
                    screen_on,
                    speaking: audio_on,
                    rtt_ms: None,
                });
                let _ = self.events_tx.send(RoomEvent::PeerAnnounced {
                    peer_id,
                    peer_name,
                    audio_on,
                    camera_on,
                    screen_on,
                    kind,
                });
            }
            GossipMessage::FileOffer(mut offer) => {
                // İlan edilen ad güvenilmez: yalnızca güvenli dosya adı gösterilir/kaydedilir.
                offer.name = safe_file_name(&offer.name);
                if offer.size > MAX_FILE_BYTES {
                    return;
                }
                let _ = self.events_tx.send(RoomEvent::FileOffered(offer));
            }
            GossipMessage::Subscribe {
                subscriber_id,
                publisher_id,
                layer,
            } => {
                self.room_router.write().await.set_subscription(
                    &publisher_id,
                    &subscriber_id,
                    layer,
                );
            }
            GossipMessage::Speaking { peer_id, speaking } => {
                if peer_id != self.endpoint.id().to_string()
                    && EndpointId::from_str(&peer_id).is_ok()
                    && !self.banned.read().await.contains(&peer_id)
                {
                    let _ = self
                        .events_tx
                        .send(RoomEvent::SpeakingChanged { peer_id, speaking });
                }
            }
            GossipMessage::Moderation(signed) => {
                self.apply_signed_moderation(&signed).await;
            }
            GossipMessage::PeerRelay {
                target_peer_id,
                from_peer_id,
                from_name,
                text,
                ..
            } => {
                if target_peer_id == self.endpoint.id().to_string() {
                    let _ = self.events_tx.send(RoomEvent::ChatReceived {
                        sender_id: from_peer_id,
                        sender_name: format!("{from_name} (Peer Aktarma)"),
                        text,
                        timestamp_ms: now_ms(),
                    });
                }
            }
        }
    }

    async fn broadcast_gossip(&self, msg: &GossipMessage) -> Result<()> {
        let Some(secret) = *self.room_secret.read().await else {
            bail!("Henüz bir odaya bağlı değilsiniz");
        };
        let bytes = seal_gossip(&secret, &serde_json::to_vec(msg)?);
        let guard = self.gossip_sender.lock().await;
        let sender = guard
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Henüz bir odaya bağlı değilsiniz"))?;
        sender
            .broadcast(bytes.into())
            .await
            .context("Gossip yayını başarısız")?;
        Ok(())
    }

    /// Odaya yazışma mesajı gönderir.
    pub async fn send_chat(&self, text: String) -> Result<()> {
        let text: String = text.chars().take(MAX_CHAT_CHARS).collect();
        let msg = GossipMessage::Chat {
            sender_id: self.endpoint.id().to_string(),
            sender_name: self.config.display_name.clone(),
            text,
            timestamp_ms: now_ms(),
        };
        self.broadcast_gossip(&msg).await
    }

    /// Kendi varlığımızı, adreslerimizi ve medya durumumuzu odaya duyurur.
    pub async fn announce_self(
        &self,
        audio_on: bool,
        camera_on: bool,
        screen_on: bool,
    ) -> Result<()> {
        let info = self.local_peer_info();
        let can_forward =
            !self.discovery.global_ipv6.is_empty() || self.discovery.upnp_ipv4.is_some();
        let msg = GossipMessage::PeerAnnounce {
            peer_id: info.endpoint_id,
            peer_name: info.name,
            addrs: info.addrs,
            can_forward,
            audio_on,
            camera_on,
            screen_on,
        };
        self.broadcast_gossip(&msg).await
    }

    /// Bir yayıncının video/ekran katmanına abone olur.
    pub async fn subscribe_video(
        &self,
        publisher_id: String,
        layer: Option<VideoLayer>,
    ) -> Result<()> {
        let msg = GossipMessage::Subscribe {
            subscriber_id: self.endpoint.id().to_string(),
            publisher_id,
            layer,
        };
        self.broadcast_gossip(&msg).await
    }

    /// Yerel bir dosyayı BLAKE3 ile özetleyip odaya paylaşım ilanı gönderir.
    pub async fn share_file(&self, path: &Path) -> Result<FileOffer> {
        let path_buf = path.to_path_buf();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("dosya")
            .to_string();

        // Dosya özetini bloklamadan hesapla
        let (size, blake3_hex) = tokio::task::spawn_blocking(move || -> Result<(u64, String)> {
            let mut file = std::fs::File::open(&path_buf)?;
            let size = file.metadata()?.len();
            let mut hasher = blake3::Hasher::new();
            std::io::copy(&mut file, &mut hasher)?;
            Ok((size, hasher.finalize().to_hex().to_string()))
        })
        .await??;

        if size > MAX_FILE_BYTES {
            bail!("Dosya çok büyük (en fazla 2 GiB)");
        }
        let name = safe_file_name(&name);
        let file_id = format!("{}-{}", &blake3_hex[..12], now_ms());
        self.shared_files.write().await.insert(
            file_id.clone(),
            SharedFile {
                path: path.to_path_buf(),
                size,
                blake3_hex: blake3_hex.clone(),
            },
        );

        let offer = FileOffer {
            file_id,
            name,
            size,
            blake3_hex,
            seeder_id: self.endpoint.id().to_string(),
            seeder_name: self.config.display_name.clone(),
        };
        self.broadcast_gossip(&GossipMessage::FileOffer(offer.clone()))
            .await?;
        Ok(offer)
    }

    /// İlan edilen bir dosyayı doğrudan QUIC akışı (/p2p-oda/file/1) ile indirir ve BLAKE3 doğrular.
    pub async fn download_file(&self, offer: &FileOffer, dest_path: &Path) -> Result<u64> {
        let seeder = EndpointId::from_str(&offer.seeder_id)?;
        // Karşı tarafa oda üyesi olduğumuzu kanıtla (ve onun da üye olduğunu doğrula).
        self.ensure_authorized(seeder)
            .await
            .context("Dosya göndericisiyle oda üyeliği doğrulanamadı")?;
        let conn = self
            .endpoint
            .connect(seeder, FILE_ALPN)
            .await
            .context("Dosya göndericisine doğrudan QUIC bağlantısı kurulamadı")?;

        let (mut send, mut recv) = conn.open_bi().await?;
        let req_bytes = serde_json::to_vec(&FileRequest {
            file_id: offer.file_id.clone(),
        })?;
        send.write_all(&req_bytes).await?;
        send.finish()?;

        let mut len_buf = [0u8; 4];
        recv.read_exact(&mut len_buf).await?;
        let header_len = u32::from_be_bytes(len_buf) as usize;
        if header_len > MAX_FILE_HEADER_BYTES {
            bail!("Dosya yanıt başlığı çok büyük");
        }
        let mut header_buf = vec![0u8; header_len];
        recv.read_exact(&mut header_buf).await?;
        let header: FileResponseHeader = serde_json::from_slice(&header_buf)?;
        if !header.found {
            bail!("Gönderici dosyayı artık paylaşmıyor");
        }
        if header.size > MAX_FILE_BYTES || offer.size > MAX_FILE_BYTES {
            bail!("Dosya çok büyük (en fazla 2 GiB)");
        }

        // Üzerine yazma: hedef varsa "ad (1).uzanti" kullanılır.
        let final_path = unique_destination(dest_path);
        let mut out_file = tokio::fs::File::create(&final_path).await?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;

        loop {
            match recv.read(&mut buf).await? {
                Some(n) if n > 0 => {
                    if total + n as u64 > header.size {
                        drop(out_file);
                        let _ = tokio::fs::remove_file(&final_path).await;
                        bail!("Gönderici ilan edilenden fazla veri gönderdi");
                    }
                    out_file.write_all(&buf[..n]).await?;
                    hasher.update(&buf[..n]);
                    total += n as u64;
                }
                _ => break,
            }
        }
        out_file.flush().await?;

        let actual_hex = hasher.finalize().to_hex().to_string();
        if actual_hex != header.blake3_hex || total != header.size {
            let _ = tokio::fs::remove_file(&final_path).await;
            bail!(
                "BLAKE3 bütünlük doğrulaması başarısız! Beklenen: {}, Gelen: {}",
                header.blake3_hex,
                actual_hex
            );
        }

        let _ = self.events_tx.send(RoomEvent::FileDownloaded {
            file_id: offer.file_id.clone(),
            saved_path: final_path.clone(),
            bytes: total,
        });
        Ok(total)
    }

    /// Tek bir medya paketini (ses/kamera/ekran) hedeflenen peer'lara doğrudan QUIC ile gönderir.
    pub async fn send_media_to_peers(&self, target_ids: &[String], pkt: &MediaPacket) {
        let Ok(bytes) = serde_json::to_vec(pkt) else {
            return;
        };
        for tid in target_ids {
            let Ok(eid) = EndpointId::from_str(tid) else {
                continue;
            };
            if eid == self.endpoint.id() {
                continue;
            }
            if self.ensure_authorized(eid).await.is_err() {
                continue;
            }
            if let Ok(conn) = self.endpoint.connect(eid, MEDIA_ALPN).await {
                if let Ok(mut send) = conn.open_uni().await {
                    let _ = send.write_all(&bytes).await;
                    let _ = send.finish();
                    let _ = send.stopped().await;
                }
            }
        }
    }

    pub async fn is_owner(&self) -> bool {
        *self.is_owner.read().await
    }

    pub async fn owner_id(&self) -> Option<String> {
        self.owner_id.read().await.clone()
    }

    pub async fn room_name(&self) -> String {
        self.room_name.read().await.clone()
    }

    pub async fn banned_ids(&self) -> Vec<String> {
        let mut v: Vec<String> = self.banned.read().await.iter().cloned().collect();
        v.sort();
        v
    }

    pub async fn in_room(&self) -> bool {
        self.topic_id.read().await.is_some()
    }

    /// Güncel oda biletini üretir.
    pub async fn current_ticket(&self) -> Result<RoomTicket> {
        let Some(topic) = *self.topic_id.read().await else {
            bail!("Henüz bir odaya bağlı değilsiniz");
        };
        let Some(secret) = *self.room_secret.read().await else {
            bail!("Oda sırrı yok");
        };
        let owner = self.owner_id.read().await.clone().unwrap_or_default();
        let name = self.room_name.read().await.clone();
        Ok(RoomTicket::new(
            name,
            topic,
            self.local_peer_info(),
            secret,
            owner,
        ))
    }

    /// Odadan çıkar. Ağ düğümü açık kalır.
    pub async fn leave_room(&self) {
        self.persist_room_log().await;
        *self.gossip_sender.lock().await = None;
        *self.topic_id.write().await = None;
        *self.room_secret.write().await = None;
        *self.owner_id.write().await = None;
        *self.is_owner.write().await = false;
        self.banned.write().await.clear();
        self.access.authorized.write().await.clear();
        let ids: Vec<String> = self
            .access
            .connections
            .lock()
            .ok()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for id in ids {
            self.access.close_peer(&id, b"left");
        }
        self.room_name.write().await.clear();
    }

    async fn next_mod_version(&self) -> u64 {
        let mut v = self.mod_version.write().await;
        *v += 1;
        *v
    }

    async fn sign_action(&self, action: ModAction) -> Result<SignedModeration> {
        if !*self.is_owner.read().await {
            bail!("Bu işlem yalnızca oda sahibi tarafından yapılabilir");
        }
        let owner = self.owner_id.read().await.clone().unwrap_or_default();
        let version = *self.mod_version.read().await + 1;
        let payload = ModerationPayload {
            owner_id: owner,
            version,
            ts_ms: now_ms(),
            action,
        };
        SignedModeration::sign(self.endpoint.secret_key(), &payload)
    }

    /// Sahip: hedefi odadan atar. Hedef biletle tekrar girebilir.
    pub async fn kick_peer(&self, target: &str) -> Result<()> {
        self.owner_moderate(ModAction::Kick {
            target: target.to_string(),
        })
        .await
    }

    /// Sahip: hedefi süresiz banlar.
    pub async fn ban_peer(&self, target: &str) -> Result<()> {
        self.owner_moderate(ModAction::Ban {
            target: target.to_string(),
        })
        .await
    }

    /// Sahip: banı kaldırır.
    pub async fn unban_peer(&self, target: &str) -> Result<()> {
        self.owner_moderate(ModAction::Unban {
            target: target.to_string(),
        })
        .await
    }

    async fn owner_moderate(&self, action: ModAction) -> Result<()> {
        let signed = self.sign_action(action).await?;
        self.apply_signed_moderation(&signed).await;
        self.broadcast_gossip(&GossipMessage::Moderation(signed))
            .await
    }

    async fn broadcast_ban_list(&self) -> Result<()> {
        if !*self.is_owner.read().await {
            return Ok(());
        }
        let banned = self.banned_ids().await;
        let version = (*self.mod_version.read().await).max(1);
        let owner = self.owner_id.read().await.clone().unwrap_or_default();
        let payload = ModerationPayload {
            owner_id: owner,
            version,
            ts_ms: now_ms(),
            action: ModAction::BanList { banned },
        };
        let signed = SignedModeration::sign(self.endpoint.secret_key(), &payload)?;
        self.broadcast_gossip(&GossipMessage::Moderation(signed))
            .await
    }

    async fn apply_signed_moderation(&self, signed: &SignedModeration) {
        let Some(owner) = self.owner_id.read().await.clone() else {
            return;
        };
        let Ok(payload) = signed.verify(&owner) else {
            return;
        };
        let last = *self.mod_version.read().await;
        let is_list = matches!(payload.action, ModAction::BanList { .. });
        if is_list {
            if payload.version < last || payload.version == 0 {
                return;
            }
        } else if !is_fresh_version(payload.version, last) {
            return;
        }
        if payload.version > last {
            *self.mod_version.write().await = payload.version;
        }
        self.apply_moderation_action(owner, payload.action).await;
        self.persist_room_log().await;
    }

    async fn apply_moderation_action(&self, owner: String, action: ModAction) {
        let me = self.endpoint.id().to_string();
        match action {
            ModAction::Kick { target } => {
                if target == owner {
                    return;
                }
                self.access.authorized.write().await.remove(&target);
                self.access.close_peer(&target, b"kicked");
                if target == me {
                    self.leave_room().await;
                    let _ = self.events_tx.send(RoomEvent::Kicked);
                } else {
                    let _ = self
                        .events_tx
                        .send(RoomEvent::PeerDisconnected { peer_id: target });
                }
            }
            ModAction::Ban { target } => {
                if target == owner {
                    return;
                }
                self.banned.write().await.insert(target.clone());
                self.access.authorized.write().await.remove(&target);
                self.access.close_peer(&target, b"banned");
                if target == me {
                    self.leave_room().await;
                    let _ = self.events_tx.send(RoomEvent::Banned);
                } else {
                    let _ = self.events_tx.send(RoomEvent::BanListChanged);
                    let _ = self
                        .events_tx
                        .send(RoomEvent::PeerDisconnected { peer_id: target });
                }
            }
            ModAction::Unban { target } => {
                self.banned.write().await.remove(&target);
                let _ = self.events_tx.send(RoomEvent::BanListChanged);
            }
            ModAction::BanList { banned } => {
                let mut set = self.banned.write().await;
                set.clear();
                for id in banned {
                    if id != owner {
                        set.insert(id);
                    }
                }
                let me_banned = set.contains(&me);
                drop(set);
                let _ = self.events_tx.send(RoomEvent::BanListChanged);
                if me_banned {
                    self.leave_room().await;
                    let _ = self.events_tx.send(RoomEvent::Banned);
                }
            }
        }
    }

    fn clear_known_peers(&self) {
        self.known_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Sahibin kayıtlı odaları (en son kullanılan önce).
    pub fn saved_rooms(&self) -> Result<Vec<crate::storage::SavedRoom>> {
        match &self.store {
            Some(st) => st.load_rooms(),
            None => Ok(Vec::new()),
        }
    }

    async fn persist_room(&self, _touch: bool) -> Result<()> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let _guard = self.persist_lock.lock().await;
        if !*self.is_owner.read().await {
            return Ok(());
        }
        let Some(topic) = *self.topic_id.read().await else {
            return Ok(());
        };
        let Some(secret) = *self.room_secret.read().await else {
            return Ok(());
        };
        let owner_id = self.owner_id.read().await.clone().unwrap_or_default();
        if owner_id != self.endpoint.id().to_string() {
            return Ok(());
        }
        let banned = self.banned_ids().await;
        let mut known_peers: Vec<PeerTicketInfo> = self
            .known_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|p| !banned.contains(&p.endpoint_id))
            .cloned()
            .collect();
        known_peers.sort_by(|a, b| a.endpoint_id.cmp(&b.endpoint_id));
        let room = crate::storage::SavedRoom {
            room_name: self.room_name.read().await.clone(),
            topic_bytes: *topic.as_bytes(),
            room_secret: secret,
            owner_id,
            owner_secret: self.endpoint.secret_key().to_bytes(),
            banned,
            mod_version: *self.mod_version.read().await,
            known_peers,
            updated_ms: now_ms(),
        };
        store.save_room(room)
    }

    async fn persist_room_log(&self) {
        if let Err(e) = self.persist_room(false).await {
            let _ = self.events_tx.send(RoomEvent::SystemNotice(format!(
                "Oda bilgileri diske kaydedilemedi: {e}"
            )));
        }
    }

    /// Kayıtlı bir odayı aynı sahip kimliği, aynı sır ve aynı ban listesiyle yeniden açar.
    pub async fn reopen_room(self: &Arc<Self>, topic_bytes: [u8; 32]) -> Result<RoomTicket> {
        let Some(store) = &self.store else {
            bail!("Kalıcı depolama etkin değil");
        };
        let saved = store
            .load_rooms()?
            .into_iter()
            .find(|r| r.topic_bytes == topic_bytes)
            .context("Kayıtlı oda bulunamadı")?;
        let owner_key = iroh::SecretKey::from_bytes(&saved.owner_secret);
        if owner_key.public().to_string() != saved.owner_id
            || saved.owner_id != self.endpoint.id().to_string()
        {
            bail!(
                "Bu odanın sahip anahtarı mevcut kimlikle eşleşmiyor (kimlik dosyası değişmiş olabilir)"
            );
        }
        if saved.room_secret == [0u8; 32] {
            bail!("Kayıtlı odanın sırrı geçersiz");
        }
        if self.in_room().await {
            self.leave_room().await;
        }
        let topic_id = TopicId::from_bytes(saved.topic_bytes);
        // Erişim kurallarını ağ bağlantılarından önce geri yükle.
        *self.banned.write().await = saved.banned.iter().cloned().collect();
        *self.mod_version.write().await = saved.mod_version;
        *self.owner_id.write().await = Some(saved.owner_id.clone());
        *self.is_owner.write().await = true;
        *self.room_secret.write().await = Some(saved.room_secret);
        *self.topic_id.write().await = Some(topic_id);
        *self.room_name.write().await = saved.room_name.clone();

        let mut bootstrap = Vec::new();
        for peer in saved.known_peers.iter().take(50) {
            if saved.banned.contains(&peer.endpoint_id) {
                continue;
            }
            if let (Ok(addr), Ok(id)) = (peer.to_endpoint_addr(), peer.endpoint_id()) {
                if id != self.endpoint.id() {
                    self.memory_lookup.add_endpoint_info(addr);
                    bootstrap.push(id);
                    self.known_peers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(peer.endpoint_id.clone(), peer.clone());
                }
            }
        }
        self.access.authorized.write().await.clear();
        self.start_gossip_loop(topic_id, bootstrap.clone()).await?;
        // Önceki katılımcılara arka planda yeniden bağlanmayı dene.
        for id in bootstrap {
            let node = Arc::clone(self);
            tokio::spawn(async move {
                let _ = node.ensure_authorized(id).await;
            });
        }
        self.persist_room(true).await?;
        if self.config.enable_lan_discovery {
            self.broadcast_lan_beacon(topic_id).await;
        }
        self.current_ticket().await
    }

    /// VAD (konuşma algılama) durumu değiştiğinde odaya küçük bir durum mesajı gönderir.
    pub async fn send_speaking(&self, speaking: bool) -> Result<()> {
        self.broadcast_gossip(&GossipMessage::Speaking {
            peer_id: self.endpoint.id().to_string(),
            speaking,
        })
        .await
    }

    /// Sahip: oda sırrını yeniler ve banlı olmayan yetkili üyelere doğrudan iletir.
    pub async fn rotate_room_secret(self: &Arc<Self>) -> Result<RoomTicket> {
        if !*self.is_owner.read().await {
            bail!("Oda şifresini yalnızca sahip yenileyebilir");
        }
        let new_secret = generate_room_secret();
        let version = self.next_mod_version().await;
        *self.room_secret.write().await = Some(new_secret);
        self.persist_room(true).await?;

        let peers: Vec<String> = self
            .access
            .authorized
            .read()
            .await
            .iter()
            .cloned()
            .collect();
        let banned = self.banned.read().await.clone();
        let owner = self.owner_id.read().await.clone().unwrap_or_default();
        let payload = ModerationPayload {
            owner_id: owner,
            version,
            ts_ms: now_ms(),
            action: ModAction::BanList { banned: Vec::new() },
        };
        let signed = SignedModeration::sign(self.endpoint.secret_key(), &payload)?;
        let signed_bytes = serde_json::to_vec(&signed)?;
        let mut body = Vec::new();
        body.extend_from_slice(&new_secret);
        body.extend_from_slice(&(signed_bytes.len() as u32).to_be_bytes());
        body.extend_from_slice(&signed_bytes);

        for pid in peers {
            if banned.contains(&pid) || pid == self.endpoint.id().to_string() {
                continue;
            }
            let Ok(eid) = EndpointId::from_str(&pid) else {
                continue;
            };
            let body = body.clone();
            let endpoint = self.endpoint.clone();
            tokio::spawn(async move {
                if let Ok(Ok(conn)) = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    endpoint.connect(eid, ROTATE_ALPN),
                )
                .await
                {
                    if let Ok(mut send) = conn.open_uni().await {
                        let _ = send.write_all(&body).await;
                        let _ = send.finish();
                        let _ = send.stopped().await;
                    }
                }
            });
        }
        let _ = self.events_tx.send(RoomEvent::SystemNotice(
            "Oda şifresi yenilendi. Eski bilet geçersiz; yeni bileti paylaşın.".into(),
        ));
        self.current_ticket().await
    }

    /// Düğümü temiz bir şekilde kapatır.
    pub async fn shutdown(&self) -> Result<()> {
        self.release_upnp().await;
        self.router.shutdown().await?;
        Ok(())
    }

    /// Router'daki UPnP port eşlememizi kaldırır.
    pub async fn release_upnp(&self) {
        let port = self.upnp_port.lock().ok().and_then(|mut g| g.take());
        if let Some(port) = port {
            let _ = tokio::task::spawn_blocking(move || remove_upnp_map(port)).await;
        }
    }

    /// Karşı peer ile oda sırrı el sıkışması yapar; başarılıysa iki taraf da birbirini yetkili sayar.
    pub async fn ensure_authorized(&self, peer: EndpointId) -> Result<()> {
        if self.access.is_authorized(&peer).await {
            return Ok(());
        }
        if self.access.is_banned(&self.endpoint.id()).await {
            bail!("Bu odadan banlandınız");
        }
        let Some(secret) = *self.room_secret.read().await else {
            bail!("Henüz bir odaya bağlı değilsiniz");
        };
        let conn = tokio::time::timeout(AUTH_TIMEOUT, self.endpoint.connect(peer, AUTH_ALPN))
            .await
            .context("Kimlik doğrulama bağlantısı zaman aşımı")?
            .context("Kimlik doğrulama bağlantısı kurulamadı")?;
        let (mut send, mut recv) = conn.open_bi().await?;
        let my_id = *self.endpoint.id().as_bytes();
        let peer_id = *peer.as_bytes();
        tokio::time::timeout(
            AUTH_TIMEOUT,
            client_handshake(&mut send, &mut recv, &secret, &my_id, &peer_id),
        )
        .await
        .context("Kimlik doğrulama zaman aşımı")??;
        let _ = send.finish();
        self.access
            .authorized
            .write()
            .await
            .insert(peer.to_string());
        Ok(())
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn two_peers_connect_chat_and_transfer_file_without_servers() {
        let cfg_a = NodeConfig {
            display_name: "Huseyin".into(),
            enable_upnp: false,
            enable_stun: false,
            enable_lan_discovery: false,
        };
        let cfg_b = NodeConfig {
            display_name: "Hollanda".into(),
            enable_upnp: false,
            enable_stun: false,
            enable_lan_discovery: false,
        };

        let node_a = RoomNode::start(cfg_a).await.unwrap();
        let node_b = RoomNode::start(cfg_b).await.unwrap();

        let mut ev_a = node_a.subscribe_events();
        let mut ev_b = node_b.subscribe_events();

        // A oda kurar, B biletle katılır (hiçbir sunucu/relay yok!)
        let ticket = node_a.create_room("Test Odasi".into()).await.unwrap();
        let encoded = ticket.encode().unwrap();
        let decoded = RoomTicket::decode(&encoded).unwrap();
        let _answer = node_b.join_room(&decoded).await.unwrap();

        // Bağlantının kurulmasını bekle
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(RoomEvent::PeerConnected { .. }) = ev_a.recv().await {
                    break;
                }
            }
        })
        .await
        .expect("Peer A, Peer B bağlantısını alamadı");

        // Yazışma testi (A -> B)
        node_a.send_chat("Merhaba Hollanda!".into()).await.unwrap();
        let got_chat = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(RoomEvent::ChatReceived {
                    text, sender_name, ..
                }) = ev_b.recv().await
                {
                    if text == "Merhaba Hollanda!" && sender_name == "Huseyin" {
                        return true;
                    }
                }
            }
        })
        .await
        .expect("Yazışma mesajı B'ye ulaşmadı");
        assert!(got_chat);

        // Dosya aktarımı testi (A -> B, BLAKE3 doğrulamalı)
        let src_path = std::env::temp_dir().join("p2p_oda_test_src.txt");
        let dst_path = std::env::temp_dir().join("p2p_oda_test_dst.txt");
        let content = b"Merhaba P2P dosya aktarimi - BLAKE3 test icerigi 1234567890!";
        tokio::fs::write(&src_path, content).await.unwrap();

        let offer = node_a.share_file(&src_path).await.unwrap();

        // B dosya ilanını alsın
        let recv_offer = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(RoomEvent::FileOffered(o)) = ev_b.recv().await {
                    return o;
                }
            }
        })
        .await
        .expect("Dosya ilanı B'ye ulaşmadı");

        let downloaded = node_b.download_file(&recv_offer, &dst_path).await.unwrap();
        assert_eq!(downloaded, content.len() as u64);
        assert_eq!(tokio::fs::read(&dst_path).await.unwrap(), content);
        assert_eq!(offer.blake3_hex, recv_offer.blake3_hex);

        let _ = tokio::fs::remove_file(&src_path).await;
        let _ = tokio::fs::remove_file(&dst_path).await;
        node_a.shutdown().await.unwrap();
        node_b.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn unauthorized_peer_cannot_fetch_file_or_send_media() {
        let cfg = |name: &str| NodeConfig {
            display_name: name.into(),
            enable_upnp: false,
            enable_stun: false,
            enable_lan_discovery: false,
        };
        let host = RoomNode::start(cfg("Host")).await.unwrap();
        let attacker = RoomNode::start(cfg("Saldirgan")).await.unwrap();
        let _ticket = host.create_room("Gizli".into()).await.unwrap();

        let src = std::env::temp_dir().join("p2p_oda_auth_src.txt");
        tokio::fs::write(&src, b"gizli dosya").await.unwrap();
        let offer = host.share_file(&src).await.unwrap();

        attacker
            .memory_lookup
            .add_endpoint_info(host.endpoint.addr());

        // Dosya: yetkisiz bağlantı kapatılır, içerik gelmez.
        let file_conn = attacker
            .endpoint
            .connect(host.endpoint.id(), FILE_ALPN)
            .await;
        let mut leaked = false;
        if let Ok(conn) = file_conn {
            if let Ok((mut send, mut recv)) = conn.open_bi().await {
                let req = serde_json::to_vec(&FileRequest {
                    file_id: offer.file_id.clone(),
                })
                .unwrap();
                let _ = send.write_all(&req).await;
                let _ = send.finish();
                if let Ok(Ok(bytes)) = tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    recv.read_to_end(64 * 1024),
                )
                .await
                {
                    leaked = bytes.windows(5).any(|w| w == b"gizli");
                }
            }
        }
        assert!(!leaked, "yetkisiz peer dosya içeriği aldı");

        // Medya: yetkisiz paket uygulamaya ulaşmamalı.
        let mut ev = host.subscribe_events();
        if let Ok(conn) = attacker
            .endpoint
            .connect(host.endpoint.id(), MEDIA_ALPN)
            .await
        {
            if let Ok(mut send) = conn.open_uni().await {
                let pkt = MediaPacket {
                    sender_id: attacker.endpoint.id().to_string(),
                    sender_name: "Saldirgan".into(),
                    kind: crate::protocol::MediaKind::AudioOpus,
                    seq: 1,
                    width: 0,
                    height: 0,
                    payload: vec![1, 2, 3],
                };
                let _ = send.write_all(&serde_json::to_vec(&pkt).unwrap()).await;
                let _ = send.finish();
            }
        }
        let media = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let Ok(RoomEvent::MediaReceived(_)) = ev.recv().await {
                    return true;
                }
            }
        })
        .await;
        assert!(media.is_err(), "yetkisiz medya kabul edildi");

        // Gossip: yetkisiz bağlantı yetki beklemesinden sonra kapanır.
        if let Ok(conn) = attacker
            .endpoint
            .connect(host.endpoint.id(), iroh_gossip::ALPN)
            .await
        {
            let closed =
                tokio::time::timeout(std::time::Duration::from_secs(8), conn.closed()).await;
            assert!(closed.is_ok(), "yetkisiz gossip bağlantısı kapatılmadı");
        }

        let _ = tokio::fs::remove_file(&src).await;
        host.shutdown().await.unwrap();
        attacker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn download_does_not_overwrite_existing_file() {
        let cfg = |name: &str| NodeConfig {
            display_name: name.into(),
            enable_upnp: false,
            enable_stun: false,
            enable_lan_discovery: false,
        };
        let a = RoomNode::start(cfg("A")).await.unwrap();
        let b = RoomNode::start(cfg("B")).await.unwrap();
        let ticket = a.create_room("Dosya".into()).await.unwrap();
        let answer = b.join_room(&ticket).await.unwrap();
        let _ = a.apply_answer_ticket(&answer).await;

        let src = std::env::temp_dir().join("p2p_oda_overwrite_src.txt");
        let dst = std::env::temp_dir().join("p2p_oda_overwrite_dst.txt");
        tokio::fs::write(&src, b"yeni").await.unwrap();
        tokio::fs::write(&dst, b"eski").await.unwrap();
        let offer = a.share_file(&src).await.unwrap();
        let n = b.download_file(&offer, &dst).await.unwrap();
        assert_eq!(n, 4);
        assert_eq!(tokio::fs::read(&dst).await.unwrap(), b"eski");
        let alt = std::env::temp_dir().join("p2p_oda_overwrite_dst (1).txt");
        assert_eq!(tokio::fs::read(&alt).await.unwrap(), b"yeni");

        let _ = tokio::fs::remove_file(&src).await;
        let _ = tokio::fs::remove_file(&dst).await;
        let _ = tokio::fs::remove_file(&alt).await;
        a.shutdown().await.unwrap();
        b.shutdown().await.unwrap();
    }

    fn test_cfg(name: &str) -> NodeConfig {
        NodeConfig {
            display_name: name.into(),
            enable_upnp: false,
            enable_stun: false,
            enable_lan_discovery: false,
        }
    }

    async fn wait_peer(rx: &mut broadcast::Receiver<RoomEvent>) {
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(RoomEvent::PeerConnected { .. }) = rx.recv().await {
                    break;
                }
            }
        })
        .await;
    }

    #[tokio::test]
    async fn moderation_ban_rejects_reconnect_and_unban_restores() {
        let owner = RoomNode::start(test_cfg("Sahip")).await.unwrap();
        let guest = RoomNode::start(test_cfg("Misafir")).await.unwrap();
        let mut ev_owner = owner.subscribe_events();
        let mut ev_guest = guest.subscribe_events();

        let ticket = owner.create_room("Moderasyon".into()).await.unwrap();
        assert!(owner.is_owner().await);
        assert_eq!(ticket.owner_id, owner.endpoint_id().to_string());
        let answer = guest.join_room(&ticket).await.unwrap();
        let _ = owner.apply_answer_ticket(&answer).await;
        wait_peer(&mut ev_owner).await;
        assert!(!guest.is_owner().await);

        // Sahip olmayan kick deneyemez.
        assert!(
            guest
                .kick_peer(&owner.endpoint_id().to_string())
                .await
                .is_err()
        );

        let guest_id = guest.endpoint_id().to_string();
        owner.ban_peer(&guest_id).await.unwrap();

        let banned = tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if let Ok(RoomEvent::Banned) = ev_guest.recv().await {
                    return true;
                }
            }
        })
        .await
        .unwrap_or(false);
        assert!(banned, "ban hedefe ulaşmadı");
        assert!(owner.banned_ids().await.contains(&guest_id));

        // Banlı peer yeniden el sıkışamaz.
        guest.memory_lookup.add_endpoint_info(owner.endpoint.addr());
        // Ban leave_room sırrı sildiği için tekrar katılmayı dener.
        let rejoin = guest.join_room(&ticket).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let auth = guest.ensure_authorized(owner.endpoint_id()).await;
        assert!(auth.is_err(), "banlı peer yeniden yetkilendi");
        let _ = rejoin;

        owner.unban_peer(&guest_id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!owner.banned_ids().await.contains(&guest_id));

        owner.shutdown().await.unwrap();
        guest.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn secret_rotation_changes_ticket_secret() {
        let owner = RoomNode::start(test_cfg("Sahip")).await.unwrap();
        let ticket = owner.create_room("Sır".into()).await.unwrap();
        let rotated = owner.rotate_room_secret().await.unwrap();
        assert_ne!(ticket.room_secret, rotated.room_secret);
        assert_eq!(rotated.owner_id, ticket.owner_id);
        owner.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn forged_moderation_from_non_owner_is_ignored() {
        let owner = RoomNode::start(test_cfg("Sahip")).await.unwrap();
        let guest = RoomNode::start(test_cfg("Misafir")).await.unwrap();
        let ticket = owner.create_room("Sahte".into()).await.unwrap();
        let _ = guest.join_room(&ticket).await.unwrap();

        let fake = iroh::SecretKey::generate();
        let payload = ModerationPayload {
            owner_id: ticket.owner_id.clone(),
            version: 9,
            ts_ms: 1,
            action: ModAction::Ban {
                target: guest.endpoint_id().to_string(),
            },
        };
        let forged = SignedModeration::sign(&fake, &payload).unwrap();
        owner.apply_signed_moderation(&forged).await;
        assert!(owner.banned_ids().await.is_empty());

        owner.shutdown().await.unwrap();
        guest.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn reopening_saved_room_restores_owner_secret_and_bans() {
        let dir = crate::storage::test_dir("reopen");
        let guest_dir = crate::storage::test_dir("guest");
        let owner = RoomNode::start_persistent(test_cfg("Sahip"), dir.clone())
            .await
            .unwrap();
        let guest = RoomNode::start_persistent(test_cfg("Misafir"), guest_dir.clone())
            .await
            .unwrap();
        let mut ev_owner = owner.subscribe_events();
        let mut ev_guest = guest.subscribe_events();

        let ticket = owner.create_room("Kalıcı Oda".into()).await.unwrap();
        guest.join_room(&ticket).await.unwrap();
        wait_peer(&mut ev_owner).await;
        wait_peer(&mut ev_guest).await;

        // Konuşma durumu diğer katılımcıya ulaşır.
        guest.send_speaking(true).await.unwrap();
        let got = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(RoomEvent::SpeakingChanged { speaking: true, .. }) = ev_owner.recv().await
                {
                    return true;
                }
            }
        })
        .await
        .unwrap_or(false);
        assert!(got, "konuşma durumu ulaşmadı");

        let rotated = owner.rotate_room_secret().await.unwrap();
        // Ban listesini doğrudan saklama yolundan doğrulamak için ban kararı uygula.
        let guest_id = guest.endpoint_id().to_string();
        let _ = owner.ban_peer(&guest_id).await;
        let owner_id = owner.endpoint_id();
        let version = *owner.mod_version.read().await;
        assert!(owner.banned_ids().await.contains(&guest_id));
        owner.shutdown().await.unwrap();
        guest.shutdown().await.unwrap();
        owner.endpoint.close().await;
        guest.endpoint.close().await;

        let owner2 = RoomNode::start_persistent(test_cfg("Sahip"), dir.clone())
            .await
            .unwrap();
        let guest2 = RoomNode::start_persistent(test_cfg("Misafir"), guest_dir)
            .await
            .unwrap();
        assert_eq!(owner2.endpoint_id(), owner_id);
        assert_eq!(guest2.endpoint_id().to_string(), guest_id);
        let saved = owner2.saved_rooms().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(
            saved[0].owner_secret,
            owner2.endpoint.secret_key().to_bytes()
        );

        let reopened = owner2.reopen_room(ticket.topic_bytes).await.unwrap();
        assert!(owner2.is_owner().await);
        assert_eq!(reopened.room_secret, rotated.room_secret);
        assert_eq!(reopened.room_name, "Kalıcı Oda");
        assert_eq!(reopened.owner_id, owner_id.to_string());
        assert_eq!(*owner2.mod_version.read().await, version);
        assert!(owner2.banned_ids().await.contains(&guest_id));

        guest2
            .memory_lookup
            .add_endpoint_info(owner2.endpoint.addr());
        let _ = guest2.join_room(&reopened).await;
        assert!(
            guest2
                .ensure_authorized(owner2.endpoint_id())
                .await
                .is_err()
        );
        assert!(!owner2.access.is_authorized(&guest2.endpoint_id()).await);

        // Yeniden açılan odada sahip moderasyona devam edebilir.
        let _ = owner2.unban_peer(&guest_id).await;
        assert!(owner2.saved_rooms().unwrap()[0].banned.is_empty());
        assert_eq!(owner2.saved_rooms().unwrap()[0].mod_version, version + 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("rooms.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = ev_guest.try_recv();
        owner2.shutdown().await.unwrap();
        guest2.shutdown().await.unwrap();
    }
}
