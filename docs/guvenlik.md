# Güvenlik

p2p-oda sunucusuzdur. Her katılımcı kendi bilgisayarında bir UDP/QUIC portu açar. Bu belge, o port yüzünden bilgisayara yetkisiz erişim olup olmayacağını ve alınan önlemleri anlatır.

## Tehdit modeli

Saldırgan şunları yapabilir:

- Açık UDP/QUIC portunu internetten veya aynı yerel ağdan bulup bağlanmayı denemek.
- Bileti olmadan odaya girmek, sohbet, dosya veya medya göndermek.
- Dosya adıyla indirme klasörünün dışına yazdırmak (`../`, `C:\\`, `..\\`, NUL).
- Bozuk STUN, gossip veya medya paketiyle uygulamayı çökertmek ya da belleği şişirmek.
- UPnP ile router'da gereksiz port açtırmak.
- Bileti ele geçirip içindeki adresleri ve oda sırrını öğrenmek.

Saldırganın hedefi uygulama protokolüdür. İşletim sistemi, sürücü veya fiziksel erişim bu modelin dışındadır.

## Alınan önlemler

### Odaya yetkisiz katılım

- Oda bileti ve yanıt bileti 32 baytlık rastgele **oda sırrı** taşır. Sırrı olmayan bilet reddedilir.
- Ayrı bir protokol (`/p2p-oda/auth/1`) ile karşılıklı el sıkışma yapılır. Sır ağda gönderilmez; BLAKE3 anahtarlı MAC ile bilindiği kanıtlanır. Nonce'lar tekrar oynatmayı engeller. Karşılaştırma sabit zamanlıdır.
- Dosya (`/p2p-oda/file/1`) ve medya (`/p2p-oda/media/1`) bağlantıları, el sıkışmayı geçmemiş peer için hemen kapatılır.
- Gossip (`iroh-gossip` ALPN) bağlantısı da aynı yetkiyi bekler; 5 saniye içinde kanıt yoksa kapatılır.
- Gossip içeriği oda sırrıyla şifrelenir ve MAC ile korunur. Sırrı bilmeyen biri mesajı okuyamaz veya değiştiremez.
- Medya paketindeki `sender_id`, bağlantının doğrulanmış kimliğiyle aynı değilse paket atılır.
- Yanıt bileti, odanın sırrıyla aynı değilse uygulanmaz.

### Dosya aktarımı

- Gelen dosya adından yalnızca güvenli taban ad kalır. `../`, mutlak yol, `C:\\`, `..\\` ve NUL etkisizleşir. Windows ayrılmış adlarının önüne `_` eklenir.
- İndirme, kullanıcının **İndir** düğmesi veya CLI `/dl` komutu olmadan başlamaz. Otomatik indirme yoktur.
- Var olan dosyanın üzerine yazılmaz; `ad (1).uzantı` kullanılır.
- Dosya üst sınırı 2 GiB, yanıt başlığı üst sınırı 16 KiB. İlan edilenden fazla bayt gelirse veya BLAKE3 tutmazsa yarım dosya silinir.

### Keşif ve STUN

- LAN keşif portu 45789 yalnızca dışarı UDP yayın gönderir. Bu portta dinleyici yoktur; gelen paket ayrıştırılmaz.
- STUN yanıtı en fazla 512 baytlık tampona alınır, uzunluk alanları sınır kontrolünden geçer. Yanıt yalnızca sorgulanan STUN sunucusundan kabul edilir.
- Bilet metni 16 KiB, peer sayısı 50, adres sayısı 32 ile sınırlıdır.

### Gossip ve medya

- Gossip mesaj üst sınırı 64 KiB.
- Medya paketi üst sınırı 2 MiB. Bağlantı başına saniyede 200 paketten fazlası atılır.
- Sohbet 4000 karakterle kısaltılır.
- Opus, openh264, JPEG ve VideoToolbox çözücüleri bozuk girdide hata döndürür; testlerde çökme olmadığı doğrulandı. Çözülen kare 1920x1920 ile sınırlandı. VideoToolbox piksel dönüşümünde satır/düzlem sınırları kontrol edilir.

### UPnP

- Yalnızca kendi UDP portumuz eşlenir. TCP veya başka bir port açılmaz.
- `add_port` başarısızsa eşleme yok sayılır ve dış adres kullanılmaz.
- Kira süresi 1800 saniyedir ve uygulama açıkken yarısında yenilenir.
- `shutdown` ve `Drop` eşlemeyi `remove_port` ile kaldırır. Uygulama çökerse eşleme en geç 30 dakikada kendiliğinden silinir.

## Bilet gizliliği

Bilet; görünen ad, endpoint kimliği, yerel ağ IP'leri, varsa genel IPv6, UPnP veya STUN ile öğrenilen dış IPv4:port ve **oda sırrını** içerir.

--ÖNEMLİ-- Bileti alan kişi odaya girebilir ve içindeki IP adreslerini görür. Bileti yalnızca güvendiğiniz kişiye, özel bir kanaldan gönderin. Herkese açık yerde paylaşmayın.

## Güvenlik duvarı (ilk çalıştırma)

Windows ve macOS, uygulama ilk kez ağ dinlemeye başladığında izin sorabilir.

- **Windows:** "Windows Defender Güvenlik Duvarı, bu uygulamanın bazı özelliklerini engelledi" penceresinde **İzin ver** deyin. Özel ağ yeterlidir; genel ağda izin vermek portu daha geniş açar ama yetkisiz peer yine oda sırrı olmadan içeri giremez.
- **macOS:** Gelen bağlantılar için izin istenirse izin verin. Yerel ağ izni, aynı Wi-Fi'daki keşif için gerekebilir.

