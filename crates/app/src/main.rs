//! p2p-oda: Saf Rust (egui/eframe) sunucusuz P2P masaüstü görüşme uygulaması.
//!
//! - Sıfır sunucu, sıfır relay (IPv6 öncelikli, UPnP, isteğe bağlı STUN, iki yönlü bilet hole punch, LAN)
//! - Yazışma, BLAKE3 dosya aktarımı, VAD+ADPCM ses, kamera, ekran paylaşımı ve 50-kişi yönlendirici.

use eframe::egui;
use p2p_oda_core::discovery::ConnectionKind;
use p2p_oda_core::node::{NodeConfig, RoomEvent, RoomNode};
use p2p_oda_core::protocol::{FileOffer, MediaKind, MediaPacket, VideoLayer};
use p2p_oda_core::router::{MAX_ACTIVE_SCREEN, MAX_ACTIVE_VIDEO};
use p2p_oda_core::safe_path::safe_file_name;
use p2p_oda_core::ticket::{AnswerTicket, RoomTicket};
use p2p_oda_media::audio::{AudioInput, AudioOutput, EncodedAudioFrame};
use p2p_oda_media::camera::CameraCapture;
use p2p_oda_media::screen::ScreenCapture;
use p2p_oda_media::video::{
    AdaptiveH264Codec, SimulcastJpegCodec, VideoCodec, VideoFrame, generate_test_pattern,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

struct PeerUiInfo {
    name: String,
    kind: ConnectionKind,
    audio_on: bool,
    camera_on: bool,
    screen_on: bool,
}

struct ChatEntry {
    sender: String,
    text: String,
    mine: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RoomPhase {
    Outside,
    Connecting,
    Inside,
}

struct P2pOdaApp {
    rt: tokio::runtime::Runtime,
    node: Option<Arc<RoomNode>>,
    event_rx: Option<tokio::sync::broadcast::Receiver<RoomEvent>>,

    // Form alanları
    display_name: String,
    room_name: String,
    enable_stun: bool,
    enable_upnp: bool,
    join_ticket_input: String,
    answer_ticket_input: String,
    chat_input: String,

    // Aktif biletler
    my_offer_ticket: String,
    my_answer_ticket: String,
    discovered_summary: Vec<String>,
    status_line: String,

    // Oda durumu
    peers: HashMap<String, PeerUiInfo>,
    chat_log: Vec<ChatEntry>,
    file_offers: Vec<FileOffer>,

    // Medya motorları
    audio_in: Option<AudioInput>,
    audio_out: Option<AudioOutput>,
    audio_rx: Option<mpsc::Receiver<EncodedAudioFrame>>,
    denoise_enabled: Arc<AtomicBool>,
    mic_rms: f32,
    mic_speaking: bool,

    camera: Option<CameraCapture>,
    camera_rx: Option<mpsc::Receiver<VideoFrame>>,

    screen: Option<ScreenCapture>,
    screen_rx: Option<mpsc::Receiver<VideoFrame>>,

    test_pattern_on: bool,
    last_pattern_tick: Instant,
    media_seq: u32,

    // H.264 kodlayıcı (yerel) ve her uzak peer için ayrı H.264 çözücü
    video_encoder: Option<AdaptiveH264Codec>,
    peer_decoders: HashMap<String, AdaptiveH264Codec>,

    // Ekranda gösterilen dokular (yerel + uzak peer'lar)
    textures: HashMap<String, egui::TextureHandle>,

    // Oda görünümü
    phase: RoomPhase,
    active_room: String,
    is_owner: bool,
    owner_id: String,
    banned: Vec<String>,
    show_bans: bool,
    saved_rooms: Vec<p2p_oda_core::storage::SavedRoom>,
    peer_speaking: HashMap<String, bool>,
    speaking_tx: Option<tokio::sync::watch::Sender<bool>>,
}

impl P2pOdaApp {
    fn new() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("Tokio runtime başlatılamadı");

        Self {
            rt,
            node: None,
            event_rx: None,
            display_name: "Huseyin".into(),
            room_name: "TR-NL-Oda".into(),
            enable_stun: true,
            enable_upnp: true,
            join_ticket_input: String::new(),
            answer_ticket_input: String::new(),
            chat_input: String::new(),
            my_offer_ticket: String::new(),
            my_answer_ticket: String::new(),
            discovered_summary: Vec::new(),
            status_line: "Hazır — Oda oluşturun veya biletle katılın (Sıfır Sunucu).".into(),
            peers: HashMap::new(),
            chat_log: Vec::new(),
            file_offers: Vec::new(),
            audio_in: None,
            audio_out: None,
            audio_rx: None,
            denoise_enabled: Arc::new(AtomicBool::new(true)),
            mic_rms: 0.0,
            mic_speaking: false,
            camera: None,
            camera_rx: None,
            screen: None,
            screen_rx: None,
            test_pattern_on: false,
            last_pattern_tick: Instant::now(),
            media_seq: 0,
            video_encoder: AdaptiveH264Codec::new().ok(),
            peer_decoders: HashMap::new(),
            textures: HashMap::new(),
            phase: RoomPhase::Outside,
            active_room: String::new(),
            is_owner: false,
            owner_id: String::new(),
            banned: Vec::new(),
            show_bans: false,
            saved_rooms: Vec::new(),
            peer_speaking: HashMap::new(),
            speaking_tx: None,
        }
    }

    fn ensure_node(&mut self) -> Option<Arc<RoomNode>> {
        if let Some(n) = &self.node {
            return Some(Arc::clone(n));
        }
        let cfg = NodeConfig {
            display_name: self.display_name.trim().to_string(),
            enable_upnp: self.enable_upnp,
            enable_stun: self.enable_stun,
            enable_lan_discovery: true,
        };
        let started = match p2p_oda_core::storage::default_data_dir() {
            Ok(dir) => self.rt.block_on(RoomNode::start_persistent(cfg, dir)),
            Err(e) => Err(e),
        };
        match started {
            Ok(n) => {
                let (tx, mut rx) = tokio::sync::watch::channel(false);
                let sender_node = Arc::clone(&n);
                // Tek görev: konuşma değişikliklerini sırayla ve yalnızca değişince gönderir.
                self.rt.spawn(async move {
                    while rx.changed().await.is_ok() {
                        let speaking = *rx.borrow_and_update();
                        if sender_node.in_room().await {
                            let _ = sender_node.send_speaking(speaking).await;
                        }
                        tokio::time::sleep(Duration::from_millis(150)).await;
                    }
                });
                self.speaking_tx = Some(tx);
                self.discovered_summary = n
                    .discovery
                    .prioritized_addrs()
                    .into_iter()
                    .map(|a| format!("[{}] {}", a.kind.label(), a.addr))
                    .collect();
                self.event_rx = Some(n.subscribe_events());
                self.node = Some(Arc::clone(&n));
                Some(n)
            }
            Err(e) => {
                self.status_line = format!("Düğüm başlatılamadı: {e}");
                None
            }
        }
    }

    fn refresh_saved_rooms(&mut self) {
        let store = match p2p_oda_core::storage::default_data_dir()
            .and_then(p2p_oda_core::storage::LocalStore::open)
        {
            Ok(st) => st,
            Err(e) => {
                self.status_line = format!("Kayıtlı veriler açılamadı: {e}");
                return;
            }
        };
        // Kimliği ilk açılışta oluştur veya doğrula.
        let _ = store.load_or_create_key();
        match store.load_rooms() {
            Ok(rooms) => self.saved_rooms = rooms,
            Err(e) => self.status_line = format!("Kayıtlı odalar okunamadı: {e}"),
        }
        let warnings = store.warnings();
        if !warnings.is_empty() {
            self.status_line = warnings.join(" ");
        }
    }

    fn reopen_saved_room(&mut self, topic: [u8; 32]) {
        let Some(node) = self.ensure_node() else {
            return;
        };
        match self.rt.block_on(node.reopen_room(topic)).and_then(|t| {
            let enc = t.encode()?;
            Ok((t, enc))
        }) {
            Ok((t, enc)) => {
                self.my_offer_ticket = enc;
                self.my_answer_ticket.clear();
                self.phase = RoomPhase::Inside;
                self.active_room = t.room_name.clone();
                self.room_name = t.room_name.clone();
                self.is_owner = true;
                self.owner_id = t.owner_id;
                self.peers.clear();
                self.peer_speaking.clear();
                self.banned = self.rt.block_on(node.banned_ids());
                self.status_line = format!(
                    "'{}' odası sahip olarak yeniden açıldı. Güncel adresi içeren bileti kopyalayabilirsiniz.",
                    t.room_name
                );
            }
            Err(e) => self.status_line = format!("Oda yeniden açılamadı: {e}"),
        }
    }

    fn sync_speaking(&self) {
        if let Some(tx) = &self.speaking_tx {
            let speaking =
                self.phase != RoomPhase::Outside && self.audio_in.is_some() && self.mic_speaking;
            tx.send_if_modified(|v| {
                if *v != speaking {
                    *v = speaking;
                    true
                } else {
                    false
                }
            });
        }
    }

    fn create_room(&mut self) {
        let Some(node) = self.ensure_node() else {
            return;
        };
        let room = self.room_name.trim().to_string();
        match self.rt.block_on(node.create_room(room.clone())) {
            Ok(ticket) => match ticket.encode() {
                Ok(enc) => {
                    self.my_offer_ticket = enc;
                    self.phase = RoomPhase::Inside;
                    self.active_room = room.clone();
                    self.is_owner = true;
                    self.owner_id = node.endpoint_id().to_string();
                    self.peers.clear();
                    self.status_line =
                        format!("'{room}' odası kuruldu. Bileti kopyalayıp karşıya gönderin.");
                }
                Err(e) => self.status_line = format!("Bilet kodlama hatası: {e}"),
            },
            Err(e) => self.status_line = format!("Oda kurulamadı: {e}"),
        }
    }

    fn join_room(&mut self) {
        let raw = self.join_ticket_input.trim().to_string();
        if raw.is_empty() {
            self.status_line = "Önce Oda Biletini (p2poda1:...) yapıştırın.".into();
            return;
        }
        let ticket = match RoomTicket::decode(&raw) {
            Ok(t) => t,
            Err(e) => {
                self.status_line = format!("Geçersiz bilet: {e}");
                return;
            }
        };
        let Some(node) = self.ensure_node() else {
            return;
        };
        match self.rt.block_on(node.join_room(&ticket)) {
            Ok(answer) => {
                self.room_name = ticket.room_name.clone();
                self.active_room = ticket.room_name.clone();
                self.phase = RoomPhase::Connecting;
                self.is_owner = false;
                self.owner_id = ticket.owner_id.clone();
                self.peers.clear();
                if let Ok(enc) = answer.encode() {
                    self.my_answer_ticket = enc;
                }
                self.status_line = format!(
                    "'{}' odasına bağlanılıyor. Firewall/CGNAT varsa Yanıt Biletini karşıya gönderin.",
                    ticket.room_name
                );
            }
            Err(e) => self.status_line = format!("Katılım hatası: {e}"),
        }
    }

    fn apply_answer(&mut self) {
        let raw = self.answer_ticket_input.trim().to_string();
        let Some(node) = self.node.clone() else {
            self.status_line = "Önce bir oda oluşturun.".into();
            return;
        };
        match AnswerTicket::decode(&raw) {
            Ok(ans) => match self.rt.block_on(node.apply_answer_ticket(&ans)) {
                Ok(()) => {
                    self.answer_ticket_input.clear();
                    self.status_line =
                        "Yanıt bileti eklendi — eşzamanlı hole punch başlatıldı!".into();
                }
                Err(e) => self.status_line = format!("Yanıt bileti uygulanamadı: {e}"),
            },
            Err(e) => self.status_line = format!("Geçersiz yanıt bileti: {e}"),
        }
    }

    fn send_chat(&mut self) {
        let text = self.chat_input.trim().to_string();
        if text.is_empty() {
            return;
        }
        if let Some(node) = self.node.clone() {
            self.chat_log.push(ChatEntry {
                sender: format!("{} (sen)", self.display_name),
                text: text.clone(),
                mine: true,
            });
            self.chat_input.clear();
            self.rt.spawn(async move {
                let _ = node.send_chat(text).await;
            });
        }
    }

    fn toggle_audio(&mut self) {
        if self.audio_in.is_some() {
            self.audio_in = None;
            self.audio_rx = None;
            self.mic_rms = 0.0;
            self.mic_speaking = false;
            self.status_line = "Mikrofon kapatıldı.".into();
        } else {
            let (tx, rx) = mpsc::sync_channel(8);
            match AudioInput::start(tx, Arc::clone(&self.denoise_enabled)) {
                Ok(inp) => {
                    self.audio_in = Some(inp);
                    self.audio_rx = Some(rx);
                    if self.audio_out.is_none() {
                        self.audio_out = AudioOutput::start().ok();
                    }
                    self.status_line =
                        "Mikrofon açık (Opus 20 kbps + RNNoise gürültü engelleme + VAD).".into();
                }
                Err(e) => self.status_line = format!("Mikrofon açılamadı: {e}"),
            }
        }
        self.announce_media_state();
    }

    fn toggle_camera(&mut self) {
        if self.camera.is_some() {
            self.camera = None;
            self.camera_rx = None;
            self.textures.remove("local_cam");
            self.status_line = "Kamera kapatıldı.".into();
        } else {
            let (tx, rx) = mpsc::sync_channel(2);
            match CameraCapture::start(tx, 12) {
                Ok(cam) => {
                    self.camera = Some(cam);
                    self.camera_rx = Some(rx);
                    self.status_line = "Kamera açık (12 FPS, Simulcast).".into();
                }
                Err(e) => self.status_line = format!("Kamera açılamadı: {e}"),
            }
        }
        self.announce_media_state();
    }

    fn toggle_screen(&mut self) {
        if self.screen.is_some() {
            self.screen = None;
            self.screen_rx = None;
            self.textures.remove("local_screen");
            self.status_line = "Ekran paylaşımı durduruldu.".into();
        } else {
            let (tx, rx) = mpsc::sync_channel(2);
            match ScreenCapture::start(tx, 8) {
                Ok(scr) => {
                    self.screen = Some(scr);
                    self.screen_rx = Some(rx);
                    self.status_line = "Ekran paylaşımı açık (8 FPS).".into();
                }
                Err(e) => self.status_line = format!("Ekran paylaşılamadı: {e}"),
            }
        }
        self.announce_media_state();
    }

    fn announce_media_state(&self) {
        if let Some(node) = self.node.clone() {
            let a = self.audio_in.is_some();
            let c = self.camera.is_some() || self.test_pattern_on;
            let s = self.screen.is_some();
            self.rt.spawn(async move {
                let _ = node.announce_self(a, c, s).await;
            });
        }
    }

    fn update_texture(&mut self, ctx: &egui::Context, key: &str, frame: &VideoFrame) {
        let color_img = egui::ColorImage::from_rgba_unmultiplied(
            [frame.width as usize, frame.height as usize],
            &frame.rgba,
        );
        if let Some(tex) = self.textures.get_mut(key) {
            tex.set(color_img, egui::TextureOptions::LINEAR);
        } else {
            let tex = ctx.load_texture(key, color_img, egui::TextureOptions::LINEAR);
            self.textures.insert(key.to_string(), tex);
        }
    }

    fn broadcast_video_frame(&mut self, frame: &VideoFrame, is_screen: bool) {
        let Some(node) = self.node.clone() else {
            return;
        };
        let peer_ids: Vec<String> = self.peers.keys().cloned().collect();
        if peer_ids.is_empty() {
            return;
        }
        let layer = if peer_ids.len() > 4 && !is_screen {
            VideoLayer::Thumbnail
        } else {
            VideoLayer::Active
        };
        let encoded = if let Some(enc) = self.video_encoder.as_mut() {
            enc.encode(frame, layer, is_screen).map(|v| (v, true))
        } else {
            SimulcastJpegCodec
                .encode(frame, layer, is_screen)
                .map(|v| (v, false))
        };
        let Ok(((payload, w, h), is_h264)) = encoded else {
            return;
        };
        self.media_seq = self.media_seq.wrapping_add(1);
        let pkt = MediaPacket {
            sender_id: node.endpoint_id().to_string(),
            sender_name: self.display_name.clone(),
            kind: match (is_screen, is_h264) {
                (true, true) => MediaKind::ScreenH264(layer),
                (false, true) => MediaKind::CameraH264(layer),
                (true, false) => MediaKind::ScreenFrame(layer),
                (false, false) => MediaKind::CameraFrame(layer),
            },
            seq: self.media_seq,
            width: w,
            height: h,
            payload,
        };
        self.rt.spawn(async move {
            node.send_media_to_peers(&peer_ids, &pkt).await;
        });
    }

    fn poll_events_and_media(&mut self, ctx: &egui::Context) {
        // 1) Ağ olaylarını tüket
        let mut incoming = Vec::new();
        if let Some(rx) = &mut self.event_rx {
            while let Ok(ev) = rx.try_recv() {
                incoming.push(ev);
            }
        }
        for ev in incoming {
            match ev {
                RoomEvent::PeerConnected { peer_id, kind } => {
                    self.peers.entry(peer_id.clone()).or_insert(PeerUiInfo {
                        name: peer_id[..peer_id.len().min(10)].to_string(),
                        kind,
                        audio_on: false,
                        camera_on: false,
                        screen_on: false,
                    });
                    self.status_line = format!("Yeni katılımcı bağlandı ({}).", kind.label());
                }
                RoomEvent::PeerDisconnected { peer_id } => {
                    self.peer_speaking.remove(&peer_id);
                    self.peers.remove(&peer_id);
                    self.textures.remove(&format!("peer_{peer_id}"));
                }
                RoomEvent::PeerAnnounced {
                    peer_id,
                    peer_name,
                    audio_on,
                    camera_on,
                    screen_on,
                    kind,
                } => {
                    self.peers.insert(
                        peer_id,
                        PeerUiInfo {
                            name: peer_name,
                            kind,
                            audio_on,
                            camera_on,
                            screen_on,
                        },
                    );
                }
                RoomEvent::ChatReceived {
                    sender_name, text, ..
                } => {
                    self.chat_log.push(ChatEntry {
                        sender: sender_name,
                        text,
                        mine: false,
                    });
                }
                RoomEvent::FileOffered(offer) => {
                    self.file_offers.push(offer);
                }
                RoomEvent::FileDownloaded {
                    saved_path, bytes, ..
                } => {
                    self.status_line = format!(
                        "Dosya indirildi ve BLAKE3 doğrulandı: {} ({bytes} byte)",
                        saved_path.display()
                    );
                }
                RoomEvent::MediaReceived(pkt) => match pkt.kind {
                    MediaKind::AudioOpus => {
                        if self.audio_out.is_none() {
                            self.audio_out = AudioOutput::start().ok();
                        }
                        if let Some(out) = &self.audio_out {
                            out.push_opus(&pkt.payload);
                        }
                    }
                    MediaKind::AudioAdpcm => {
                        if self.audio_out.is_none() {
                            self.audio_out = AudioOutput::start().ok();
                        }
                        if let Some(out) = &self.audio_out {
                            out.push_adpcm(&pkt.payload);
                        }
                    }
                    MediaKind::CameraH264(_) | MediaKind::ScreenH264(_) => {
                        if !self.peer_decoders.contains_key(&pkt.sender_id) {
                            if let Ok(dec) = AdaptiveH264Codec::new() {
                                self.peer_decoders.insert(pkt.sender_id.clone(), dec);
                            }
                        }
                        if let Some(dec) = self.peer_decoders.get_mut(&pkt.sender_id) {
                            if let Ok(Some(frame)) = dec.decode(&pkt.payload) {
                                let key = format!("peer_{}", pkt.sender_id);
                                self.update_texture(ctx, &key, &frame);
                            }
                        }
                    }
                    MediaKind::CameraFrame(_) | MediaKind::ScreenFrame(_) => {
                        let mut codec = SimulcastJpegCodec;
                        if let Ok(Some(frame)) = codec.decode(&pkt.payload) {
                            let key = format!("peer_{}", pkt.sender_id);
                            self.update_texture(ctx, &key, &frame);
                        }
                    }
                },
                RoomEvent::SpeakingChanged { peer_id, speaking } => {
                    if self.peer_speaking.len() < 100 || self.peer_speaking.contains_key(&peer_id) {
                        self.peer_speaking.insert(peer_id, speaking);
                    }
                }
                RoomEvent::SystemNotice(msg) => {
                    self.status_line = msg;
                }
                RoomEvent::Kicked => {
                    self.phase = RoomPhase::Outside;
                    self.peers.clear();
                    self.status_line =
                        "Oda sahibi sizi odadan attı. Yeni biletle tekrar katılabilirsiniz.".into();
                }
                RoomEvent::Banned => {
                    self.phase = RoomPhase::Outside;
                    self.peers.clear();
                    self.status_line = "Oda sahibi sizi banladı.".into();
                }
                RoomEvent::BanListChanged => {
                    if let Some(node) = self.node.clone() {
                        self.banned = self.rt.block_on(node.banned_ids());
                    }
                }
            }
        }

        // 2) Mikrofon VAD karelerini gönder
        let mut audio_frames = Vec::new();
        if let Some(rx) = &self.audio_rx {
            while let Ok(f) = rx.try_recv() {
                audio_frames.push(f);
            }
        }
        for af in audio_frames {
            self.mic_rms = af.rms;
            self.mic_speaking = af.speaking;
            if af.speaking && !af.payload.is_empty() {
                if let Some(node) = self.node.clone() {
                    let peer_ids: Vec<String> = self.peers.keys().cloned().collect();
                    if !peer_ids.is_empty() {
                        self.media_seq = self.media_seq.wrapping_add(1);
                        let pkt = MediaPacket {
                            sender_id: node.endpoint_id().to_string(),
                            sender_name: self.display_name.clone(),
                            kind: MediaKind::AudioOpus,
                            seq: self.media_seq,
                            width: 0,
                            height: 0,
                            payload: af.payload,
                        };
                        self.rt.spawn(async move {
                            node.send_media_to_peers(&peer_ids, &pkt).await;
                        });
                    }
                }
            }
        }

        // 3) Kamera karesi
        let mut latest_cam = None;
        if let Some(rx) = &self.camera_rx {
            while let Ok(f) = rx.try_recv() {
                latest_cam = Some(f);
            }
        }
        if let Some(frame) = latest_cam {
            self.update_texture(ctx, "local_cam", &frame);
            self.broadcast_video_frame(&frame, false);
        }

        // 4) Ekran paylaşımı karesi
        let mut latest_scr = None;
        if let Some(rx) = &self.screen_rx {
            while let Ok(f) = rx.try_recv() {
                latest_scr = Some(f);
            }
        }
        if let Some(frame) = latest_scr {
            self.update_texture(ctx, "local_screen", &frame);
            self.broadcast_video_frame(&frame, true);
        }

        // 5) Donanımsız test deseni (isteğe bağlı)
        if self.test_pattern_on && self.last_pattern_tick.elapsed() >= Duration::from_millis(250) {
            self.last_pattern_tick = Instant::now();
            let frame = generate_test_pattern(320, 180, self.media_seq);
            self.update_texture(ctx, "local_cam", &frame);
            self.broadcast_video_frame(&frame, false);
        }
    }
}

impl eframe::App for P2pOdaApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(topic) =
            ctx.data_mut(|d| d.remove_temp::<[u8; 32]>(egui::Id::new("reopen_room")))
        {
            if self.phase == RoomPhase::Outside {
                self.reopen_saved_room(topic);
            }
        }
        // Odalardan çıkılınca listeyi tazelemek için önceki durumu izle.
        let was_outside = ctx
            .data(|d| d.get_temp::<bool>(egui::Id::new("was_outside")))
            .unwrap_or(false);
        self.poll_events_and_media(ctx);

        // Düşük CPU: aktif medya varsa ~20 FPS, boşta 4 FPS yenile
        self.sync_speaking();
        let refresh = if self.camera.is_some()
            || self.screen.is_some()
            || self.audio_in.is_some()
            || self.test_pattern_on
            || !self.peers.is_empty()
        {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(250)
        };
        ctx.request_repaint_after(refresh);

        // Koyu tema ve okunur yazı boyutu
        let mut style = (*ctx.style()).clone();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        ctx.set_style(style);
        ctx.set_visuals(egui::Visuals::dark());

        if self.phase == RoomPhase::Connecting && !self.peers.is_empty() {
            self.phase = RoomPhase::Inside;
        }
        if let Some(node) = self.node.clone() {
            if self.phase != RoomPhase::Outside && !self.rt.block_on(node.in_room()) {
                self.phase = RoomPhase::Outside;
                self.peers.clear();
            }
            if self.phase != RoomPhase::Outside {
                self.is_owner = self.rt.block_on(node.is_owner());
                self.banned = self.rt.block_on(node.banned_ids());
            }
        }

        if self.phase == RoomPhase::Outside && !self.peer_speaking.is_empty() {
            self.peer_speaking.clear();
        }
        let outside = self.phase == RoomPhase::Outside;
        if outside && !was_outside {
            self.refresh_saved_rooms();
        }
        ctx.data_mut(|d| d.insert_temp(egui::Id::new("was_outside"), outside));

        self.draw_status_bar(ctx);
        self.draw_media_bar(ctx);
        self.draw_participants(ctx);
        self.draw_chat(ctx);
        self.draw_center(ctx);
    }
}

