# Rust Öğrenme Notları (p2p-oda)

Bu dosya, `p2p-oda` projesini geliştirirken kullandığımız Rust kavramlarını kısa ve pratik Türkçe örneklerle özetler.

## 1. Cargo Workspace ve Crate
Rust'ta her kütüphane veya çalıştırılabilir programa **crate** denir. **Workspace**, birden fazla crate'i tek bir `Cargo.toml` altında toplayıp ortak bağımlılıkları ve tek bir `target/` derleme klasörünü paylaşmasını sağlar.
```toml
[workspace]
members = ["crates/core", "crates/media", "crates/app"]
```
Bu projede ağ mantığını `core`, ses/görüntüyü `media`, arayüzü `app` crate'ine ayırdık; böylece arayüz olmadan da ağ çekirdeğini test edebiliyoruz.

## 2. `Result<T, E>` ve `?` Operatörü
Rust'ta istisna (exception) yoktur; hata verebilecek her işlem `Result<Başarı, Hata>` döndürür. Satır sonundaki `?` operatörü "hata varsa fonksiyonu hemen bu hatayla sonlandır, yoksa değeri al" demektir.
```rust
let socket = UdpSocket::bind("0.0.0.0:0").await?;
```
Bu sayede hiçbir hata sessizce yutulmaz.

## 3. Ownership (Sahiplik) ve Borrowing (Ödünç Alma)
Rust'ta her değerin tek bir sahibi vardır; sahip kapsam dışına çıkınca bellek çöp toplayıcı (GC) olmadan otomatik temizlenir. Değeri taşımadan sadece okumak için `&T` (referans), değiştirmek için `&mut T` ile ödünç alırız.
```rust
pub async fn download_file(&self, offer: &FileOffer, dest_path: &Path) -> Result<u64>
```
Burada `offer` ve `dest_path` kopyalanmadan ödünç alınır; bellek ve CPU tasarrufu sağlar.

## 4. `async` / `await` ve `tokio`
Ağ ve dosya G/Ç işlemlerinde işlemciyi boşa bekletmemek için `async fn` kullanılır. `tokio` çalışma zamanı (runtime), binlerce eşzamanlı görevi (`tokio::spawn`) az sayıda işletim sistemi iş parçacığında verimli biçimde yürütür.
```rust
tokio::spawn(async move {
    while let Some(ev) = receiver.next().await { /* ... */ }
});
```

## 5. `Arc<RwLock<T>>` ve `broadcast` Kanalı
Birden fazla async görevin aynı veriyi güvenle paylaşması için `Arc` (Atomic Reference Counting — paylaşımlı sahiplik) ve `RwLock` (aynı anda çoklu okuma, tekil yazma kilidi) birlikte kullanılır. `tokio::sync::broadcast` ise ağdan gelen olayları hem CLI hem GUI'ye kopyasız haber vermek için kullanılır.

## 6. `trait` (Arayüz / Soyutlama)
Rust'ta kalıtım (inheritance) yerine **trait** kullanılır. Bir trait, farklı yapıların ortak davranış sözleşmesini tanımlar.
```rust
pub trait AudioCodec: Send + Sync {
    fn encode(&self, pcm: &[i16]) -> Vec<u8>;
    fn decode(&self, encoded: &[u8]) -> Vec<i16>;
}
```
Bu sayede bugün saf Rust `ImaAdpcmCodec` kullanırken yarın tek satır değiştirmeden Opus codec'i takabiliyoruz.

## 7. `Drop` Trait'i ve RAII (Otomatik Kaynak Temizliği)
Bir yapı kapsam dışına çıktığında Rust onun `drop(&mut self)` metodunu otomatik çağırır. `CameraCapture` ve `ScreenCapture` kapandığında arka plan iş parçacıkları ve donanım akışları sızıntı olmadan otomatik durur.

## 8. `async move` ve Sahiplik Taşınması
`tokio::spawn(async move { ... })` bloğu dışarıdaki değişkenlerin sahipliğini içine taşır (`move`). Bloğun dışında da aynı veriye (örneğin `offer.name`) ihtiyacımız varsa taşımadan önce `let offer_name = offer.name.clone();` ile küçük alanı kopyalarız.