İzin verilmezse karşı taraf size bağlanamayabilir. Bu, güvenlik açığı değil, işletim sisteminin engelidir.

## cargo audit

`cargo audit` çalıştırıldı. 5 bilinen açık raporlandı: `quick-xml 0.30`, `zbus 4.4`, `zvariant 4.2`. Bunlar Linux erişilebilirlik yığını (`accesskit_unix` / AT-SPI) üzerinden gelir ve macOS ile Windows hedeflerinde derlemeye girmez.

`atty 0.2.14` (bakımsız / unsound) `nnnoiseless`ın komut satırı özelliğinden geliyordu. `nnnoiseless` için `default-features = false` yapılarak bu bağımlılık kaldırıldı.

## Kalan riskler

--ÖNEMLİ-- Oda sırrını bilen herkes (bileti alan kişi) oda üyesidir. Üye, sohbette başka bir görünen ad yazabilir; üye kimliği görünen ada değil, bağlantı kimliğine dayanır ama arayüz adı doğrulamaz.

--ÖNEMLİ-- QUIC taşıması şifrelidir, ancak uçtan uca kimlik oda sırrına dayanır. Bilet sızarsa sızan kişi odaya katılabilir. Sızıntıdan sonra yeni oda kurup yeni bilet üretin.

--ÖNEMLİ-- Yetkisiz biri porta bağlanıp el sıkışmayı deneyerek kaynak tüketebilir (hizmeti yavaşlatma). Bağlantı kapatılır ama tamamen engellenmez.

--ÖNEMLİ-- İndirilen dosya kullanıcının seçtiği yere yazılır. Dosyayı açmadan önce göndereni tanıyın; uygulama dosya içeriğini antivirüs gibi taramaz.

--ÖNEMLİ-- Medya ve dosya içeriği oda üyeleri arasında QUIC ile gider. Üye, aldığı görüntüyü veya dosyayı kaydedebilir.

--ÖNEMLİ-- Linux'ta eframe'in erişilebilirlik bağımlılıklarındaki `quick-xml` / `zbus` açıkları vardır. Hedef platformlar Windows ve macOS olduğu için bu derlemelere girmez; Linux dağıtımı yapılırsa yeniden bakılmalıdır.


## Moderasyon tehdit modeli

- Sahip olmayan biri kick/ban mesajı üretirse imza sahip anahtarıyla tutmaz ve karar yok sayılır.
- Eski bir ban kaldırma veya ban mesajının tekrar oynatılması sürüm numarasıyla reddedilir.
- Banlı kimlik, oda sırrını bilse bile el sıkışmada reddedilir ve açık bağlantısı kapatılır.

Sahip anahtarı artık diskte kalıcı olarak saklanır. Sahip, uygulamayı yeniden açıp **Son odalar** listesinden odayı açınca sahipliğini ve ban listesini korur.

--ÖNEMLİ-- Ban, kalıcı uç nokta kimliğine bağlıdır; banlı kişi uygulamayı yeniden başlatınca aynı kimlik kalır ve ban sürer. Ancak banlı kişi uygulamayı elle sıfırlayarak veya veri dosyalarını değiştirerek yeni kimlik üretebilir. Bu durumda sahip **Oda şifresini yenile** seçeneğini kullanmalı ve yeni bileti yalnızca güvendiği kişilere vermelidir. Yenileme sırasında çevrimdışı olan üyenin yeni biletle katılması gerekir.

--ÖNEMLİ-- Kick kalıcı değildir. Atılan kişi aynı biletle yeniden girebilir. Kalıcı engel için ban gerekir.


## Kalıcı kimlik ve yerel dosyalar

- Arayüzün kimlik anahtarı `identity.key`, kurulan odalar `rooms.json` dosyasında saklanır.
  - macOS: `~/Library/Application Support/p2p-oda/`
  - Windows: `%APPDATA%\p2p-oda\`
  - CLI aynı klasörün `cli` alt klasörünü kullanır.
- Unix'te dosya izinleri 0600, klasör izni 0700'dür. Windows'ta dosyalar kullanıcı profilinin erişim izinlerine bağlıdır.
- `rooms.json`; oda adı, oda sırrı, sahip anahtarı, ban listesi ve moderasyon sürümünü içerir. Bozuk dosyalar silinmez, `.bak` (veya `.bak.1`, ...) adıyla korunur; yedekler de gizli bilgi içerebilir.

--ÖNEMLİ-- Anahtar ve oda dosyaları yerel diskte şifrelenmeden durur. Bu dosyaları okuyabilen biri (aynı kullanıcı hesabındaki kötü amaçlı yazılım, çalınan veya yedeklenen bilgisayar) sizin kimliğinizle bağlanabilir, sahibi olduğunuz odalarda kullanıcı atabilir veya banlayabilir ve oda sırrıyla odaya girebilir. Disk şifrelemesini (FileVault / BitLocker) açık tutun. Dosyalar çalındıysa yeni kimlik ve yeni oda oluşturup katılımcılara haber verin.

--ÖNEMLİ-- `identity.key` kaybolursa veya bozulursa yeni kimlik üretilir. Eski odalar yeni kimlikle sahip olarak açılamaz. Eski dosya yedekte kaldıysa geri yüklenebilir.
