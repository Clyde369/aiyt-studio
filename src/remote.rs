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

/// Saving settings that came back masked keeps the real secrets saved here (a screen never sees them, and a screen
/// passing a phone's save on to the PC never swaps in its own).
pub fn keep_masked(new: &mut Value, saved: &Value) {
    for k in SECRETS {
        if new[k] == MASK {
            new[k] = saved[k].clone();
        }
    }
}
/// Events the screens listen to.
const EVENTS: [&str; 14] = ["voice-tips", "news", "log", "queue", "queue-state", "jobs-changed", "usage-changed", "smart-pick", "story-changed", "director-changed", "auto-changed", "autopilot-changed", "channel-changed", "remote-ping"];
/// The app's own commands another computer may run (everything on its screens). Anything else, including Tauri's
/// built-in plugin commands and the remote-control settings themselves, is refused.
pub const ALLOWED: &[&str] = &[
    "get_settings", "save_settings", "app_info", "open_link", "yt_channel", "yt_connect", "yt_disconnect", "suggest_niches", "research", "generate",
    "retry_job", "list_jobs", "save_job_meta", "delete_job", "delete_unfinished", "open_job_folder", "upload", "autopilot", "fetch_comments", "reply_comment", "skip_comment",
    "brand_concepts", "brand_backup", "brand_review", "brand_apply", "brand_rollback",
    "find_clips", "channel_clips", "twitch_clips", "make_clips", "rebrand", "brand_art", "apply_brand", "cancel_task", "usage_summary", "list_models",
    "channel_ideas", "analytics", "preview_voice", "kokoro_voices", "piper_voices", "gpu_status", "setup_gpu_voice", "trends_now", "trend_picks",
    "watch_video", "studio_insights", "auto_status", "auto_run_now", "smart_picks", "dismiss_pick", "check_growth", "monetization", "published_status",
    "list_channels", "sync_channels", "switch_channel", "pending_kit", "niche_finder", "launch_channel", "quick_batch", "flux_status", "setup_flux", "check_update",
    "upload_status", "story_status", "story_prefs", "setup_story_tools", "story_research", "story_new", "story_make", "story_delete", "story_extend",
    "formula_get", "formula_analyse", "formula_make", "formula_auto", "forecast", "live_stats", "queue_state", "queue_remove", "channels_overview",
    "director_status", "director_brief", "director_discover", "director_add", "director_competitor", "director_ask", "director_set",
    "set_auto_publish", "director_make", "autopilot_status", "autopilot_set", "autopilot_channel",
    "brain_status", "brain_set", "brain_think", "brain_on", "remote_where", "voice_overview", "voice_suggest", "voice_apply", "factory_status", "factory_limits", "factory_balance", "flow_approve", "stop_job", "reupload", "write_package", "news_list", "news_check", "news_seen", "news_dismiss", "news_make", "mission_get", "mission_set", "upload_timers", "flow_plan", "flow_add", "flow_list", "flow_chunk", "flow_make",
    "vod_analyze", "vod_make", "vod_report", "vod_preview", "vod_trim", "vod_queue_list", "vod_queue_add", "vod_queue_start", "vod_queue_cancel",
    "vod_queue_remove", "vod_make_many",
    "faceless_list", "faceless_get", "faceless_start", "faceless_source_add", "faceless_source_remove", "faceless_watch", "faceless_set",
    "faceless_reference_add", "faceless_reference_remove", "faceless_style", "faceless_rank", "faceless_drafts", "faceless_brand_report", "faceless_apply",
    "faceless_cancel", "faceless_pilot_start", "faceless_approve", "faceless_mode", "faceless_pause", "faceless_evaluate",
];
/// Only this app's own screens may call (never a web page in a browser): Windows and macOS app origins.
const ORIGINS: [&str; 3] = ["http://tauri.localhost", "https://tauri.localhost", "tauri://localhost"];
const SESSION_SECS: u64 = 12 * 3600;

static PENDING: Mutex<Option<HashMap<u64, mpsc::Sender<(bool, Value)>>>> = Mutex::new(None);
static SUBS: Mutex<Vec<mpsc::Sender<String>>> = Mutex::new(Vec::new());
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// Failed logins per computer: (minute, count). A wrong guesser only locks out itself.
static FAILS: Mutex<Option<HashMap<IpAddr, (u64, u32)>>> = Mutex::new(None);
/// Login challenges (nonce -> expiry) and sessions (sha256 of token -> expiry). Kept in memory: a restart signs out.
/// Challenges are self-checking (signed with a secret made at start-up, bound to the asking computer and the minute),
/// so there is no shared list anyone could fill. Used ones are remembered for their last minute so none works twice.
static SECRET: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static USED: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
/// sha256(token) -> (expiry, fingerprint of the pairing code it was made with): a new code or turning the switch off
/// ends every earlier session.
static SESSIONS: Mutex<Option<HashMap<String, (u64, String)>>> = Mutex::new(None);
static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// A screen whose PC is off makes shorts itself (set by its window; in memory only, so a restart starts as a screen).
static FALLBACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Where this screen reaches its PC (the relay or the PC), for checking it again right before automated work.
static PC_HOST: Mutex<String> = Mutex::new(String::new());
/// This PC-off stretch (random, new each time the screen falls back; "" while it doesn't). Kept on every short the
/// screen's autopilot makes: one made in another stretch, or before a restart, is never posted by it.
static STRETCH: Mutex<String> = Mutex::new(String::new());
/// The window saw the PC itself down behind a working relay (not merely the relay gone): only then may this screen automate.
static AUTOMATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// What the window's last look for the PC found (probe's state), for saying why automation waits.
static PC_STATE: Mutex<String> = Mutex::new(String::new());
/// The PC this screen is signed in to while it answers (host, session token), set by the window and kept in memory only,
/// to pass the PC's pictures and videos on to a phone signed in here. The token is only ever sent to that PC.
static PC_SESSION: Mutex<Option<(String, String)>> = Mutex::new(None);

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

