//! Dosya adı güvenliği: karşı taraftan gelen dosya adı güvenilmez girdidir.
//! Yalnızca güvenli bir dosya adı (basename) bırakır; yol geçişi (path traversal) engellenir.

/// Karşı taraftan gelen dosya adını güvenli bir dosya adına çevirir.
///
/// - '/' ve '\\' ile ayrılmış parçalardan yalnızca sonuncusu alınır (../, C:\\, mutlak yol etkisiz).
/// - NUL, kontrol karakterleri ve Windows'ta yasak karakterler (< > : " | ? *) '_' olur.
/// - Baştaki/sondaki nokta ve boşluklar atılır; '.' ve '..' reddedilir.
/// - Windows ayrılmış adları (CON, PRN, AUX, NUL, COM1.., LPT1..) önüne '_' eklenir.
/// - En fazla 120 bayt; boş kalırsa 'dosya' döner.
pub fn safe_file_name(name: &str) -> String {
    let base = name
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or("")
        .trim();
    let mut out: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    out = out.trim_matches(|c| c == '.' || c == ' ').to_string();
    if out.is_empty() {
        return "dosya".to_string();
    }
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        out.insert(0, '_');
    }
    while out.len() > 120 {
        out.pop();
    }
    if out.is_empty() { "dosya".to_string() } else { out }
}

/// `dest` zaten varsa üzerine yazmadan `ad (1).uzanti`, `ad (2).uzanti` ... üretir.
pub fn unique_destination(dest: &std::path::Path) -> std::path::PathBuf {
    if !dest.exists() {
        return dest.to_path_buf();
    }
    let parent = dest.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let stem = dest
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("dosya")
        .to_string();
    let ext = dest.extension().and_then(|s| s.to_str()).map(|s| s.to_string());
    for i in 1..10_000 {
        let name = match &ext {
            Some(e) => format!("{stem} ({i}).{e}"),
            None => format!("{stem} ({i})"),
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{stem}-{}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_and_absolute_paths() {
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("/etc/shadow"), "shadow");
        assert_eq!(safe_file_name("C:\\Windows\\evil.exe"), "evil.exe");
        assert_eq!(safe_file_name("..\\..\\boot.ini"), "boot.ini");
        assert_eq!(safe_file_name(".."), "dosya");
        assert_eq!(safe_file_name("."), "dosya");
        assert_eq!(safe_file_name(""), "dosya");
        assert_eq!(safe_file_name("a\0b.txt"), "a_b.txt");
        assert_eq!(safe_file_name("NUL.txt"), "_NUL.txt");
        assert_eq!(safe_file_name("rapor.pdf"), "rapor.pdf");
        assert!(safe_file_name(&"x".repeat(500)).len() <= 120);
    }

    #[test]
    fn unique_destination_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("p2p_oda_uniq_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, b"x").unwrap();
        let u = unique_destination(&f);
        assert_eq!(u.file_name().unwrap(), "a (1).txt");
        let _ = std::fs::remove_file(&f);
        let _ = std::fs::remove_dir(&dir);
    }
}
