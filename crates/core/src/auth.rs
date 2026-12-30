//! Oda üyeliği doğrulaması (oda sırrı + BLAKE3 anahtarlı MAC).
//!
//! Oda bileti 32 baytlık rastgele bir **oda sırrı** taşır. Bileti olmayan biri sırrı bilmez.
//! Bağlanan peer, sırrı göndermeden bildiğini kanıtlar:
//! 1. İstemci -> Sunucu: "P2PAUTH1" + istemci nonce (16 bayt)
//! 2. Sunucu -> İstemci: sunucu nonce (16 bayt)
//! 3. İstemci -> Sunucu: MAC(sır, "client" + istemci_id + sunucu_id + nonce_i + nonce_s)
//! 4. Sunucu -> İstemci: MAC(sır, "server" + istemci_id + sunucu_id + nonce_i + nonce_s)
//!
//! Nonce'lar her seferinde rastgele olduğu için eski kanıt tekrar oynatılamaz (replay).
//! Kimlikler (EndpointId) QUIC/TLS ile doğrulanır; araya giren kanıtı başka bağlantıya taşıyamaz.

use anyhow::{Result, bail};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Kimlik doğrulama için ayrı QUIC ALPN protokolü.
pub const AUTH_ALPN: &[u8] = b"/p2p-oda/auth/1";

const MAGIC: &[u8; 8] = b"P2PAUTH1";
/// El sıkışmanın tamamı için zaman aşımı.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(5);

/// Rastgele 32 baytlık oda sırrı üretir.
pub fn generate_room_secret() -> [u8; 32] {
    let mut s = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut s);
    s
}

fn random_nonce() -> [u8; 16] {
    let mut n = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut n);
    n
}

fn handshake_mac(
    secret: &[u8; 32],
    role: &[u8],
    client_id: &[u8; 32],
    server_id: &[u8; 32],
    nonce_c: &[u8; 16],
    nonce_s: &[u8; 16],
) -> [u8; 32] {
    let mut h = blake3::Hasher::new_keyed(secret);
    h.update(b"p2p-oda-auth-v1");
    h.update(role);
    h.update(client_id);
    h.update(server_id);
    h.update(nonce_c);
    h.update(nonce_s);
    *h.finalize().as_bytes()
}

/// Sabit zamanlı karşılaştırma (zamanlama saldırılarına karşı).
fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

const GOSSIP_NONCE_LEN: usize = 16;
const GOSSIP_MAC_LEN: usize = 32;

fn gossip_keystream(secret: &[u8; 32], nonce: &[u8], len: usize) -> Vec<u8> {
    let mut h = blake3::Hasher::new_keyed(secret);
    h.update(b"p2p-oda-gossip-enc-v1");
    h.update(nonce);
    let mut out = vec![0u8; len];
    h.finalize_xof().fill(&mut out);
    out
}

fn gossip_mac(secret: &[u8; 32], nonce: &[u8], ciphertext: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_keyed(secret);
    h.update(b"p2p-oda-gossip-mac-v1");
    h.update(nonce);
    h.update(ciphertext);
    *h.finalize().as_bytes()
}

/// Gossip mesajını oda sırrıyla şifreler ve imzalar.
/// Biçim: 16 bayt nonce + şifreli içerik + 32 bayt MAC.
/// Şifreleme, gossip bağlantısına sızan birinin sohbeti okumasını engeller.
pub fn seal_gossip(secret: &[u8; 32], body: &[u8]) -> Vec<u8> {
    let mut nonce = [0u8; GOSSIP_NONCE_LEN];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut nonce);
    let stream = gossip_keystream(secret, &nonce, body.len());
    let mut ciphertext = Vec::with_capacity(body.len());
    for (b, k) in body.iter().zip(stream.iter()) {
        ciphertext.push(b ^ k);
    }
    let mac = gossip_mac(secret, &nonce, &ciphertext);
    let mut out = Vec::with_capacity(GOSSIP_NONCE_LEN + ciphertext.len() + GOSSIP_MAC_LEN);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ciphertext);
    out.extend_from_slice(&mac);
    out
}

/// Şifreli gossip mesajını doğrular ve çözer; geçersizse None.
pub fn open_gossip(secret: &[u8; 32], sealed: &[u8]) -> Option<Vec<u8>> {
    if sealed.len() < GOSSIP_NONCE_LEN + GOSSIP_MAC_LEN {
        return None;
    }
    let nonce = &sealed[..GOSSIP_NONCE_LEN];
    let mac = &sealed[sealed.len() - GOSSIP_MAC_LEN..];
    let ciphertext = &sealed[GOSSIP_NONCE_LEN..sealed.len() - GOSSIP_MAC_LEN];
    let expected = gossip_mac(secret, nonce, ciphertext);
    let mut got = [0u8; 32];
    got.copy_from_slice(mac);
    if !ct_eq(&expected, &got) {
        return None;
    }
    let stream = gossip_keystream(secret, nonce, ciphertext.len());
    let mut body = Vec::with_capacity(ciphertext.len());
    for (b, k) in ciphertext.iter().zip(stream.iter()) {
        body.push(b ^ k);
    }
    Some(body)
}