/// HMAC-SHA256 (RFC 2104) as lowercase hex.
pub fn hmac(key: &[u8], msg: &[u8]) -> String {
    use sha2::Digest;
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha2::Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let (mut inner, mut outer) = (sha2::Sha256::new(), sha2::Sha256::new());
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn random_hex(n: usize) -> String {
    let mut r = vec![0u8; n];
    let _ = getrandom::fill(&mut r);
    r.iter().map(|b| format!("{b:02x}")).collect()
}

/// The screen's side of the login, done by its own app (the code never crosses the network): asks the PC for a
/// one-time challenge, answers it with HMAC(sha256(code), challenge), and gets a 12-hour session token.
pub fn login(host: &str, code: &str) -> Result<String> {
    if !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') || host.is_empty() {
        bail!("enter the PC's address, e.g. 192.168.1.20");
    }
    let base = format!("http://{host}:{PORT}");
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).build();
    let ch: Value = agent.get(&format!("{base}/challenge")).set("Origin", "tauri://localhost").call()
        .map_err(|e| anyhow::anyhow!("can't reach the PC at {host} ({e}). Same Wi-Fi? Is AIYT Studio open there with \"Let my other computer control this app\" on?"))?.into_json()?;
    let nonce = ch["nonce"].as_str().unwrap_or("").to_string();
    let proof = hmac(sha(code.trim()).as_bytes(), nonce.as_bytes());
    let r = agent.post(&format!("{base}/login")).set("Origin", "tauri://localhost").send_json(json!({"nonce": nonce, "proof": proof}));
    match r {
        Ok(resp) => {
            let v: Value = resp.into_json()?;
            v["token"].as_str().map(String::from).ok_or_else(|| anyhow::anyhow!("the PC did not sign this screen in"))
        }
        Err(ureq::Error::Status(401, _)) => bail!("wrong pairing code"),
        Err(ureq::Error::Status(429, _)) => bail!("too many wrong codes from this computer; wait a minute"),
        Err(e) => bail!("the PC refused: {e}"),
    }
}

/// What a screen saw when it looked for the PC.
pub struct Seen {
    /// Something accepts connections on the PC's port (the relay, or the PC itself).
    pub relay: bool,
    /// AIYT Studio answered.
    pub answered: bool,
    /// Ollama on the PC answered through the same address.
    pub ollama: bool,
    pub token: bool,
    /// HTTP status of a signed-in call (None = not tried, or no answer).
    pub call: Option<u16>,
}

/// (state, reason): "pc" when the PC does the work, else why not.
pub fn verdict(host: &str, s: &Seen) -> (&'static str, String) {
    match (s.relay, s.answered, s.ollama, s.token, s.call) {
        (false, ..) => ("relay", format!("nothing answers at {host}: the relay laptop is off or offline")),
        (true, false, false, ..) => ("pc_off", "the PC is off or asleep: the relay answers, the PC behind it does not".into()),
        (true, false, true, ..) => ("closed", "AIYT Studio is closed on the PC (its Ollama answers)".into()),
        (true, true, _, false, _) => ("signin", "not signed in: enter the pairing code".into()),
        (true, true, _, true, Some(200)) => ("pc", String::new()),
        (true, true, _, true, Some(401)) => ("expired", "the session ended (12 hours passed or the PC app restarted): enter the pairing code".into()),
        (true, true, _, true, Some(c)) => ("error", format!("the PC answered {c}")),
        (true, true, _, true, None) => ("error", "the PC stopped answering".into()),
    }
}

/// Only addresses on the home network: these checks never leave it.
fn lan_host(host: &str) -> Result<()> {
    use std::net::ToSocketAddrs;
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        bail!("not an address on your network");
    }
    let addrs: Vec<_> = (host, PORT).to_socket_addrs()?.collect();
    if addrs.is_empty() || !addrs.iter().all(|a| local_peer(&a.ip())) {
        bail!("{host} is not on your home network");
    }
    Ok(())
}

