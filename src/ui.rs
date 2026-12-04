//! `ccp ui`: serves the live view (assets/live.html, built into the binary:
//! WebGPU graph, no framework) and the live feed on localhost. `ccp ui --ensure` starts it in the
//! background only when nothing is listening on the port yet.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use anyhow::Context;

use crate::live;

/// 6000 would be nicer, but browsers refuse it (ERR_UNSAFE_PORT, X11).
pub const DEFAULT_PORT: u16 = 6001;

pub fn port() -> u16 {
    std::env::var("CCP_UI_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT)
}

pub fn listening(port: u16) -> bool {
    TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(150)).is_ok()
}

/// Starts `ccp ui` in the background unless something already listens on
/// the port. Returns the URL either way.
pub fn ensure(port: u16) -> anyhow::Result<String> {
    let url = format!("http://localhost:{port}/");
    if listening(port) {
        return Ok(url);
    }
    let exe = std::env::current_exe().context("cannot find the ccp binary")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["ui", "--port", &port.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        // Own process group: outlives the hook or shell that started it.
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().context("cannot start the UI server")?;
    for _ in 0..20 {
        if listening(port) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(url)
}

pub fn serve(port: u16) -> anyhow::Result<String> {
    let listener = TcpListener::bind(("127.0.0.1", port)).with_context(|| format!("port {port} is busy"))?;
    eprintln!("ccp: live view at http://localhost:{port}/");
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || {
            let _ = handle(stream);
        });
    }
    Ok(String::new())
}

const LIVE_HTML: &str = include_str!("../assets/live.html");
const FAVICON: &str = include_str!("../assets/favicon.svg");

fn handle(mut stream: TcpStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut line = String::new();
    let mut reader = BufReader::new(stream.try_clone()?);
    reader.read_line(&mut line)?;
    let mut origin_ok = true;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? <= 2 {
            break;
        }
        // Only the page itself may clear history, not other sites.
        let lower = h.to_ascii_lowercase();
        if let Some(o) = lower.strip_prefix("origin:") {
            let o = o.trim();
            origin_ok = o.starts_with("http://localhost:") || o.starts_with("http://127.0.0.1:");
        }
    }
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
    let head = method == "HEAD";
    let path = target.split(['?', '#']).next().unwrap_or("/");
    match (method, path) {
        ("POST", "/ccp-clear") if origin_ok => match live::clear_current() {
            Some(()) => respond(&mut stream, "200 OK", "text/plain", b"cleared", false),
            None => respond(&mut stream, "404 Not Found", "text/plain", b"no feed", false),
        },
        ("POST", "/ccp-prune") if origin_ok => match live::prune_current() {
            Some(names) => respond(&mut stream, "200 OK", "text/plain", names.join(",").as_bytes(), false),
            None => respond(&mut stream, "404 Not Found", "text/plain", b"no feed", false),
        },
        ("GET" | "HEAD", "/ccp-live.json") => match live::live_path().and_then(|p| std::fs::read(p).ok()) {
            Some(body) => respond(&mut stream, "200 OK", "application/json", &body, head),
            None => respond(&mut stream, "404 Not Found", "text/plain", b"no live feed yet", head),
        },
        ("GET" | "HEAD", "/favicon.svg") => respond(&mut stream, "200 OK", "image/svg+xml", FAVICON.as_bytes(), head),
        ("GET" | "HEAD", _) => respond(&mut stream, "200 OK", "text/html; charset=utf-8", LIVE_HTML.as_bytes(), head),
        _ => respond(&mut stream, "405 Method Not Allowed", "text/plain", b"no", false),
    }
}

fn respond(stream: &mut TcpStream, status: &str, ctype: &str, body: &[u8], head: bool) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    if !head {
        stream.write_all(body)?;
    }
    stream.flush()
}
