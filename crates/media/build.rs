// macOS: apple-cf/videotoolbox crate'leri Swift köprüleri içerir; bağlayıcının
// Swift uyumluluk kütüphanelerini (libswiftCompatibility56.a vb.) bulması için
// Command Line Tools / Xcode Swift kütüphane dizinini ekliyoruz.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let dev = std::process::Command::new("xcode-select")
            .arg("-p")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_else(|| "/Library/Developer/CommandLineTools".to_string());
        println!("cargo:rustc-link-search=native={dev}/usr/lib/swift/macosx");
        println!("cargo:rerun-if-changed=build.rs");
    }
}
