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
