//! İki yönlü Oda Bileti (Offer / Answer) — sıfır sinyalleşme sunucusu.
//!
//! - Oda kurucu (A) bir `RoomTicket` (p2poda1:...) üretip karşıya gönderir.
//! - Katılan (B) bu biletle bağlanır ve gerekiyorsa kendi `AnswerTicket` (p2poda-ans1:...)
//!   kodunu A'ya geri gönderir; A bunu ekleyince iki taraf eşzamanlı hole punch yapar.

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use iroh::{EndpointAddr, EndpointId, TransportAddr};
use iroh_gossip::TopicId;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::str::FromStr;

const OFFER_PREFIX: &str = "p2poda1:";
const MAX_TICKET_CHARS: usize = 16 * 1024;
const ANSWER_PREFIX: &str = "p2poda-ans1:";

/// Bir peer'ın kimliği ve doğrudan bağlantı adresleri.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerTicketInfo {
    pub endpoint_id: String,
    pub name: String,
    /// Öncelik sıralı doğrudan adresler (Global IPv6 -> UPnP -> STUN -> LAN).
    pub addrs: Vec<SocketAddr>,
}

impl PeerTicketInfo {
    pub fn to_endpoint_addr(&self) -> Result<EndpointAddr> {
        let id = EndpointId::from_str(&self.endpoint_id)
            .context("Geçersiz EndpointId")?;
        let transport_addrs = self.addrs.iter().copied().map(TransportAddr::Ip);
        Ok(EndpointAddr::from_parts(id, transport_addrs))
    }

    pub fn endpoint_id(&self) -> Result<EndpointId> {
        EndpointId::from_str(&self.endpoint_id).context("Geçersiz EndpointId")
    }
}

/// Oda kurucunun ürettiği katılım bileti (Offer).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomTicket {
    pub room_name: String,
    pub topic_bytes: [u8; 32],
    /// 32 baytlık rastgele oda sırrı. Bileti olmayan odaya giremez. Bilet = davetiye + anahtar.
    #[serde(default)]
    pub room_secret: [u8; 32],
    /// Oda sahibinin kimliği (kuran peer'ın EndpointId'si). Moderasyon imzaları bununla doğrulanır.
    #[serde(default)]
    pub owner_id: String,
    pub peers: Vec<PeerTicketInfo>,
}

impl RoomTicket {
    pub fn new(
        room_name: String,
        topic_id: TopicId,
        creator: PeerTicketInfo,
        room_secret: [u8; 32],
        owner_id: String,
    ) -> Self {
        Self {
            room_name,
            topic_bytes: *topic_id.as_bytes(),
            room_secret,
            owner_id,
            peers: vec![creator],
        }
    }

    pub fn topic_id(&self) -> TopicId {
        TopicId::from_bytes(self.topic_bytes)
    }

    /// Kopyalanabilir kısa metin biletine dönüştürür (`p2poda1:...`).
    pub fn encode(&self) -> Result<String> {
        let json = serde_json::to_vec(self)?;
        Ok(format!("{OFFER_PREFIX}{}", URL_SAFE_NO_PAD.encode(json)))
    }

    /// Metin biletini çözer.
    pub fn decode(s: &str) -> Result<Self> {
        let trimmed = s.trim();
        if trimmed.len() > MAX_TICKET_CHARS {
            bail!("Bilet çok uzun");
        }
        let payload = trimmed
            .strip_prefix(OFFER_PREFIX)
            .ok_or_else(|| anyhow::anyhow!("Bilet 'p2poda1:' ile başlamalı"))?;
        let bytes = URL_SAFE_NO_PAD
            .decode(payload)
            .context("Bilet base64 çözülemedi")?;
        let ticket: Self = serde_json::from_slice(&bytes).context("Bilet JSON çözülemedi")?;
        if ticket.peers.is_empty() {
            bail!("Bilette hiç peer bilgisi yok");
        }
        if ticket.peers.len() > 50 || ticket.peers.iter().any(|p| p.addrs.len() > 32) {
            bail!("Bilette çok fazla peer veya adres var");
        }
        if ticket.room_secret == [0u8; 32] {
            bail!("Bilette oda sırrı yok (eski sürüm bileti?)");
        }
        if ticket.owner_id.is_empty() || ticket.owner_id.len() > 128 {
            bail!("Bilette oda sahibi kimliği yok (eski sürüm bileti?)");
        }
        Ok(ticket)
    }
}

/// Katılan peer'ın eşzamanlı hole punch için oda kurucuya geri gönderdiği Yanıt Bileti (Answer).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnswerTicket {
    pub topic_bytes: [u8; 32],
    pub peer: PeerTicketInfo,
    /// Yanıt biletinin bu odaya ait olduğunu gösteren sır (offer ile aynı).
    #[serde(default)]
    pub room_secret: [u8; 32],
}

impl AnswerTicket {
    pub fn new(topic_id: TopicId, peer: PeerTicketInfo, room_secret: [u8; 32]) -> Self {
        Self {
            topic_bytes: *topic_id.as_bytes(),
            peer,
            room_secret,
        }
    }

    pub fn topic_id(&self) -> TopicId {
        TopicId::from_bytes(self.topic_bytes)
    }

    pub fn encode(&self) -> Result<String> {
        let json = serde_json::to_vec(self)?;
        Ok(format!("{ANSWER_PREFIX}{}", URL_SAFE_NO_PAD.encode(json)))
    }

    pub fn decode(s: &str) -> Result<Self> {
        let trimmed = s.trim();
        if trimmed.len() > MAX_TICKET_CHARS {
            bail!("Yanıt bileti çok uzun");
        }
        let payload = trimmed
            .strip_prefix(ANSWER_PREFIX)
            .ok_or_else(|| anyhow::anyhow!("Yanıt bileti 'p2poda-ans1:' ile başlamalı"))?;
        let bytes = URL_SAFE_NO_PAD
            .decode(payload)
            .context("Yanıt bileti base64 çözülemedi")?;
        let ans: Self = serde_json::from_slice(&bytes).context("Yanıt bileti JSON çözülemedi")?;
        if ans.peer.addrs.len() > 32 {
            bail!("Yanıt biletinde çok fazla adres var");
        }
        if ans.room_secret == [0u8; 32] {
            bail!("Yanıt biletinde oda sırrı yok");
        }
        Ok(ans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offer_and_answer_roundtrip() {
        let secret = iroh::SecretKey::generate();
        let id = secret.public();
        let topic = TopicId::from_bytes([7u8; 32]);
        let info = PeerTicketInfo {
            endpoint_id: id.to_string(),
            name: "Huseyin".into(),
            addrs: vec![
                "[2001:db8::1]:4000".parse().unwrap(),
                "192.168.1.5:4000".parse().unwrap(),
            ],
        };
        let offer = RoomTicket::new("TR-NL Odasi".into(), topic, info.clone(), [9u8; 32], "owner".into());
        let encoded = offer.encode().unwrap();
        assert!(encoded.starts_with("p2poda1:"));
        let decoded = RoomTicket::decode(&encoded).unwrap();
        assert_eq!(decoded, offer);
        assert_eq!(decoded.peers[0].endpoint_id().unwrap(), id);

        let ans = AnswerTicket::new(topic, info, [9u8; 32]);
        let ans_enc = ans.encode().unwrap();
        assert!(ans_enc.starts_with("p2poda-ans1:"));
        assert_eq!(AnswerTicket::decode(&ans_enc).unwrap(), ans);
    }
}
