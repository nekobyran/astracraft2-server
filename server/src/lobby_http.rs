//! Read-only HTTP endpoint that publishes the lobby room list.
//!
//! The admin API is bound to loopback, so other devices cannot reach its
//! `/api/lobby/rooms`. This listener binds `config.bind_ip` and serves the same
//! room data with a hand-rolled HTTP/1.0-1.1 implementation: plain
//! `TcpListener`, one thread per connection, no extra dependencies.

use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::lobby_rooms::LobbyStore;

const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Caps a single request head so an idle or abusive client cannot grow memory.
const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// Binds `bind_ip:port` and serves requests on a background thread.
///
/// The listener is bound synchronously so a port conflict surfaces at startup.
pub fn spawn(bind_ip: IpAddr, port: u16, db_path: &Path) -> std::io::Result<()> {
    let listener = TcpListener::bind((bind_ip, port))?;
    serve_in_background(listener, db_path.to_path_buf());
    Ok(())
}

/// Serves an already-bound listener on a background thread. Tests use this to
/// bind `127.0.0.1:0` and learn the port before serving.
pub(crate) fn serve_in_background(listener: TcpListener, db_path: PathBuf) {
    std::thread::spawn(move || serve_listener(listener, db_path));
}

fn serve_listener(listener: TcpListener, db_path: PathBuf) {
    let limits = crate::connection_budget::ListenerBudget::default();
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let Ok(peer) = stream.peer_addr() else { continue };
                let Some(lease) = limits.acquire(peer.ip()) else { continue };
                let db_path = db_path.clone();
                if let Err(error) = std::thread::Builder::new().spawn(move || {
                    let _lease = lease;
                    if handle_connection(stream, &db_path).is_err() {
                        // Fixed text only; request contents never reach the log.
                        eprintln!("lobby http connection closed");
                    }
                }) {
                    eprintln!("lobby worker unavailable: {error}");
                }
            }
            Err(_) => eprintln!("lobby http accept failed"),
        }
    }
}

fn handle_connection(mut stream: TcpStream, db_path: &Path) -> std::io::Result<()> {
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    stream.set_write_timeout(Some(READ_TIMEOUT))?;
    let head = read_request_head(&mut stream)?;
    let response = route(&head, db_path);
    stream.write_all(&response)?;
    stream.flush()?;
    let _ = stream.shutdown(std::net::Shutdown::Both);
    Ok(())
}

/// Reads until the blank line that ends the request head. Any body is ignored.
fn read_request_head(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buffer = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    let deadline = std::time::Instant::now() + READ_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(remaining))?;
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        let overlap = buffer.len().saturating_sub(3);
        if buffer.len() + read > MAX_REQUEST_BYTES {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer[overlap..].windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    Ok(buffer)
}

fn route(head: &[u8], db_path: &Path) -> Vec<u8> {
    let Some(request_line) = head.split(|byte| *byte == b'\n').next().map(|line| {
        String::from_utf8_lossy(line)
            .trim_end_matches('\r')
            .to_owned()
    }) else {
        return response(400, "text/plain", b"bad request");
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    if method.is_empty() || target.is_empty() {
        return response(400, "text/plain", b"bad request");
    }
    let path = target.split('?').next().unwrap_or(target);
    if method != "GET" {
        return response(405, "text/plain", b"method not allowed");
    }
    match path {
        "/api/lobby/rooms" => match LobbyStore::open(db_path).and_then(|store| store.rooms()) {
            Ok(rooms) => match serde_json::to_vec(&rooms) {
                Ok(body) => response(200, "application/json", &body),
                Err(_) => response(500, "text/plain", b"internal error"),
            },
            Err(_) => response(500, "text/plain", b"internal error"),
        },
        "/health" => response(200, "application/json", br#"{"status":"ready"}"#),
        _ => response(404, "text/plain", b"not found"),
    }
}

fn response(status: u16, content_type: &str, body: &[u8]) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut encoded = head.into_bytes();
    encoded.extend_from_slice(body);
    encoded
}


