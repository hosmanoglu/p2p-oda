//! 50 Kişilik Oda Yönlendiricisi (Abonelik + Simulcast + Peer Forwarder).
//!
//! Tam mesh video 50 kişide çöker. Bu modül:
//! - Aynı anda en fazla MAX_ACTIVE_VIDEO kamera ve MAX_ACTIVE_SCREEN ekran yayınına izin verir.
//! - Yayıncının abone sayısı DIRECT_FANOUT_LIMIT'i aşarsa, odadaki erişilebilir peer'ları
//!   "Forwarder" (backend'siz SFU) olarak seçip ağaç dağılımı planlar.

use crate::protocol::VideoLayer;
use std::collections::{HashMap, HashSet};

/// Aynı anda tam katmanda yayın yapabilecek en fazla kamera sayısı.
pub const MAX_ACTIVE_VIDEO: usize = 4;
/// Aynı anda ekran paylaşabilecek en fazla kişi sayısı.
pub const MAX_ACTIVE_SCREEN: usize = 1;
/// Bir yayıncının doğrudan göndereceği maksimum abone sayısı (aşarsa Peer Forwarder devreye girer).
pub const DIRECT_FANOUT_LIMIT: usize = 6;
/// Bir forwarder'ın besleyeceği maksimum alt abone sayısı.
pub const FORWARDER_FANOUT: usize = 16;

/// Odadaki bir katılımcının durumu.
#[derive(Debug, Clone)]
pub struct PeerState {
    pub id: String,
    pub name: String,
    pub can_forward: bool,
    pub audio_on: bool,
    pub camera_on: bool,
    pub screen_on: bool,
    pub speaking: bool,
    pub rtt_ms: Option<u32>,
}

/// Yayıncı için hesaplanan gönderim planı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FanoutPlan {
    /// Yayıncının doğrudan kare göndereceği peer'lar (abone veya forwarder).
    pub direct_targets: Vec<(String, VideoLayer)>,
    /// Seçilen forwarder -> onun besleyeceği alt aboneler.
    pub forwarder_trees: HashMap<String, Vec<(String, VideoLayer)>>,
}

/// 50 kişilik oda için abonelik, aktif yayın ve Peer Forwarder yöneticisi.
#[derive(Debug, Default)]
pub struct RoomRouter {
    pub peers: HashMap<String, PeerState>,
    /// publisher_id -> (subscriber_id -> istenen VideoLayer)
    pub subscriptions: HashMap<String, HashMap<String, VideoLayer>>,
    pub active_video_publishers: Vec<String>,
    pub active_screen_publisher: Option<String>,
}

