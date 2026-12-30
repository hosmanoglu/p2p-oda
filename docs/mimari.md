# 50 Kişilik Sunucusuz P2P Oda Mimarisi

## Neden Tam Mesh Çöker?
50 kişinin herkesle doğrudan video paylaştığı tam mesh'te kişi başı 49 upload + 49 download akışı gerekir (~50 Mbps+ upload ve aşırı CPU). Bu yüzden `p2p-oda` trafiği 4 ayrı düzleme böler:

## 1. Kontrol ve Yazışma Düzlemi (`iroh-gossip`)
- **Protokol**: HyParView + PlumTree tabanlı yayılım ağacı.
- **Ölçek**: 50 kişide her peer yalnızca ~5-7 komşuya bağlı kalır; mesajlar O(log N) adımda tüm odaya yayılır.
- **Taşınanlar**: Yazışma mesajları, katılımcı varlık/kalp atışı (`Presence`), doğrudan adres duyuruları (`PeerAnnounce`), dosya ilanları (`FileOffer`), aktif konuşan ve aktif video/ekran ilanları.

## 2. Dosya Aktarım Düzlemi (Doğrudan QUIC `/p2p-oda/file/1`)
- Dosya içeriği gossip'ten geçmez (ağı boğmamak için).
- Gönderen, dosya adını, boyutunu, BLAKE3 özetini ve kendi `EndpointId`'sini gossip'le ilan eder.
- İndirmek isteyen peer, gönderene (veya dosyayı indirmiş başka bir peer'a) doğrudan QUIC akışı açıp 64 KB'lık parçalarla çeker ve BLAKE3 ile doğrular.

## 3. Ses Düzlemi (VAD + Aktif Konuşan Geçidi, `/p2p-oda/media/1`)
- Her katılımcıda enerji tabanlı **VAD (Voice Activity Detection)** çalışır.
- 50 kişilik odada aynı anda genelde yalnızca 1–3 kişi konuşur; sessiz kullanıcılar sıfır ses paketi gönderir.
- 16 kHz mono IMA-ADPCM (~64 kbps) ile 3 eşzamanlı konuşmacı toplam < 200 kbps indirir.

## 4. Video ve Ekran Düzlemi (Abonelik + Simulcast + Peer Forwarder)
- **Aktif Yayın Sınırı**: Aynı anda en fazla **4 aktif kamera** + **1 ekran paylaşımı** tam katmanda yayınlanır.
- **Abonelik (Subscription)**: İzleyici, hangi yayıncıdan hangi katmanı (`Thumbnail` veya `Active`) istediğini bildirir. Abonesi olmayan yayıncı boşuna kare göndermez.
- **Simulcast Katmanları**:
  - `Thumbnail`: 160x90, 2–3 FPS (~15–25 kbps) — katılımcı ızgarası için.
  - `Active`: 640x360, 12–15 FPS (kamera) veya 1280x720, 8–10 FPS (ekran) — odaklanan pencere için.
- **Peer Forwarder (Backend'siz SFU)**:
  - Bir yayıncının abone sayısı `DIRECT_FANOUT_LIMIT` (varsayılan 6) değerini aştığında, `RoomRouter` odadaki en erişilebilir/düşük gecikmeli peer'ları **Forwarder** seçer.
  - Yayıncı kareyi yalnızca 2–3 forwarder'a gönderir; her forwarder kendi alt dalındaki ~15–20 aboneye dağıtır.
  - Böylece 50 kişilik odada yayıncının upload yükü 49x yerine 3x'te kalır.
