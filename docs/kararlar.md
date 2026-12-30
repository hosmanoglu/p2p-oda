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

## 5. Medya Yükseltmeleri (Opus + RNNoise + OpenH264)

### Ses: `opus2` (statik, gömülü `libopus`) + `nnnoiseless` (RNNoise)
- **Neden `opus2` (`bundled` + `static`)?** Saf Rust `backend-mousiki` (mousiki 0.2.1) test sırasında CELT kodlayıcıda iç hata (panic) verdi; resmi Xiph `libopus` C kaynağını `cmake` ile statik gömen `opus2` (`features = ["bundled", "static"]`) seçildi. Böylece hem macOS `.app` hem Windows `.exe` harici `.dylib`/`.dll` gerektirmez.
- **Profil**: 48 kHz mono, 20 ms kare (960 örnek), **20 kbps** (16–24 kbps hedef aralığı), VoIP modu, VBR + DTX + In-band FEC.
- **Gürültü Engelleme**: Saf Rust `nnnoiseless 0.5.2` (RNNoise), 48 kHz / 480 örnek (10 ms) karelerle mikrofon yolunda çalışır; VAD her zaman gürültü bastırılmış sinyal üzerinden karar verir. Arayüzden açılıp kapatılabilir (varsayılan açık).
- **Yedek**: `ImaAdpcmCodec`, `AudioCodec` trait arkasında geriye dönük uyumluluk için korunur.

### Video: `openh264` (Cisco OpenH264, BSD)
- **Profil**: Simulcast iki katman — `Thumbnail` (160x90, ~45 kbps, 3 fps), `Active` kamera (640x360, ~350 kbps, 15 fps), `Active` ekran (1280x720, ~600 kbps, 8 fps).
- **Donanım Hızlandırma Notu**: macOS VideoToolbox ve Windows Media Foundation için güvensiz (unsafe) Objective-C/COM FFI katmanı yerine, hem macOS Apple Silicon hem Windows MSVC'de sıfır ek kurulumla derlenen BSD lisanslı Cisco `openh264 0.9.10` seçildi. `VideoCodec` trait'i sayesinde ileride VideoToolbox / Media Foundation doğrudan takılabilir.

### GitHub Actions Ücret Notu
- **Ücretsizdir**: GitHub Actions, herkese açık (public) repolarda sınırsız ücretsizdir; özel (private) repolarda da aylık 2.000 dakika ücretsiz kota vardır (bir Windows `.exe` derlemesi ~5–8 dakika sürer).

## 6. Donanım Video Kodlama: macOS VideoToolbox
- **Seçim:** `videotoolbox 0.23` (doom-fish, güvenli sarmalayıcı) + `apple-cf 0.12` (CoreMedia/CoreVideo/IOSurface). `objc2-video-toolbox` daha düşük seviyeli ham bağlama sunar; güvenli sarmalayıcı daha az `unsafe` gerektirdiği için tercih edildi.
- **Koşullu derleme:** `videotoolbox` ve `apple-cf` yalnızca `[target.'cfg(target_os = "macos")'.dependencies]` altında; `videotoolbox.rs` modülü `#[cfg(target_os = "macos")]` ile derlenir. Windows'ta bu bağımlılıklar hiç derlenmez.
- **Uyarlanabilir codec:** `AdaptiveH264Codec` macOS'ta önce VideoToolbox'ı dener; oturum açılamazsa veya kodlama/çözme hata verirse otomatik olarak `openh264`'e düşer. Windows'ta doğrudan openh264.
- **Uyumluluk:** VideoToolbox çıktısı AVCC (uzunluk önekli) gelir; ağda openh264 ile uyumlu **Annex-B** kullanılır ve her anahtar kareye SPS/PPS eklenir. Çapraz test: VT -> openh264 ve openh264 -> VT iki yönde de çözüldü.
- **Düşük gecikme:** real-time açık, kare yeniden sıralama (B-frame) kapalı, GOP openh264 ile aynı (thumbnail 15, kamera 30, ekran 24). Simulcast katmanları ve bitrate'ler değişmedi (45 / 350 / 600 kbps).
- **Bağlama notu:** `apple-cf` Swift köprüleri içerdiği için `crates/media/build.rs`, bağlayıcıya Swift uyumluluk kütüphanesi dizinini (`xcode-select -p`/usr/lib/swift/macosx) ekler.
- **Ölçüm (release, 640x360, 120 kare kodlama, işlemci zamanı):** VideoToolbox 0.033 s, openh264 0.322 s (~10 kat daha az CPU). Duvar saati 0.253 s / 0.323 s.


## Moderasyon ve oda sahipliği

- Oda sahibi, odayı kuran peer'ın uç nokta kimliğidir (Ed25519). Bu kimlik oda biletine `owner_id` olarak yazılır.
- Atma, ban ve ban kaldırma kararları sahibin gizli anahtarıyla imzalanır ve gossip ile yayılır. Her peer imzayı biletteki sahip kimliğiyle doğrular.
- Her kararda artan sürüm numarası vardır. Eski veya tekrar gelen sürüm reddedilir.
- Kick hedefi odadan çıkarır; aynı biletle tekrar girebilir. Ban, kimliği ban listesine ekler ve el sıkışmada reddeder.
- Banlı kişinin kimliği uygulama yeniden başlayınca değişmez. Elle yeni kimlik üretilmesine karşı sahip **Oda şifresini yenile** ile yeni sır üretir ve bunu yalnızca banlı olmayan yetkili üyelere doğrudan gönderir.
- Sahiplik, diskte saklanan kalıcı anahtara bağlıdır.


## Kalıcı kimlik ve konuşma durumu

- `dirs` crate'i ile bulunan uygulama veri klasöründe `identity.key` ve `rooms.json` saklanır. Sahip anahtarı, düğümün kalıcı Ed25519 kimliğidir ve oda kaydında da tutulur.
- Arayüz giriş ekranındaki **Son odalar** listesi, sahibin kurduğu odaları ban listesi ve sürümüyle yeniden açar. Portlar uygulamayı yeniden açınca değişebildiği için güncel bilet üretilir.
- CLI, arayüzle aynı bilgisayarda çakışmasın diye `cli` alt klasörünü kullanır. Aynı anda birden çok CLI için `--data-dir <klasör>` veya `--ephemeral` kullanılabilir. Testler geçici klasörler veya geçici kimlikler kullanır.
- VAD durumu değişince "Speaking"` gossip mesajı gönderilir; katılımcı panelinde gerçek konuşma durumu gösterilir.