## 9. `AtomicBool` ve `Box<T>` (Yığın Bellek)
- **`AtomicBool`**: Kilit (`Mutex`) kullanmadan iki farklı iş parçacığı (ör. UI ve mikrofon ses akışı) arasında `true`/`false` bayrağı paylaşmamızı sağlar. Arayüzdeki "Gürültü Engelleme (RNNoise)" kutusu mikrofona sıfır gecikmeyle bu şekilde haber verir.
- **`Box<T>`**: RNNoise'ın `DenoiseState` yapısı büyük bir sinir ağı durumu tutar. `Box<DenoiseState>` onu stack yerine heap'te (yığın) saklayarak stack taşmasını önler.

## 10. `unsafe`, FFI ve `#[cfg(...)]`
- **FFI (Foreign Function Interface):** Rust dışındaki (C/Objective-C) kütüphaneleri çağırmaktır. Apple'ın CoreMedia fonksiyonları (`CMSampleBufferCreateReady` gibi) `unsafe extern` olarak gelir; derleyici işaretçilerin geçerliliğini bilemez.
- **`unsafe`:** Bu bloklarda sorumluluk geliştiriciye geçer. Her `unsafe` bloğunun üstüne neden güvenli olduğunu yazan bir `// SAFETY:` yorumu koyduk (ör. bellek, CoreMedia nesnesi düşürülene kadar canlı kalır).
- **`#[cfg(target_os = "macos")]`:** Kodu yalnızca belirli platformda derler. Böylece VideoToolbox kodu Windows derlemesine hiç girmez ve Windows openh264 kullanır.


## 11. Oda sırrı, MAC ve sabit zamanlı karşılaştırma
Oda bileti rastgele 32 baytlık bir sır taşır. Bağlanan taraf bu sırrı göndermez; BLAKE3 anahtarlı MAC ile sırrı bildiğini kanıtlar. MAC'leri `==` ile karşılaştırmak, ilk farklı baytta durduğu için zamanlama sızdırabilir. Sabit zamanlı karşılaştırmada tüm baytlar XOR ile biriktirilir ve süre veriye bağlı olmaz.

## 12. Güvenilmeyen dosya adı
Karşıdan gelen dosya adı bir yol olabilir. `rsplit` ile `/` ve `\\` ayraçlarından sonraki son parça alınır; böylece `../` ve `C:\\` etkisiz kalır. `Path` birleştirmeden önce bu temizlik yapılmazsa dosya indirme klasörünün dışına yazılabilir.


## 13. Ed25519 imza ve sahiplik
İmza, bir mesajın belirli bir gizli anahtarla üretildiğini kanıtlar. Doğrulama yalnızca açık anahtarı kullanır, gizli anahtarı bilmek gerekmez. p2p-oda'da oda sahibinin kimliği açık anahtardır; kick ve ban kararları bu anahtarla imzalanır. Başkası aynı kararı üretse bile imza tutmaz.

## 14. Sürüm numarası ile replay koruması
İmzalı bir mesaj geçerli olsa bile daha önce gönderilmiş olabilir. Her karara artan bir sürüm koyup yalnızca daha yeni sürümü kabul edersek, eski mesajın tekrar gönderilmesi etkisiz kalır.


## 15. Dosya yazma, `Arc` ile paylaşılan depo ve crate
`dirs` crate'i, her işletim sisteminde doğru uygulama veri klasörünü verir; böylece yol bilgisini koda elle yazmayız. `Arc<LocalStore>`, aynı deponun kopyalanmadan birden fazla yerden kullanılmasını sağlar. `fs::rename` yazılan geçici dosyayı asıl dosyanın yerine koyar; yazma yarıda kalırsa eski dosya bozulmaz.

## 16. `tokio::sync::watch`
`watch` kanalı yalnızca en son değeri tutar. Gönderen taraf `send_if_modified` ile sadece konuşma durumu değişince haber verir; tek bir alıcı görev bu değişiklikleri sırayla ağa gönderir. Her değişiklikte ayrı görev başlatmak, mesajların sırasını karıştırabilirdi.
