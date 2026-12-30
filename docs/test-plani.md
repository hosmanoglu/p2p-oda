# Test Planı (Otomatik + Manuel + TR–NL)

## 1. Otomatik Testler (CI / Lokal)
```bash
source "$HOME/.cargo/env"
cargo test --workspace
```
Kapsam:
- Oda bileti oluşturma/çözme (Offer & Answer) ve adres öncelik sıralaması (IPv6 > UPnP > STUN > LAN)
- RFC 5389 STUN paket kodlama/çözme testi
- Aynı makinede iki gerçek `iroh` (RelayMode::Disabled) düğümünün biletle bağlanıp yazışması
- BLAKE3 doğrulamalı doğrudan QUIC dosya aktarımı testi
- Ses VAD + IMA-ADPCM kodlama/çözme döngü testi
- Video Simulcast (`Thumbnail` / `Active`) kodlama/çözme testi
- 50 kişilik `RoomRouter` abonelik ve Peer Forwarder ağaç bölüşüm testi

## 2. Manuel Donanım Testleri (macOS / Windows)
1. `cargo run --release --bin p2p-oda` ile uygulamayı açın.
2. **Mikrofon**: "Ses Aç" butonuna basın, macOS izin penceresini onaylayın, konuştuğunuzda VAD (Konuşuyor) göstergesinin yeşil yandığını görün.
3. **Kamera**: "Kamera Aç" butonuna basın, macOS izin penceresini onaylayın, kendi önizlemenizin göründüğünü doğrulayın.
4. **Ekran Paylaşımı**: "Ekran Paylaş" butonuna basın, macOS Ekran Kaydı iznini verin (gerekirse uygulamayı yeniden başlatın), ekran önizlemesinin aktığını doğrulayın.

5. **Güvenlik duvarı (Windows):** İlk açılışta Windows Defender Güvenlik Duvarı izin sorarsa **İzin ver** deyin. İzin verilmezse karşı taraf bağlanamayabilir. Ayrıntı: `docs/guvenlik.md`.
6. **Güvenlik duvarı (macOS):** Gelen bağlantı izni sorulursa izin verin.

## 3. Türkiye – Hollanda (TR–NL) Ev İnterneti Testi

### Adım 0: İki Tarafta IPv6 Kontrolü
Her iki bilgisayarda (TR ve NL) terminalden kontrol edin:
- **macOS**:
  ```bash
  curl -6 -m 5 https://ifconfig.me && echo ""
  ifconfig | grep "inet6 " | grep -v fe80 | grep -v "::1"
  ```
- **Windows (PowerShell)**:
  ```powershell
  curl.exe -6 -m 5 https://ifconfig.me
  ipconfig | findstr IPv6
  ```
Eğer iki tarafta da `2001:...` veya `2a02:...` gibi bir adres çıkıyorsa **global IPv6 vardır** ve CGNAT'a takılmadan en yüksek başarıyla doğrudan bağlanacaktır.

### Adım 1: Oda Oluşturma (Türkiye — A)
1. `p2p-oda` uygulamasını açın, adınızı yazın, STUN seçeneğinin açık olduğundan emin olun.
2. **"Oda Oluştur"** butonuna basın.
3. Arayüzde kendi keşfedilen adreslerinizi görün (IPv6 / UPnP / STUN).
4. **"Oda Biletini Kopyala (Offer)"** butonuna basıp kodu Hollanda'daki arkadaşınıza (WhatsApp/Telegram vb.) gönderin.

### Adım 2: Odaya Katılma (Hollanda — B)
1. Arkadaşınız `p2p-oda` uygulamasında **"Biletle Katıl"** alanına A'nın biletini yapıştırıp **"Katıl"**a basar.
2. Eğer A'nın IPv6 veya UPnP portu açıksa birkaç saniye içinde bağlantı kurulur (durum: `IPv6 Doğrudan` veya `UPnP / Doğrudan IPv4`).

### Adım 3: İki Yönlü Hole Punch (Firewall / CGNAT Durumu)
1. Eğer 5 saniye içinde bağlantı kurulmazsa, B'nin ekranında otomatik üretilen **"Yanıt Biletini Kopyala (Answer)"** kodunu B, A'ya geri gönderir.
2. A, bu yanıt kodunu **"Yanıt Bileti Ekle (Hole Punch)"** kutusuna yapıştırıp **"Bağlan"**a basar.
3. İki taraf aynı anda birbirine QUIC/UDP paketleri göndererek router firewall'larını deler (durum: `IPv6 Doğrudan` veya `Hole Punch (STUN)`).

### Adım 4: Doğrulama Kontrol Listesi
- [ ] Yazışma mesajları iki yönde gidip geliyor
- [ ] Küçük bir dosya (ör. 1–5 MB) aktarımı BLAKE3 doğrulamasıyla tamamlanıyor
- [ ] Ses açıkken konuşma net duyuluyor, susunca VAD paketleri kesiyor
- [ ] Kamera görüntüsü karşıda görünüyor
- [ ] Ekran paylaşımı karşıda görünüyor
- [ ] Bağlantı türü rozeti (IPv6 / UPnP / Hole Punch / Peer Üzerinden) doğru gösteriliyor

### Not: İki Taraf da IPv6'sız ve Simetrik CGNAT Arkasındaysa
Doğrudan bağlantı fiziksel olarak kurulamaz. Bu durumda IPv6'lı veya UPnP'li üçüncü bir arkadaş odaya katıldığında, uygulama o kişiyi otomatik olarak **Peer Aktarıcı (Forwarder)** olarak kullanır.


## 4. Moderasyon (kick / ban / unban) manuel adımları

1. A bilgisayarında oda kurun. Üst çubukta "Odada" rozeti, oda adı ve "Sahip" rozeti görünmeli.
2. B biletle katılsın. İki tarafta soldaki katılımcı panelinde diğer kişi görünmeli; kendi adınızın yanında "(sen)" yazmalı.
3. A, B'nin adına sağ tıklasın: "Odadan at" ve "Banla (süresiz)" görünmeli. B'de bu menü görünmemeli.
4. A "Odadan at" seçsin. B giriş ekranına dönmeli. B aynı biletle tekrar katılabilmeli.
5. A, B'yi "Banla (süresiz)" ile banlasın. B odadan düşmeli. B aynı biletle tekrar girmeyi denesin; girememeli.
6. A "Banlılar" listesinden "Banı kaldır" seçsin. B aynı biletle tekrar katılabilmeli.
7. B uygulamayı yeniden başlatsın; banın sürdüğünü doğrulayın. Ardından A **Oda şifresini yenile** desin. Ban kalktığında bile eski biletle giriş başarısız olmalı, yeni biletle başarılı olmalı.


## 5. Kalıcı kimlik ve konuşma göstergesi

1. A bir oda kursun, B'yi banlasın. İki tarafta da uygulamayı kapatıp açın.
2. A giriş ekranındaki **Son odalar** listesinden odayı **Yeniden aç** ile açsın. A hâlâ sahip olmalı ve B **Banlılar** listesinde kalmalı.
3. B, A'nın yeni kopyaladığı biletle katılmayı denesin; ban nedeniyle girememeli.
4. C katılsın ve mikrofona konuşsun. A'nın katılımcı panelinde C'nin yanında yeşil **Konuşuyor** yazmalı; C susunca veya mikrofonu kapatınca **Sessiz** olmalı.
5. macOS'ta `ls -l ~/Library/Application\ Support/p2p-oda` çıktısında dosya izinleri `-rw-------` olmalı.