/// Looks for the PC through `host` (the relay or the PC) and, with a session token, asks which PC answers and its GPU.
pub fn probe(host: &str, token: &str) -> Result<Value> {
    use std::net::ToSocketAddrs;
    lan_host(host)?;
    let addr = (host, PORT).to_socket_addrs()?.next().ok_or_else(|| anyhow::anyhow!("no address"))?;
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(6)).build();
    let base = format!("http://{host}:{PORT}");
    let call = |cmd: &str| agent.post(&format!("{base}/call")).set("Origin", "tauri://localhost").set("Authorization", &format!("Bearer {token}")).send_json(json!({"cmd": cmd, "args": {}}));
    let relay = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).is_ok();
    let answered = relay && agent.get(&format!("{base}/challenge")).set("Origin", "tauri://localhost").call().is_ok();
    let ollama = relay && !answered && ureq::get(&format!("http://{host}:11434/api/version")).timeout(Duration::from_secs(3)).call().is_ok();
    let (mut code, mut info, mut gpu) = (None, Value::Null, Value::Null);
    if answered && !token.is_empty() {
        match call("app_info") {
            Ok(r) => {
                code = Some(200);
                info = r.into_json::<Value>().map(|v| v["value"].clone()).unwrap_or_default();
                gpu = call("gpu_status").ok().and_then(|r| r.into_json::<Value>().ok()).map(|v| v["value"].clone()).unwrap_or_default();
            }
            Err(ureq::Error::Status(c, _)) => code = Some(c),
            Err(_) => {}
        }
    }
    let (state, reason) = verdict(host, &Seen { relay, answered, ollama, token: !token.is_empty(), call: code });
    Ok(json!({"state": state, "reason": reason, "host": info["host"], "os": info["os"], "gpu": gpu}))
}

/// The models Ollama on the PC has, and which are loaded and how much of each sits on the GPU. Read-only.
pub fn pc_models(host: &str) -> Result<Value> {
    lan_host(host)?;
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build();
    let get = |p: &str| -> Result<Value> { Ok(agent.get(&format!("http://{host}:11434{p}")).call()?.into_json()?) };
    let (tags, ps) = (get("/api/tags")?, get("/api/ps")?);
    let models: Vec<Value> = tags["models"].as_array().into_iter().flatten().filter_map(|m| m["name"].as_str().map(Value::from)).collect();
    let loaded: Vec<Value> = ps["models"].as_array().into_iter().flatten().map(|m| {
        let (size, vram) = (m["size"].as_f64().unwrap_or(0.0), m["size_vram"].as_f64().unwrap_or(0.0));
        json!({"name": m["name"], "gpu": if size > 0.0 { (vram * 100.0 / size).round() } else { 0.0 }})
    }).collect();
    Ok(json!({"models": models, "loaded": loaded}))
}

/// A file name that is safe to save: letters, digits, spaces, dots, dashes; never a path.
fn safe_name(name: &str) -> String {
    let n: String = name.chars().map(|c| if c.is_alphanumeric() || " .-_".contains(c) { c } else { '-' }).collect();
    let n = n.trim_matches(|c: char| c == '.' || c == ' ' || c == '-').chars().take(120).collect::<String>();
    if n.is_empty() { "file".into() } else { n }
}

/// `name` in `dir`, or "name (2).ext"… when that is taken: nothing is ever overwritten.
fn free_path(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let (stem, ext) = name.rsplit_once('.').map_or((name.to_string(), String::new()), |(s, e)| (s.to_string(), format!(".{e}")));
    (1..).map(|k| dir.join(if k == 1 { name.to_string() } else { format!("{stem} ({k}){ext}") })).find(|p| !p.exists()).unwrap_or_else(|| dir.join(name))
}

/// Copies a file of the PC's (one this screen may see) into this computer's Downloads/AIYT Studio. Returns where it went.
pub fn download(host: &str, token: &str, path: &str, name: &str) -> Result<String> {
    lan_host(host)?;
    let home = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    let dir = std::path::Path::new(&home).join("Downloads").join("AIYT Studio");
    std::fs::create_dir_all(&dir)?;
    let to = free_path(&dir, &safe_name(name));
    let part = to.with_extension("part");
    let r = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout_read(Duration::from_secs(60)).build()
        .get(&format!("http://{host}:{PORT}/file")).set("Origin", "tauri://localhost").query("t", token).query("path", path).call()
        .map_err(|e| anyhow::anyhow!("the PC did not send it: {e}"))?;
    let copied = std::io::copy(&mut r.into_reader().take(4 << 30), &mut std::fs::File::create(&part)?);
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&part);
        bail!("the download stopped: {e}");
    }
    std::fs::rename(&part, &to)?;
    Ok(to.to_string_lossy().into())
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

pub fn host_name() -> String {
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "this computer".into())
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
    // Any screen signed in with the old code is signed out.
    *SESSIONS.lock().unwrap() = None;
    *USED.lock().unwrap() = None;
    SUBS.lock().unwrap().clear(); // open live-event streams end too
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

/// This screen works by itself right now because its PC is off: by hand only, never its automations.
pub fn fallback() -> bool {
    FALLBACK.load(std::sync::atomic::Ordering::SeqCst) && client_mode()
}

