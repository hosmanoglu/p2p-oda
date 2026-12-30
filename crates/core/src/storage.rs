//! Kalıcı kimlik ve sahip olunan odaların yerel diskte saklanması.

use crate::ticket::PeerTicketInfo;
use anyhow::{Context, Result};
use iroh::SecretKey;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_STORE_BYTES: u64 = 4 * 1024 * 1024;

/// Platformun uygulama veri klasörü:
/// macOS ~/Library/Application Support/p2p-oda, Windows %APPDATA%\p2p-oda.
pub fn default_data_dir() -> Result<PathBuf> {
    dirs::data_dir()
        .map(|d| d.join("p2p-oda"))
        .context("Uygulama veri klasörü bulunamadı")
}

/// Sahibin kurduğu ve sonra yeniden açabileceği oda.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedRoom {
    pub room_name: String,
    pub topic_bytes: [u8; 32],
    pub room_secret: [u8; 32],
    pub owner_id: String,
    /// Oda sahibinin gizli Ed25519 anahtarı.
    pub owner_secret: [u8; 32],
    pub banned: Vec<String>,
    pub mod_version: u64,
    #[serde(default)]
    pub known_peers: Vec<PeerTicketInfo>,
    #[serde(default)]
    pub updated_ms: u64,
}

// Gizli anahtarlar ve oda sırrı loglara yazılmasın.
impl std::fmt::Debug for SavedRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedRoom")
            .field("room_name", &self.room_name)
            .field("owner_id", &self.owner_id)
            .field("banned", &self.banned)
            .field("mod_version", &self.mod_version)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct LocalStore {
    dir: PathBuf,
    lock: Mutex<()>,
    warnings: Mutex<Vec<String>>,
}

impl LocalStore {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)
            .with_context(|| format!("Veri klasörü oluşturulamadı: {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            dir,
            lock: Mutex::new(()),
            warnings: Mutex::new(Vec::new()),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn warnings(&self) -> Vec<String> {
        self.warnings.lock().map(|w| w.clone()).unwrap_or_default()
    }

    fn backup(&self, path: &Path) -> Result<()> {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("veri");
        let mut backup = self.dir.join(format!("{name}.bak"));
        let mut i = 1;
        while fs::symlink_metadata(&backup).is_ok() {
            backup = self.dir.join(format!("{name}.bak.{i}"));
            i += 1;
        }
        fs::rename(path, &backup)
            .with_context(|| format!("Bozuk dosya yedeklenemedi: {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::symlink_metadata(&backup)
                .map(|m| m.file_type().is_file())
                .unwrap_or(false)
            {
                let _ = fs::set_permissions(&backup, fs::Permissions::from_mode(0o600));
            }
        }
        if let Ok(mut w) = self.warnings.lock() {
            w.push(format!(
                "{name} okunamadı veya bozuktu. Eski dosya korundu: {}",
                backup.display()
            ));
        }
        Ok(())
    }

    /// Dosyayı okur. Yoksa Ok(None). Bozuksa .bak olarak ayırır ve Ok(None) döner.
    fn read_parsed<T>(&self, name: &str, parse: impl Fn(&[u8]) -> Option<T>) -> Result<Option<T>> {
        let path = self.dir.join(name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context(format!("Dosya okunamadı: {}", path.display())),
        };
        if meta.file_type().is_file() && meta.len() <= MAX_STORE_BYTES {
            match fs::File::open(&path) {
                Ok(f) => {
                    let mut bytes = Vec::new();
                    match f.take(MAX_STORE_BYTES + 1).read_to_end(&mut bytes) {
                        Ok(_) => {
                            if let Some(v) = parse(&bytes) {
                                #[cfg(unix)]
                                {
                                    use std::os::unix::fs::PermissionsExt;
                                    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
                                }
                                return Ok(Some(v));
                            }
                        }
                        Err(_) => {}
                    }
                }
                Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                    // İzin hatası geçici olabilir; geçerli kimliği kaybetmemek için dosyaya dokunma.
                    return Err(e).context(format!("Dosya okuma izni yok: {}", path.display()));
                }
                Err(_) => {}
            }
        }
        self.backup(&path)?;
        Ok(None)
    }

    fn write_private(&self, name: &str, bytes: &[u8]) -> Result<()> {
        let path = self.dir.join(name);
        let mut rnd = [0u8; 8];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut rnd);
        let tmp = self
            .dir
            .join(format!(".{name}.{:016x}.tmp", u64::from_le_bytes(rnd)));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let result = (|| -> Result<()> {
            let mut f = opts.open(&tmp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            f.write_all(bytes)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, &path)?;
            Ok(())
        })();
        result.with_context(|| format!("Dosya yazılamadı: {}", path.display()))
    }

    /// Kalıcı kimliği yükler; yoksa yeni anahtar üretir.
    pub fn load_or_create_key(&self) -> Result<SecretKey> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let existing = self.read_parsed("identity.key", |b| {
            <[u8; 32]>::try_from(b)
                .ok()
                .map(|k| SecretKey::from_bytes(&k))
        })?;
        if let Some(k) = existing {
            return Ok(k);
        }
        let key = SecretKey::generate();
        self.write_private("identity.key", &key.to_bytes())?;
        Ok(key)
    }

    fn load_rooms_unlocked(&self) -> Result<Vec<SavedRoom>> {
        let rooms = self.read_parsed("rooms.json", |b| {
            serde_json::from_slice::<Vec<SavedRoom>>(b).ok()
        })?;
        match rooms {
            Some(r) => Ok(r),
            None => {
                // Eksik veya bozuk oda dosyası boş bir listeyle yeniden oluşturulur.
                self.write_private("rooms.json", b"[]")?;
                Ok(Vec::new())
            }
        }
    }

    pub fn load_rooms(&self) -> Result<Vec<SavedRoom>> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut rooms = self.load_rooms_unlocked()?;
        rooms.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms));
        Ok(rooms)
    }

    pub fn save_room(&self, room: SavedRoom) -> Result<()> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut rooms = self.load_rooms_unlocked()?;
        if let Some(existing) = rooms.iter_mut().find(|r| r.topic_bytes == room.topic_bytes) {
            *existing = room;
        } else {
            rooms.push(room);
        }
        let bytes = serde_json::to_vec_pretty(&rooms)?;
        self.write_private("rooms.json", &bytes)
    }
}

