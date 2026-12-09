//! catchzap: a minimal listener for zap() messages. Logs every incoming request and answers 204.
//!
//! Listens on 127.0.0.1:35357 (the port zap() posts to); set ZAP_PORT to change it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                thread::spawn(move || {
                    if let Err(err) = handle(stream) {
                        eprintln!("catchzap: connection error: {err}");
                    }
                });
            }
            Err(err) => eprintln!("catchzap: accept failed: {err}"),
        }
    }
}

fn handle(mut stream: TcpStream) -> std::io::Result<()> {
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

    log_request(&peer, request_line.trim_end(), &headers, &body);
    Ok(())
}

fn respond(stream: &mut TcpStream, status: &str) -> std::io::Result<()> {
    write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
    stream.flush()
}

fn log_request(peer: &str, request_line: &str, headers: &[(String, String)], body: &[u8]) {
    let mut out = format!("\n=== [{}] {request_line} from {peer} ===\n", clock());
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\n"));
    }
    if !body.is_empty() {
        out.push('\n');
        match serde_json::from_slice::<serde_json::Value>(body) {
            Ok(json) => out.push_str(&serde_json::to_string_pretty(&json).unwrap_or_default()),
            Err(_) => out.push_str(&String::from_utf8_lossy(body)),
        }
        out.push('\n');
    }
    print!("{out}");
}

fn clock() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("{:02}:{:02}:{:02} UTC", secs / 3600 % 24, secs / 60 % 60, secs % 60)
}
