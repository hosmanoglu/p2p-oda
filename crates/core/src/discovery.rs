//! Sunucusuz adres keşif katmanı:
//! 1. Global IPv6 (öncelikli — CGNAT'sız doğrudan bağlantı)
//! 2. UPnP IGD port yönlendirme
//! 3. İsteğe bağlı halka açık STUN (yalnızca dış IPv4:port tespiti)
//! 4. Yerel ağ (LAN) arayüzleri ve UDP broadcast keşfi

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::net::UdpSocket;

use crate::stun::{DEFAULT_STUN_SERVERS, discover_external_ipv4};

/// Yerel ağ (LAN) keşif UDP portu.
pub const LAN_DISCOVERY_PORT: u16 = 45789;

/// Bir bağlantının nasıl kurulduğunu arayüzde göstermek için kullanılır.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionKind {
    Ipv6Direct,
    UpnpDirect,
    LanDirect,
    HolePunchStun,
    PeerRelayed,
    Unknown,
}

impl ConnectionKind {
    /// Arayüzde gösterilecek kısa Türkçe rozet metni.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Ipv6Direct => "IPv6 Doğrudan",
            Self::UpnpDirect => "UPnP / Doğrudan IPv4",
            Self::LanDirect => "Yerel Ağ (LAN)",
            Self::HolePunchStun => "Hole Punch (STUN)",
            Self::PeerRelayed => "Peer Üzerinden",
            Self::Unknown => "Bağlanıyor...",
        }
    }
}

/// Keşfedilen tek bir adres ve kaynağı.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredAddr {
    pub addr: SocketAddr,
    pub kind: ConnectionKind,
}

/// Bu düğümün keşfettiği tüm doğrudan adreslerin özeti.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiscoveryReport {
    pub global_ipv6: Vec<SocketAddr>,
    pub upnp_ipv4: Option<SocketAddr>,
    pub stun_ipv4: Option<SocketAddr>,
    pub lan_addrs: Vec<SocketAddr>,
    pub stun_enabled: bool,
}

impl DiscoveryReport {
    /// Bilette ve bağlantı denemelerinde kullanılacak öncelikli adres listesi:
    /// 1) Global IPv6  2) UPnP IPv4  3) STUN IPv4  4) LAN IPv4/IPv6
    pub fn prioritized_addrs(&self) -> Vec<DiscoveredAddr> {
        let mut out = Vec::new();
        for &a in &self.global_ipv6 {
            out.push(DiscoveredAddr {
                addr: a,
                kind: ConnectionKind::Ipv6Direct,
            });
        }
        if let Some(a) = self.upnp_ipv4 {
            out.push(DiscoveredAddr {
                addr: a,
                kind: ConnectionKind::UpnpDirect,
            });
        }
        if let Some(a) = self.stun_ipv4 {
            if self.upnp_ipv4 != Some(a) {
                out.push(DiscoveredAddr {
                    addr: a,
                    kind: ConnectionKind::HolePunchStun,
                });
            }
        }
        for &a in &self.lan_addrs {
            if !out.iter().any(|d| d.addr == a) {
                out.push(DiscoveredAddr {
                    addr: a,
                    kind: ConnectionKind::LanDirect,
                });
            }
        }
        out
    }

    /// Yalnızca SocketAddr listesini öncelik sırasıyla döndürür.
    pub fn socket_addrs(&self) -> Vec<SocketAddr> {
        self.prioritized_addrs().into_iter().map(|d| d.addr).collect()
    }
}

/// Bir IPv6 adresinin global (internetten yönlendirilebilir) olup olmadığını kontrol eder.
pub fn is_global_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let seg0 = ip.segments()[0];
    // Link-local (fe80::/10) veya Unique Local (fc00::/7) hariç
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    let is_ula = (seg0 & 0xfe00) == 0xfc00;
    !is_link_local && !is_ula
}

/// Bir IPv4 adresinin özel/yerel (RFC 1918 / loopback / link-local) olup olmadığını kontrol eder.
pub fn is_private_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_loopback() || ip.is_link_local()
}

/// Bir SocketAddr için tahmini bağlantı türünü belirler.
pub fn classify_socket_addr(addr: SocketAddr) -> ConnectionKind {
    match addr.ip() {
        IpAddr::V6(v6) if is_global_ipv6(v6) => ConnectionKind::Ipv6Direct,
        IpAddr::V6(_) => ConnectionKind::LanDirect,
        IpAddr::V4(v4) if is_private_ipv4(v4) => ConnectionKind::LanDirect,
        IpAddr::V4(_) => ConnectionKind::HolePunchStun,
    }
}