/// İstemci tarafı: karşı tarafa oda sırrını bildiğimizi kanıtlar ve onun da bildiğini doğrular.
pub async fn client_handshake<W, R>(
    send: &mut W,
    recv: &mut R,
    secret: &[u8; 32],
    my_id: &[u8; 32],
    server_id: &[u8; 32],
) -> Result<()>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let nonce_c = random_nonce();
    send.write_all(MAGIC).await?;
    send.write_all(&nonce_c).await?;
    let mut nonce_s = [0u8; 16];
    recv.read_exact(&mut nonce_s).await?;
    let mac_c = handshake_mac(secret, b"client", my_id, server_id, &nonce_c, &nonce_s);
    send.write_all(&mac_c).await?;
    send.flush().await?;
    let mut mac_s = [0u8; 32];
    recv.read_exact(&mut mac_s).await?;
    let expected = handshake_mac(secret, b"server", my_id, server_id, &nonce_c, &nonce_s);
    if !ct_eq(&expected, &mac_s) {
        bail!("Karşı taraf oda sırrını kanıtlayamadı (sahte peer?)");
    }
    Ok(())
}

/// Sunucu tarafı: bağlanan peer oda sırrını biliyorsa Ok döner.
pub async fn server_handshake<W, R>(
    send: &mut W,
    recv: &mut R,
    secret: &[u8; 32],
    client_id: &[u8; 32],
    my_id: &[u8; 32],
) -> Result<()>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let mut magic = [0u8; 8];
    recv.read_exact(&mut magic).await?;
    if &magic != MAGIC {
        bail!("Geçersiz kimlik doğrulama başlığı");
    }
    let mut nonce_c = [0u8; 16];
    recv.read_exact(&mut nonce_c).await?;
    let nonce_s = random_nonce();
    send.write_all(&nonce_s).await?;
    send.flush().await?;
    let mut mac_c = [0u8; 32];
    recv.read_exact(&mut mac_c).await?;
    let expected = handshake_mac(secret, b"client", client_id, my_id, &nonce_c, &nonce_s);
    if !ct_eq(&expected, &mac_c) {
        bail!("Bağlanan peer oda sırrını bilmiyor");
    }
    let mac_s = handshake_mac(secret, b"server", client_id, my_id, &nonce_c, &nonce_s);
    send.write_all(&mac_s).await?;
    send.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn handshake_succeeds_with_same_secret_and_fails_with_wrong_secret() {
        let secret = generate_room_secret();
        let wrong = generate_room_secret();
        let client_id = [1u8; 32];
        let server_id = [2u8; 32];

        let (mut c_send, mut s_recv) = tokio::io::duplex(256);
        let (mut s_send, mut c_recv) = tokio::io::duplex(256);
        let s = secret;
        let server = tokio::spawn(async move {
            server_handshake(&mut s_send, &mut s_recv, &s, &client_id, &server_id).await
        });
        let client = client_handshake(&mut c_send, &mut c_recv, &secret, &client_id, &server_id).await;
        assert!(client.is_ok());
        assert!(server.await.unwrap().is_ok());

        let (mut c_send, mut s_recv) = tokio::io::duplex(256);
        let (mut s_send, mut c_recv) = tokio::io::duplex(256);
        let server = tokio::spawn(async move {
            server_handshake(&mut s_send, &mut s_recv, &s, &client_id, &server_id).await
        });
        let client = client_handshake(&mut c_send, &mut c_recv, &wrong, &client_id, &server_id).await;
        assert!(server.await.unwrap().is_err());
        assert!(client.is_err());
    }

    #[test]
    fn gossip_seal_detects_tampering_and_wrong_secret() {
        let secret = generate_room_secret();
        let sealed = seal_gossip(&secret, b"merhaba");
        assert_eq!(open_gossip(&secret, &sealed).as_deref(), Some(&b"merhaba"[..]));
        assert!(!sealed.windows(7).any(|w| w == b"merhaba"));
        let mut tampered = sealed.clone();
        tampered[20] ^= 1;
        assert!(open_gossip(&secret, &tampered).is_none());
        assert!(open_gossip(&generate_room_secret(), &sealed).is_none());
        assert!(open_gossip(&secret, b"kisa").is_none());
    }
}
