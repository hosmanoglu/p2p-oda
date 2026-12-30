//! Ana P2P Oda Düğümü (RoomNode).
//!
//! - iroh 1.7.0 üzerinde RelayMode::Disabled ve sıfır n0 DNS ile çalışır.
//! - MemoryLookup ile doğrudan IPv6 / UPnP / STUN / LAN adreslerini yönetir.
//! - iroh-gossip ile yazışma, varlık ve dosya ilanlarını dağıtır.
//! - Doğrudan QUIC ALPN'leri ile BLAKE3 doğrulamalı dosya ve düşük gecikmeli medya taşır.

use crate::discovery::{
    ConnectionKind, DiscoveryReport, LanBeacon, classify_socket_addr, discover_local_addresses,
    send_lan_beacon,
};
use crate::protocol::{
    FILE_ALPN, FileOffer, FileRequest, FileResponseHeader, GossipMessage, MEDIA_ALPN, MediaPacket,
    VideoLayer,
};
use crate::router::{PeerState, RoomRouter};
use crate::ticket::{AnswerTicket, PeerTicketInfo, RoomTicket};

use anyhow::{Context, Result, bail};
use futures_lite::StreamExt;
use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::{Connection, presets};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointId, RelayMode, TransportAddr};
use iroh_gossip::{Event as GossipEvent, GossipSender};
use iroh_gossip::{Gossip, TopicId};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, RwLock, broadcast};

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
    SystemNotice(String),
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
}

impl ProtocolHandler for FileProtocolHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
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
                let _ = send.finish(); let _ = send.stopped().await;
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
                let _ = send.finish(); let _ = send.stopped().await;
            }
        }
        Ok(())
    }
}

/// Gelen doğrudan ses/video/ekran karelerini (/p2p-oda/media/1) karşılayan işleyici.
#[derive(Debug, Clone)]
struct MediaProtocolHandler {
    events_tx: broadcast::Sender<RoomEvent>,
}

impl ProtocolHandler for MediaProtocolHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        loop {
            let Ok(mut recv) = conn.accept_uni().await else {
                break;
            };
            // En fazla 2 MB medya karesi
            if let Ok(bytes) = recv.read_to_end(2 * 1024 * 1024).await {
                if let Ok(pkt) = serde_json::from_slice::<MediaPacket>(&bytes) {
                    let _ = self.events_tx.send(RoomEvent::MediaReceived(pkt));
                }
            }
        }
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
}

impl RoomNode {
    /// Sıfır sunucu, sıfır relay (RelayMode::Disabled) ile yeni bir P2P düğümü başlatır.
    pub async fn start(config: NodeConfig) -> Result<Arc<Self>> {
        let memory_lookup = MemoryLookup::new();

        // ÖNEMLİ: presets::Minimal + RelayMode::Disabled + clear_address_lookup()
        // Hiçbir n0 relay veya n0 DNS sunucusuna bağlanmaz!
        let endpoint = Endpoint::builder(presets::Minimal)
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

        let discovery = discover_local_addresses(
            v4_port,
            v6_port,
            config.enable_upnp,
            config.enable_stun,
        )
        .await;

        let (events_tx, _) = broadcast::channel(256);
        let shared_files = Arc::new(RwLock::new(HashMap::new()));

        let gossip = Gossip::builder().spawn(endpoint.clone());
        let file_handler = FileProtocolHandler {
            shared_files: shared_files.clone(),
        };
        let media_handler = MediaProtocolHandler {
            events_tx: events_tx.clone(),
        };

        let router = Router::builder(endpoint.clone())
            .accept(iroh_gossip::ALPN, gossip.clone())
            .accept(FILE_ALPN, file_handler)
            .accept(MEDIA_ALPN, media_handler)
            .spawn();

        Ok(Arc::new(Self {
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
        }))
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

        *self.topic_id.write().await = Some(topic_id);
        *self.room_name.write().await = room_name.clone();

        self.start_gossip_loop(topic_id, vec![]).await?;

        let ticket = RoomTicket::new(room_name, topic_id, self.local_peer_info());
        if self.config.enable_lan_discovery {
            self.broadcast_lan_beacon(topic_id).await;
        }
        Ok(ticket)
    }

