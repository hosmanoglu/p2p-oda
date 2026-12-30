# p2p-oda — Geliştirme Kılavuzu

Rust ile yazılmış, tamamen sunucusuz (backend'siz) P2P masaüstü görüşme uygulaması.

## Temel İlkeler
- **Sıfır Sunucu**: Kendi sunucumuz, n0 public relay veya üçüncü parti relay yok. Öncelik: Global IPv6 -> UPnP -> isteğe bağlı halka açık STUN (yalnızca dış IP tespiti) -> iki yönlü Offer/Answer bilet ile hole punch -> LAN keşfi -> Peer üzerinden aktarma.
- **Medya**: Ses `opus2` (statik gömülü `libopus`, 48 kHz mono, 20 kbps, 20 ms, DTX+FEC) + `nnnoiseless` (RNNoise gürültü engelleme) + VAD; Video `openh264` (Cisco BSD H.264 Simulcast); Kamera `nokhwa`; Ekran `xcap`.
- **Minimal Kod & Token Ekonomisi**: `zucder`, `caveman` ve `ponytail` ilkeleri `.cursor/rules/` ve `.cursor/skills/` altında uygulanır.
- **Öğretici Yaklaşım**: Yeni Rust kavramları 2–3 cümle Türkçe ile `docs/rust-ogrenme.md`'ye eklenir.
- **Güvenlik & Git**: `.env*` yasak (yalnızca `.env.example`), `git push` yasak, yalnızca `main`'de lokal commit.

## Workspace
- `crates/core` (`p2p_oda_core`): Sunucusuz P2P ağ (`iroh` RelayMode::Disabled + `iroh-gossip`), bilet, IPv6/UPnP/STUN/LAN keşfi, BLAKE3 dosya aktarımı, 50-kişi yönlendirici.
- `crates/media` (`p2p_oda_media`): `cpal` + `nnnoiseless` + `opus2` ses, `nokhwa` kamera, `xcap` ekran, `openh264` Simulcast video.
- `crates/app` (`p2p_oda_app`): `egui`/`eframe` masaüstü arayüzü (`p2p-oda`) ve CLI (`p2p-oda-cli`).
