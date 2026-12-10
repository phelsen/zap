//! catchzap: a minimal listener for zap() messages. Logs every incoming request and answers 204.
//!
//! Listens on 127.0.0.1:35357 (the port zap() posts to); set ZAP_PORT to change it.

// A release build on Windows is a GUI app: no console window opens next to it.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod ui;

const MAX_BODY_BYTES: usize = 50 * 1024 * 1024;

fn main() {
    let port = std::env::var("ZAP_PORT").ok().and_then(|p| p.parse::<u16>().ok()).unwrap_or(35357);
    let address = format!("127.0.0.1:{port}");

    let listener = match TcpListener::bind(&address) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("catchzap: cannot listen on {address}: {err}");
            std::process::exit(1);
        }
    };
    println!("catchzap listening on http://{address}");

    let (sender, receiver) = async_channel::unbounded();
    // GPUI must run on the main thread; accepting requests must not block it.
    thread::spawn(move || listen(listener, sender));
    ui::run(receiver, format!("http://{address}"));
}

fn listen(listener: TcpListener, sender: async_channel::Sender<LogEntry>) {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let sender = sender.clone();
                thread::spawn(move || {
                    if let Err(err) = handle(stream, &sender) {
                        eprintln!("catchzap: connection error: {err}");
                    }
                });
            }
            Err(err) => eprintln!("catchzap: accept failed: {err}"),
        }
    }
}

fn handle(mut stream: TcpStream, sender: &async_channel::Sender<LogEntry>) -> std::io::Result<()> {
    // Stamp the arrival now: a large body takes longer to process than a later small one.
    let received = SystemTime::now();
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_else(|_| "?".into());
    let mut reader = BufReader::new(stream.try_clone()?);

    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }

    let mut headers = Vec::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let (name, value) = (name.trim().to_string(), value.trim().to_string());
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
        }
    }

    if content_length > MAX_BODY_BYTES {
        return respond(&mut stream, "413 Payload Too Large");
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body)?;

    // Answer first: zap() gives up after 200 ms.
    respond(&mut stream, "204 No Content")?;

    let entry = LogEntry::new(received, &peer, request_line.trim_end(), &headers, &body);
    print!("{}", entry.text);
    // A closed window disconnects the receiver; the HTTP response is already sent.
    let _ = sender.try_send(entry);
    Ok(())
}

fn respond(stream: &mut TcpStream, status: &str) -> std::io::Result<()> {
    write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
    stream.flush()
}

pub(crate) struct LogEntry {
    /// The console rendering of the request, printed to stdout.
    pub(crate) text: String,
    pub(crate) received: SystemTime,
    pub(crate) time: String,
    pub(crate) request_line: String,
    pub(crate) peer: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Body,
    pub(crate) body_len: usize,
}

pub(crate) enum Body {
    Empty,
    Json(serde_json::Value),
    Text(String),
}

impl LogEntry {
    fn new(received: SystemTime, peer: &str, request_line: &str, headers: &[(String, String)], body: &[u8]) -> Self {
        let time = clock(received);
        let mut out = format!("\n=== [{time}] {request_line} from {peer} ===\n");
        for (name, value) in headers {
            out.push_str(&format!("{name}: {value}\n"));
        }
        let parsed = if body.is_empty() {
            Body::Empty
        } else {
            out.push('\n');
            let parsed = match serde_json::from_slice::<serde_json::Value>(body) {
                Ok(json) => {
                    out.push_str(&serde_json::to_string_pretty(&json).unwrap_or_default());
                    Body::Json(json)
                }
                Err(_) => {
                    let text = String::from_utf8_lossy(body).into_owned();
                    out.push_str(&text);
                    Body::Text(text)
                }
            };
            out.push('\n');
            parsed
        };
        Self {
            text: out,
            received,
            time,
            request_line: request_line.to_owned(),
            peer: peer.to_owned(),
            headers: headers.to_vec(),
            body: parsed,
            body_len: body.len(),
        }
    }
}

fn clock(time: SystemTime) -> String {
    let secs = time.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("{:02}:{:02}:{:02} UTC", secs / 3600 % 24, secs / 60 % 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_entry_formats_json_and_headers() {
        let entry = LogEntry::new(SystemTime::now(), "peer", "POST / HTTP/1.1", &[("Content-Type".into(), "application/json".into())], br#"{"z":1,"a":2}"#);
        assert!(entry.text.contains("POST / HTTP/1.1 from peer"));
        assert!(entry.text.contains("Content-Type: application/json\n"));
        assert!(entry.text.contains("{\n  \"z\": 1,\n  \"a\": 2\n}"));
    }

    #[test]
    fn log_entry_preserves_non_json_and_empty_bodies() {
        let text = LogEntry::new(SystemTime::now(), "peer", "POST /", &[], b"plain \xff").text;
        assert!(text.ends_with("\nplain \u{fffd}\n"));
        let empty = LogEntry::new(SystemTime::now(), "peer", "POST /", &[], b"").text;
        assert!(empty.ends_with("from peer ===\n"));
    }

    #[test]
    fn request_is_acknowledged_and_sent_to_the_view() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let (sender, receiver) = async_channel::unbounded();
        let worker = thread::spawn(move || handle(stream, &sender).unwrap());

        client.write_all(b"POST / HTTP/1.1\r\nContent-Length: 7\r\n\r\n{\"x\":1}").unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        worker.join().unwrap();

        assert!(response.starts_with("HTTP/1.1 204 No Content\r\n"));
        assert!(receiver.try_recv().unwrap().text.contains("{\n  \"x\": 1\n}"));
    }
}