/// `state` is what the window's last look for the PC found (remote::probe).
pub fn set_fallback(on: bool, host: Option<&str>, state: &str) {
    if let Some(h) = host {
        *PC_HOST.lock().unwrap() = h.trim().to_string();
    }
    AUTOMATE.store(on && automates(state), std::sync::atomic::Ordering::SeqCst);
    *PC_STATE.lock().unwrap() = state.to_string();
    let was = FALLBACK.swap(on, std::sync::atomic::Ordering::SeqCst);
    let mut st = STRETCH.lock().unwrap();
    *st = next_stretch(was, on, &st);
}

fn next_stretch(was: bool, on: bool, current: &str) -> String {
    match (was, on) {
        (false, true) => random_hex(8),
        (_, false) => String::new(),
        (true, true) => current.to_string(),
    }
}

pub fn stretch() -> String {
    STRETCH.lock().unwrap().clone()
}

/// Only a PC seen down behind a relay that answers ("pc_off") is surely not automating. With the relay gone or an odd
/// answer it may still be running, and with its Ollama answering ("closed") its app may be running with remote control
/// off: a screen then makes by hand only.
pub fn automates(state: &str) -> bool {
    state == "pc_off"
}

/// Why this screen's autopilot waits although its PC can't be reached (None: it may automate).
pub fn automation_waits() -> Option<&'static str> {
    if may_automate() {
        return None;
    }
    Some(if PC_STATE.lock().unwrap().as_str() == "closed" { "Can't confirm the PC's app is off, so automation waits" } else { "Can't see the PC, so automation waits: it may still be running there" })
}

/// This screen may automate now, by the window's last look.
pub fn may_automate() -> bool {
    fallback() && AUTOMATE.load(std::sync::atomic::Ordering::SeqCst)
}

/// Asked again right before a screen's automated make or upload: the relay answers and the PC's app behind it does not.
/// Anything else (no address, the relay gone, the PC answering) counts as "the PC may be working".
pub fn pc_seen_down() -> bool {
    use std::net::ToSocketAddrs;
    let host = PC_HOST.lock().unwrap().clone();
    if lan_host(&host).is_err() {
        return false;
    }
    let Some(addr) = (host.as_str(), PORT).to_socket_addrs().ok().and_then(|mut a| a.next()) else { return false };
    let relay = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).is_ok();
    let answered = relay && ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build().get(&format!("http://{host}:{PORT}/challenge")).set("Origin", "tauri://localhost").call().is_ok();
    let ollama = relay && !answered && ureq::get(&format!("http://{host}:11434/api/version")).timeout(Duration::from_secs(3)).call().is_ok();
    down_behind_relay(relay, answered, ollama)
}

/// The relay answers and nothing of the PC behind it does (its app, or its Ollama: then the PC itself is up).
fn down_behind_relay(relay: bool, answered: bool, ollama: bool) -> bool {
    relay && !answered && !ollama
}

/// The window signed in to the PC and sees it answer (an empty token: it doesn't, or this is no screen).
pub fn set_pc_session(host: &str, token: &str) {
    let host = host.trim();
    *PC_SESSION.lock().unwrap() = (!token.is_empty() && lan_host(host).is_ok()).then(|| (host.to_string(), token.to_string()));
}

/// Who writes scripts and titles on this screen while the PC is off: auto (ChatGPT, then Claude, then local), or one
/// of them. Kept on this computer only (never in the settings the PC sees).
pub const MAC_WRITERS: [&str; 4] = ["auto", "codex", "claude", "ollama"];

pub fn mac_writer() -> String {
    let v: Value = std::fs::read_to_string(config_dir().join("mac_writer.json")).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_default();
    v["writer"].as_str().filter(|w| MAC_WRITERS.contains(w)).unwrap_or("auto").to_string()
}

