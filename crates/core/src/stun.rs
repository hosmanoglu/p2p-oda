//! Saf Rust RFC 5389 STUN istemcisi.
//! Yalnızca kendi dış (reflexive) IPv4:port bilgisini öğrenmek için 20 byte'lık
//! UDP Binding Request gönderir. Hiçbir görüşme trafiği STUN üzerinden akmaz.

use anyhow::{Result, bail};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::net::UdpSocket;

/// Varsayılan herkese açık, ücretsiz STUN sunucuları (yalnızca dış IP tespiti için).
pub const DEFAULT_STUN_SERVERS: &[&str] = &[
    "stun.l.google.com:19302",
    "stun.cloudflare.com:3478",
];

const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// RFC 5389 STUN Binding Request paketi oluşturur (20 byte).
pub fn build_binding_request(tx_id: [u8; 12]) -> [u8; 20] {
    let mut buf = [0u8; 20];
    buf[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    buf[2..4].copy_from_slice(&0u16.to_be_bytes()); // gövde uzunluğu = 0
    buf[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    buf[8..20].copy_from_slice(&tx_id);
    buf
}

/// RFC 5389 STUN Binding Response paketinden dış IP:port (XOR-MAPPED-ADDRESS veya MAPPED-ADDRESS) çözer.
pub fn parse_binding_response(pkt: &[u8], expected_tx_id: &[u8; 12]) -> Result<SocketAddr> {
    if pkt.len() < 20 {
        bail!("STUN yanıtı çok kısa");
    }
    let msg_type = u16::from_be_bytes([pkt[0], pkt[1]]);
    if msg_type != BINDING_SUCCESS {
        bail!("Beklenmeyen STUN mesaj tipi: 0x{msg_type:04x}");
    }
    let cookie = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    if cookie != STUN_MAGIC_COOKIE {
        bail!("Geçersiz STUN magic cookie");
    }
    if &pkt[8..20] != expected_tx_id {
        bail!("STUN transaction ID uyuşmuyor");
    }

    let msg_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    let end = (20 + msg_len).min(pkt.len());
    let mut pos = 20;

    let mut fallback_mapped: Option<SocketAddr> = None;

    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let attr_len = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]) as usize;
        pos += 4;
        if pos + attr_len > end {
            break;
        }
        let val = &pkt[pos..pos + attr_len];

        if attr_type == ATTR_XOR_MAPPED_ADDRESS && val.len() >= 8 {
            let family = val[1];
            let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            if family == 0x01 {
                let xip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ STUN_MAGIC_COOKIE;
                return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(xip)), xport));
            } else if family == 0x02 && val.len() >= 20 {
                let mut mask = [0u8; 16];
                mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
                mask[4..16].copy_from_slice(expected_tx_id);
                let mut ip_bytes = [0u8; 16];
                for i in 0..16 {
                    ip_bytes[i] = val[4 + i] ^ mask[i];
                }
                return Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip_bytes)), xport));
            }
        } else if attr_type == ATTR_MAPPED_ADDRESS && val.len() >= 8 {
            let family = val[1];
            let port = u16::from_be_bytes([val[2], val[3]]);
            if family == 0x01 {
                let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
                fallback_mapped = Some(SocketAddr::new(IpAddr::V4(ip), port));
            }
        }

        // 4-byte hizalama (padding)
        let padded = (attr_len + 3) & !3;
        pos += padded;
    }

    if let Some(addr) = fallback_mapped {
        return Ok(addr);
    }
    bail!("STUN yanıtında MAPPED-ADDRESS bulunamadı")
}

/// Verilen STUN sunucularını sırayla deneyerek dış IPv4:port adresimizi öğrenir.
pub async fn discover_external_ipv4(servers: &[&str], timeout: Duration) -> Option<SocketAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    let mut tx_id = [0u8; 12];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut tx_id);
    let req = build_binding_request(tx_id);

    for server in servers {
        let Ok(mut addrs) = tokio::net::lookup_host(*server).await else {
            continue;
        };
        let Some(target) = addrs.find(|a| a.is_ipv4()) else {
            continue;
        };
        if sock.send_to(&req, target).await.is_err() {
            continue;
        }
        let mut buf = [0u8; 512];
        if let Ok(Ok((n, from))) = tokio::time::timeout(timeout, sock.recv_from(&mut buf)).await {
            // Yalnızca sorguladığımız STUN sunucusundan gelen yanıt kabul edilir.
            if from != target {
                continue;
            }
            if let Ok(mapped) = parse_binding_response(&buf[..n], &tx_id) {
                return Some(mapped);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_xor_mapped_v4_roundtrip() {
        let tx_id = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let req = build_binding_request(tx_id);
        assert_eq!(&req[0..2], &BINDING_REQUEST.to_be_bytes());
        assert_eq!(&req[4..8], &STUN_MAGIC_COOKIE.to_be_bytes());

        // 203.0.113.42:54321 için sahte XOR-MAPPED-ADDRESS yanıtı oluştur
        let ip = Ipv4Addr::new(203, 0, 113, 42);
        let port: u16 = 54321;
        let xport = port ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
        let xip = u32::from(ip) ^ STUN_MAGIC_COOKIE;

        let mut resp = Vec::new();
        resp.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
        resp.extend_from_slice(&12u16.to_be_bytes()); // attr header (4) + body (8)
        resp.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
        resp.extend_from_slice(&tx_id);
        resp.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
        resp.extend_from_slice(&8u16.to_be_bytes());
        resp.push(0);
        resp.push(0x01); // IPv4
        resp.extend_from_slice(&xport.to_be_bytes());
        resp.extend_from_slice(&xip.to_be_bytes());

        let parsed = parse_binding_response(&resp, &tx_id).unwrap();
        assert_eq!(parsed, SocketAddr::new(IpAddr::V4(ip), port));
    }
}
