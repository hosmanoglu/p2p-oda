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
use p2p_oda_media::video::{AdaptiveH264Codec, SimulcastJpegCodec, VideoCodec, VideoFrame, generate_test_pattern};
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
        match self.rt.block_on(RoomNode::start(cfg)) {
            Ok(n) => {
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

    fn create_room(&mut self) {
        let Some(node) = self.ensure_node() else {
            return;
        };
        let room = self.room_name.trim().to_string();
        match self.rt.block_on(node.create_room(room.clone())) {
            Ok(ticket) => match ticket.encode() {
                Ok(enc) => {
                    self.my_offer_ticket = enc;
                    self.status_line = format!("'{room}' odası kuruldu. Bileti kopyalayıp karşıya gönderin.");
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
                    self.status_line = "Yanıt bileti eklendi — eşzamanlı hole punch başlatıldı!".into();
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
                sender: format!("{} (Ben)", self.display_name),
                text: text.clone(),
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
                    self.status_line = "Mikrofon açık (Opus 20 kbps + RNNoise gürültü engelleme + VAD).".into();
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
            SimulcastJpegCodec.encode(frame, layer, is_screen).map(|v| (v, false))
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
                RoomEvent::SystemNotice(msg) => {
                    self.status_line = msg;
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
        self.poll_events_and_media(ctx);

        // Düşük CPU: aktif medya varsa ~20 FPS, boşta 4 FPS yenile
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

        // ÜST PANEL: Bağlantı ve Biletler
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.heading("p2p-oda");
                ui.separator();
                ui.label("Ad:");
                ui.add(egui::TextEdit::singleline(&mut self.display_name).desired_width(100.0));
                ui.label("Oda:");
                ui.add(egui::TextEdit::singleline(&mut self.room_name).desired_width(110.0));
                ui.checkbox(&mut self.enable_stun, "STUN (Dış IP)");
                ui.checkbox(&mut self.enable_upnp, "UPnP");

                if ui.button("Oda Oluştur").clicked() {
                    self.create_room();
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.label("Oda Bileti:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.join_ticket_input)
                        .hint_text("p2poda1:... yapıştırın")
                        .desired_width(260.0),
                );
                if ui.button("Biletle Katıl").clicked() {
                    self.join_room();
                }

                if !self.my_offer_ticket.is_empty() && ui.button("Oda Biletini Kopyala").clicked() {
                    ctx.copy_text(self.my_offer_ticket.clone());
                    self.status_line = "Oda bileti (Offer) panoya kopyalandı!".into();
                }
                if !self.my_answer_ticket.is_empty()
                    && ui.button("Yanıt Biletini Kopyala").clicked()
                {
                    ctx.copy_text(self.my_answer_ticket.clone());
                    self.status_line = "Yanıt bileti (Answer) panoya kopyalandı!".into();
                }
            });

            if self.node.is_some() {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Hole Punch (Yanıt Bileti):");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.answer_ticket_input)
                            .hint_text("p2poda-ans1:... (firewall/CGNAT varsa)")
                            .desired_width(260.0),
                    );
                    if ui.button("Yanıt Ekle & Bağlan").clicked() {
                        self.apply_answer();
                    }
                });
            }

            ui.label(egui::RichText::new(&self.status_line).small().italics());
        });

        // SOL PANEL: Katılımcılar ve Adresler
        egui::SidePanel::left("peers_panel")
            .min_width(210.0)
            .show(ctx, |ui| {
                ui.heading(format!("Katılımcılar ({}/50)", self.peers.len() + 1));
                ui.label(format!("• {} (Ben)", self.display_name));
                for (pid, p) in &self.peers {
                    ui.group(|ui| {
                        ui.strong(&p.name);
                        ui.label(
                            egui::RichText::new(p.kind.label())
                                .small()
                                .color(egui::Color32::LIGHT_GREEN),
                        );
                        ui.small(format!(
                            "Ses:{}  Kam:{}  Ekr:{}",
                            if p.audio_on { "Açık" } else { "-" },
                            if p.camera_on { "Açık" } else { "-" },
                            if p.screen_on { "Açık" } else { "-" }
                        ));
                        let _ = pid;
                    });
                }

                ui.separator();
                ui.small(format!(
                    "50-Kişi Limiti: Video max {MAX_ACTIVE_VIDEO}, Ekran max {MAX_ACTIVE_SCREEN}"
                ));
                if !self.discovered_summary.is_empty() {
                    ui.separator();
                    ui.strong("Kendi Adreslerim:");
                    for line in &self.discovered_summary {
                        ui.small(line);
                    }
                }
            });

        // SAĞ PANEL: Yazışma ve Dosya Aktarımı
        egui::SidePanel::right("chat_panel")
            .min_width(270.0)
            .show(ctx, |ui| {
                ui.heading("Yazışma");
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for entry in &self.chat_log {
                            ui.label(format!("{}: {}", entry.sender, entry.text));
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
                ui.heading("Dosya Aktarımı (BLAKE3)");
                if ui.button("Dosya Paylaş...").clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_file() {
                        if let Some(node) = self.node.clone() {
                            match self.rt.block_on(node.share_file(&path)) {
                                Ok(o) => {
                                    self.status_line = format!("Paylaşıldı: {} ({} byte)", o.name, o.size);
                                }
                                Err(e) => self.status_line = format!("Paylaşım hatası: {e}"),
                            }
                        } else {
                            self.status_line = "Önce bir odaya katılın.".into();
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

        // ALT PANEL: Medya Kontrolleri
        egui::TopBottomPanel::bottom("media_controls").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut denoise = self.denoise_enabled.load(Ordering::Relaxed);
                if ui.checkbox(&mut denoise, "Gürültü Engelleme (RNNoise)").changed() {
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
                    "KONUŞUYOR (VAD)"
                } else {
                    "Sessiz"
                };
                ui.add(
                    egui::ProgressBar::new((self.mic_rms * 5.0).clamp(0.0, 1.0))
                        .desired_width(130.0)
                        .text(vad_text),
                );
            });
        });

        // ORTA PANEL: Canlı Video / Ekran Izgarası
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.textures.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label("Aktif kamera veya ekran yayını yok.
Aşağıdan Kamera, Ekran Paylaş veya Test Deseni açabilirsiniz.");
                });
            } else {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (key, tex) in &self.textures {
                            ui.group(|ui| {
                                ui.vertical(|ui| {
                                    ui.small(key);
                                    ui.image((tex.id(), egui::vec2(320.0, 180.0)));
                                });
                            });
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