pub fn set_mac_writer(w: &str) -> Result<()> {
    if !MAC_WRITERS.contains(&w) {
        bail!("unknown writer");
    }
    write_atomic(&config_dir().join("mac_writer.json"), &json!({"writer": w}).to_string())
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
        app.listen_any(name, move |e| broadcast(name, serde_json::from_str(e.payload()).unwrap_or(Value::Null)));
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

fn broadcast(name: &str, payload: Value) {
    let line = json!({"event": name, "payload": payload}).to_string();
    SUBS.lock().unwrap().retain(|tx| tx.send(line.clone()).is_ok());
}

/// A live event from the PC (this computer is its screen), passed on to the phones signed in here. It is not emitted
/// in this app again, so it can never come back round.
pub fn forward(name: &str, payload: Value) {
    if client_mode() && EVENTS.contains(&name) {
        broadcast(name, payload);
    }
}

/// CORS for this app's own screens only (a web page in a browser gets no access to the answers).
fn cors(origin: &str) -> String {
    if ORIGINS.contains(&origin) {
        format!("Access-Control-Allow-Origin: {origin}\r\nVary: Origin\r\nAccess-Control-Allow-Headers: Authorization, Content-Type\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Private-Network: true\r\n")
    } else {
        String::new()
    }
}

fn respond(s: &mut TcpStream, origin: &str, code: u16, ctype: &str, body: &[u8]) -> Result<()> {
    let reason = match code { 200 => "OK", 204 => "No Content", 206 => "Partial Content", 400 => "Bad Request", 401 => "Unauthorized", 403 => "Forbidden", 404 => "Not Found", 429 => "Too Many Requests", _ => "Error" };
    write!(s, "HTTP/1.1 {code} {reason}\r\n{}Content-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", cors(origin), body.len())?;
    s.write_all(body)?;
    Ok(())
}

fn locked(ip: &IpAddr) -> bool {
    let now = crate::youtube::now_secs() / 60;
    FAILS.lock().unwrap().as_ref().and_then(|m| m.get(&computer(*ip))).is_some_and(|f| f.0 == now && f.1 >= 10)
}

fn failed(ip: IpAddr) {
    let now = crate::youtube::now_secs() / 60;
    let mut g = FAILS.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() > 10_000 {
        m.retain(|_, f| f.0 == now);
    }
    let f = m.entry(computer(ip)).or_insert((now, 0));
    *f = if f.0 == now { (now, f.1 + 1) } else { (now, 1) };
}

/// The session token of a request (header, or `t=` for pictures, videos and the event stream, which cannot send headers).
fn token_of(headers: &HashMap<String, String>, query: &HashMap<String, String>) -> String {
    headers.get("authorization").and_then(|h| h.strip_prefix("Bearer ")).map(String::from).or_else(|| query.get("t").cloned()).unwrap_or_default()
}

/// "One computer" for the wrong-code limit: its exact address (an IPv4-mapped IPv6 address counts as the IPv4 one).
fn computer(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v) => v.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

fn secret() -> &'static str {
    SECRET.get_or_init(|| random_hex(32))
}

/// "time.random.signature", valid 60 s, only for the computer that asked.
fn make_challenge(ip: IpAddr, now: u64) -> String {
    let r = random_hex(12);
    format!("{now}.{r}.{}", hmac(secret().as_bytes(), format!("{}|{now}|{r}", computer(ip)).as_bytes()))
}

fn challenge_ok(nonce: &str, ip: IpAddr, now: u64) -> bool {
    let mut p = nonce.splitn(3, '.');
    let (Some(ts), Some(r), Some(sig)) = (p.next(), p.next(), p.next()) else { return false };
    let Ok(t) = ts.parse::<u64>() else { return false };
    let want = hmac(secret().as_bytes(), format!("{}|{t}|{r}", computer(ip)).as_bytes());
    if t > now || now > t + 60 || !eq_ct(want.as_bytes(), sig.as_bytes()) {
        return false;
    }
    // Once only.
    let mut g = USED.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    m.retain(|_, exp| *exp > now);
    m.insert(nonce.to_string(), t + 61).is_none()
}

fn session_ok(headers: &HashMap<String, String>, query: &HashMap<String, String>) -> bool {
    token_valid(&token_of(headers, query))
}

/// Valid now: remote control is on, the session has not expired, and it was made with the current pairing code.
fn token_valid(token: &str) -> bool {
    if token.len() < 32 {
        return false;
    }
    let c = conf();
    let code = c["code_sha256"].as_str().unwrap_or("").to_string();
    if c["enabled"] != true || code.is_empty() {
        return false;
    }
    let now = crate::youtube::now_secs();
    let mut g = SESSIONS.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    m.retain(|_, (exp, made_with)| *exp > now && *made_with == code);
    m.contains_key(&sha(token))
}

/// Constant-time comparison (no early exit that would leak how much of a value matched).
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

