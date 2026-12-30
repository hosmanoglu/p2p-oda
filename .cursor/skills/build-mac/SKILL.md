---
name: build-mac
description: macOS Apple Silicon (M serisi) release derlemesi ve .app paketi oluşturma
---

# macOS (.app) Derleme Skill'i

## Gereksinimler
- Apple Silicon Mac (`aarch64-apple-darwin`)
- Xcode Command Line Tools ve Rust (`rustup`)

## Adımlar
1. Release derle:
   ```bash
   source "$HOME/.cargo/env"
   cargo build --release --bin p2p-oda
   ```
2. `.app` paketini oluştur:
   ```bash
   ./scripts/bundle-mac.sh
   ```
3. Çıktı: `dist/p2p-oda.app` (içinde `Info.plist` kamera, mikrofon ve ekran kaydı izin açıklamaları ile birlikte).

## Önemli Not
--ÖNEMLİ-- İlk çalıştırmada macOS; Mikrofon, Kamera ve Ekran Kaydı için izin penceresi açar. İzin verilmezse Sistem Ayarları > Gizlilik ve Güvenlik altından açılmalıdır.