/// Sistem arayüzlerinden global IPv6 ve yerel LAN adreslerini toplar,
/// isteğe bağlı olarak UPnP port yönlendirme ve STUN dış IP sorgusu yapar.
pub async fn discover_local_addresses(
    local_v4_port: Option<u16>,
    local_v6_port: Option<u16>,
    enable_upnp: bool,
    enable_stun: bool,
) -> DiscoveryReport {
    let mut report = DiscoveryReport {
        stun_enabled: enable_stun,
        ..Default::default()
    };

    // 1) Yerel arayüzleri tara (IPv6 global + LAN IPv4)
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if iface.is_loopback() {
                continue;
            }
            match iface.ip() {
                IpAddr::V6(v6) if is_global_ipv6(v6) => {
                    if let Some(p) = local_v6_port.or(local_v4_port) {
                        let sa = SocketAddr::new(IpAddr::V6(v6), p);
                        if !report.global_ipv6.contains(&sa) {
                            report.global_ipv6.push(sa);
                        }
                    }
                }
                IpAddr::V4(v4) => {
                    if let Some(p) = local_v4_port {
                        let sa = SocketAddr::new(IpAddr::V4(v4), p);
                        if !report.lan_addrs.contains(&sa) {
                            report.lan_addrs.push(sa);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // Her zaman loopback'i en son yedek olarak ekle (aynı makinede test için)
    if let Some(p) = local_v4_port {
        let lo = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), p);
        if !report.lan_addrs.contains(&lo) {
            report.lan_addrs.push(lo);
        }
    }

    // 2) UPnP IGD port yönlendirme (ev router'ında açıksa dış IPv4:port alır)
    if enable_upnp {
        if let Some(port) = local_v4_port {
            let lan_v4 = report
                .lan_addrs
                .iter()
                .find_map(|a| match a.ip() {
                    IpAddr::V4(v4) if !v4.is_loopback() => Some(SocketAddr::new(IpAddr::V4(v4), port)),
                    _ => None,
                });
            if let Some(local_sock) = lan_v4 {
                let upnp_res = tokio::task::spawn_blocking(move || try_upnp_map(local_sock)).await;
                if let Ok(Some(ext)) = upnp_res {
                    report.upnp_ipv4 = Some(ext);
                }
            }
        }
    }

    // 3) İsteğe bağlı halka açık STUN (yalnızca kendi dış IPv4 adresimizi öğrenmek için)
    if enable_stun {
        if let Some(port) = local_v4_port {
            if let Some(mut mapped) =
                discover_external_ipv4(DEFAULT_STUN_SERVERS, Duration::from_secs(2)).await
            {
                // Port korumalı NAT'larda iroh portuyla eşleşmesi için dış IP + iroh portu da yararlıdır
                // (aynı IP'nin STUN portunu ekliyoruz; UPnP yoksa hole punch için başlangıç noktası)
                if mapped.port() == 0 {
                    mapped.set_port(port);
                }
                report.stun_ipv4 = Some(mapped);
            }
        }
    }

    report
}

/// UPnP port eşlemesinin kira süresi (saniye). Uygulama açıkken yarısında yenilenir;
/// uygulama çökerse eşleme en geç bu süre sonunda router'dan kendiliğinden silinir.
pub const UPNP_LEASE_SECS: u32 = 1800;

/// Yalnızca kendi UDP portumuzu router'da eşler. Başarılıysa dış IPv4:port döner,
/// eşleme başarısızsa None (önceden sonuç yok sayılıyordu).
pub fn try_upnp_map(local_addr: SocketAddr) -> Option<SocketAddr> {
    let opts = igd_next::SearchOptions {
        timeout: Some(Duration::from_secs(2)),
        ..Default::default()
    };
    let gateway = igd_next::search_gateway(opts).ok()?;
    let ext_ip = gateway.get_external_ip().ok()?;
    let port = local_addr.port();
    if port == 0 {
        return None;
    }
    // Sadece UDP ve sadece bizim portumuz; TCP veya başka port açılmaz.
    gateway
        .add_port(
            igd_next::PortMappingProtocol::UDP,
            port,
            local_addr,
            UPNP_LEASE_SECS,
            "p2p-oda",
        )
        .ok()?;
    Some(SocketAddr::new(ext_ip, port))
}

/// UPnP eşlemesini yeniler (kira süresini uzatır).
pub fn renew_upnp_map(local_addr: SocketAddr) -> bool {
    try_upnp_map(local_addr).is_some()
}

/// Kapatırken kendi UDP port eşlememizi router'dan kaldırır.
pub fn remove_upnp_map(port: u16) -> bool {
    let opts = igd_next::SearchOptions {
        timeout: Some(Duration::from_secs(2)),
        ..Default::default()
    };
    let Ok(gateway) = igd_next::search_gateway(opts) else {
        return false;
    };
    gateway
        .remove_port(igd_next::PortMappingProtocol::UDP, port)
        .is_ok()
}

/// Yerel ağda (LAN) diğer p2p-oda düğümlerini otomatik keşfetmek için UDP broadcast ilanı.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanBeacon {
    pub magic: String,
    pub topic_hex: String,
    pub endpoint_id: String,
    pub peer_name: String,
    pub addrs: Vec<SocketAddr>,
}

/// Yerel ağa tek bir keşif paketi yayınlar (hata olursa sessizce geçer).
pub async fn send_lan_beacon(beacon: &LanBeacon) {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await else {
        return;
    };
    let _ = sock.set_broadcast(true);
    if let Ok(bytes) = serde_json::to_vec(beacon) {
        let _ = sock
            .send_to(&bytes, SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), LAN_DISCOVERY_PORT))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv6_classification_and_priority() {
        assert!(is_global_ipv6("2001:db8::1".parse().unwrap()));
        assert!(!is_global_ipv6("fe80::1".parse().unwrap()));
        assert!(!is_global_ipv6("fd00::1".parse().unwrap()));
        assert!(!is_global_ipv6("::1".parse().unwrap()));

        let rep = DiscoveryReport {
            global_ipv6: vec!["[2001:db8::1]:4000".parse().unwrap()],
            upnp_ipv4: Some("198.51.100.10:4000".parse().unwrap()),
            stun_ipv4: Some("198.51.100.10:51234".parse().unwrap()),
            lan_addrs: vec!["192.168.1.50:4000".parse().unwrap()],
            stun_enabled: true,
        };
        let ordered = rep.prioritized_addrs();
        assert_eq!(ordered[0].kind, ConnectionKind::Ipv6Direct);
        assert_eq!(ordered[1].kind, ConnectionKind::UpnpDirect);
        assert_eq!(ordered[2].kind, ConnectionKind::HolePunchStun);
        assert_eq!(ordered[3].kind, ConnectionKind::LanDirect);
    }
}
