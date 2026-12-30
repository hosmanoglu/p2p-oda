//! Oda moderasyonu: sahip tarafından imzalanan atma (kick), ban ve ban kaldırma kararları.
//!
//! Oda sahibi, odayı kuran peer'ın uç nokta anahtarıdır (iroh EndpointId = Ed25519 açık anahtarı).
//! Sahip her kararı kendi gizli anahtarıyla imzalar. Diğer peer'lar imzayı biletteki sahip
//! kimliğiyle doğrular. Sahip olmayan birinin imzası geçersizdir.
//!
//! Her kararda artan bir `version` vardır. Daha önce görülmüş veya daha eski bir sürüm
//! tekrar oynatma (replay) sayılır ve reddedilir.

use anyhow::{Result, bail};
use iroh::{EndpointId, SecretKey, Signature};
use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// İmzalanan verinin başına eklenen alan ayracı; başka amaçla üretilmiş imzalar karışmasın.
const DOMAIN: &[u8] = b"p2p-oda-moderation-v1";

/// Sahibin verebileceği kararlar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModAction {
    /// Hedefi odadan atar. Hedef yeni biletle tekrar girebilir.
    Kick { target: String },
    /// Hedefi süresiz banlar.
    Ban { target: String },
    /// Hedefin banını kaldırır.
    Unban { target: String },
    /// Yeni katılanlara güncel ban listesini bildirir.
    BanList { banned: Vec<String> },
}

/// İmzalanan karar içeriği.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModerationPayload {
    pub owner_id: String,
    pub version: u64,
    pub ts_ms: u64,
    pub action: ModAction,
}

/// Ağda taşınan imzalı karar. İmza, `payload` baytlarının üzerindedir.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedModeration {
    pub payload: Vec<u8>,
    pub signature: Vec<u8>,
}

impl SignedModeration {
    /// Sahip anahtarıyla kararı imzalar.
    pub fn sign(owner: &SecretKey, payload: &ModerationPayload) -> Result<Self> {
        let bytes = serde_json::to_vec(payload)?;
        let mut msg = Vec::with_capacity(DOMAIN.len() + bytes.len());
        msg.extend_from_slice(DOMAIN);
        msg.extend_from_slice(&bytes);
        let sig = owner.sign(&msg);
        Ok(Self {
            payload: bytes,
            signature: sig.to_bytes().to_vec(),
        })
    }

    /// İmzayı biletteki sahip kimliğiyle doğrular ve içeriği döndürür.
    pub fn verify(&self, expected_owner: &str) -> Result<ModerationPayload> {
        if self.payload.len() > 16 * 1024 || self.signature.len() != Signature::LENGTH {
            bail!("Moderasyon mesajı geçersiz boyutta");
        }
        let payload: ModerationPayload =
            serde_json::from_slice(&self.payload).map_err(|_| anyhow::anyhow!("Moderasyon içeriği çözülemedi"))?;
        if payload.owner_id != expected_owner {
            bail!("Moderasyon kararı oda sahibine ait değil");
        }
        let owner = EndpointId::from_str(expected_owner)
            .map_err(|_| anyhow::anyhow!("Geçersiz sahip kimliği"))?;
        let sig_bytes: [u8; Signature::LENGTH] = self
            .signature
            .as_slice()
            .try_into()
            .map_err(|_| anyhow::anyhow!("Geçersiz imza boyutu"))?;
        let sig = Signature::from_bytes(&sig_bytes);
        let mut msg = Vec::with_capacity(DOMAIN.len() + self.payload.len());
        msg.extend_from_slice(DOMAIN);
        msg.extend_from_slice(&self.payload);
        owner
            .verify(&msg, &sig)
            .map_err(|_| anyhow::anyhow!("Moderasyon imzası doğrulanamadı"))?;
        if let ModAction::BanList { banned } = &payload.action {
            if banned.len() > 500 {
                bail!("Ban listesi çok büyük");
            }
        }
        Ok(payload)
    }
}

/// Sürüm kontrolü: yalnızca daha yeni sürüm kabul edilir (replay koruması).
pub fn is_fresh_version(version: u64, last_seen: u64) -> bool {
    version > last_seen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(owner: &SecretKey, version: u64, action: ModAction) -> ModerationPayload {
        ModerationPayload {
            owner_id: owner.public().to_string(),
            version,
            ts_ms: 1,
            action,
        }
    }

    #[test]
    fn owner_signature_verifies_and_fake_owner_is_rejected() {
        let owner = SecretKey::generate();
        let fake = SecretKey::generate();
        let p = payload(&owner, 1, ModAction::Ban { target: "x".into() });
        let signed = SignedModeration::sign(&owner, &p).unwrap();
        assert_eq!(signed.verify(&owner.public().to_string()).unwrap(), p);

        // Sahte sahip kendi anahtarıyla imzalar ama gerçek sahip kimliğini yazar.
        let forged = SignedModeration::sign(&fake, &p).unwrap();
        assert!(forged.verify(&owner.public().to_string()).is_err());

        // İçerik sonradan değiştirilirse imza tutmaz.
        let mut tampered = signed.clone();
        let text = String::from_utf8(tampered.payload.clone()).unwrap().replace("\"x\"", "\"y\"");
        tampered.payload = text.into_bytes();
        assert!(tampered.verify(&owner.public().to_string()).is_err());
    }

    #[test]
    fn replayed_or_old_versions_are_rejected() {
        assert!(is_fresh_version(2, 1));
        assert!(!is_fresh_version(1, 1));
        assert!(!is_fresh_version(1, 5));
    }
}
