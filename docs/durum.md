# p2p-oda İlerleme Günlüğü

- **Kurulum**: macOS Apple Silicon üzerine `rustup` ile Rust 1.101.0 kuruldu, `x86_64-pc-windows-gnu` hedefi eklendi.
- **İskelet & Kurallar**: `~/projeler/p2p-oda` oluşturuldu, `git init` yapıldı, `.cursor/rules`, `.cursor/skills`, `AGENTS.md`, `README.md` ve `docs/` dokümanları hazırlandı. (Not: `~/projeler` altında `caveman` ve `ponytail` klasörleri bulunamadığı için proje için standart `.cursor/rules` + `.cursor/skills` + `AGENTS.md` yapısı kuruldu.)
- **Aşama a, b ve f (Çekirdek — `p2p-oda-core`)**:
  - `iroh 1.7.0` + `iroh-gossip 0.103.0` üzerinde `RelayMode::Disabled` ve sıfır n0 DNS ile tamamen sunucusuz P2P düğüm kuruldu.
  - Adres keşif sırası: Global IPv6 > UPnP IGD > İsteğe bağlı halka açık STUN (RFC 5389) > LAN.
  - İki yönlü bilet (`p2poda1:` Offer ve `p2poda-ans1:` Answer) ile hole punch desteği eklendi.
  - Doğrudan QUIC (`/p2p-oda/file/1`) ile BLAKE3 doğrulamalı dosya aktarımı tamamlandı.
  - 50 kişilik `RoomRouter` (max 4 aktif video, 1 ekran, abonelik + Peer Forwarder ağacı) eklendi.
  - `cargo test -p p2p-oda-core`: **6/6 test geçti** (gerçek 2-peer sunucusuz bağlantı + yazışma + dosya aktarımı dahil).

- **Aşama c, d, e (Medya — `p2p-oda-media`)**:
  - `cpal 0.18` ile mikrofon/hoparlör motoru + RMS tabanlı VAD (sessizlikte 0 paket) + 4:1 sıkıştırmalı saf Rust 16 kHz IMA-ADPCM (~65 kbps) ses codec'i yazıldı.
  - `nokhwa 0.10` ile canlı kamera yakalayıcı (`CameraCapture`), `xcap 0.11` ile ekran yakalayıcı (`ScreenCapture`) ve iki katmanlı Simulcast (`Thumbnail` 160x90 + `Active` 640x360/1280x720) video codec'i yazıldı.
  - `cargo test -p p2p-oda-media`: **3/3 test geçti**.

- **Aşama a–f (Uygulama — `p2p-oda` GUI + `p2p-oda-cli` CLI)**:
  - `egui`/`eframe 0.31` ile saf Rust masaüstü arayüzü yazıldı: Oda Oluştur, Biletle Katıl, İki Yönlü Hole Punch (Answer), STUN/UPnP aç-kapa, Katılımcı listesinde bağlantı türü rozeti (`IPv6 Doğrudan`, `UPnP`, `LAN`, `Hole Punch`, `Peer Üzerinden`), yazışma, BLAKE3 dosya paylaşımı/indirme, Mikrofon+VAD seviye çubuğu, Kamera, Ekran Paylaşımı ve donanımsız Test Deseni.
  - İki ayrı process ile canlı CLI testi yapıldı: Hüseyin'in Mac'inde global IPv6 (`2a00:1d35:...`) otomatik keşfedildi, iki process sunucusuz **IPv6 Doğrudan** bağlanıp yazıştı.

- **Aşama g (Paketleme — macOS `.app` ve Windows `.exe` taslağı)**:
  - `cargo build --release --bin p2p-oda --bin p2p-oda-cli` başarıyla tamamlandı (`p2p-oda`: 16 MB, `p2p-oda-cli`: 11 MB).
  - `scripts/bundle-mac.sh` ile Apple Silicon `dist/p2p-oda.app` (16 MB) üretildi; `Info.plist` içine Kamera, Mikrofon, Ekran Kaydı ve Yerel Ağ izin açıklamaları eklendi.
  - Windows `.exe` (`x86_64-pc-windows-msvc`) ve macOS `.app` üretimi için `.github/workflows/release.yml` GitHub Actions iş akışı eklendi (`x86_64-pc-windows-gnu` hedefi rustup'a eklendi; lokal cross-compile için `brew install mingw-w64` gerekir, tam MSVC Windows `.exe` için GitHub Actions önerilir).

- **Medya Yükseltmesi (Opus + RNNoise + OpenH264)**:
  - Ses: `opus2 0.4` (`bundled`+`static` resmi Xiph `libopus`) ile 48 kHz mono, 20 kbps, 20 ms, DTX+FEC'e geçildi (`ImaAdpcmCodec` yedek olarak korundu).
  - Gürültü Engelleme: `nnnoiseless 0.5.2` (saf Rust RNNoise, 48 kHz / 480 örnek) eklendi; VAD temizlenmiş sinyal üzerinde çalışır, UI'da canlı aç/kapa eklendi (varsayılan açık).
  - Video: `openh264 0.9.10` (Cisco BSD H.264) ile Simulcast (`Thumbnail` 160x90 ~45 kbps, `Active` 640x360 ~350 kbps / ekran 1280x720 ~600 kbps) ve her peer için ayrı çözücü eklendi.
  - `cargo test --workspace`: **12/12 test geçti**.

- **Donanım video (macOS VideoToolbox):** `videotoolbox 0.23` ile H.264 donanım kodlayıcı + çözücü eklendi, `AdaptiveH264Codec` ile `VideoCodec` trait'ine bağlandı (hata/Windows -> openh264). Çapraz uyumluluk iki yönde test edildi. Release ölçümde kodlama CPU'su ~10 kat düştü.

- **Güvenlik taraması:** Oda sırrı el sıkışması, gossip şifreleme, dosya adı temizliği, UPnP kaldırma/yenileme eklendi. Ayrıntı `docs/guvenlik.md`.

- **Arayüz ve moderasyon:** Durum çubuğu, giriş ekranı, katılımcı paneli, sahip imzalı kick/ban/unban ve oda şifresi yenileme eklendi.

- **Kalıcı kimlik:** Kimlik anahtarı ve kurulan odalar uygulama veri klasöründe saklanıyor; **Son odalar** ile sahip odayı yeniden açabiliyor. Diğer katılımcıların gerçek konuşma durumu gösteriliyor.