impl RoomRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Katılımcı durumunu ekler veya günceller.
    pub fn upsert_peer(&mut self, state: PeerState) {
        let id = state.id.clone();
        if state.camera_on {
            if !self.active_video_publishers.contains(&id)
                && self.active_video_publishers.len() < MAX_ACTIVE_VIDEO
            {
                self.active_video_publishers.push(id.clone());
            }
        } else {
            self.active_video_publishers.retain(|p| p != &id);
        }

        if state.screen_on {
            if self.active_screen_publisher.is_none() {
                self.active_screen_publisher = Some(id.clone());
            }
        } else if self.active_screen_publisher.as_deref() == Some(id.as_str()) {
            self.active_screen_publisher = None;
        }

        self.peers.insert(id, state);
    }

    /// Bir izleyicinin bir yayıncıya aboneliğini günceller (None ise abonelikten çıkar).
    pub fn set_subscription(
        &mut self,
        publisher_id: &str,
        subscriber_id: &str,
        layer: Option<VideoLayer>,
    ) {
        let entry = self
            .subscriptions
            .entry(publisher_id.to_string())
            .or_default();
        match layer {
            Some(l) => {
                entry.insert(subscriber_id.to_string(), l);
            }
            None => {
                entry.remove(subscriber_id);
            }
        }
    }

    /// Verilen yayıncı için gönderim planı üretir.
    /// Abone sayısı DIRECT_FANOUT_LIMIT'in altındaysa doğrudan gönderir;
    /// üstündeyse erişilebilir peer'ları Forwarder seçerek ağaç kurar.
    pub fn compute_fanout(&self, publisher_id: &str) -> FanoutPlan {
        let Some(subs) = self.subscriptions.get(publisher_id) else {
            return FanoutPlan {
                direct_targets: vec![],
                forwarder_trees: HashMap::new(),
            };
        };

        let mut all_subs: Vec<(String, VideoLayer)> = subs
            .iter()
            .filter(|(id, _)| id.as_str() != publisher_id)
            .map(|(id, &l)| (id.clone(), l))
            .collect();
        all_subs.sort_by(|a, b| a.0.cmp(&b.0));

        // Küçük oda: doğrudan gönderim
        if all_subs.len() <= DIRECT_FANOUT_LIMIT {
            return FanoutPlan {
                direct_targets: all_subs,
                forwarder_trees: HashMap::new(),
            };
        }

        // Büyük oda (ör. 50 kişi): erişilebilir peer'lardan forwarder seç
        let needed_forwarders = (all_subs.len() + FORWARDER_FANOUT - 1) / FORWARDER_FANOUT;
        let mut candidates: Vec<&PeerState> = self
            .peers
            .values()
            .filter(|p| p.id != publisher_id && p.can_forward)
            .collect();
        candidates.sort_by_key(|p| (p.rtt_ms.unwrap_or(999), p.id.clone()));

        let chosen: Vec<String> = candidates
            .into_iter()
            .take(needed_forwarders.max(1).min(DIRECT_FANOUT_LIMIT))
            .map(|p| p.id.clone())
            .collect();

        if chosen.is_empty() {
            // Hiç forwarder adayı yoksa kapasite sınırına kadar doğrudan gönder
            return FanoutPlan {
                direct_targets: all_subs.into_iter().take(DIRECT_FANOUT_LIMIT).collect(),
                forwarder_trees: HashMap::new(),
            };
        }

        let chosen_set: HashSet<&str> = chosen.iter().map(String::as_str).collect();
        let mut forwarder_trees: HashMap<String, Vec<(String, VideoLayer)>> = HashMap::new();
        let mut direct_targets = Vec::new();

        for fwd in &chosen {
            // Forwarder en yüksek ihtiyaç duyulan katmanı alır
            direct_targets.push((fwd.clone(), VideoLayer::Active));
            forwarder_trees.insert(fwd.clone(), Vec::new());
        }

        // Kalan aboneleri round-robin ile forwarder'lara bölüştür
        let mut idx = 0;
        for (sub_id, layer) in all_subs {
            if chosen_set.contains(sub_id.as_str()) {
                continue;
            }
            let fwd = &chosen[idx % chosen.len()];
            forwarder_trees.entry(fwd.clone()).or_default().push((sub_id, layer));
            idx += 1;
        }

        FanoutPlan {
            direct_targets,
            forwarder_trees,
        }
    }

    /// Konuşan katılımcı sayısını döndürür.
    pub fn active_speaker_count(&self) -> usize {
        self.peers.values().filter(|p| p.speaking).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifty_peer_room_uses_forwarder_tree() {
        let mut router = RoomRouter::new();
        router.upsert_peer(PeerState {
            id: "pub".into(),
            name: "Yayıncı".into(),
            can_forward: true,
            audio_on: true,
            camera_on: true,
            screen_on: false,
            speaking: true,
            rtt_ms: Some(10),
        });

        for i in 1..50 {
            let id = format!("peer-{i:02}");
            router.upsert_peer(PeerState {
                id: id.clone(),
                name: format!("Kisi {i}"),
                can_forward: i <= 5, // ilk 5 peer erişilebilir (ör. global IPv6 / UPnP)
                audio_on: false,
                camera_on: false,
                screen_on: false,
                speaking: false,
                rtt_ms: Some(20 + i as u32),
            });
            let layer = if i <= 4 {
                VideoLayer::Active
            } else {
                VideoLayer::Thumbnail
            };
            router.set_subscription("pub", &id, Some(layer));
        }

        let plan = router.compute_fanout("pub");
        // Yayıncı 49 kişiye değil, yalnızca ~4 forwarder'a gönderir!
        assert!(plan.direct_targets.len() <= DIRECT_FANOUT_LIMIT);
        assert!(!plan.forwarder_trees.is_empty());
        let forwarded_total: usize = plan.forwarder_trees.values().map(Vec::len).sum();
        assert_eq!(forwarded_total + plan.direct_targets.len(), 49);
    }

    #[test]
    fn active_video_limit_enforced() {
        let mut router = RoomRouter::new();
        for i in 0..10 {
            router.upsert_peer(PeerState {
                id: format!("p{i}"),
                name: format!("P{i}"),
                can_forward: false,
                audio_on: false,
                camera_on: true,
                screen_on: true,
                speaking: false,
                rtt_ms: None,
            });
        }
        assert_eq!(router.active_video_publishers.len(), MAX_ACTIVE_VIDEO);
        assert!(router.active_screen_publisher.is_some());
    }
}
