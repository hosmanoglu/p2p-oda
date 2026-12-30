# p2p-oda

Tamamen sunucusuz (backend'siz), Rust ile yazılmış, düşük kaynak tüketimli P2P masaüstü görüşme uygulaması.

## Özellikler
- **Sıfır Sunucu**: Kendi sunucumuz veya üçüncü parti relay sunucusu yok. Doğrudan client-to-client QUIC bağlantısı.
- **Akıllı Bağlantı Sırası (TR–NL Ev İnterneti Uyumlu)**:
  1. **IPv6 Doğrudan** (NAT yok, eşzamanlı bağlantı ile router firewall geçişi)
  2. **UPnP / NAT-PMP Port Yönlendirme**
  3. **İsteğe Bağlı Halka Açık STUN** (yalnızca kendi dış IPv4:port bilgisini öğrenmek için; trafik STUN'dan akmaz, ayarlardan kapatılabilir)
  4. **İki Yönlü Oda Bileti (Offer / Answer)** ile eşzamanlı UDP hole punch + **Yerel Ağ (LAN) Keşfi**
  5. **Peer Üzerinden Aktarma**: Odadaki erişilebilir bir katılımcı diğerleri için aktarıcı olabilir.
- **Oda İçi Özellikler**: Yazışma, BLAKE3 doğrulamalı dosya aktarımı, VAD destekli ses, kamera, ekran paylaşımı ve 50 kişiye kadar ölçeklenebilir yönlendirme.
- **Hedef Platformlar**: macOS Apple Silicon (`.app`) ve Windows (`.exe`).

## Hızlı Başlangıç

```bash
source "$HOME/.cargo/env"

# Masaüstü arayüzü
cargo run --release --bin p2p-oda

# Komut satırı (CLI) ile hızlı test
cargo run --bin p2p-oda-cli -- create --name "Huseyin" --room "deneme"
cargo run --bin p2p-oda-cli -- join --name "Arkadas" --ticket "<BILET>"
```

## Dokümantasyon
- `docs/kararlar.md` — Teknoloji ve mimari kararlar
- `docs/mimari.md` — 50 kişi ölçekleme ve bağlantı mimarisi
- `docs/rust-ogrenme.md` — Proje boyunca kullanılan Rust kavramları (Türkçe)
- `docs/test-plani.md` — Otomatik ve manuel test adımları (TR–NL testi dahil)
- `docs/durum.md` — Aşama aşama ilerleme günlüğü