    /// Oda Bileti (Offer) ile mevcut bir odaya katılır ve eşzamanlı hole punch için
    /// karşıya gönderilebilecek Yanıt Bileti (Answer) döndürür.
    pub async fn join_room(self: &Arc<Self>, ticket: &RoomTicket) -> Result<AnswerTicket> {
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
            self.peer_kinds.write().await.insert(p.endpoint_id.clone(), kind);
            self.memory_lookup.add_endpoint_info(addr);
            bootstrap_ids.push(p.endpoint_id()?);
        }

        self.start_gossip_loop(topic_id, bootstrap_ids).await?;
        let _ = self.announce_self(false, false, false).await;

        if self.config.enable_lan_discovery {
            self.broadcast_lan_beacon(topic_id).await;
        }

        Ok(AnswerTicket::new(topic_id, self.local_peer_info()))
    }

    /// Karşı taraftan gelen Yanıt Biletini (Answer) ekleyerek eşzamanlı bağlantı / hole punch başlatır.
    pub async fn apply_answer_ticket(&self, answer: &AnswerTicket) -> Result<()> {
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
            topic_hex: blake3::Hash::from(topic_id.as_bytes().to_owned()).to_hex().to_string(),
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
                        let _ = node.events_tx.send(RoomEvent::PeerConnected {
                            peer_id: pid,
                            kind,
                        });
                        // Yeni komşu gelince kendi varlığımızı duyur
                        let _ = node.announce_self(false, false, false).await;
                    }
                    Ok(GossipEvent::NeighborDown(peer_id)) => {
                        let _ = node.events_tx.send(RoomEvent::PeerDisconnected {
                            peer_id: peer_id.to_string(),
                        });
                    }
                    Ok(GossipEvent::Received(msg)) => {
                        if let Ok(gmsg) = serde_json::from_slice::<GossipMessage>(&msg.content) {
                            node.handle_gossip_message(gmsg).await;
                        }
                    }
                    Ok(GossipEvent::Lagged) => {
                        let _ = node.events_tx.send(RoomEvent::SystemNotice(
                            "Gossip mesaj kuyruğu gecikti".into(),
                        ));
                    }
                    Ok(_) => {} Err(e) => {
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
            GossipMessage::FileOffer(offer) => {
                let _ = self.events_tx.send(RoomEvent::FileOffered(offer));
            }
            GossipMessage::Subscribe {
                subscriber_id,
                publisher_id,
                layer,
            } => {
                self.room_router
                    .write()
                    .await
                    .set_subscription(&publisher_id, &subscriber_id, layer);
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
        let bytes = serde_json::to_vec(msg)?;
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
        let can_forward = !self.discovery.global_ipv6.is_empty() || self.discovery.upnp_ipv4.is_some();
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
        let mut header_buf = vec![0u8; header_len];
        recv.read_exact(&mut header_buf).await?;
        let header: FileResponseHeader = serde_json::from_slice(&header_buf)?;
        if !header.found {
            bail!("Gönderici dosyayı artık paylaşmıyor");
        }

        let mut out_file = tokio::fs::File::create(dest_path).await?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;

        loop {
            match recv.read(&mut buf).await? {
                Some(n) if n > 0 => {
                    out_file.write_all(&buf[..n]).await?;
                    hasher.update(&buf[..n]);
                    total += n as u64;
                }
                _ => break,
            }
        }
        out_file.flush().await?;

        let actual_hex = hasher.finalize().to_hex().to_string();
        if actual_hex != header.blake3_hex {
            bail!(
                "BLAKE3 bütünlük doğrulaması başarısız! Beklenen: {}, Gelen: {}",
                header.blake3_hex,
                actual_hex
            );
        }

        let _ = self.events_tx.send(RoomEvent::FileDownloaded {
            file_id: offer.file_id.clone(),
            saved_path: dest_path.to_path_buf(),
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
            if let Ok(conn) = self.endpoint.connect(eid, MEDIA_ALPN).await {
                if let Ok(mut send) = conn.open_uni().await {
                    let _ = send.write_all(&bytes).await;
                    let _ = send.finish(); let _ = send.stopped().await;
                }
            }
        }
    }

    /// Düğümü temiz bir şekilde kapatır.
    pub async fn shutdown(&self) -> Result<()> {
        self.router.shutdown().await?;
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
                if let Ok(RoomEvent::ChatReceived { text, sender_name, .. }) = ev_b.recv().await {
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
}