#[cfg(test)]
pub(crate) fn test_dir(tag: &str) -> PathBuf {
    let mut rnd = [0u8; 8];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut rnd);
    std::env::temp_dir().join(format!("p2p_oda_{tag}_{:016x}", u64::from_le_bytes(rnd)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_persists_across_restarts() {
        let dir = test_dir("identity");
        let a = LocalStore::open(&dir)
            .unwrap()
            .load_or_create_key()
            .unwrap();
        let b = LocalStore::open(&dir)
            .unwrap()
            .load_or_create_key()
            .unwrap();
        assert_eq!(a.public(), b.public());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join("identity.key"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn corrupt_files_are_preserved_as_backup() {
        let dir = test_dir("corrupt");
        let store = LocalStore::open(&dir).unwrap();
        fs::write(dir.join("identity.key"), b"bozuk").unwrap();
        let k1 = store.load_or_create_key().unwrap();
        assert_eq!(fs::read(dir.join("identity.key.bak")).unwrap(), b"bozuk");
        assert_eq!(store.load_or_create_key().unwrap().public(), k1.public());

        // İkinci bozulmada önceki yedek de korunur.
        fs::write(dir.join("identity.key"), b"yine bozuk").unwrap();
        let k2 = store.load_or_create_key().unwrap();
        assert_ne!(k1.public(), k2.public());
        assert_eq!(fs::read(dir.join("identity.key.bak")).unwrap(), b"bozuk");
        assert_eq!(
            fs::read(dir.join("identity.key.bak.1")).unwrap(),
            b"yine bozuk"
        );

        fs::write(dir.join("rooms.json"), b"{bozuk").unwrap();
        assert!(store.load_rooms().unwrap().is_empty());
        assert_eq!(fs::read(dir.join("rooms.json.bak")).unwrap(), b"{bozuk");
        assert_eq!(fs::read(dir.join("rooms.json")).unwrap(), b"[]");
    }
}
