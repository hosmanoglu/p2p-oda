//! p2p-oda-cli: Komut satırından sunucusuz oda kurma, biletle katılma,
//! iki yönlü hole punch (Offer/Answer), yazışma ve BLAKE3 dosya aktarımı.

use anyhow::{Context, Result};
use p2p_oda_core::node::{NodeConfig, RoomEvent, RoomNode};
use p2p_oda_core::protocol::FileOffer;
use p2p_oda_core::safe_path::safe_file_name;
use p2p_oda_core::ticket::{AnswerTicket, RoomTicket};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::Mutex;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        print_usage();
        return Ok(());
    }

    let mode = args[1].as_str();
    let mut name = "Kullanici".to_string();
    let mut room = "p2p-oda".to_string();
    let mut ticket_str: Option<String> = None;
    let mut enable_stun = true;
    let mut enable_upnp = true;
    let mut ephemeral = false;
    let mut data_dir: Option<PathBuf> = None;

    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--name" if i + 1 < args.len() => {
                name = args[i + 1].clone();
                i += 2;
            }
            "--room" if i + 1 < args.len() => {
                room = args[i + 1].clone();
                i += 2;
            }
            "--ticket" if i + 1 < args.len() => {
                ticket_str = Some(args[i + 1].clone());
                i += 2;
            }
            "--no-stun" => {
                enable_stun = false;
                i += 1;
            }
            "--ephemeral" => {
                ephemeral = true;
                i += 1;
            }
            "--data-dir" if i + 1 < args.len() => {
                data_dir = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--no-upnp" => {
                enable_upnp = false;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let cfg = NodeConfig {
        display_name: name,
        enable_upnp,
        enable_stun,
        enable_lan_discovery: true,
    };

    let node = if ephemeral {
        RoomNode::start(cfg).await?
    } else {
        // CLI, arayüzle aynı anda çalışabilsin diye ayrı bir kalıcı kimlik kullanır.
        let dir = match data_dir {
            Some(d) => d,
            None => p2p_oda_core::storage::default_data_dir()?.join("cli"),
        };
        RoomNode::start_persistent(cfg, dir).await?
    };
    println!("Düğüm hazır (Sıfır Sunucu / Relay Kapalı)");
    println!("EndpointId: {}", node.endpoint_id());
    println!("Keşfedilen adresler:");
    for a in node.discovery.prioritized_addrs() {
        println!("  - [{}] {}", a.kind.label(), a.addr);
    }

    match mode {
        "create" => {
            let ticket = node.create_room(room.clone()).await?;
            let encoded = ticket.encode()?;
            println!(
                "
=== ODA BİLETİ (OFFER) ==="
            );
            println!("{encoded}");
            println!(
                "==========================
"
            );
            println!(
                "Komutlar: mesaj yazıp Enter | /answer <kod> | /file <yol> | /dl <no> <hedef> | /quit"
            );
        }
        "join" => {
            let raw = ticket_str.context("--ticket <BILET> gerekli")?;
            let ticket = RoomTicket::decode(&raw)?;
            let answer = node.join_room(&ticket).await?;
            let ans_enc = answer.encode()?;
            println!(
                "
'{}' odasına katılım başlatıldı.",
                ticket.room_name
            );
            println!("=== YANIT BİLETİ (ANSWER - Hole Punch gerekirse karşıya gönder) ===");
            println!("{ans_enc}");
            println!(
                "===================================================================
"
            );
            println!("Komutlar: mesaj yazıp Enter | /file <yol> | /dl <no> <hedef> | /quit");
        }
        _ => {
            print_usage();
            return Ok(());
        }
    }

    let offers: Arc<Mutex<Vec<FileOffer>>> = Arc::new(Mutex::new(Vec::new()));
    let offers_rx = Arc::clone(&offers);
    let mut events = node.subscribe_events();

    tokio::spawn(async move {
        while let Ok(ev) = events.recv().await {
            match ev {
                RoomEvent::PeerConnected { peer_id, kind } => {
                    println!(
                        "[BAĞLANDI] {} ({})",
                        &peer_id[..peer_id.len().min(10)],
                        kind.label()
                    );
                }
                RoomEvent::PeerDisconnected { peer_id } => {
                    println!("[AYRILDI] {}", &peer_id[..peer_id.len().min(10)]);
                }
                RoomEvent::ChatReceived {
                    sender_name, text, ..
                } => {
                    println!("[{sender_name}]: {text}");
                }
                RoomEvent::FileOffered(offer) => {
                    let mut list = offers_rx.lock().await;
                    let idx = list.len();
                    println!(
                        "[DOSYA #{idx}] {} ({} byte) — Gönderen: {} | İndirmek için: /dl {idx} ./{}",
                        offer.name,
                        offer.size,
                        offer.seeder_name,
                        safe_file_name(&offer.name)
                    );
                    list.push(offer);
                }
                RoomEvent::FileDownloaded {
                    saved_path, bytes, ..
                } => {
                    println!(
                        "[İNDİRİLDİ] {} ({bytes} byte, BLAKE3 doğrulandı)",
                        saved_path.display()
                    );
                }
                RoomEvent::SystemNotice(msg) => {
                    println!("[SİSTEM] {msg}");
                }
                _ => {}
            }
        }
    });

    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "/quit" {
            break;
        } else if let Some(ans_raw) = trimmed.strip_prefix("/answer ") {
            match AnswerTicket::decode(ans_raw) {
                Ok(ans) => {
                    if let Err(e) = node.apply_answer_ticket(&ans).await {
                        eprintln!("Yanıt bileti hatası: {e}");
                    }
                }
                Err(e) => eprintln!("Geçersiz yanıt bileti: {e}"),
            }
        } else if let Some(path_str) = trimmed.strip_prefix("/file ") {
            let path = PathBuf::from(path_str.trim());
            match node.share_file(&path).await {
                Ok(o) => println!(
                    "[PAYLAŞILDI] {} ({} byte, BLAKE3: {}...)",
                    o.name,
                    o.size,
                    &o.blake3_hex[..12]
                ),
                Err(e) => eprintln!("Dosya paylaşım hatası: {e}"),
            }
        } else if let Some(rest) = trimmed.strip_prefix("/dl ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 2 {
                eprintln!("Kullanım: /dl <no> <hedef_dosya>");
                continue;
            }
            let Ok(idx) = parts[0].parse::<usize>() else {
                eprintln!("Geçersiz dosya numarası");
                continue;
            };
            let dest = PathBuf::from(parts[1]);
            let offer = { offers.lock().await.get(idx).cloned() };
            match offer {
                Some(o) => {
                    if let Err(e) = node.download_file(&o, &dest).await {
                        eprintln!("İndirme hatası: {e}");
                    }
                }
                None => eprintln!("Dosya #{idx} bulunamadı"),
            }
        } else if let Err(e) = node.send_chat(trimmed.to_string()).await {
            eprintln!("Mesaj gönderilemedi: {e}");
        }
    }

    node.shutdown().await?;
    Ok(())
}

fn print_usage() {
    println!("p2p-oda-cli (Sunucusuz P2P Görüşme & Dosya Aktarımı)");
    println!("  Oda kur:   p2p-oda-cli create --name <AD> --room <ODA> [--no-stun] [--no-upnp]");
    println!(
        "  Katıl:     p2p-oda-cli join --name <AD> --ticket <p2poda1:...> [--no-stun] [--no-upnp]"
    );
}
