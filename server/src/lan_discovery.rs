//! Discovery for explicitly LAN-advertised servers. No player names or credentials.
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

const QUERY: &[u8] = b"ASTRA-LAN-1?";
const ANSWER: &[u8] = b"ASTRA-LAN-1!";

fn answer(packet: &[u8], port: u16) -> Option<[u8; 26]> {
    if packet.len() != 26 || !packet.starts_with(QUERY) || packet[24..] != [0, 0] {
        return None;
    }
    let mut result = [0; 26];
    result[..12].copy_from_slice(ANSWER);
    result[12..24].copy_from_slice(&packet[12..24]);
    result[24..].copy_from_slice(&port.to_be_bytes());
    Some(result)
}

pub(crate) fn start(config: &crate::runtime::ServerConfig) -> std::io::Result<()> {
    let Ok(host) = config.advertised_ip.parse::<Ipv4Addr>() else { return Ok(()) };
    if !host.is_private() || config.bind_ip != IpAddr::V4(Ipv4Addr::UNSPECIFIED) {
        return Ok(());
    }
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 31004))?;
    let port = config.auth_port;
    std::thread::Builder::new().name("lobby-discovery".into()).spawn(move || {
        let mut packet = [0; 27];
        let mut window = Instant::now();
        let mut remaining = 32;
        loop {
            let (n, peer) = match socket.recv_from(&mut packet) {
                Ok(message) => message,
                Err(error) => {
                    eprintln!("LAN discovery stopped: {error}");
                    break;
                }
            };
            if !matches!(peer.ip(), IpAddr::V4(ip) if ip.is_private()) {
                continue;
            }
            if window.elapsed() >= Duration::from_secs(1) {
                window = Instant::now();
                remaining = 32;
            }
            if remaining == 0 {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            if let Some(message) = answer(&packet[..n], port) {
                remaining -= 1;
                if let Err(error) = socket.send_to(&message, peer) {
                    eprintln!("LAN discovery reply failed: {error}");
                }
            }
        }
    })?;
    Ok(())
}
