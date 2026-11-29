//! Remote control over the home network: another computer (e.g. a Mac) runs the same screens while this PC does the
//! work. Off until the user turns it on in Settings; then a small server on port 47820 answers only computers on the
//! local network that send the pairing code. Each call is handed to this app's own window (so it runs exactly like a
//! click here), and the app's live events (log, queue, jobs…) are streamed back.
//!
//! The other computer, once connected, sets "client mode": its own background automations stay off, so the same
//! channels are never worked on twice.

use crate::settings::{config_dir, write_atomic};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Listener};

pub const PORT: u16 = 47820;
/// Settings fields that never leave this PC (the other computer sees them masked; saving the mask keeps them).
const SECRETS: [&str; 5] = ["gemini_key", "pexels_key", "pixabay_key", "google_client_secret", "twitch_client_secret"];
const MASK: &str = "••••••••";
/// Events the screens listen to.
const EVENTS: [&str; 11] = ["log", "queue", "queue-state", "jobs-changed", "usage-changed", "smart-pick", "story-changed", "director-changed", "auto-changed", "channel-changed", "remote-ping"];
/// Commands that only make sense on the computer itself.
const LOCAL_ONLY: [&str; 4] = ["remote_status", "remote_enable", "remote_reply", "remote_client"];

static PENDING: Mutex<Option<HashMap<u64, mpsc::Sender<(bool, Value)>>>> = Mutex::new(None);
static SUBS: Mutex<Vec<mpsc::Sender<String>>> = Mutex::new(Vec::new());
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static FAILS: Mutex<(u64, u32)> = Mutex::new((0, 0)); // (minute, failed attempts)
static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn conf_path() -> std::path::PathBuf {
    config_dir().join("remote.json")
}

fn conf() -> Value {
    std::fs::read_to_string(conf_path()).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_else(|| json!({}))
}

fn sha(s: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// A new pairing code: 4 groups of 5 letters/digits without look-alikes (~100 bits).
fn new_code() -> String {
    const A: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut r = [0u8; 20];
    let _ = getrandom::fill(&mut r);
    let s: String = r.iter().map(|b| A[*b as usize % A.len()] as char).collect();
    format!("{}-{}-{}-{}", &s[..5], &s[5..10], &s[10..15], &s[15..])
}

/// This computer only receives calls from the home network (private, link-local or loopback addresses).
pub fn local_peer(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local(),
        IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xfe00) == 0xfc00 || (v.segments()[0] & 0xffc0) == 0xfe80
            || v.to_ipv4_mapped().is_some_and(|m| local_peer(&IpAddr::V4(m))),
    }
}

/// The addresses another computer on the network can use to reach this one.
fn lan_addresses() -> Vec<String> {
    // The route the system would use to reach the internet shows the main network address (nothing is sent).
    let mut out = vec![];
    if let Ok(s) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if s.connect("8.8.8.8:53").is_ok() {
            if let Ok(a) = s.local_addr() {
                out.push(a.ip().to_string());
            }
        }
    }
    out
}

fn host_name() -> String {
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "this PC".into())
}

/// For Settings: is it on, and how to reach it.
pub fn status() -> Value {
    let c = conf();
    json!({"enabled": c["enabled"] == true, "running": RUNNING.load(std::sync::atomic::Ordering::SeqCst), "port": PORT,
           "addresses": lan_addresses(), "host": host_name(), "client": client_mode()})
}

/// Turns remote control on (returns a fresh pairing code, shown once) or off.
pub fn enable(app: &AppHandle, on: bool) -> Result<Value> {
    let mut c = conf();
    c["enabled"] = on.into();
    let code = if on {
        let code = new_code();
        c["code_sha256"] = sha(&code).into();
        Some(code)
    } else {
        c.as_object_mut().map(|m| m.remove("code_sha256"));
        None
    };
    write_atomic(&conf_path(), &c.to_string())?;
    if on {
        start(app.clone());
    }
    let mut s = status();
    s["code"] = code.into();
    Ok(s)
}

/// This computer is a remote screen for another one: its own background automations stay off.
pub fn client_mode() -> bool {
    conf()["client"] == true
}

pub fn set_client(on: bool) -> Result<()> {
    let mut c = conf();
    c["client"] = on.into();
    write_atomic(&conf_path(), &c.to_string())
}

/// The window's answer to a call it was handed.
pub fn reply(id: u64, ok: bool, value: Value) {
    if let Some(tx) = PENDING.lock().unwrap().as_mut().and_then(|m| m.remove(&id)) {
        let _ = tx.send((ok, value));
    }
}

