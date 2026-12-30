---
name: build-windows
description: Windows x86_64 .exe cross-compile ve GitHub Actions derleme yönergesi
---

# Windows (.exe) Derleme Skill'i

## Yöntem 1: macOS'tan Cross-Compile (MinGW)
1. Hedefi ve bağlayıcıyı kur:
   ```bash
   rustup target add x86_64-pc-windows-gnu
   brew install mingw-w64
   ```
2. `p2p-oda-cli` (ağ çekirdeği) veya tam uygulamayı derle:
   ```bash
   cargo build --release --target x86_64-pc-windows-gnu --bin p2p-oda-cli
   cargo build --release --target x86_64-pc-windows-gnu --bin p2p-oda
   ```
   Not: Bazı Windows medya crate'leri (`nokhwa` Media Foundation / `xcap` DXGI) MSVC hedefi isteyebilir; o durumda Yöntem 2 (GitHub Actions `windows-latest`) kullanılır.

## Yöntem 2: GitHub Actions (Önerilen Tam .exe)
- `.github/workflows/release.yml` dosyası `windows-latest` üzerinde `x86_64-pc-windows-msvc` ile tam `p2p-oda.exe` üretir.
