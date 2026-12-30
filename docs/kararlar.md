# Mimari ve Teknoloji Kararları

## 1. P2P Ağ Katmanı: `iroh` (Relay Kapalı) vs `libp2p` vs `webrtc-rs` vs `quinn`

**Seçim:** `iroh 1.7.0` + `iroh-gossip 0.103.0` — **`RelayMode::Disabled` ve n0 DNS/pkarr kapalı** (yalnızca doğrudan peer-to-peer QUIC).

| Kriter | `iroh` (Relay Kapalı) | `quinn` (Ham QUIC) | `libp2p` | `webrtc-rs` |
|---|---|---|---|---|
| Sunucusuz çalışma | Evet (`RelayMode::Disabled`) | Evet | Evet | Sinyalleşme sunucusu gerekir |
| 50 kişi oda keşfi | Hazır `iroh-gossip` (HyParView+PlumTree) | Sıfırdan yazılmalı | Gossipsub var ama ağır | Yok |
| Ed25519 TLS kimlik | Dahili (`EndpointId`) | Elle sertifika yönetimi | Var | DTLS karmaşık |
| Doğrudan adres / IPv6 | `MemoryLookup` ile tam kontrol | Tam kontrol | Orta | ICE karmaşık |
| Kod/RAM verimliliği | Yüksek | Çok yüksek | Düşük (ağır) | Düşük (ağır) |

**Neden `iroh` (Relay Kapalı)?**
Altında zaten `quinn` (QUIC) çalışır; buna ek olarak Ed25519 tabanlı sıfır-sertifika şifreleme, ALPN protokol yönlendiricisi (`Router`) ve 50 kişiye ölçeklenen `iroh-gossip` katmanını bedava verir. `RelayMode::Disabled` ve boş adres keşfi (`Endpoint::empty_builder()`) kullanarak **n0 relay sunucularına ve n0 DNS sunucularına hiçbir istek atılmaz**.

## 2. Sunucusuz Bağlantı Stratejisi (Özellikle TR–NL Ev İnternetleri)

Türk ISS'lerinde (TTNET, Superonline, TurkNet vb.) IPv4 tarafında CGNAT yaygındır. Hiçbir kendi/ücretli sunucu veya relay olmadan bağlantı sırası şöyledir:

1. **IPv6 Öncelikli (Birincil)**: Çoğu ev internetinde global IPv6 vardır ve NAT yoktur. Yerel ağ arayüzlerindeki global IPv6 adresleri biletin en başına konur. İki taraf birbirinin biletini girip eşzamanlı bağlantı denediğinde (simultaneous open) ev router'larının durumlu IPv6 güvenlik duvarları doğrudan açılır.
2. **UPnP / NAT-PMP / PCP Port Yönlendirme**: Ev router'ında destekleniyorsa UDP port haritası açılır ve dış IPv4:port bilete eklenir.
3. **İsteğe Bağlı Halka Açık STUN (Varsayılan Açık, Kapatılabilir)**:
   - `stun.l.google.com:19302` ve `stun.cloudflare.com:3478` gibi herkese açık, ücretsiz, kurulumsuz STUN sunucularına yalnızca 20 byte'lık RFC 5389 UDP sorgusu atılarak kendi dış IPv4:port bilgimiz öğrenilir.
   - **Trafik asla STUN üzerinden akmaz.** Yalnızca dış IP öğrenme yardımcısıdır. Arayüzden veya `--no-stun` ile tek tıkla kapatılabilir.
4. **İki Yönlü Bilet (Offer / Answer) + LAN Keşfi**:
   - Sinyalleşme sunucusu yoktur. Oda kurucu A biletini (Offer) kopyalayıp B'ye gönderir.
   - B bağlanmaya çalışır; A doğrudan erişilebilirse (IPv6 / UPnP / LAN) bağlantı hemen kurulur.
   - İki taraf da firewall/NAT arkasındaysa B kendi kısa **Yanıt Biletini (Answer)** A'ya geri gönderir; A bunu yapıştırdığında iki taraf aynı anda birbirine QUIC paketi atarak **UDP Hole Punch** yapar.
   - Aynı Wi-Fi/LAN içindeki cihazlar UDP yerel keşif (broadcast) ile birbirini otomatik bulur.
5. **Peer Üzerinden Aktarma (Backend'siz Aktarıcı)**:
   - --ÖNEMLİ-- İki taraf da katı simetrik NAT veya IPv6'sız CGNAT arkasındaysa doğrudan bağlantı ağ fiziği gereği başarısız olabilir. Bu durumda odadaki erişilebilir bir başka peer (ör. global IPv6 veya UPnP'li üçüncü kişi) diğerleri için şifreli aktarıcı (forwarder) görevi görür. Bu bir sunucu değildir; yalnızca odadaki normal bir katılımcıdır.

## 3. Arayüz (UI): `egui` / `eframe` vs Tauri 2 vs Slint

**Seçim:** `egui` + `eframe` (saf Rust).
- **Tauri 2** sistem WebView'ı (WebKit/WebView2) yüzünden boşta bile 100–250 MB RAM yer ve Node.js toolchain gerektirir.
- **Slint** ayrı bir `.slint` DSL dili ekler.
- **`egui`/`eframe`** %100 Rust'tır, ~25–45 MB RAM ile çalışır, kamera/ekran karelerini doğrudan bellekten GPU dokusuna çizer ve Hüseyin'in saf Rust öğrenmesine tam uygundur.

## 4. Medya ve Codec Kararları
- **Ses**: `cpal` (macOS CoreAudio, Windows WASAPI) + enerji tabanlı VAD (sessizlikte paket göndermez) + `AudioCodec` trait'i. Varsayılan olarak sıfır C bağımlılıklı, ultra düşük CPU'lu **16 kHz Mono IMA-ADPCM (~64 kbps)** kullanılır (cross-compile sorunsuz). İleride Opus aynı trait arkasından eklenebilir.
- **Kamera**: `nokhwa` (macOS AVFoundation, Windows Media Foundation) + testler için sahte desen üreteci (`MockVideoSource`).
- **Ekran Paylaşımı**: `xcap` (macOS ScreenCaptureKit/CoreGraphics, Windows DXGI).
- **Video Kodlama**: `VideoCodec` trait'i arkasında iki katmanlı (Simulcast) kodlama: `Thumbnail` (160x90, ~3 fps) ve `Active` (640x360, ~15 fps / ekran 1280x720). Düşük CPU ve kolay cross-compile için önce saf Rust JPEG (`image` crate) katmanı; donanım hızlandırma (macOS VideoToolbox / Windows Media Foundation) ve `openh264` aynı trait'e takılabilir olarak tasarlandı.
