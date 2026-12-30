# p2p-oda — Geliştirme Kılavuzu

Bu repo, Rust ile yazılmış tamamen sunucusuz (backend'siz) P2P masaüstü görüşme uygulamasıdır.

## Temel İlkeler
- **Sıfır Sunucu**: Kendi sunucumuz, n0 public relay veya ücretli/ücretsiz relay kullanılmaz. Yalnızca doğrudan client-to-client bağlantılar (IPv6 öncelikli, UPnP/NAT-PMP, isteğe bağlı halka açık STUN ile dış IP tespiti, iki yönlü bilet ile hole punch, LAN keşfi ve odadaki erişilebilir peer üzerinden aktarma).
- **Düşük Kaynak**: Az CPU ve RAM tüketimi önceliklidir. Gereksiz bellek kopyasından kaçın, `Bytes` ve `Arc` kullan.
- **Öğretici Yaklaşım**: Hüseyin Rust öğreniyor. Her önemli adımda kullanılan Rust kavramını 2-3 cümleyle Türkçe olarak `docs/rust-ogrenme.md` dosyasına ekle.
- **Güvenlik**: `.env*` dosyalarını asla okuma veya ekleme (yalnızca `.env.example` serbest).
- **Git**: Asla `git push` yapma. `main` dalında temiz lokal commit'ler at, feature branch açma.

## Workspace Yapısı
- `crates/core` (`p2p_oda_core`): P2P ağ, oda bileti, IPv6/UPnP/STUN/LAN keşfi, gossip yazışma/durum, dosya aktarımı, 50-kişi yönlendirici.
- `crates/media` (`p2p_oda_media`): Ses (`cpal` + VAD + ADPCM), kamera (`nokhwa`), ekran paylaşımı (`xcap`), simulcast video katmanları.
- `crates/app` (`p2p_oda_app`): `egui`/`eframe` masaüstü arayüzü (`p2p-oda`) ve test/komut satırı aracı (`p2p-oda-cli`).

## Kural ve Skill Dosyaları
- `.cursor/rules/`: Rust kod stili, performans, commit/test ve Rust öğretme kuralları.
- `.cursor/skills/`: `build-mac` ve `build-windows` derleme yönergeleri.