impl P2pOdaApp {
    fn badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
        egui::Frame::new()
            .fill(color.gamma_multiply(0.25))
            .stroke(egui::Stroke::new(1.0, color))
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(8, 3))
            .show(ui, |ui| {
                ui.label(egui::RichText::new(text).color(color).strong());
            });
    }

    fn leave_room_ui(&mut self) {
        if let Some(node) = self.node.clone() {
            self.rt.block_on(node.leave_room());
        }
        self.phase = RoomPhase::Outside;
        self.peers.clear();
        self.banned.clear();
        self.my_offer_ticket.clear();
        self.my_answer_ticket.clear();
        self.chat_log.clear();
        self.file_offers.clear();
        self.is_owner = false;
        self.status_line = "Odadan çıktınız.".into();
    }

    fn draw_status_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("status_bar")
            .exact_height(52.0)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.heading("p2p-oda");
                    ui.separator();
                    match self.phase {
                        RoomPhase::Outside => {
                            Self::badge(ui, "Odada değil", egui::Color32::from_rgb(160, 160, 170));
                        }
                        RoomPhase::Connecting => {
                            Self::badge(ui, "Bağlanıyor", egui::Color32::from_rgb(240, 180, 60));
                            ui.label(egui::RichText::new(&self.active_room).strong().size(18.0));
                        }
                        RoomPhase::Inside => {
                            Self::badge(ui, "Odada", egui::Color32::from_rgb(70, 200, 120));
                            ui.label(egui::RichText::new(&self.active_room).strong().size(18.0));
                            if self.is_owner {
                                Self::badge(ui, "Sahip", egui::Color32::from_rgb(240, 200, 80));
                            }
                        }
                    }
                    if self.phase != RoomPhase::Outside {
                        let kind = self
                            .peers
                            .values()
                            .next()
                            .map(|p| p.kind.label().to_string())
                            .unwrap_or_else(|| "Bekleniyor".into());
                        Self::badge(ui, &kind, egui::Color32::from_rgb(90, 170, 240));
                        ui.label(format!("{} kişi", self.peers.len() + 1));
                        if !self.my_offer_ticket.is_empty() && ui.button("Bileti kopyala").clicked()
                        {
                            ctx.copy_text(self.my_offer_ticket.clone());
                            self.status_line = "Oda bileti panoya kopyalandı.".into();
                        }
                        if !self.my_answer_ticket.is_empty()
                            && ui.button("Yanıt biletini kopyala").clicked()
                        {
                            ctx.copy_text(self.my_answer_ticket.clone());
                            self.status_line = "Yanıt bileti panoya kopyalandı.".into();
                        }
                        if ui.button("Odadan çık").clicked() {
                            self.leave_room_ui();
                        }
                    }
                });
            });
    }

    fn draw_media_bar(&mut self, ctx: &egui::Context) {
        if self.phase == RoomPhase::Outside {
            return;
        }
        egui::TopBottomPanel::bottom("media_controls").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut denoise = self.denoise_enabled.load(Ordering::Relaxed);
                if ui
                    .checkbox(&mut denoise, "Gürültü Engelleme (RNNoise)")
                    .changed()
                {
                    self.denoise_enabled.store(denoise, Ordering::Relaxed);
                }
                let mic_lbl = if self.audio_in.is_some() {
                    "Mikrofonu Kapat"
                } else {
                    "Mikrofonu Aç"
                };
                if ui.button(mic_lbl).clicked() {
                    self.toggle_audio();
                }
                let cam_lbl = if self.camera.is_some() {
                    "Kamerayı Kapat"
                } else {
                    "Kamerayı Aç"
                };
                if ui.button(cam_lbl).clicked() {
                    self.toggle_camera();
                }
                let scr_lbl = if self.screen.is_some() {
                    "Ekranı Durdur"
                } else {
                    "Ekran Paylaş"
                };
                if ui.button(scr_lbl).clicked() {
                    self.toggle_screen();
                }
                if ui
                    .selectable_label(self.test_pattern_on, "Test Deseni")
                    .clicked()
                {
                    self.test_pattern_on = !self.test_pattern_on;
                    if !self.test_pattern_on {
                        self.textures.remove("local_cam");
                    }
                    self.announce_media_state();
                }
                ui.separator();
                let vad_text = if self.mic_speaking {
                    "Konuşuyor"
                } else {
                    "Sessiz"
                };
                ui.add(
                    egui::ProgressBar::new((self.mic_rms * 5.0).clamp(0.0, 1.0))
                        .desired_width(130.0)
                        .text(vad_text),
                );
                ui.separator();
                ui.label(egui::RichText::new(&self.status_line).small().italics());
            });
        });
    }

    fn draw_participants(&mut self, ctx: &egui::Context) {
        if self.phase == RoomPhase::Outside {
            return;
        }
        let mut action: Option<(String, u8)> = None;
        egui::SidePanel::left("peers_panel")
            .min_width(230.0)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.heading(format!("Katılımcılar ({}/50)", self.peers.len() + 1));
                ui.separator();
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let me_owner = self.is_owner;
                        ui.strong(format!("{} (sen)", self.display_name));
                        if me_owner {
                            ui.label(egui::RichText::new("Sahip").color(egui::Color32::from_rgb(240, 200, 80)).small());
                        }
                    });
                    ui.small(if self.mic_speaking { "Konuşuyor" } else { "Sessiz" });
                    ui.small(format!(
                        "Mik: {}   Kam: {}   Ekran: {}",
                        if self.audio_in.is_some() { "açık" } else { "kapalı" },
                        if self.camera.is_some() { "açık" } else { "kapalı" },
                        if self.screen.is_some() { "açık" } else { "kapalı" },
                    ));
                });
                let owner_id = self.owner_id.clone();
                let can_moderate = self.is_owner;
                let mut rows: Vec<(String, String, String, bool, bool, bool, bool)> = self
                    .peers
                    .iter()
                    .map(|(id, p)| {
                        (
                            id.clone(),
                            p.name.clone(),
                            p.kind.label().to_string(),
                            p.audio_on,
                            p.camera_on,
                            p.screen_on,
                            id == &owner_id,
                        )
                    })
                    .collect();
                rows.sort_by(|a, b| a.1.cmp(&b.1));
                for (pid, name, kind, audio, camera, screen, is_owner_peer) in rows {
                    let peer_is_speaking = audio
                        && self.peer_speaking.get(&pid).copied().unwrap_or(false);
                    let resp = egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.strong(&name);
                            if is_owner_peer {
                                ui.label(
                                    egui::RichText::new("Sahip")
                                        .color(egui::Color32::from_rgb(240, 200, 80))
                                        .small(),
                                );
                            }
                        });
                        ui.label(
                            egui::RichText::new(kind)
                                .small()
                                .color(egui::Color32::from_rgb(120, 200, 150)),
                        );
                        if peer_is_speaking {
                            ui.label(
                                egui::RichText::new("Konuşuyor")
                                    .small()
                                    .strong()
                                    .color(egui::Color32::from_rgb(70, 220, 120)),
                            );
                        } else {
                            ui.small("Sessiz");
                        }
                        ui.small(format!(
                            "Mik: {}   Kam: {}   Ekran: {}",
                            if audio { "açık" } else { "kapalı" },
                            if camera { "açık" } else { "kapalı" },
                            if screen { "açık" } else { "kapalı" },
                        ));
                    });
                    if can_moderate && !is_owner_peer {
                        resp.response.context_menu(|ui| {
                            if ui.button("Odadan at").clicked() {
                                action = Some((pid.clone(), 1));
                                ui.close_menu();
                            }
                            if ui.button("Banla (süresiz)").clicked() {
                                action = Some((pid.clone(), 2));
                                ui.close_menu();
                            }
                        });
                    }
                }

                if can_moderate {
                    ui.separator();
                    if ui.button("Banlılar").clicked() {
                        self.show_bans = !self.show_bans;
                    }
                    if self.show_bans {
                        if self.banned.is_empty() {
                            ui.small("Banlı kullanıcı yok.");
                        }
                        let bans = self.banned.clone();
                        for id in bans {
                            ui.horizontal(|ui| {
                                ui.small(format!("{}…", &id[..id.len().min(10)]));
                                if ui.small_button("Banı kaldır").clicked() {
                                    action = Some((id.clone(), 3));
                                }
                            });
                        }
                    }
                    if ui.button("Oda şifresini yenile").clicked() {
                        action = Some((String::new(), 4));
                    }
                    if !self.banned.is_empty() {
                        ui.small("Banlı kişi elle yeni kimlik üretirse girebilir. Bunu önlemek için oda şifresini yenileyin.");
                    }
                }

                ui.separator();
                ui.collapsing("Bağlantı ayrıntıları", |ui| {
                    ui.label("Yanıt bileti (hole punch):");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.answer_ticket_input)
                            .hint_text("p2poda-ans1:...")
                            .desired_width(190.0),
                    );
                    if ui.button("Yanıtı ekle").clicked() {
                        self.apply_answer();
                    }
                    for line in &self.discovered_summary {
                        ui.small(line);
                    }
                    ui.small(format!(
                        "Video en fazla {MAX_ACTIVE_VIDEO}, ekran en fazla {MAX_ACTIVE_SCREEN}"
                    ));
                });
            });

        if let Some((target, kind)) = action {
            if let Some(node) = self.node.clone() {
                let result = match kind {
                    1 => self.rt.block_on(node.kick_peer(&target)),
                    2 => self.rt.block_on(node.ban_peer(&target)),
                    3 => self.rt.block_on(node.unban_peer(&target)),
                    _ => match self.rt.block_on(node.rotate_room_secret()) {
                        Ok(ticket) => match ticket.encode() {
                            Ok(enc) => {
                                self.my_offer_ticket = enc;
                                Ok(())
                            }
                            Err(e) => Err(e),
                        },
                        Err(e) => Err(e),
                    },
                };
                self.status_line = match result {
                    Ok(()) => match kind {
                        1 => "Kullanıcı odadan atıldı.".into(),
                        2 => "Kullanıcı banlandı.".into(),
                        3 => "Ban kaldırıldı.".into(),
                        _ => "Oda şifresi yenilendi. Yeni bileti kopyalayıp paylaşın.".into(),
                    },
                    Err(e) => format!("İşlem başarısız: {e}"),
                };
                self.banned = self.rt.block_on(node.banned_ids());
            }
        }
    }

    fn draw_chat(&mut self, ctx: &egui::Context) {
        if self.phase == RoomPhase::Outside {
            return;
        }
        egui::SidePanel::right("chat_panel")
            .min_width(280.0)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.heading("Yazışma");
                egui::ScrollArea::vertical()
                    .max_height(280.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for entry in &self.chat_log {
                            let fill = if entry.mine {
                                egui::Color32::from_rgb(36, 78, 120)
                            } else {
                                egui::Color32::from_rgb(48, 52, 62)
                            };
                            ui.with_layout(
                                if entry.mine {
                                    egui::Layout::right_to_left(egui::Align::TOP)
                                } else {
                                    egui::Layout::left_to_right(egui::Align::TOP)
                                },
                                |ui| {
                                    egui::Frame::new()
                                        .fill(fill)
                                        .corner_radius(10.0)
                                        .inner_margin(egui::Margin::symmetric(10, 6))
                                        .show(ui, |ui| {
                                            ui.vertical(|ui| {
                                                ui.small(
                                                    egui::RichText::new(&entry.sender).strong(),
                                                );
                                                ui.label(&entry.text);
                                            });
                                        });
                                },
                            );
                            ui.add_space(4.0);
                        }
                    });
                ui.horizontal(|ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.chat_input)
                            .hint_text("Mesaj yazın...")
                            .desired_width(180.0),
                    );
                    if (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        || ui.button("Gönder").clicked()
                    {
                        self.send_chat();
                    }
                });

                ui.separator();
                ui.heading("Dosyalar");
                if ui.button("Dosya Paylaş...").clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_file() {
                        if let Some(node) = self.node.clone() {
                            match self.rt.block_on(node.share_file(&path)) {
                                Ok(o) => {
                                    self.status_line =
                                        format!("Paylaşıldı: {} ({} bayt)", o.name, o.size);
                                }
                                Err(e) => self.status_line = format!("Paylaşım hatası: {e}"),
                            }
                        }
                    }
                }
                let offers_snapshot = self.file_offers.clone();
                for offer in offers_snapshot {
                    ui.horizontal(|ui| {
                        ui.small(format!("{} ({} B)", offer.name, offer.size));
                        if ui.small_button("İndir").clicked() {
                            if let Some(dest) = rfd::FileDialog::new()
                                .set_file_name(safe_file_name(&offer.name))
                                .save_file()
                            {
                                if let Some(node) = self.node.clone() {
                                    let offer_name = offer.name.clone();
                                    self.rt.spawn(async move {
                                        let _ = node.download_file(&offer, &dest).await;
                                    });
                                    self.status_line = format!("İndiriliyor: {offer_name}...");
                                }
                            }
                        }
                    });
                }
            });
    }

    fn draw_center(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.phase == RoomPhase::Outside {
                ui.vertical_centered(|ui| {
                    ui.add_space(40.0);
                    ui.heading("Bir odaya girin");
                    ui.label("Odada değilsiniz. Yeni oda kurun veya size gönderilen biletle katılın.");
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.label("Görünen ad");
                        ui.add(egui::TextEdit::singleline(&mut self.display_name).desired_width(180.0));
                    });
                    ui.add_space(12.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_max_width(460.0);
                        ui.strong("Oda kur");
                        ui.horizontal(|ui| {
                            ui.label("Oda adı");
                            ui.add(egui::TextEdit::singleline(&mut self.room_name).desired_width(200.0));
                        });
                        ui.checkbox(&mut self.enable_stun, "STUN (dış IP)");
                        ui.checkbox(&mut self.enable_upnp, "UPnP");
                        if ui.button("Oda kur").clicked() {
                            self.create_room();
                        }
                    });
                    ui.add_space(12.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_max_width(460.0);
                        ui.strong("Bilet ile katıl");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.join_ticket_input)
                                .hint_text("p2poda1:... yapıştırın")
                                .desired_width(400.0),
                        );
                        if ui.button("Katıl").clicked() {
                            self.join_room();
                        }
                    });
                    if !self.saved_rooms.is_empty() {
                        ui.add_space(12.0);
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.set_max_width(460.0);
                            ui.strong("Son odalar");
                            egui::ScrollArea::vertical()
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    for room in &self.saved_rooms {
                                        ui.horizontal(|ui| {
                                            ui.label(&room.room_name);
                                            ui.small(format!("Sahip · {} banlı", room.banned.len()));
                                            if ui.small_button("Yeniden aç").clicked() {
                                                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("reopen_room"), room.topic_bytes));
                                            }
                                        });
                                    }
                                });
                        });
                    }
                    ui.add_space(12.0);
                    ui.label(egui::RichText::new(&self.status_line).italics());
                });
                return;
            }

            if self.phase == RoomPhase::Connecting {
                ui.vertical_centered(|ui| {
                    ui.add_space(20.0);
                    ui.heading(format!("{} odasına bağlanılıyor", self.active_room));
                    ui.label("Firewall veya CGNAT varsa yanıt biletini oda sahibine gönderin.");
                    if !self.my_answer_ticket.is_empty() && ui.button("Yanıt biletini kopyala").clicked() {
                        ctx.copy_text(self.my_answer_ticket.clone());
                    }
                });
            }

            if self.textures.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label("Kamera veya ekran yayını yok.\nAlttan mikrofon, kamera veya ekran paylaşımını açabilirsiniz.");
                });
            } else {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let mut keys: Vec<String> = self.textures.keys().cloned().collect();
                        keys.sort();
                        for key in keys {
                            if let Some(tex) = self.textures.get(&key) {
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.vertical(|ui| {
                                        let label = if key == "local_cam" {
                                            "Siz".to_string()
                                        } else if key == "local_screen" {
                                            "Ekranınız".to_string()
                                        } else {
                                            key.trim_start_matches("peer_").chars().take(10).collect()
                                        };
                                        ui.small(label);
                                        ui.image((tex.id(), egui::vec2(320.0, 180.0)));
                                    });
                                });
                            }
                        }
                    });
                });
            }
        });
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 720.0])
            .with_title("p2p-oda — Sunucusuz P2P Görüşme"),
        ..Default::default()
    };
    eframe::run_native(
        "p2p-oda",
        options,
        Box::new(|_cc| Ok(Box::new(P2pOdaApp::new()))),
    )
}