fn read_body(r: &mut BufReader<TcpStream>, headers: &HashMap<String, String>) -> Result<Vec<u8>> {
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if len > 4 << 20 {
        bail!("too large");
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(body)
}

fn handle(mut s: TcpStream, app: &AppHandle) -> Result<()> {
    let peer = s.peer_addr()?.ip();
    s.set_read_timeout(Some(Duration::from_secs(20)))?;
    if !local_peer(&peer) {
        return respond(&mut s, "", 403, "text/plain", b"home network only");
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
    let origin = headers.get("origin").cloned().unwrap_or_default();
    // Browsers always send Origin on cross-site requests; a web page (any other origin) is turned away.
    if !origin.is_empty() && !ORIGINS.contains(&origin.as_str()) {
        return respond(&mut s, "", 403, "text/plain", b"only the AIYT Studio app can connect");
    }
    let (path, qs) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let query: HashMap<String, String> = qs.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (decode(k), decode(v))).collect();
    if method == "OPTIONS" {
        return respond(&mut s, &origin, 204, "text/plain", b"");
    }
    let now = crate::youtube::now_secs();
    match (method.as_str(), path) {
        // Login step 1: a one-time challenge (valid 60 s, for this computer only).
        ("GET", "/challenge") => respond(&mut s, &origin, 200, "application/json", json!({"nonce": make_challenge(peer, now)}).to_string().as_bytes()),
        // Login step 2: the answer proves the pairing code without sending it; a session token comes back.
        ("POST", "/login") => {
            // Only sign-ins are limited: a computer that typed 10 wrong codes this minute waits (others are unaffected,
            // and screens already signed in keep working).
            if locked(&peer) {
                return respond(&mut s, &origin, 429, "text/plain", b"too many wrong codes from this computer; wait a minute");
            }
            let req: Value = serde_json::from_slice(&read_body(&mut r, &headers)?).unwrap_or_default();
            let nonce = req["nonce"].as_str().unwrap_or("").to_string();
            let fresh = challenge_ok(&nonce, peer, now);
            let key = conf()["code_sha256"].as_str().unwrap_or("").to_string();
            let ok = fresh && !key.is_empty() && eq_ct(hmac(key.as_bytes(), nonce.as_bytes()).as_bytes(), req["proof"].as_str().unwrap_or("").as_bytes());
            if !ok {
                failed(peer);
                return respond(&mut s, &origin, 401, "text/plain", b"wrong pairing code");
            }
            let token = random_hex(32);
            SESSIONS.lock().unwrap().get_or_insert_with(HashMap::new).insert(sha(&token), (now + SESSION_SECS, key));
            respond(&mut s, &origin, 200, "application/json", json!({"token": token, "expires_in": SESSION_SECS}).to_string().as_bytes())
        }
        _ if !session_ok(&headers, &query) => respond(&mut s, &origin, 401, "text/plain", b"sign in again"),
        ("POST", "/call") => {
            let req: Value = serde_json::from_slice(&read_body(&mut r, &headers)?).unwrap_or_default();
            let (ok, value) = call(app, req["cmd"].as_str().unwrap_or(""), req["args"].clone());
            respond(&mut s, &origin, 200, "application/json", json!({"ok": ok, "value": value}).to_string().as_bytes())
        }
        ("GET", "/events") => {
            write!(s, "HTTP/1.1 200 OK\r\n{}Content-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n", cors(&origin))?;
            let (tx, rx) = mpsc::channel::<String>();
            SUBS.lock().unwrap().push(tx);
            s.write_all(b": connected\n\n")?;
            let token = token_of(&headers, &query);
            loop {
                // A stream lives only as long as its session (a new code, or remote control off, ends it).
                if !token_valid(&token) {
                    return Ok(());
                }
                match rx.recv_timeout(Duration::from_secs(20)) {
                    Ok(line) => s.write_all(format!("data: {line}\n\n").as_bytes())?,
                    Err(mpsc::RecvTimeoutError::Timeout) => s.write_all(b": keep-alive\n\n")?, // also notices a closed screen
                    Err(_) => return Ok(()),
                }
            }
        }
        ("GET", "/file") => serve_file(&mut s, &origin, query.get("path").map(String::as_str).unwrap_or(""), headers.get("range").map(String::as_str)),
        _ => respond(&mut s, &origin, 404, "text/plain", b"not found"),
    }
}
/// Hands one call to this app's window and waits for its answer (long tasks may take hours).
fn call(app: &AppHandle, cmd: &str, args: Value) -> (bool, Value) {
    if !ALLOWED.contains(&cmd) {
        return (false, "not available from another computer".into());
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
fn serve_file(s: &mut TcpStream, origin: &str, path: &str, range: Option<&str>) -> Result<()> {
    let root = std::fs::canonicalize(crate::settings::out_dir())?;
    let Ok(p) = std::fs::canonicalize(path) else {
        // Not a file on this computer: a screen signed in to its PC, which answers, passes the PC's file on (a phone
        // signed in here sees the PC's shorts). The PC checks the path against its own folder.
        let pc = PC_SESSION.lock().unwrap().clone().filter(|_| client_mode() && !fallback());
        return match pc {
            Some((host, token)) => pass_pc_file(s, origin, &host, PORT, &token, path, range),
            None => respond(s, origin, 404, "text/plain", b"not found"),
        };
    };
    if !p.starts_with(&root) || !p.is_file() {
        return respond(s, origin, 403, "text/plain", b"outside the app's folder");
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
    write!(s, "HTTP/1.1 {status}\r\n{}Content-Type: {ctype}\r\nAccept-Ranges: bytes\r\nContent-Length: {len}\r\n", cors(origin))?;
    if range.is_some() {
        write!(s, "Content-Range: bytes {start}-{end}/{total}\r\n")?;
    }
    write!(s, "Connection: close\r\n\r\n")?;
    use std::io::Seek;
    f.seek(std::io::SeekFrom::Start(start))?;
    std::io::copy(&mut f.take(len), s)?;
    Ok(())
}

/// What a passed-on file may be, as the PC's own /file serves them.
const FILE_TYPES: [&str; 7] = ["image/jpeg", "image/png", "video/mp4", "image/webp", "audio/wav", "audio/mpeg", "application/octet-stream"];

/// Streams one file from the PC's /file (signed in with this screen's own session; the token goes only to the PC, on the
/// home network) to the phone: its status, type, length and byte range, nothing else of the PC's answer.
fn pass_pc_file(s: &mut TcpStream, origin: &str, host: &str, port: u16, token: &str, path: &str, range: Option<&str>) -> Result<()> {
    if path.is_empty() || path.len() > 1024 || path.chars().any(char::is_control) || lan_host(host).is_err() {
        return respond(s, origin, 404, "text/plain", b"not found");
    }
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(3)).timeout_read(Duration::from_secs(30)).build();
    let mut req = agent.get(&format!("http://{host}:{port}/file?path={}", encode(path))).set("Authorization", &format!("Bearer {token}"));
    if let Some(r) = range.filter(|r| byte_range(r)) {
        req = req.set("Range", r);
    }
    match req.call() {
        Ok(resp) => {
            let head = passed_head(origin, resp.status(), resp.header("Content-Type"), resp.header("Content-Length"), resp.header("Content-Range"));
            s.write_all(head.as_bytes())?;
            std::io::copy(&mut resp.into_reader(), s)?;
            Ok(())
        }
        Err(ureq::Error::Status(code @ (403 | 404 | 416), _)) => respond(s, origin, code, "text/plain", b"not found on the PC"),
        // The PC's session for this screen ended, or the PC stopped answering: never "sign in again" to the phone.
        Err(_) => respond(s, origin, 502, "text/plain", b"the PC did not send it"),
    }
}

fn byte_range(r: &str) -> bool {
    r.len() < 64 && r.strip_prefix("bytes=").is_some_and(|x| x.split_once('-').is_some() && x.chars().all(|c| c.is_ascii_digit() || c == '-'))
}

/// The answer's head for the phone, from the PC's: only known types, digits for the length and a plain byte range.
fn passed_head(origin: &str, status: u16, ctype: Option<&str>, len: Option<&str>, content_range: Option<&str>) -> String {
    let status = if status == 206 { "206 Partial Content" } else { "200 OK" };
    let ctype = ctype.map(str::trim).filter(|c| FILE_TYPES.contains(c)).unwrap_or("application/octet-stream");
    let mut h = format!("HTTP/1.1 {status}\r\n{}Content-Type: {ctype}\r\nAccept-Ranges: bytes\r\n", cors(origin));
    if let Some(n) = len.filter(|n| !n.is_empty() && n.len() < 20 && n.chars().all(|c| c.is_ascii_digit())) {
        h += &format!("Content-Length: {n}\r\n");
    }
    if let Some(r) = content_range.filter(|r| r.len() < 80 && r.strip_prefix("bytes ").is_some_and(|x| x.chars().all(|c| c.is_ascii_digit() || "-/*".contains(c)))) {
        h += &format!("Content-Range: {r}\r\n");
    }
    h + "Connection: close\r\n\r\n"
}

fn encode(x: &str) -> String {
    x.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A phone signed in to this Mac asks for a PC file: the Mac fetches it from a stand-in PC on this computer with its
    /// own session and passes on the bytes, type and range, never the token.
    #[test]
    fn a_pc_file_reaches_the_phone_through_the_mac() {
        use std::io::{BufRead, Read};
        let pc = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = pc.local_addr().unwrap().port();
        let fake_pc = std::thread::spawn(move || {
            let (c, _) = pc.accept().unwrap();
            let mut r = BufReader::new(c.try_clone().unwrap());
            let mut head = vec![];
            loop {
                let mut l = String::new();
                r.read_line(&mut l).unwrap();
                if l.trim().is_empty() { break; }
                head.push(l.trim().to_string());
            }
            let mut c = c;
            c.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Length: 4\r\nContent-Range: bytes 2-5/10\r\nX-Secret: no\r\n\r\nWXYZ").unwrap();
            head
        });
        let phone = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(phone.local_addr().unwrap()).unwrap();
        let (mut to_phone, _) = phone.accept().unwrap();
        pass_pc_file(&mut to_phone, "tauri://localhost", "127.0.0.1", port, "pc-token-1234", "C:\\AIYT\\out\\a b\\short.mp4", Some("bytes=2-5")).unwrap();
        drop(to_phone);
        let mut got = String::new();
        client.read_to_string(&mut got).unwrap();
        let asked = fake_pc.join().unwrap();
        assert!(asked[0].starts_with("GET /file?path=C%3A%5CAIYT%5Cout%5Ca%20b%5Cshort.mp4 "), "{}", asked[0]);
        assert!(asked.iter().any(|h| h == "Authorization: Bearer pc-token-1234") && asked.iter().any(|h| h == "Range: bytes=2-5"));
        assert!(got.starts_with("HTTP/1.1 206 Partial Content\r\n") && got.contains("Content-Type: video/mp4\r\n") && got.contains("Content-Range: bytes 2-5/10\r\n") && got.ends_with("\r\n\r\nWXYZ"), "{got}");
        assert!(!got.contains("pc-token") && !got.contains("X-Secret"));
        // Only the home network, and odd headers from the PC are not passed on.
        let mut sink = TcpStream::connect(phone.local_addr().unwrap()).unwrap();
        let (mut s2, _) = phone.accept().unwrap();
        pass_pc_file(&mut s2, "", "8.8.8.8", port, "t", "/x.mp4", None).unwrap();
        drop(s2);
        let mut refused = String::new();
        sink.read_to_string(&mut refused).unwrap();
        assert!(refused.starts_with("HTTP/1.1 404"));
        let h = passed_head("", 200, Some("text/html\r\nSet-Cookie: x"), Some("12; evil"), Some("bytes 0-1/2\r\nX: y"));
        assert!(h.contains("Content-Type: application/octet-stream") && !h.contains("Content-Length") && !h.contains("Content-Range") && !h.contains("Set-Cookie"));
        assert!(byte_range("bytes=0-") && !byte_range("bytes=0-1\r\nX: y") && !byte_range("items=1-2"));
    }

    #[test]
    fn the_badge_says_where_it_runs_and_why_not() {
        let seen = |relay, answered, ollama, token, call| Seen { relay, answered, ollama, token, call };
        let state = |s: Seen| verdict("192.168.0.5", &s).0;
        assert_eq!(state(seen(true, true, true, true, Some(200))), "pc");
        assert_eq!(state(seen(true, true, false, true, Some(401))), "expired");
        assert_eq!(state(seen(true, true, false, false, None)), "signin");
        assert_eq!(state(seen(false, false, false, true, None)), "relay");
        assert_eq!(state(seen(true, false, false, true, None)), "pc_off");
        assert_eq!(state(seen(true, false, true, true, None)), "closed");
        assert_eq!(state(seen(true, true, true, true, None)), "error");
        assert!(verdict("192.168.0.5", &seen(false, false, false, true, None)).1.contains("192.168.0.5"));
        assert!(lan_host("127.0.0.1").is_ok() && lan_host("192.168.0.5").is_ok());
        assert_eq!((safe_name("../../etc/passwd"), safe_name("Ghostie! banner.jpg"), safe_name("..")), ("etc-passwd".into(), "Ghostie- banner.jpg".into(), "file".into()));
        let dir = std::env::temp_dir().join(format!("aiyt-free-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.jpg"), "x").unwrap();
        assert_eq!(free_path(&dir, "a.jpg").file_name().unwrap(), "a (2).jpg");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(lan_host("8.8.8.8").is_err() && lan_host("").is_err() && lan_host("a/b").is_err());
    }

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
        // RFC 4231 test case 2.
        assert_eq!(hmac(b"Jefe", b"what do ya want for nothing?"), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        // The one remote_ command a screen may ask: where the work runs (read-only, answered by the window).
        assert!(!ALLOWED.iter().any(|c| (c.starts_with("remote_") && *c != "remote_where") || c.contains(':') || c.contains('|')));
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_ne!(computer(ip("fe80::1")), computer(ip("fe80::2")));
        assert_eq!(computer(ip("::ffff:192.168.1.2")), ip("192.168.1.2"));
        let (me, other, now) = (ip("192.168.1.2"), ip("192.168.1.3"), 1_000_000);
        let n = make_challenge(me, now);
        assert!(!challenge_ok(&n, other, now), "bound to the computer that asked");
        assert!(challenge_ok(&n, me, now + 30));
        assert!(!challenge_ok(&n, me, now + 31), "works only once");
        assert!(!challenge_ok(&make_challenge(me, now), me, now + 61), "expires after a minute");
        assert_ne!(computer(ip("192.168.1.2")), computer(ip("192.168.1.3")));
    }

    #[test]
    fn a_screen_automates_only_with_the_pc_seen_down() {
        assert!(automates("pc_off"));
        for st in ["closed", "relay", "error", "pc", "signin", "expired", ""] {
            assert!(!automates(st), "{st}: the PC may still be working");
        }
        assert!(down_behind_relay(true, false, false));
        assert!(!down_behind_relay(false, false, false), "relay gone: can't see the PC");
        assert!(!down_behind_relay(true, true, false), "the PC answers");
        assert!(!down_behind_relay(true, false, true), "its Ollama answers: the PC is up, its app may be running");
        // A new random stretch each time it falls back; none while it doesn't.
        let a = next_stretch(false, true, "");
        assert_eq!(next_stretch(true, true, &a), a, "still the same stretch");
        assert_eq!(next_stretch(true, false, &a), "");
        let b = next_stretch(false, true, "");
        assert!(a.len() == 16 && b.len() == 16 && a != b);
    }

    #[test]
    fn masked_secrets_keep_the_saved_ones() {
        let saved = json!({"gemini_key": "real", "pexels_key": "p", "writer": "codex"});
        let mut new = json!({"gemini_key": MASK, "pexels_key": "typed", "writer": "claude"});
        keep_masked(&mut new, &saved);
        assert_eq!(new, json!({"gemini_key": "real", "pexels_key": "typed", "writer": "claude"}));
    }

    /// What the badge and Settings see right now through AIYT_RELAY (no token, read-only): `cargo test probe_live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn probe_live() {
        let host = std::env::var("AIYT_RELAY").unwrap();
        println!("PROBE {}", probe(&host, "").unwrap());
        println!("BAD TOKEN {}", probe(&host, "not-a-real-token").unwrap());
        println!("MODELS {}", pc_models(&host).map_err(|e| e.to_string()).map(|v| v.to_string()).unwrap_or_else(|e| e));
        println!("NOTHING THERE {}", probe("192.168.0.254", "").unwrap());
    }
}