/// Starts the server if it is turned on (once). Live events are forwarded to every connected screen.
pub fn start(app: AppHandle) {
    if conf()["enabled"] != true || RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    for name in EVENTS {
        app.listen_any(name, move |e| broadcast(name, e.payload()));
    }
    std::thread::spawn(move || {
        let listener = match TcpListener::bind(("0.0.0.0", PORT)) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("remote control could not start: {e}");
                RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
                return;
            }
        };
        for stream in listener.incoming().flatten() {
            if conf()["enabled"] != true {
                continue; // turned off: answer nobody (the port closes when the app restarts)
            }
            let app = app.clone();
            std::thread::spawn(move || {
                let _ = handle(stream, &app);
            });
        }
    });
}

fn broadcast(name: &str, payload: &str) {
    let line = json!({"event": name, "payload": serde_json::from_str::<Value>(payload).unwrap_or(Value::Null)}).to_string();
    SUBS.lock().unwrap().retain(|tx| tx.send(line.clone()).is_ok());
}

const CORS: &str = "Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Authorization, Content-Type\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Private-Network: true\r\n";

fn respond(s: &mut TcpStream, code: u16, ctype: &str, body: &[u8]) -> Result<()> {
    let reason = match code { 200 => "OK", 204 => "No Content", 206 => "Partial Content", 400 => "Bad Request", 401 => "Unauthorized", 403 => "Forbidden", 404 => "Not Found", 429 => "Too Many Requests", _ => "Error" };
    write!(s, "HTTP/1.1 {code} {reason}\r\n{CORS}Content-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())?;
    s.write_all(body)?;
    Ok(())
}

/// Checks the pairing code (header, or `t=` for images and the event stream, which cannot send headers). Too many
/// wrong codes in a minute lock everyone out for that minute.
fn authorized(headers: &HashMap<String, String>, query: &HashMap<String, String>) -> Result<bool, u16> {
    let want = conf()["code_sha256"].as_str().unwrap_or("").to_string();
    let now = crate::youtube::now_secs() / 60;
    {
        let f = FAILS.lock().unwrap();
        if f.0 == now && f.1 >= 20 {
            return Err(429);
        }
    }
    let given = headers.get("authorization").and_then(|h| h.strip_prefix("Bearer ")).map(String::from).or_else(|| query.get("t").cloned()).unwrap_or_default();
    let ok = !want.is_empty() && !given.is_empty() && eq_ct(sha(given.trim()).as_bytes(), want.as_bytes());
    if !ok {
        let mut f = FAILS.lock().unwrap();
        *f = if f.0 == now { (now, f.1 + 1) } else { (now, 1) };
    }
    Ok(ok)
}

/// Constant-time comparison (no early exit that would leak how much of the code matched).
fn eq_ct(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len()).then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        match (b[i], hex) {
            (_, Some(v)) => {
                out.push(v);
                i += 3;
            }
            (b'+', _) => {
                out.push(b' ');
                i += 1;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into()
}
fn handle(mut s: TcpStream, app: &AppHandle) -> Result<()> {
    let peer = s.peer_addr()?.ip();
    s.set_read_timeout(Some(Duration::from_secs(20)))?;
    if !local_peer(&peer) {
        return respond(&mut s, 403, "text/plain", b"home network only");
    }
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    let (path, qs) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let query: HashMap<String, String> = qs.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (decode(k), decode(v))).collect();
    if method == "OPTIONS" {
        return respond(&mut s, 204, "text/plain", b"");
    }
    match authorized(&headers, &query) {
        Err(code) => return respond(&mut s, code, "text/plain", b"too many wrong codes; wait a minute"),
        Ok(false) => return respond(&mut s, 401, "text/plain", b"wrong pairing code"),
        Ok(true) => {}
    }
    match (method.as_str(), path) {
        ("POST", "/call") => {
            let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
            if len > 4 << 20 {
                return respond(&mut s, 400, "text/plain", b"too large");
            }
            let mut body = vec![0u8; len];
            r.read_exact(&mut body)?;
            let req: Value = serde_json::from_slice(&body).unwrap_or_default();
            let (ok, value) = call(app, req["cmd"].as_str().unwrap_or(""), req["args"].clone());
            respond(&mut s, 200, "application/json", json!({"ok": ok, "value": value}).to_string().as_bytes())
        }
        ("GET", "/events") => {
            write!(s, "HTTP/1.1 200 OK\r\n{CORS}Content-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n")?;
            let (tx, rx) = mpsc::channel::<String>();
            SUBS.lock().unwrap().push(tx);
            s.write_all(b": connected\n\n")?;
            loop {
                match rx.recv_timeout(Duration::from_secs(20)) {
                    Ok(line) => s.write_all(format!("data: {line}\n\n").as_bytes())?,
                    Err(mpsc::RecvTimeoutError::Timeout) => s.write_all(b": keep-alive\n\n")?, // also notices a closed screen
                    Err(_) => return Ok(()),
                }
            }
        }
        ("GET", "/file") => serve_file(&mut s, query.get("path").map(String::as_str).unwrap_or(""), headers.get("range").map(String::as_str)),
        _ => respond(&mut s, 404, "text/plain", b"not found"),
    }
}

/// Hands one call to this app's window and waits for its answer (long tasks may take hours).
fn call(app: &AppHandle, cmd: &str, mut args: Value) -> (bool, Value) {
    if cmd.is_empty() || LOCAL_ONLY.contains(&cmd) {
        return (false, "not available from another computer".into());
    }
    if cmd == "save_settings" {
        // Masked secrets coming back keep the real ones that live only here.
        let current = serde_json::to_value(crate::settings::Settings::load()).unwrap_or_default();
        for k in SECRETS {
            if args["settings"][k] == MASK {
                args["settings"][k] = current[k].clone();
            }
        }
    }
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let (tx, rx) = mpsc::channel();
    PENDING.lock().unwrap().get_or_insert_with(HashMap::new).insert(id, tx);
    if app.emit_to("main", "remote-call", json!({"id": id, "cmd": cmd, "args": args})).is_err() {
        return (false, "the AIYT Studio window on the PC is closed".into());
    }
    match rx.recv_timeout(Duration::from_secs(8 * 3600)) {
        Ok((ok, mut v)) => {
            if ok && cmd == "get_settings" {
                for k in SECRETS {
                    if v[k].as_str().is_some_and(|x| !x.is_empty()) {
                        v[k] = MASK.into();
                    }
                }
            }
            (ok, v)
        }
        Err(_) => {
            PENDING.lock().unwrap().as_mut().map(|m| m.remove(&id));
            (false, "no answer from the PC's window".into())
        }
    }
}

/// Thumbnails and videos for the remote screens: only files inside the app's own output folder, with byte ranges so
/// videos can be scrubbed.
fn serve_file(s: &mut TcpStream, path: &str, range: Option<&str>) -> Result<()> {
    let root = std::fs::canonicalize(crate::settings::out_dir())?;
    let Ok(p) = std::fs::canonicalize(path) else { return respond(s, 404, "text/plain", b"not found") };
    if !p.starts_with(&root) || !p.is_file() {
        return respond(s, 403, "text/plain", b"outside the app's folder");
    }
    let ctype = match p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "mp4" => "video/mp4",
        "webp" => "image/webp",
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    };
    let mut f = std::fs::File::open(&p)?;
    let total = f.metadata()?.len();
    let (start, end) = match range.and_then(|r| r.strip_prefix("bytes=")).and_then(|r| r.split_once('-')) {
        Some((a, b)) => {
            let a: u64 = a.parse().unwrap_or(0);
            let b: u64 = b.parse().unwrap_or(total.saturating_sub(1)).min(total.saturating_sub(1));
            if a > b || a >= total {
                bail!("bad range");
            }
            (a, b)
        }
        None => (0, total.saturating_sub(1)),
    };
    let len = if total == 0 { 0 } else { end - start + 1 };
    let status = if range.is_some() { "206 Partial Content" } else { "200 OK" };
    write!(s, "HTTP/1.1 {status}\r\n{CORS}Content-Type: {ctype}\r\nAccept-Ranges: bytes\r\nContent-Length: {len}\r\n")?;
    if range.is_some() {
        write!(s, "Content-Range: bytes {start}-{end}/{total}\r\n")?;
    }
    write!(s, "Connection: close\r\n\r\n")?;
    use std::io::Seek;
    f.seek(std::io::SeekFrom::Start(start))?;
    std::io::copy(&mut f.take(len), s)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_home_network_is_answered() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        for ok in ["192.168.1.20", "10.0.0.4", "172.16.5.5", "127.0.0.1", "169.254.3.3", "::1", "fe80::1", "fd12::1", "::ffff:192.168.0.9"] {
            assert!(local_peer(&ip(ok)), "{ok}");
        }
        for bad in ["8.8.8.8", "100.64.0.1", "2001:4860::8888", "::ffff:8.8.8.8"] {
            assert!(!local_peer(&ip(bad)), "{bad}");
        }
    }

    #[test]
    fn codes_are_long_and_compared_safely() {
        let c = new_code();
        assert_eq!(c.len(), 23);
        assert_ne!(c, new_code());
        assert!(eq_ct(sha(&c).as_bytes(), sha(&c).as_bytes()));
        assert!(!eq_ct(sha(&c).as_bytes(), sha("x").as_bytes()));
        assert_eq!(decode("a%20b+c%2Fd"), "a b c/d");
    }
}
