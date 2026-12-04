//! YouTube Data API v3: sign-in (OAuth desktop flow), upload + scheduling, trend research, comments.

use crate::llm::http_err;
use crate::settings::{config_dir, Settings};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// yt-analytics.readonly: Studio-style stats (watch time, retention, traffic sources). Added later, so older logins must reconnect.
const SCOPES: &str = "https://www.googleapis.com/auth/youtube.upload https://www.googleapis.com/auth/youtube.force-ssl https://www.googleapis.com/auth/yt-analytics.readonly";
const TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const API: &str = "https://www.googleapis.com/youtube/v3";

/// Cached access tokens per channel id (token, fetched at): jobs for different channels run side by side with the UI.
static TOKEN: Mutex<std::collections::BTreeMap<String, (String, Instant)>> = Mutex::new(std::collections::BTreeMap::new());

fn forget_token() {
    TOKEN.lock().unwrap().remove(&crate::settings::active_channel());
}

fn token_file() -> std::path::PathBuf {
    crate::settings::channel_dir().join("youtube_token.json")
}

fn client(s: &Settings) -> Result<(&str, &str)> {
    let (id, secret) = (s.google_client_id.trim(), s.google_client_secret.trim());
    if id.is_empty() || secret.is_empty() {
        bail!("add your Google OAuth client ID and secret in Settings first");
    }
    Ok((id, secret))
}

pub fn is_connected() -> bool {
    token_file().exists()
}

pub fn disconnect() -> Result<()> {
    forget_token();
    if token_file().exists() {
        fs::remove_file(token_file())?;
    }
    Ok(())
}

/// No single YouTube request may hang the queue.
const API_TIMEOUT: Duration = Duration::from_secs(60);

fn access_token(s: &Settings) -> Result<String> {
    if let Some((tok, at)) = TOKEN.lock().unwrap().get(&crate::settings::active_channel()) {
        if at.elapsed() < Duration::from_secs(45 * 60) {
            return Ok(tok.clone());
        }
    }
    let saved: Value = serde_json::from_str(&fs::read_to_string(token_file()).context("connect your YouTube channel in Settings first")?)?;
    let refresh = saved["refresh_token"].as_str().context("saved YouTube login is invalid; reconnect in Settings")?;
    let (id, secret) = client(s)?;
    let tok: Value = ureq::post(TOKEN_URI)
        .timeout(API_TIMEOUT)
        .send_form(&[("client_id", id), ("client_secret", secret), ("refresh_token", refresh), ("grant_type", "refresh_token")])
        .map_err(http_err)
        .context("YouTube login expired; reconnect in Settings")?
        .into_json()?;
    let access = tok["access_token"].as_str().context("no access_token from Google")?.to_string();
    TOKEN.lock().unwrap().insert(crate::settings::active_channel(), (access.clone(), Instant::now()));
    Ok(access)
}

/// Browser sign-in with a loopback redirect, state check and PKCE. Returns the channel name.
pub fn connect(s: &Settings) -> Result<String> {
    let (id, secret) = client(s)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let (state, verifier) = (random_hex(), random_hex() + &random_hex());
    let challenge = {
        use base64::Engine;
        use sha2::Digest;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()))
    };
    let url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent%20select_account&state={state}&code_challenge={challenge}&code_challenge_method=S256",
        enc(id), enc(&redirect), enc(SCOPES)
    );
    open_url(&url);

    listener.set_nonblocking(true)?; // poll so an abandoned sign-in times out instead of hanging
    let started = Instant::now();
    let code = loop {
        let mut stream = match listener.accept() {
            Ok((st, _)) => st,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if started.elapsed() > Duration::from_secs(300) {
                    bail!("sign-in timed out after 5 minutes");
                }
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut line = String::new();
        if BufReader::new(&stream).read_line(&mut line).is_err() {
            continue; // browser preconnect that never sends a request
        }
        let query = line.split_whitespace().nth(1).and_then(|p| p.split_once('?')).map(|q| q.1).unwrap_or("");
        let param = |k: &str| query.split('&').find_map(|kv| kv.split_once('=').filter(|(a, _)| *a == k).map(|(_, v)| dec(v)));
        // Ignore favicon requests and anything not carrying our state (stray local requests can't cancel sign-in).
        if param("state").as_deref() != Some(state.as_str()) {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            continue;
        }
        let page = "<html><body style='font-family:system-ui;background:#0b0b10;color:#fff;display:grid;place-items:center;height:100vh'><h2>Connected. You can close this tab and return to AIYT Studio.</h2></body></html>";
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{page}", page.len());
        if let Some(err) = param("error") {
            bail!("sign-in cancelled: {err}");
        }
        break param("code").context("Google sent no sign-in code")?;
    };

    let tok: Value = ureq::post(TOKEN_URI)
        .send_form(&[("code", &code), ("client_id", id), ("client_secret", secret), ("redirect_uri", &redirect), ("grant_type", "authorization_code"), ("code_verifier", &verifier)])
        .map_err(http_err)?
        .into_json()?;
    let refresh = tok["refresh_token"].as_str().context("Google did not return a refresh token")?;
    let access = tok["access_token"].as_str().context("no access_token from Google")?.to_string();
    // Whichever channel was picked on Google's screen becomes a linked channel and the active one.
    let (chan_id, title) = register_channel(&access)?;
    crate::settings::write_atomic(&token_file(), &json!({"refresh_token": refresh}).to_string())?;
    TOKEN.lock().unwrap().insert(chan_id, (access, Instant::now()));
    Ok(title)
}

// ---------- daily quota ledger (one per Google project, shared by every channel and feature) ----------

/// Units YouTube charges this project per day, and what each call costs (legacy metering: the conservative case).
pub const QUOTA_LIMIT: u64 = 10_000;
const COST_SEARCH: u64 = 100;
pub const COST_UPLOAD: u64 = 1_600;

/// Days since 1970-01-01 for a calendar date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

/// The quota day YouTube uses: the calendar date in Pacific Time (PDT from the 2nd Sunday of March, 10:00 UTC, to the
/// 1st Sunday of November, 09:00 UTC; PST otherwise), as "YYYY-MM-DD".
pub fn quota_day(now: u64) -> String {
    let year: i64 = rfc3339(now)[..4].parse().unwrap_or(1970);
    let sunday_on_or_after = |m: i64, d: i64| { let x = days_from_civil(year, m, d); x + (3 - x).rem_euclid(7) }; // 1970-01-04 was a Sunday
    let dst_start = (sunday_on_or_after(3, 8) * 86400 + 10 * 3600) as u64;
    let dst_end = (sunday_on_or_after(11, 1) * 86400 + 9 * 3600) as u64;
    let offset = if (dst_start..dst_end).contains(&now) { 7 } else { 8 };
    rfc3339(now - offset * 3600)[..10].to_string()
}

/// When today's quota starts again (the next midnight Pacific time).
pub fn quota_resets(now: u64) -> u64 {
    let day = quota_day(now);
    (1..=25).map(|h| (now / 3600 + h) * 3600).find(|t| quota_day(*t) != day).unwrap_or(now + 86400)
}

#[cfg(test)]
#[test]
fn quota_resets_at_midnight_pacific() {
    let at = |x: &str| parse_rfc3339(x).unwrap();
    assert_eq!(quota_resets(at("2026-11-30T13:20:00Z")), at("2026-12-01T08:00:00Z"));
    assert_eq!(quota_resets(at("2026-11-30T07:59:59Z")), at("2026-11-30T08:00:00Z"));
    assert_eq!(quota_resets(at("2026-07-01T08:00:00Z")), at("2026-07-02T07:00:00Z")); // summer time
}

fn ledger_path() -> std::path::PathBuf {
    config_dir().join("quota_ledger.json")
}

/// Today's ledger: {"day", "units", "search", "upload", "analytics"}. A new Pacific day starts at zero.
pub fn quota() -> Value {
    let day = quota_day(now_secs());
    let v: Value = fs::read_to_string(ledger_path()).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_default();
    if v["day"] == day.as_str() { v } else { json!({"day": day, "units": 0, "search": 0, "upload": 0, "analytics": 0}) }
}

/// Share of today's units used (0.0-1.0).
pub fn quota_used() -> f64 {
    quota()["units"].as_u64().unwrap_or(0) as f64 / QUOTA_LIMIT as f64
}

static LEDGER: Mutex<()> = Mutex::new(());

/// Books a call before it is sent (a failed or unclear call still used its reservation). Refuses when it would go
/// over the daily limit, so one feature cannot starve the uploads of every channel.
/// The count is an estimate (real costs depend on the Google project), so it only steers optional work (the Director
/// holds back discovery and extra shorts near the limit). Calls stop only once YouTube itself has said the quota is
/// used up, until the reset.
fn debit(kind: &str, units: u64) -> Result<()> {
    let _g = LEDGER.lock().unwrap();
    let mut v = quota();
    let used = v["units"].as_u64().unwrap_or(0);
    if v["exhausted"] == true {
        bail!("YouTube says today's API quota is used up; it resets at midnight Pacific time (10:00 in South Africa)");
    }
    v["units"] = (used + units).into();
    v[kind] = (v[kind].as_u64().unwrap_or(0) + 1).into();
    let _ = crate::settings::write_atomic(&ledger_path(), &v.to_string());
    Ok(())
}

/// YouTube refused a call for quota: everything else waits for the reset instead of failing call after call.
fn note_quota_error(e: &anyhow::Error) {
    let m = e.to_string();
    if m.contains("quotaExceeded") || m.contains("dailyLimitExceeded") || m.contains("exceeded your") && m.contains("quota") {
        let _g = LEDGER.lock().unwrap();
        let mut v = quota();
        v["units"] = QUOTA_LIMIT.into();
        v["exhausted"] = true.into();
        let _ = crate::settings::write_atomic(&ledger_path(), &v.to_string());
    }
}

fn get(s: &Settings, path: &str, query: &[(&str, &str)]) -> Result<Value> {
    debit(if path == "search" { "search" } else { "reads" }, if path == "search" { COST_SEARCH } else { 1 })?;
    let call = || {
        let mut req = ureq::get(&format!("{API}/{path}")).timeout(API_TIMEOUT).set("Authorization", &format!("Bearer {}", access_token(s)?));
        for (k, v) in query {
            req = req.query(k, v);
        }
        req.call().map_err(http_err).inspect_err(note_quota_error)
    };
    let resp = match call() {
        // Cached token revoked or expired early: drop it and refresh once.
        Err(e) if e.to_string().starts_with("HTTP 401") => {
            forget_token();
            call()?
        }
        r => r?,
    };
    Ok(resp.into_json()?)
}

/// Authenticated JSON request (POST/PUT) with the same one-shot 401 refresh.
fn send(s: &Settings, method: &str, url: &str, body: &Value) -> Result<Value> {
    debit("writes", 50)?;
    let call = || ureq::request(method, url).timeout(API_TIMEOUT).set("Authorization", &format!("Bearer {}", access_token(s)?)).send_json(body).map_err(http_err);
    let resp = match call() {
        Err(e) if e.to_string().starts_with("HTTP 401") => {
            forget_token();
            call()?
        }
        r => r?,
    };
    Ok(resp.into_json().unwrap_or(Value::Null))
}

/// (channel id, channel title)
pub fn channel(s: &Settings) -> Result<(String, String)> {
    let v = get(s, "channels", &[("part", "snippet"), ("mine", "true")])?;
    let c = &v["items"][0];
    Ok((c["id"].as_str().context("this Google account has no YouTube channel")?.into(), c["snippet"]["title"].as_str().unwrap_or("").into()))
}

/// The video's bytes on their way up: reports the percentage and ends at once when the upload is stopped.
struct Body<'a> {
    data: &'a [u8],
    sent: u64,
    total: u64,
    progress: &'a dyn Fn(u64),
}

impl std::io::Read for Body<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if crate::llm::cancelled() {
            return Err(std::io::Error::other("cancelled"));
        }
        let n = buf.len().min(64 << 10).min(self.data.len());
        buf[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        self.sent += n as u64;
        (self.progress)(self.sent * 100 / self.total.max(1));
        Ok(n)
    }
}

/// Kept next to a short from the start of its upload until its end is known and recorded.
pub const UNFINISHED: &str = "upload_unfinished.json";

/// How an upload that was cut off ended: Some(id) = the video is on YouTube, None = it is not (what had arrived was thrown
/// away), an error = YouTube could not be asked: nothing may be sent or deleted yet. Asked as the pinned channel.
pub fn left_over(s: &Settings, dir: &Path) -> Result<Option<String>> {
    let file = dir.join(UNFINISHED);
    let Ok(text) = fs::read_to_string(&file) else { return Ok(None) };
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    if let Some(id) = v["id"].as_str() {
        return Ok(Some(id.into()));
    }
    let (Some(session), Some(total)) = (v["session"].as_str(), v["total"].as_u64()) else { bail!("the record of the last upload is damaged: look in YouTube Studio, then delete {}", file.display()) };
    let auth = format!("Bearer {}", access_token(s)?);
    let id = match settle_session(session, &auth, total).context("YouTube could not be reached to check the last upload")? {
        Ended::There(id) => Some(id),
        Ended::NotThere => None,
        // The address is gone, which says nothing: look whether a video with that title came in since.
        Ended::Expired => analytics(s)?["list"].as_array().into_iter().flatten()
            .find(|x| x["title"] == v["title"] && x["published"].as_str().and_then(parse_rfc3339).is_some_and(|t| t + 120 >= v["at"].as_u64().unwrap_or(0)))
            .and_then(|x| x["id"].as_str().map(String::from)),
    };
    match &id {
        Some(id) => crate::settings::write_atomic(&file, &json!({"id": id}).to_string())?,
        None => fs::remove_file(&file)?,
    }
    Ok(id)
}

enum Ended {
    There(String),
    NotThere,
    Expired,
}

/// Asks a resumable upload address how far it got and, when the video is not complete, throws away what had arrived.
fn settle_session(session: &str, auth: &str, total: u64) -> Result<Ended> {
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(15)).timeout_read(Duration::from_secs(20)).timeout_write(Duration::from_secs(15)).redirects(0).build();
    let expired = |code: u16| [404, 410, 499].contains(&code);
    match agent.put(session).set("Authorization", auth).set("Content-Range", &format!("bytes */{total}")).set("Content-Length", "0").send_bytes(&[]) {
        Ok(r) => match sent(r)? {
            Sent::Done(v) => return Ok(Ended::There(v["id"].as_str().context("YouTube returned no video id")?.into())),
            Sent::Next(n) if n >= total => bail!("YouTube is still receiving it"),
            Sent::Next(_) => {}
        },
        Err(ureq::Error::Status(code, _)) if expired(code) => return Ok(Ended::Expired),
        Err(e) => return Err(http_err(e)),
    }
    match agent.delete(session).set("Authorization", auth).call() {
        Ok(_) => Ok(Ended::NotThere),
        Err(ureq::Error::Status(code, _)) if expired(code) => Ok(Ended::NotThere),
        Err(e) => Err(http_err(e)),
    }
}

/// Where a resumable upload stands.
enum Sent {
    Done(Value),
    Next(u64),
}

fn sent(r: ureq::Response) -> Result<Sent> {
    if r.status() == 308 {
        // "bytes=0-1023": the next one is 1024. No header: nothing has arrived.
        return Ok(Sent::Next(r.header("Range").and_then(|x| x.rsplit('-').next()?.trim().parse::<u64>().ok()).map_or(0, |n| n + 1)));
    }
    Ok(Sent::Done(r.into_json()?))
}

/// Sends the video to its resumable upload address. A connection that stalls or drops is picked up where YouTube says it
/// stopped, so nothing hangs and nothing is uploaded twice. `limits` = seconds without (an answer, sending).
fn put_video(session: &str, auth: &str, bytes: &[u8], limits: (u64, u64), progress: &dyn Fn(u64)) -> Result<Value> {
    let agent = |read: u64, write: u64| ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(20)).timeout_read(Duration::from_secs(read)).timeout_write(Duration::from_secs(write)).redirects(0).build();
    let total = bytes.len() as u64;
    let ask = |read: u64| agent(read, 10).put(session).set("Authorization", auth).set("Content-Range", &format!("bytes */{total}")).set("Content-Length", "0").send_bytes(&[]);
    let (mut from, mut tries, mut sure) = (0u64, 0u32, true);
    loop {
        if crate::llm::cancelled() {
            // It may have arrived in full just before: then it is on YouTube, and saying so is the truth.
            if let Some(Sent::Done(v)) = ask(15).ok().and_then(|r| sent(r).ok()) {
                return Ok(v);
            }
            bail!("cancelled"); // what had arrived is settled by the caller
        }
        let r = if sure {
            let body = Body { data: &bytes[from as usize..], sent: from, total, progress };
            let mut req = agent(limits.0, limits.1).put(session).set("Authorization", auth).set("Content-Type", "video/mp4").set("Content-Length", &(total - from).to_string());
            if from > 0 {
                req = req.set("Content-Range", &format!("bytes {from}-{}/{total}", total - 1));
            }
            req.send(body)
        } else {
            ask(limits.0)
        };
        match r {
            Ok(r) => match sent(r)? {
                Sent::Done(v) => return Ok(v),
                Sent::Next(n) if n >= total => sure = false, // all there, still being put together: ask again
                Sent::Next(n) => {
                    if n > from {
                        tries = 0;
                    }
                    (from, sure) = (n, true);
                }
            },
            Err(ureq::Error::Status(code, r)) if code < 500 && code != 429 => return Err(http_err(ureq::Error::Status(code, r))),
            Err(_) => sure = false,
        }
        tries += 1;
        if tries > 8 {
            bail!("the connection to YouTube kept dropping. Look in YouTube Studio first: if the video is not there, upload it again");
        }
        for _ in 0..(5u64 << tries.min(4)) {
            if crate::llm::cancelled() {
                break;
            }
            std::thread::sleep(Duration::from_millis(if limits.0 < 10 { 2 } else { 100 }));
        }
    }
}

#[cfg(test)]
mod upload_tests {
    use super::*;
    use std::io::{Read, Write};

    /// A pretend YouTube: answers each connection with the next step: (body bytes to read before answering, answer or hang up).
    fn server(steps: Vec<(usize, Option<&'static str>)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/up", l.local_addr().unwrap());
        (url, std::thread::spawn(move || {
            let (mut seen, mut held) = (vec![], vec![]);
            for (want, answer) in steps {
                let (mut c, _) = l.accept().unwrap();
                let (mut head, mut b) = (vec![], [0u8; 1]);
                while !head.ends_with(b"\r\n\r\n") {
                    c.read_exact(&mut b).unwrap();
                    head.push(b[0]);
                }
                let mut left = want;
                let mut buf = vec![0u8; 65536];
                while left > 0 {
                    let n = c.read(&mut buf[..left.min(65536)]).unwrap();
                    if n == 0 { break; }
                    left -= n;
                }
                let head = String::from_utf8_lossy(&head).to_lowercase();
                let line = |k: &str| head.lines().find(|l| l.starts_with(k)).unwrap_or("").to_string();
                seen.push(format!("{} {} {}", head.split(' ').next().unwrap(), line("content-range:"), line("content-length:")));
                match answer {
                    Some("hang") => held.push(c), // kept open, never answered
                    Some(a) => drop(c.write_all(a.as_bytes())),
                    None => {}
                }
            }
            seen
        }))
    }

    const DONE: &str = "HTTP/1.1 200 OK\r\nContent-Length: 14\r\nConnection: close\r\n\r\n{\"id\":\"vid-1\"}";

    #[test]
    fn a_dropped_upload_goes_on_where_it_stopped() {
        let (url, h) = server(vec![
            (1000, None), // drops in the middle
            (0, Some("HTTP/1.1 308 Resume Incomplete\r\nRange: bytes=0-999\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")),
            (3_000_000 - 1000, Some(DONE)),
        ]);
        let last = std::cell::Cell::new(0);
        let v = put_video(&url, "Bearer x", &vec![7u8; 3_000_000], (2, 2), &|p| last.set(p)).unwrap();
        assert_eq!((v["id"].as_str(), last.get()), (Some("vid-1"), 100));
        let seen = h.join().unwrap();
        assert!(seen[1].contains("bytes */3000000") && seen[2].contains("bytes 1000-2999999/3000000") && seen[2].contains("content-length: 2999000"), "{seen:?}");
    }

    #[test]
    fn a_finished_upload_is_never_sent_twice() {
        // Everything arrives, the answer is lost, and asking shows that it is there.
        let (url, h) = server(vec![(5000, None), (0, Some(DONE))]);
        assert_eq!(put_video(&url, "Bearer x", &[1u8; 5000], (2, 2), &|_| ()).unwrap()["id"], "vid-1");
        assert_eq!(h.join().unwrap().len(), 2);
        // A refusal is reported at once.
        let (url, h) = server(vec![(10, Some("HTTP/1.1 403 Forbidden\r\nContent-Length: 19\r\nConnection: close\r\n\r\nuploadLimitExceeded"))]);
        assert!(put_video(&url, "Bearer x", &[1u8; 10], (2, 2), &|_| ()).unwrap_err().to_string().contains("uploadLimitExceeded"));
        h.join().unwrap();
    }

    #[test]
    fn a_hanging_upload_can_be_stopped() {
        let none = "HTTP/1.1 308 Resume Incomplete\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (url, h) = server(vec![(10, Some("hang")), (0, Some(none)), (0, Some(none)), (0, Some("HTTP/1.1 499 x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"))]);
        let _work = crate::active::start("up-stop").unwrap();
        let stopper = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            crate::active::stop("up-stop", false);
        });
        let started = Instant::now();
        assert_eq!(put_video(&url, "Bearer x", &[1u8; 10], (1, 1), &|_| ()).unwrap_err().to_string(), "cancelled");
        assert!(started.elapsed().as_secs() < 5);
        stopper.join().unwrap();
        assert!(matches!(settle_session(&url, "Bearer x", 10).unwrap(), Ended::NotThere));
        assert!(h.join().unwrap()[3].starts_with("delete")); // YouTube throws away what had arrived
        // Unreachable: unknown, never "not there". An address that is gone says nothing either.
        assert!(settle_session("http://127.0.0.1:9/up", "Bearer x", 10).is_err());
        let (url, h) = server(vec![(0, Some("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"))]);
        assert!(matches!(settle_session(&url, "Bearer x", 10).unwrap(), Ended::Expired));
        h.join().unwrap();
        // All bytes there but no answer yet: wait, do not throw it away.
        let (url, h) = server(vec![(0, Some("HTTP/1.1 308 x\r\nRange: bytes=0-9\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"))]);
        assert!(settle_session(&url, "Bearer x", 10).is_err());
        h.join().unwrap();
        // Stopped, but it had arrived in full: the truth is told.
        let (url, h) = server(vec![(0, Some(DONE))]);
        assert_eq!(put_video(&url, "Bearer x", &[1u8; 10], (1, 1), &|_| ()).unwrap()["id"], "vid-1");
        h.join().unwrap();
    }
}

/// Uploads `short.mp4` with metadata from `script.json`. `publish_at` (RFC 3339) schedules it: YouTube keeps it
/// private and publishes it at that time, so this PC does not need to be on.
pub fn upload(s: &Settings, dir: &Path, privacy: &str, publish_at: Option<&str>, progress: &dyn Fn(u64)) -> Result<String> {
    if !["private", "unlisted", "public"].contains(&privacy) {
        bail!("privacy must be private, unlisted or public");
    }
    // An earlier try may have arrived after all: then that is the upload.
    if let Some(id) = left_over(s, dir)? {
        return Ok(id);
    }
    let bytes = fs::read(dir.join("short.mp4")).context("this short has no video yet")?;
    let script: Value = serde_json::from_str(&fs::read_to_string(dir.join("script.json"))?)?;

    let title: String = script["title"].as_str().unwrap_or("New short").chars().filter(|c| *c != '<' && *c != '>').take(100).collect();
    let mut description = script["description"].as_str().unwrap_or("").replace(['<', '>'], "");
    // Licence credit for the background music (CC BY requires it).
    if let Ok(credit) = fs::read_to_string(dir.join("music_credit.txt")) {
        if !credit.trim().is_empty() && !description.contains(credit.trim()) {
            description = format!("{}\n\n{}", description.trim_end(), credit.trim());
        }
    }
    if !description.to_lowercase().contains("#shorts") {
        description += "\n\n#Shorts";
    }
    let tags = fit_tags(script["tags"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default());
    // AI voice + AI visuals: YouTube asks creators to disclose realistic synthetic media.
    let mut status = json!({"privacyStatus": privacy, "selfDeclaredMadeForKids": false, "containsSyntheticMedia": true});
    if let Some(at) = publish_at.filter(|a| !a.is_empty()) {
        status = json!({"privacyStatus": "private", "publishAt": at, "selfDeclaredMadeForKids": false, "containsSyntheticMedia": true});
    }
    let meta = json!({"snippet": {"title": title, "description": description, "tags": tags, "categoryId": category(&script)}, "status": status});

    debit("upload", COST_UPLOAD)?;
    let auth = format!("Bearer {}", access_token(s)?);
    crate::llm::check_cancel()?;
    let start = ureq::post("https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status")
        .timeout(API_TIMEOUT)
        .set("Authorization", &auth)
        .set("X-Upload-Content-Type", "video/mp4")
        .set("X-Upload-Content-Length", &bytes.len().to_string())
        .send_json(meta)
        .map_err(http_err)?;
    let session = start.header("Location").context("YouTube did not return an upload URL")?.to_string();
    let kept = json!({"session": session, "total": bytes.len(), "title": title, "at": now_secs()});
    crate::settings::write_atomic(&dir.join(UNFINISHED), &kept.to_string())?;
    let id = match put_video(&session, &auth, &bytes, (45, 30), progress).and_then(|v| Ok(v["id"].as_str().context("YouTube returned no video id")?.to_string())) {
        Ok(id) => id,
        Err(e) => {
            let text = e.to_string();
            if text.starts_with("HTTP 4") && !text.starts_with("HTTP 404") && !text.starts_with("HTTP 410") {
                let _ = fs::remove_file(dir.join(UNFINISHED)); // refused: nothing is there
                return Err(e);
            }
            match left_over(s, dir) {
                Ok(Some(id)) => id,
                Ok(None) => return Err(e),
                Err(_) => return Err(e.context("YouTube could not be asked whether the video arrived; that is checked before it is tried again")),
            }
        }
    };
    let _ = crate::settings::write_atomic(&dir.join(UNFINISHED), &json!({"id": id}).to_string()); // until the short's own record is saved

    if let Ok(jpg) = fs::read(dir.join("thumbnail.jpg")) {
        // Needs a phone-verified channel; harmless if it fails.
        let _ = ureq::post(&format!("https://www.googleapis.com/upload/youtube/v3/thumbnails/set?videoId={id}"))
            .timeout(API_TIMEOUT)
            .set("Authorization", &auth)
            .set("Content-Type", "image/jpeg")
            .send_bytes(&jpg);
    }
    Ok(id)
}

/// YouTube allows 500 characters of tags in total (tags with spaces count their quotes).
fn fit_tags(tags: Vec<&str>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut total = 0;
    let mut out = vec![];
    for t in tags {
        let t: String = t.trim().trim_start_matches('#').chars().filter(|c| *c != '<' && *c != '>' && *c != ',').collect();
        let cost = t.chars().count() + if t.contains(' ') { 2 } else { 0 } + 1;
        if t.is_empty() || !seen.insert(t.to_lowercase()) || total + cost > 500 {
            continue;
        }
        total += cost;
        out.push(t);
    }
    out
}

/// Top Shorts for a niche over the last 30 days, plus the tags those winners use most.
pub fn trending(s: &Settings, niche: &str) -> Result<(Vec<Value>, Vec<Value>)> {
    let since = rfc3339(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() - 30 * 86400);
    let q = format!("{niche} #shorts");
    let found = get(s, "search", &[("part", "id"), ("type", "video"), ("videoDuration", "short"), ("order", "viewCount"), ("maxResults", "30"), ("publishedAfter", &since), ("q", &q)])?;
    let ids: Vec<&str> = found["items"].as_array().into_iter().flatten().filter_map(|i| i["id"]["videoId"].as_str()).collect();
    if ids.is_empty() {
        return Ok((vec![], vec![]));
    }
    let vids = get(s, "videos", &[("part", "snippet,statistics"), ("id", &ids.join(","))])?;
    let mut videos = vec![];
    let mut tags: HashMap<String, (String, u64, u64)> = HashMap::new(); // lower -> (display, count, views)
    for v in vids["items"].as_array().into_iter().flatten() {
        let views: u64 = v["statistics"]["viewCount"].as_str().and_then(|n| n.parse().ok()).unwrap_or(0);
        for t in v["snippet"]["tags"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let e = tags.entry(t.to_lowercase()).or_insert((t.to_string(), 0, 0));
            e.1 += 1;
            e.2 += views;
        }
        videos.push(json!({
            "title": v["snippet"]["title"], "channel": v["snippet"]["channelTitle"], "views": views,
            "url": format!("https://youtube.com/shorts/{}", v["id"].as_str().unwrap_or(""))
        }));
    }
    videos.sort_by_key(|v| std::cmp::Reverse(v["views"].as_u64().unwrap_or(0)));
    let mut tags: Vec<_> = tags.into_values().collect();
    tags.sort_by(|a, b| (b.1 as f64 * ((b.2 + 1) as f64).ln()).total_cmp(&(a.1 as f64 * ((a.2 + 1) as f64).ln())));
    let tags = tags.into_iter().take(30).map(|(t, c, v)| json!({"tag": t, "count": c, "views": v})).collect();
    Ok((videos, tags))
}

// ---------- Growth Director data (public stats only; competitors' private numbers are never available) ----------

/// Shorts published in the last `days` days for a query, most viewed first, with their channel ids. 100 quota units.
pub fn search_shorts(s: &Settings, query: &str, days: u64, order: &str) -> Result<Vec<Value>> {
    let since = rfc3339(now_secs().saturating_sub(days * 86400));
    let found = get(s, "search", &[("part", "snippet"), ("type", "video"), ("videoDuration", "short"), ("order", order), ("maxResults", "50"), ("publishedAfter", &since), ("q", query)])?;
    Ok(found["items"].as_array().into_iter().flatten().map(|i| json!({"id": i["id"]["videoId"], "channel_id": i["snippet"]["channelId"], "channel": i["snippet"]["channelTitle"]})).collect())
}

/// Public stats for videos (1 unit per 50): views, likes, comments, length, when published, channel.
pub fn video_stats(s: &Settings, ids: &[String]) -> Result<Vec<Value>> {
    let num = |v: &Value| v.as_str().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
    let mut out = vec![];
    for chunk in ids.chunks(50) {
        // The embed size gives the video's real shape: vertical (or square) plus <= 3 minutes is how a Short is confirmed.
        let v = get(s, "videos", &[("part", "snippet,statistics,contentDetails,player"), ("maxHeight", "1920"), ("id", &chunk.join(","))])?;
        for it in v["items"].as_array().into_iter().flatten() {
            let (w, h) = (it["player"]["embedWidth"].as_str().and_then(|x| x.parse::<u64>().ok()), it["player"]["embedHeight"].as_str().and_then(|x| x.parse::<u64>().ok()));
            out.push(json!({"vertical": match (w, h) { (Some(w), Some(h)) => Some(h >= w), _ => None },"id": it["id"], "title": it["snippet"]["title"], "channel_id": it["snippet"]["channelId"], "channel": it["snippet"]["channelTitle"],
                "published": parse_rfc3339(it["snippet"]["publishedAt"].as_str().unwrap_or("")).unwrap_or(0),
                "views": num(&it["statistics"]["viewCount"]), "likes": num(&it["statistics"]["likeCount"]), "comments": num(&it["statistics"]["commentCount"]),
                "seconds": iso_duration(it["contentDetails"]["duration"].as_str().unwrap_or(""))}));
        }
    }
    Ok(out)
}

/// Public channel stats (1 unit per 50): title, subscribers, video count.
pub fn channel_stats(s: &Settings, ids: &[String]) -> Result<Vec<Value>> {
    let num = |v: &Value| v.as_str().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
    let mut out = vec![];
    for chunk in ids.chunks(50) {
        let v = get(s, "channels", &[("part", "snippet,statistics"), ("id", &chunk.join(","))])?;
        for it in v["items"].as_array().into_iter().flatten() {
            out.push(json!({"id": it["id"], "title": it["snippet"]["title"], "subs": num(&it["statistics"]["subscriberCount"]), "videos": num(&it["statistics"]["videoCount"])}));
        }
    }
    Ok(out)
}

/// The newest uploads of any channel (its public uploads playlist), newest first. 1 quota unit.
pub fn recent_uploads(s: &Settings, channel_id: &str, max: u32) -> Result<Vec<String>> {
    let Some(rest) = channel_id.strip_prefix("UC") else { bail!("not a channel id: {channel_id}") };
    let v = get(s, "playlistItems", &[("part", "contentDetails"), ("playlistId", &format!("UU{rest}")), ("maxResults", &max.min(50).to_string())])?;
    Ok(v["items"].as_array().into_iter().flatten().filter_map(|i| i["contentDetails"]["videoId"].as_str().map(String::from)).collect())
}

/// A channel id from what the user pasted: a channel id, an @handle, or a channel / video / Shorts link.
pub fn resolve_channel(s: &Settings, input: &str) -> Result<String> {
    let t = input.trim().trim_end_matches('/');
    if let Some(id) = t.split(['/', '?', '&']).find(|p| p.starts_with("UC") && p.len() == 24) {
        return Ok(id.to_string());
    }
    if let Some(h) = t.split('/').find(|p| p.starts_with('@')).or(t.starts_with('@').then_some(t)) {
        let v = get(s, "channels", &[("part", "id"), ("forHandle", h)])?;
        return v["items"][0]["id"].as_str().map(String::from).context("no channel with that handle");
    }
    let vid = t.split(['/', '=', '?', '&']).rev().find(|p| p.len() == 11 && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    match vid {
        Some(v) => video_stats(s, &[v.to_string()])?.first().and_then(|x| x["channel_id"].as_str().map(String::from)).context("that video was not found"),
        None => bail!("paste a channel link, an @handle or a video link"),
    }
}

/// Your own videos' YouTube Analytics between two days (retention, subscribers gained), keyed by video id.
pub fn video_report(s: &Settings, ids: &[String], start: &str, end: &str) -> Result<HashMap<String, Value>> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(200) {
        debit("analytics", 0)?;
        let mut r = ureq::get("https://youtubeanalytics.googleapis.com/v2/reports")
            .set("Authorization", &format!("Bearer {}", access_token(s)?))
            .query("ids", "channel==MINE").query("startDate", start).query("endDate", end)
            .query("metrics", "views,averageViewPercentage,averageViewDuration,subscribersGained,likes,shares")
            .query("dimensions", "video");
        r = r.query("filters", &format!("video=={}", chunk.join(",")));
        let v: Value = r.call().map_err(http_err)?.into_json()?;
        let cols: Vec<String> = v["columnHeaders"].as_array().into_iter().flatten().filter_map(|c| c["name"].as_str().map(String::from)).collect();
        for row in v["rows"].as_array().into_iter().flatten() {
            let obj: serde_json::Map<String, Value> = cols.iter().cloned().zip(row.as_array().cloned().unwrap_or_default()).collect();
            if let Some(id) = obj.get("video").and_then(|x| x.as_str()) {
                out.insert(id.to_string(), Value::Object(obj.clone()));
            }
        }
    }
    Ok(out)
}

/// (channel id, title, @handle) of the signed-in channel, as YouTube has it. 1 quota unit.
pub fn channel_identity(s: &Settings) -> Result<(String, String, String)> {
    let v = get(s, "channels", &[("part", "snippet"), ("mine", "true")])?;
    let c = &v["items"][0];
    let id = c["id"].as_str().context("this Google account has no YouTube channel")?.to_string();
    Ok((id, c["snippet"]["title"].as_str().unwrap_or("").into(), c["snippet"]["customUrl"].as_str().unwrap_or("").into()))
}

/// A video's owner channel, licence ("creativeCommon" | "youtube"), length in seconds and title. 1 quota unit.
pub fn video_rights(s: &Settings, id: &str) -> Result<(String, String, f64, String)> {
    let v = get(s, "videos", &[("part", "snippet,status,contentDetails"), ("id", id)])?;
    let it = v["items"].as_array().and_then(|a| a.first()).context("that video was not found")?;
    Ok((it["snippet"]["channelId"].as_str().unwrap_or("").into(), it["status"]["license"].as_str().unwrap_or("").into(),
        iso_duration(it["contentDetails"]["duration"].as_str().unwrap_or("")) as f64, it["snippet"]["title"].as_str().unwrap_or("").into()))
}

/// One of your videos' YouTube Analytics metrics between two days (e.g. engagedViews), as {metric: value}.
pub fn video_metrics(s: &Settings, video: &str, start: &str, end: &str, metrics: &str) -> Result<Value> {
    debit("analytics", 0)?;
    let v: Value = ureq::get("https://youtubeanalytics.googleapis.com/v2/reports")
        .set("Authorization", &format!("Bearer {}", access_token(s)?))
        .query("ids", "channel==MINE").query("startDate", start).query("endDate", end).query("metrics", metrics).query("filters", &format!("video=={video}"))
        .call().map_err(http_err)?.into_json()?;
    let cols: Vec<String> = v["columnHeaders"].as_array().into_iter().flatten().filter_map(|c| c["name"].as_str().map(String::from)).collect();
    let row = v["rows"].as_array().and_then(|r| r.first()).and_then(|r| r.as_array()).cloned().unwrap_or_default();
    Ok(Value::Object(cols.into_iter().zip(row).collect()))
}

/// Recent comments on your channel that you have not answered (or skipped) yet.
pub fn unanswered_comments(s: &Settings) -> Result<Vec<Value>> {
    let (me, _) = channel(s)?;
    let handled = handled_comments();
    let v = get(s, "commentThreads", &[("part", "snippet,replies"), ("allThreadsRelatedToChannelId", &me), ("maxResults", "50"), ("order", "time"), ("textFormat", "plainText")])?;
    let mut out = vec![];
    for t in v["items"].as_array().into_iter().flatten() {
        let top = &t["snippet"]["topLevelComment"]["snippet"];
        let id = t["id"].as_str().unwrap_or("");
        let mine = |c: &Value| c["authorChannelId"]["value"].as_str() == Some(me.as_str());
        let answered = t["replies"]["comments"].as_array().into_iter().flatten().any(|r| mine(&r["snippet"]));
        if id.is_empty() || mine(top) || answered || handled.iter().any(|h| h == id) {
            continue;
        }
        out.push(json!({"id": id, "video_id": t["snippet"]["videoId"], "author": top["authorDisplayName"], "text": top["textDisplay"], "published": top["publishedAt"]}));
    }
    // Attach video titles so the AI (and you) have context.
    let vids: Vec<String> = out.iter().filter_map(|c| c["video_id"].as_str().map(String::from)).collect::<std::collections::BTreeSet<_>>().into_iter().take(50).collect();
    if !vids.is_empty() {
        let titles = get(s, "videos", &[("part", "snippet"), ("id", &vids.join(","))])?;
        let map: HashMap<&str, &str> = titles["items"].as_array().into_iter().flatten().filter_map(|v| Some((v["id"].as_str()?, v["snippet"]["title"].as_str()?))).collect();
        for c in &mut out {
            let title = c["video_id"].as_str().and_then(|v| map.get(v)).copied().unwrap_or("");
            c["video_title"] = title.into();
        }
    }
    Ok(out)
}

pub fn reply(s: &Settings, thread_id: &str, text: &str) -> Result<()> {
    send(s, "POST", &format!("{API}/comments?part=snippet"), &json!({"snippet": {"parentId": thread_id, "textOriginal": text}}))?;
    let _ = mark_handled(thread_id); // the reply is posted; failing here must not invite a duplicate retry
    Ok(())
}

/// Creative Commons (CC BY) videos for a query: licensed for reuse, including commercially, with credit.
pub fn search_cc(s: &Settings, query: &str) -> Result<Vec<Value>> {
    Ok(search_cc_page(s, query, &ClipSearch::default())?.0)
}

/// Search options from the Clips page.
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct ClipSearch {
    /// viewCount (default) | relevance | date | rating
    pub order: String,
    /// any | short (<4 min) | medium (4-20 min, default) | long (>20 min)
    pub duration: String,
    /// Prefer English: YouTube ranks English results first.
    pub english: bool,
    pub page: String,
}

/// One page (up to 50) of Creative Commons videos with full stats. Returns (videos, next page token).
pub fn search_cc_page(s: &Settings, query: &str, o: &ClipSearch) -> Result<(Vec<Value>, String)> {
    let order = if ["viewCount", "relevance", "date", "rating"].contains(&o.order.as_str()) { o.order.as_str() } else { "viewCount" };
    let duration = if ["any", "short", "medium", "long"].contains(&o.duration.as_str()) { o.duration.as_str() } else { "medium" };
    let mut q = vec![("part", "id"), ("type", "video"), ("videoLicense", "creativeCommon"), ("order", order), ("maxResults", "50"), ("q", query), ("videoDuration", duration)];
    if o.english {
        q.push(("relevanceLanguage", "en"));
    }
    if !o.page.is_empty() {
        q.push(("pageToken", o.page.as_str()));
    }
    let found = get(s, "search", &q)?;
    let next = found["nextPageToken"].as_str().unwrap_or("").to_string();
    let ids: Vec<&str> = found["items"].as_array().into_iter().flatten().filter_map(|i| i["id"]["videoId"].as_str()).collect();
    if ids.is_empty() {
        return Ok((vec![], next));
    }
    let vids = get(s, "videos", &[("part", "snippet,statistics,contentDetails,status"), ("id", &ids.join(","))])?;
    let num = |v: &Value| v.as_str().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
    let items = vids["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["status"]["license"] == "creativeCommon") // double-check the license on the video itself
        .map(|v| {
            let id = v["id"].as_str().unwrap_or("");
            let sn = &v["snippet"];
            let lang = sn["defaultAudioLanguage"].as_str().or(sn["defaultLanguage"].as_str()).unwrap_or("").to_lowercase();
            let url = format!("https://www.youtube.com/watch?v={id}");
            json!({
                "source": "youtube", "id": id, "url": url, "title": sn["title"], "channel": sn["channelTitle"],
                "views": num(&v["statistics"]["viewCount"]), "likes": num(&v["statistics"]["likeCount"]), "comments": num(&v["statistics"]["commentCount"]),
                "duration": iso_duration(v["contentDetails"]["duration"].as_str().unwrap_or("")), "language": lang, "published": sn["publishedAt"],
                "thumb": format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"), "license": "CC BY",
                "used_secs": crate::ledger::used_seconds(&crate::ledger::source_key(&url))
            })
        })
        .collect();
    Ok((items, next))
}

/// One video's licence as YouTube states it ("creativeCommon" or "youtube").
pub fn video_license(s: &Settings, id: &str) -> Result<String> {
    let v = get(s, "videos", &[("part", "status"), ("id", id)])?;
    v["items"][0]["status"]["license"].as_str().map(String::from).context("YouTube did not return that video")
}

/// Titles of your latest uploads (to understand what your channel is about).
pub fn my_titles(s: &Settings) -> Result<Vec<String>> {
    let ch = get(s, "channels", &[("part", "contentDetails"), ("mine", "true")])?;
    let uploads = ch["items"][0]["contentDetails"]["relatedPlaylists"]["uploads"].as_str().context("no uploads playlist")?.to_string();
    let items = get(s, "playlistItems", &[("part", "snippet"), ("playlistId", &uploads), ("maxResults", "25")])?;
    Ok(items["items"].as_array().into_iter().flatten().filter_map(|i| i["snippet"]["title"].as_str().map(String::from)).collect())
}

/// Updates channel description, keywords and (optionally) banner. Name and profile picture are not settable through the API.
/// Returns warnings for the log (a banner YouTube has not shown yet is a warning, never a reason to undo anything).
pub fn apply_branding(s: &Settings, description: &str, keywords: &str, banner: Option<&Path>) -> Result<Vec<String>> {
    apply_branding_with(&Live(s), description, keywords, banner)
}

pub(crate) fn apply_branding_with(api: &dyn BrandingHttp, description: &str, keywords: &str, banner: Option<&Path>) -> Result<Vec<String>> {
    // Read the banner file first: a missing or unsupported picture stops before anything is written.
    let picture = match banner {
        Some(path) => {
            let bytes = fs::read(path)?;
            let mime = banner_mime(&bytes)?;
            Some((bytes, mime))
        }
        None => None,
    };
    let (id, current) = api.branding()?;
    let before = current["image"]["bannerExternalUrl"].as_str().unwrap_or("").to_string();
    // Text first, without `image`: channels.update cannot set the banner (a request carrying only the image is refused).
    let b = text_branding(&current, Some(&description.chars().take(1000).collect::<String>()), Some(&keywords.chars().take(500).collect::<String>()));
    api.put_branding(&id, &b)?;
    let mut warnings = Vec::new();
    if let Some((bytes, mime)) = picture {
        // channelBanners.insert uploads the picture and sets it as this channel's banner.
        api.insert_banner(&bytes, mime).context("the description and keywords were saved, but the banner upload failed")?;
        match api.branding() {
            Ok((now, b)) if now == id => {
                let after = b["image"]["bannerExternalUrl"].as_str().unwrap_or("");
                if after.is_empty() || after == before {
                    warnings.push("The banner was uploaded, but YouTube does not show the new one yet (this can take a while). Check it in YouTube Studio.".to_string());
                }
            }
            Ok(_) => warnings.push("The banner was uploaded, but the signed-in channel changed before it could be checked. Check it in YouTube Studio.".to_string()),
            Err(e) => warnings.push(format!("The banner was uploaded, but it could not be checked ({e:#}). Check it in YouTube Studio.")),
        }
    }
    Ok(warnings)
}

fn iso_duration(d: &str) -> u64 {
    let (mut total, mut n) = (0, 0);
    for c in d.chars() {
        match c {
            '0'..='9' => n = n * 10 + c.to_digit(10).unwrap() as u64,
            'H' => (total, n) = (total + n * 3600, 0),
            'M' => (total, n) = (total + n * 60, 0),
            'S' => (total, n) = (total + n, 0),
            _ => n = 0,
        }
    }
    total
}

/// "YYYY-MM-DDTHH:MM:SS(.fff)Z" -> Unix seconds (days-from-civil, H. Hinnant).
pub fn parse_rfc3339(s: &str) -> Option<u64> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d, hh, mm, ss) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    u64::try_from(days * 86400 + hh * 3600 + mm * 60 + ss).ok()
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn to_rfc3339(secs: u64) -> String {
    rfc3339(secs)
}

fn handled_comments() -> Vec<String> {
    fs::read_to_string(crate::settings::channel_dir().join("handled_comments.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn mark_handled(thread_id: &str) -> Result<()> {
    let mut h = handled_comments();
    h.push(thread_id.to_string());
    let skip = h.len().saturating_sub(5000); // keep the file small
    fs::write(crate::settings::channel_dir().join("handled_comments.json"), serde_json::to_string(&h[skip..])?)?;
    Ok(())
}

pub fn open_url(url: &str) {
    let mut c = if cfg!(windows) {
        let mut c = crate::llm::command("rundll32");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    } else {
        let mut c = std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" });
        c.arg(url);
        c
    };
    let _ = c.spawn();
}

/// 128 bits from the OS CSPRNG, hex encoded.
fn random_hex() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("OS random number generator unavailable");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        let hex = b.get(i + 1..i + 3).filter(|h| h.iter().all(u8::is_ascii_hexdigit));
        match (b[i], hex) {
            (b'%', Some(h)) => {
                out.push(u8::from_str_radix(std::str::from_utf8(h).unwrap(), 16).unwrap());
                i += 3;
            }
            (b'+', _) => { out.push(b' '); i += 1; }
            (c, _) => { out.push(c); i += 1; }
        }
    }
    String::from_utf8_lossy(&out).into()
}

/// Unix seconds -> "YYYY-MM-DDTHH:MM:SSZ" (civil-from-days, H. Hinnant).
fn rfc3339(secs: u64) -> String {
    let z = (secs / 86400) as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    let r = secs % 86400;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", r / 3600, r / 60 % 60, r % 60)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_https_channel_pictures_are_kept() {
        use crate::settings::ChannelEntry;
        let mut list = vec![ChannelEntry { id: "UC1".into(), title: "A".into(), thumb: "https://yt3/a.jpg".into() }];
        for bad in ["http://yt3/b.jpg", "javascript:alert(1)", "https://yt3/x.jpg\" onerror=\"x"] {
            let r = serde_json::json!({"items": [{"id": "UC1", "snippet": {"title": "A", "thumbnails": {"default": {"url": bad}}}}]});
            super::apply_snippets(&mut list, &r);
            assert_eq!(list[0].thumb, "https://yt3/a.jpg", "{bad}");
        }
    }

    #[test]
    fn a_channel_renamed_on_youtube_gets_its_new_name_and_picture() {
        use crate::settings::ChannelEntry;
        let e = |id: &str, title: &str, thumb: &str| ChannelEntry { id: id.into(), title: title.into(), thumb: thumb.into() };
        let mut list = vec![e("UC1", "Old Name", "https://yt3/old.jpg"), e("UC2", "Lift-Off", "https://yt3/lift.jpg"), e("UC3", "Gone", "https://yt3/gone.jpg")];
        // One request for every linked channel, however many (YouTube takes up to 50 ids in one call).
        let ids: Vec<String> = (0..60).map(|i| format!("UC{i}")).collect();
        let q = super::snippet_query(&ids);
        assert_eq!(q[0], ("part", "snippet".to_string()));
        assert_eq!(q[1].1.split(',').count(), 50);
        // A mocked channels.list answer: UC1 renamed with a new picture, UC2 unchanged, UC3 missing (left as it is),
        // an id that is not linked (ignored) and a blank title (never applied).
        let resp = serde_json::json!({"kind": "youtube#channelListResponse", "items": [
            {"id": "UC1", "snippet": {"title": "New Name", "thumbnails": {"default": {"url": "https://yt3/new.jpg"}}}},
            {"id": "UC2", "snippet": {"title": "Lift-Off", "thumbnails": {"default": {"url": "https://yt3/lift.jpg"}}}},
            {"id": "UC9", "snippet": {"title": "Not mine", "thumbnails": {}}},
        ]});
        assert!(super::apply_snippets(&mut list, &resp));
        assert_eq!((list[0].title.as_str(), list[0].thumb.as_str()), ("New Name", "https://yt3/new.jpg"));
        assert_eq!((list[1].title.as_str(), list[2].title.as_str(), list[2].thumb.as_str()), ("Lift-Off", "Gone", "https://yt3/gone.jpg"));
        assert_eq!(list.len(), 3);
        // The same answer again changes nothing, so channels.json is not rewritten.
        assert!(!super::apply_snippets(&mut list, &resp));
        let blank = serde_json::json!({"items": [{"id": "UC2", "snippet": {"title": "  ", "thumbnails": {"medium": {"url": "https://yt3/m.jpg"}}}}]});
        assert!(super::apply_snippets(&mut list, &blank));
        assert_eq!((list[1].title.as_str(), list[1].thumb.as_str()), ("Lift-Off", "https://yt3/m.jpg"));
        assert!(!super::apply_snippets(&mut list, &serde_json::json!({"error": {"code": 403}})));
    }

    #[test]
    fn the_channels_history_is_read_far_enough_or_marked_incomplete() {
        use super::collect_uploads;
        let day = 86400;
        let now = 100 * day;
        // Page n holds 50 uploads, one every 3 hours going back from now.
        let page = |n: usize| (0..50).map(|i| { let t = now - ((n * 50 + i) as u64) * 3 * 3600; (t, t + day, format!("short {}", n * 50 + i), format!("v{}", n * 50 + i)) }).collect::<Vec<_>>();
        let mut asked = vec![];
        let r = collect_uploads(now - 14 * day, 6, |tok| {
            let n = tok.map_or(0, |t| t.parse().unwrap());
            asked.push(n);
            Ok((page(n), Some((n + 1).to_string())))
        }).unwrap();
        assert!(r.complete && asked == [0, 1, 2], "stops once a page reaches back 14 days (6.25 days a page)");
        assert_eq!((r.items.len(), r.ids.len(), r.ids[149].as_str()), (150, 150, "v149"));
        // Every page still inside the 14 days and more to come: the cap makes it incomplete.
        let r = collect_uploads(0, 6, |_| Ok((page(0), Some("more".into())))).unwrap();
        assert!(!r.complete && r.items.len() == 300);
        // The last page: complete. A failed page: no answer at all.
        assert!(collect_uploads(0, 6, |_| Ok((vec![], None))).unwrap().complete);
        assert!(collect_uploads(0, 6, |t| if t.is_none() { Ok((page(0), Some("1".into()))) } else { anyhow::bail!("HTTP 500") }).is_err());
    }

    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(enc("http://127.0.0.1:80"), "http%3A%2F%2F127.0.0.1%3A80");
        assert_eq!(dec("4%2F0Ab+x%zz%4"), "4/0Ab x%zz%4");
        assert_eq!(dec(&enc("a b/ü")), "a b/ü");
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        for t in [0, 951_782_400, 1_700_000_000, 1_795_000_123] {
            assert_eq!(parse_rfc3339(&rfc3339(t)), Some(t));
        }
        assert_eq!(parse_rfc3339("2026-11-27T16:00:00.000Z"), Some(1_795_795_200));
        assert_eq!(parse_rfc3339("garbage"), None);
        assert_eq!((iso_duration("PT1H2M3S"), iso_duration("PT4M"), iso_duration("P0D")), (3723, 240, 0));
        assert_eq!(random_hex().len(), 32);
        let long = "x".repeat(120);
        let t = fit_tags(vec!["#Cats", "cats", "cute cats", &long, &long, &long, &long, &long]);
        assert_eq!(t[..2], ["Cats".to_string(), "cute cats".to_string()]);
        assert!(t.iter().map(|t| t.len() + 3).sum::<usize>() <= 500);
    }
}

/// (channel title, channel description) of the signed-in channel.
pub fn channel_profile(s: &Settings) -> Result<(String, String)> {
    let v = get(s, "channels", &[("part", "snippet"), ("mine", "true")])?;
    let sn = &v["items"][0]["snippet"];
    Ok((sn["title"].as_str().unwrap_or("").into(), sn["description"].as_str().unwrap_or("").into()))
}

/// Posts a top-level comment from the channel on one of its videos. Returns the comment thread id.
/// (The YouTube API cannot pin comments; the app links to YouTube Studio for that one click.)
pub fn post_comment(s: &Settings, video_id: &str, text: &str) -> Result<String> {
    let body = json!({"snippet": {"videoId": video_id, "topLevelComment": {"snippet": {"textOriginal": text}}}});
    let v = send(s, "POST", &format!("{API}/commentThreads?part=snippet"), &body)?;
    Ok(v["id"].as_str().unwrap_or_default().to_string())
}

/// YouTube's category number for the script's own category (entertainment when it has none).
fn category(script: &Value) -> &'static str {
    match script["category"].as_str().unwrap_or("").trim().to_lowercase().as_str() {
        "education" => "27",
        "science" => "28",
        "howto" => "26",
        "people" => "22",
        "film" => "1",
        _ => "24",
    }
}

/// Subscribers, views and likes right now, cheaply enough to refresh every minute: 2 quota units (the list of
/// uploads is cached for 10 minutes). Channel totals lag behind per-video counts, so views use whichever is higher.
pub fn live_stats(s: &Settings) -> Result<Value> {
    static UPLOADS: std::sync::Mutex<std::collections::BTreeMap<String, (u64, Vec<String>)>> = std::sync::Mutex::new(std::collections::BTreeMap::new());
    let ch = get(s, "channels", &[("part", "statistics,contentDetails"), ("mine", "true")])?;
    let c = &ch["items"][0];
    let num = |v: &Value| v.as_str().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
    let channel = c["id"].as_str().unwrap_or("").to_string();
    let now = now_secs();
    let ids = {
        let cached = UPLOADS.lock().unwrap().get(&channel).cloned();
        if let Some(ids) = cached.filter(|c| now.saturating_sub(c.0) < 600).map(|c| c.1) {
            ids
        } else {
            let ids: Vec<String> = match c["contentDetails"]["relatedPlaylists"]["uploads"].as_str() {
                Some(pl) => get(s, "playlistItems", &[("part", "contentDetails"), ("playlistId", pl), ("maxResults", "50")])?["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i["contentDetails"]["videoId"].as_str().map(String::from))
                    .collect(),
                None => vec![],
            };
            UPLOADS.lock().unwrap().insert(channel, (now, ids.clone()));
            ids
        }
    };
    let (mut views, mut likes) = (0u64, 0u64);
    if !ids.is_empty() {
        let v = get(s, "videos", &[("part", "statistics"), ("id", &ids.join(","))])?;
        for item in v["items"].as_array().into_iter().flatten() {
            views += num(&item["statistics"]["viewCount"]);
            likes += num(&item["statistics"]["likeCount"]);
        }
    }
    let st = &c["statistics"];
    let subs = (!st["hiddenSubscriberCount"].as_bool().unwrap_or(false)).then(|| num(&st["subscriberCount"]));
    Ok(json!({"subs": subs, "views": views.max(num(&st["viewCount"])), "likes": likes, "at": now}))
}

/// One channel's headline numbers for the all-channels strip: live totals, plus the last 28 and 7 days from YouTube
/// Analytics (retention, subscribers gained, likes). Analytics lags about two days.
pub fn overview(s: &Settings) -> Result<Value> {
    let mut v = live_stats(s)?;
    let end = now_secs() - 86400;
    let day = |t: u64| rfc3339(t)[..10].to_string();
    match analytics_rows(s, &day(end - 28 * 86400), &day(end), "views,averageViewPercentage,subscribersGained,subscribersLost,likes", "") {
        Ok(r) => v["d28"] = r.into_iter().next().unwrap_or_default(),
        Err(e) => v["analytics_error"] = format!("{e:#}").into(),
    }
    if let Ok(r) = analytics_rows(s, &day(end - 7 * 86400), &day(end), "views,subscribersGained", "") {
        v["d7"] = r.into_iter().next().unwrap_or_default();
    }
    Ok(v)
}

/// Channel totals, the latest 50 uploads with their stats, and a daily history of subs/views (kept locally).
pub fn analytics(s: &Settings) -> Result<Value> {
    let ch = get(s, "channels", &[("part", "snippet,statistics,contentDetails"), ("mine", "true")])?;
    let c = &ch["items"][0];
    let num = |v: &Value| v.as_str().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
    let (subs, views, videos) = (num(&c["statistics"]["subscriberCount"]), num(&c["statistics"]["viewCount"]), num(&c["statistics"]["videoCount"]));

    let mut list = vec![];
    if let Some(uploads) = c["contentDetails"]["relatedPlaylists"]["uploads"].as_str() {
        let items = get(s, "playlistItems", &[("part", "contentDetails"), ("playlistId", uploads), ("maxResults", "50")])?;
        let ids: Vec<&str> = items["items"].as_array().into_iter().flatten().filter_map(|i| i["contentDetails"]["videoId"].as_str()).collect();
        if !ids.is_empty() {
            let vids = get(s, "videos", &[("part", "snippet,statistics,contentDetails,status"), ("id", &ids.join(","))])?;
            for v in vids["items"].as_array().into_iter().flatten() {
                list.push(json!({
                    "id": v["id"], "title": v["snippet"]["title"], "published": v["snippet"]["publishedAt"],
                    "privacy": v["status"]["privacyStatus"], "publish_at": v["status"]["publishAt"],
                    "views": num(&v["statistics"]["viewCount"]), "likes": num(&v["statistics"]["likeCount"]),
                    "comments": num(&v["statistics"]["commentCount"]), "duration": iso_duration(v["contentDetails"]["duration"].as_str().unwrap_or("")),
                    "thumb": format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", v["id"].as_str().unwrap_or(""))
                }));
            }
        }
    }

    // One snapshot per day so growth can be shown over time.
    let path = crate::settings::channel_dir().join("analytics_history.json");
    let mut hist: Vec<Value> = fs::read_to_string(&path).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_default();
    let day = now_secs() / 86400;
    hist.retain(|h| h["day"].as_u64() != Some(day));
    hist.push(json!({"day": day, "subs": subs, "views": views}));
    let skip = hist.len().saturating_sub(400);
    let hist = hist[skip..].to_vec();
    let _ = crate::settings::write_atomic(&path, &serde_json::to_string(&hist)?);

    Ok(json!({"title": c["snippet"]["title"], "subs": subs, "views": views, "videos": videos,
              "hidden_subs": c["statistics"]["hiddenSubscriberCount"], "list": list, "history": hist}))
}

/// What YouTube has on a channel, whatever computer posted it: (when each goes or went live, title). `complete` = every
/// upload since the asked day was seen; otherwise (too many pages) part of it is missing.
#[derive(Clone, Default)]
pub struct Schedule {
    pub items: Vec<(u64, String)>,
    pub complete: bool,
    /// The video ids read (to tell this computer's uploads from others').
    pub ids: Vec<String>,
}

/// Pages of 50 uploads read at most: plenty for 14 days of shorts.
pub const SCHEDULE_PAGES: usize = 6;

/// This channel's uploads added since `since` (Unix seconds), scheduled ones included (only the owner sees those),
/// newest first, page by page. 1 quota unit, plus 2 a page.
pub fn schedule(s: &Settings, since: u64) -> Result<Schedule> {
    static UPLOADS: std::sync::Mutex<Option<HashMap<String, String>>> = std::sync::Mutex::new(None);
    let ch = crate::settings::active_channel();
    let known = UPLOADS.lock().unwrap().as_ref().and_then(|m| m.get(&ch).cloned());
    let uploads = match known {
        Some(u) => u,
        None => {
            let c = get(s, "channels", &[("part", "contentDetails"), ("mine", "true")])?;
            let u = c["items"][0]["contentDetails"]["relatedPlaylists"]["uploads"].as_str().context("no uploads playlist")?.to_string();
            UPLOADS.lock().unwrap().get_or_insert_with(HashMap::new).insert(ch, u.clone());
            u
        }
    };
    collect_uploads(since, SCHEDULE_PAGES, |token| {
        let mut q = vec![("part", "snippet,contentDetails"), ("playlistId", uploads.as_str()), ("maxResults", "50")];
        if let Some(t) = token {
            q.push(("pageToken", t));
        }
        let page = get(s, "playlistItems", &q)?;
        let items = page["items"].as_array().cloned().unwrap_or_default();
        let ids: Vec<&str> = items.iter().filter_map(|i| i["contentDetails"]["videoId"].as_str()).collect();
        let vids = if ids.is_empty() { json!({}) } else { get(s, "videos", &[("part", "snippet,status"), ("id", &ids.join(","))])? };
        let rows = items.iter().filter_map(|i| {
            let id = i["contentDetails"]["videoId"].as_str()?;
            let v = vids["items"].as_array()?.iter().find(|v| v["id"] == id)?;
            let live = v["status"]["publishAt"].as_str().and_then(parse_rfc3339).or_else(|| v["snippet"]["publishedAt"].as_str().and_then(parse_rfc3339))?;
            let added = i["snippet"]["publishedAt"].as_str().and_then(parse_rfc3339).unwrap_or(live);
            Some((added, live, v["snippet"]["title"].as_str().unwrap_or("").to_string(), id.to_string()))
        }).collect();
        Ok((rows, page["nextPageToken"].as_str().map(String::from)))
    })
}

/// Reads pages (`page(token)` = (added, live, title, video id) rows and the next page's token) until one reaches back
/// past `since` or there are no more; `cap` pages at most, else incomplete. A failed page fails the whole read.
fn collect_uploads(since: u64, cap: usize, mut page: impl FnMut(Option<&str>) -> Result<(Vec<(u64, u64, String, String)>, Option<String>)>) -> Result<Schedule> {
    let (mut items, mut ids, mut token) = (vec![], vec![], None::<String>);
    for _ in 0..cap {
        let (rows, next) = page(token.as_deref())?;
        let reached = rows.iter().any(|r| r.0 < since);
        for (_, live, title, id) in rows {
            items.push((live, title));
            ids.push(id);
        }
        match next {
            Some(n) if !reached => token = Some(n),
            _ => return Ok(Schedule { items, complete: true, ids }),
        }
    }
    Ok(Schedule { items, complete: false, ids })
}

/// YouTube's own "trending now" chart for a country (optionally one category), Shorts-length first. 1 quota unit.
pub fn trending_chart(s: &Settings, region: &str, category: &str) -> Result<Vec<Value>> {
    let mut q = vec![("part", "snippet,statistics,contentDetails"), ("chart", "mostPopular"), ("regionCode", region), ("maxResults", "50")];
    if !category.is_empty() {
        q.push(("videoCategoryId", category));
    }
    let v = get(s, "videos", &q)?;
    let num = |x: &Value| x.as_str().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
    Ok(v["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| {
            let id = v["id"].as_str().unwrap_or("");
            json!({"id": id, "url": format!("https://www.youtube.com/watch?v={id}"), "title": v["snippet"]["title"], "channel": v["snippet"]["channelTitle"],
                   "views": num(&v["statistics"]["viewCount"]), "likes": num(&v["statistics"]["likeCount"]), "comments": num(&v["statistics"]["commentCount"]),
                   "duration": iso_duration(v["contentDetails"]["duration"].as_str().unwrap_or("")), "published": v["snippet"]["publishedAt"],
                   "thumb": format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")})
        })
        .collect())
}

/// YouTube Studio-style numbers from the YouTube Analytics API for the last `days` days:
/// totals, per-video retention, and where views come from.
pub fn studio_report(s: &Settings, days: u64) -> Result<Value> {
    let end = now_secs() - 86400; // Analytics data lags ~1-2 days
    let (start_d, end_d) = (rfc3339(end - days * 86400)[..10].to_string(), rfc3339(end)[..10].to_string());
    let report = |metrics: &str, dims: &str, extra: &[(&str, &str)]| -> Result<Value> {
        let token = access_token(s)?;
        let mut r = ureq::get("https://youtubeanalytics.googleapis.com/v2/reports")
            .set("Authorization", &format!("Bearer {token}"))
            .query("ids", "channel==MINE")
            .query("startDate", &start_d)
            .query("endDate", &end_d)
            .query("metrics", metrics);
        if !dims.is_empty() {
            r = r.query("dimensions", dims);
        }
        for (k, v) in extra {
            r = r.query(k, v);
        }
        match r.call() {
            Ok(resp) => Ok(resp.into_json()?),
            Err(e) => {
                let msg = http_err(e).to_string();
                if msg.contains("insufficient") || msg.contains("ACCESS_TOKEN_SCOPE_INSUFFICIENT") {
                    bail!("Studio stats need one more permission: click Reconnect in Settings → YouTube channel");
                }
                if msg.contains("accessNotConfigured") || msg.contains("has not been used") || msg.contains("SERVICE_DISABLED") {
                    bail!("enable the \"YouTube Analytics API\" in your Google Cloud project (APIs & Services → Library), then try again");
                }
                bail!("{msg}")
            }
        }
    };
    // Rows come back as arrays in column order; turn them into objects.
    let rows = |v: &Value| -> Vec<Value> {
        let cols: Vec<String> = v["columnHeaders"].as_array().into_iter().flatten().filter_map(|c| c["name"].as_str().map(String::from)).collect();
        v["rows"].as_array().into_iter().flatten().map(|r| Value::Object(cols.iter().cloned().zip(r.as_array().cloned().unwrap_or_default()).collect())).collect()
    };
    let core = "views,estimatedMinutesWatched,averageViewDuration,averageViewPercentage,subscribersGained,subscribersLost,likes,shares,comments";
    let totals = rows(&report(core, "", &[])?).into_iter().next().unwrap_or_default();
    let daily = rows(&report("views,subscribersGained", "day", &[("sort", "day")])?);
    let mut videos = rows(&report("views,averageViewDuration,averageViewPercentage,likes,subscribersGained", "video", &[("sort", "-views"), ("maxResults", "25")])?);
    let traffic = rows(&report("views", "insightTrafficSourceType", &[("sort", "-views")])?);
    // Attach titles (one cheap Data API call).
    let ids: Vec<String> = videos.iter().filter_map(|v| v["video"].as_str().map(String::from)).collect();
    if !ids.is_empty() {
        let t = get(s, "videos", &[("part", "snippet"), ("id", &ids.join(","))])?;
        let titles: HashMap<&str, &str> = t["items"].as_array().into_iter().flatten().filter_map(|v| Some((v["id"].as_str()?, v["snippet"]["title"].as_str()?))).collect();
        for v in &mut videos {
            let title = v["video"].as_str().and_then(|id| titles.get(id)).copied().unwrap_or("");
            v["title"] = title.into();
        }
    }
    Ok(json!({"start": start_d, "end": end_d, "totals": totals, "daily": daily, "videos": videos, "traffic": traffic}))
}

/// Top comments on one video (plain text), for the AI to read what viewers are asking.
pub fn video_comments(s: &Settings, video_id: &str, max: u32) -> Result<Vec<String>> {
    let v = get(s, "commentThreads", &[("part", "snippet"), ("videoId", video_id), ("maxResults", &max.to_string()), ("order", "relevance"), ("textFormat", "plainText")])?;
    Ok(v["items"].as_array().into_iter().flatten().filter_map(|t| t["snippet"]["topLevelComment"]["snippet"]["textDisplay"].as_str().map(|c| format!("- {}", c.chars().take(200).collect::<String>()))).collect())
}

/// Views and subscribers gained per day over the last `days` days (YouTube Analytics), oldest first.
pub fn daily_stats(s: &Settings, days: u64) -> Result<Vec<Value>> {
    let end = now_secs() - 86400; // Analytics data lags ~1-2 days
    let (a, b) = (rfc3339(end - days * 86400)[..10].to_string(), rfc3339(end)[..10].to_string());
    let mut rows = analytics_rows(s, &a, &b, "views,subscribersGained", "day")?;
    rows.sort_by(|x, y| x["day"].as_str().cmp(&y["day"].as_str()));
    Ok(rows)
}

/// One YouTube Analytics API report as row objects (needs the yt-analytics.readonly permission).
fn analytics_rows(s: &Settings, start: &str, end: &str, metrics: &str, dims: &str) -> Result<Vec<Value>> {
    let mut r = ureq::get("https://youtubeanalytics.googleapis.com/v2/reports")
        .set("Authorization", &format!("Bearer {}", access_token(s)?))
        .query("ids", "channel==MINE")
        .query("startDate", start)
        .query("endDate", end)
        .query("metrics", metrics);
    if !dims.is_empty() {
        r = r.query("dimensions", dims);
    }
    let v: Value = r.call().map_err(http_err)?.into_json()?;
    let cols: Vec<String> = v["columnHeaders"].as_array().into_iter().flatten().filter_map(|c| c["name"].as_str().map(String::from)).collect();
    Ok(v["rows"].as_array().into_iter().flatten().map(|r| Value::Object(cols.iter().cloned().zip(r.as_array().cloned().unwrap_or_default()).collect())).collect())
}

/// Progress towards the YouTube Partner Program: subscribers, Shorts views (90 days), long-form watch hours (365 days),
/// uploads (90 days), plus growth rates from the app's daily snapshots for "when will we get there".
pub fn monetization(s: &Settings) -> Result<Value> {
    let a = analytics(s)?;
    let now = now_secs();
    let day = |ago: u64| rfc3339(now.saturating_sub(86400 + ago * 86400))[..10].to_string();
    let list = a["list"].as_array().cloned().unwrap_or_default();
    let published_within = |v: &Value, days: u64| v["published"].as_str().and_then(parse_rfc3339).is_some_and(|t| now.saturating_sub(t) <= days * 86400);
    let uploads_90 = list.iter().filter(|v| published_within(v, 90) && v["privacy"] != "private").count();

    // Exact numbers from YouTube Analytics when allowed; otherwise an estimate from recent uploads.
    let by_type = |days: u64, metric: &str| -> Option<HashMap<String, f64>> {
        analytics_rows(s, &day(days), &day(0), metric, "creatorContentType")
            .ok()
            .map(|rows| rows.iter().filter_map(|r| Some((r["creatorContentType"].as_str()?.to_string(), r[metric].as_f64()?))).collect())
    };
    let (shorts_views, watch_hours, exact) = match (by_type(90, "views"), by_type(365, "estimatedMinutesWatched")) {
        (Some(v), Some(m)) => (v.get("SHORTS").copied().unwrap_or(0.0), m.get("VIDEO_ON_DEMAND").copied().unwrap_or(0.0) / 60.0, true),
        _ => {
            let shorts: f64 = list.iter().filter(|v| published_within(v, 90) && v["duration"].as_u64().unwrap_or(0) <= 180).map(|v| v["views"].as_f64().unwrap_or(0.0)).sum();
            (shorts, 0.0, false)
        }
    };

    // Growth per day from the daily snapshots (needs at least two days of history).
    let hist = a["history"].as_array().cloned().unwrap_or_default();
    let rate = |key: &str| -> Option<f64> {
        let (first, last) = (hist.first()?, hist.last()?);
        let days = (last["day"].as_u64()? as f64 - first["day"].as_u64()? as f64).max(0.0);
        (days >= 1.0).then(|| (last[key].as_f64().unwrap_or(0.0) - first[key].as_f64().unwrap_or(0.0)) / days)
    };
    let likes: u64 = list.iter().map(|v| v["likes"].as_u64().unwrap_or(0)).sum();
    Ok(json!({
        // The channel total lags behind per-video counts; use whichever is higher.
        "subs": a["subs"], "views": a["views"].as_u64().unwrap_or(0).max(list.iter().map(|v| v["views"].as_u64().unwrap_or(0)).sum::<u64>()), "likes": likes, "uploads_90": uploads_90,
        "shorts_views_90": shorts_views.round(), "watch_hours_365": watch_hours.round(), "exact": exact,
        "subs_per_day": rate("subs"), "views_per_day": rate("views"), "history_days": hist.len(),
        "tiers": [
            {"name": "Fan funding tier", "unlocks": "Channel memberships, Super Thanks, Super Chat, Shopping",
             "subs": 500, "uploads": 3, "shorts_views": 3_000_000, "watch_hours": 3000},
            {"name": "Full Partner Program", "unlocks": "Ad revenue and Shorts Feed revenue sharing",
             "subs": 1000, "uploads": 0, "shorts_views": 10_000_000, "watch_hours": 4000}
        ]
    }))
}

/// True only when YouTube says twice that the video does not exist: to its owner (the pinned channel) and to everyone.
/// A private or scheduled video, another account's, or any error counts as still there.
pub fn gone(s: &Settings, video_id: &str) -> bool {
    let state = processing_status(s, &[video_id.to_string()]).map(|v| v[video_id]["state"].clone()).unwrap_or_default();
    if state != "missing" && state != "deleted" {
        return false;
    }
    let url = format!("https://www.youtube.com/watch?v={video_id}");
    matches!(ureq::get("https://www.youtube.com/oembed").query("format", "json").query("url", &url).call(), Err(ureq::Error::Status(404, _)))
}

/// uploadStatus / failure / rejection / privacy for videos (50 per call, 1 quota unit each call).
pub fn processing_status(s: &Settings, ids: &[String]) -> Result<Value> {
    let mut out = serde_json::Map::new();
    for chunk in ids.chunks(50) {
        let v = get(s, "videos", &[("part", "snippet,status,processingDetails"), ("id", &chunk.join(","))])?;
        for item in v["items"].as_array().into_iter().flatten() {
            let st = &item["status"];
            let state = match st["uploadStatus"].as_str().unwrap_or("") {
                "processed" => "live",
                "uploaded" => "processing",
                "failed" => "failed",
                "rejected" => "rejected",
                "deleted" => "deleted",
                other => other,
            };
            let reason = st["failureReason"].as_str().or(st["rejectionReason"].as_str()).unwrap_or("");
            out.insert(item["id"].as_str().unwrap_or("").into(), json!({"state": state, "reason": reason, "privacy": st["privacyStatus"],
                "progress": item["processingDetails"]["processingStatus"],
                // Which YouTube account the video is really on (the badge that proves it went to the right channel).
                "channel_ok": item["snippet"]["channelId"].as_str() == Some(crate::settings::active_channel().as_str()), "channel": item["snippet"]["channelTitle"]}));
        }
        // Videos YouTube no longer returns were removed on YouTube.
        for id in chunk {
            out.entry(id.clone()).or_insert(json!({"state": "missing", "reason": "not found on YouTube (deleted?)"}));
        }
    }
    Ok(Value::Object(out))
}

/// Look up the channel behind an access token, add it to channels.json and make it the active channel.
fn register_channel(access: &str) -> Result<(String, String)> {
    let v: Value = ureq::get(&format!("{API}/channels"))
        .set("Authorization", &format!("Bearer {access}"))
        .query("part", "snippet")
        .query("mine", "true")
        .call()
        .map_err(http_err)?
        .into_json()?;
    let c = &v["items"][0];
    let id = c["id"].as_str().context("this Google account has no YouTube channel; create one on YouTube first")?.to_string();
    let title = c["snippet"]["title"].as_str().unwrap_or("").to_string();
    let thumb = c["snippet"]["thumbnails"]["default"]["url"].as_str().unwrap_or("").to_string();
    crate::settings::edit_channels(|list| {
        list.retain(|e| e.id != id);
        list.push(crate::settings::ChannelEntry { id: id.clone(), title: title.clone(), thumb });
        true
    })?;
    crate::settings::set_active_channel(&id)?;
    Ok((id, title))
}

/// The one channels.list request that reads every linked channel's name and picture: up to 50 ids in one call
/// (1 quota unit), whatever the number of channels.
fn snippet_query(ids: &[String]) -> Vec<(&'static str, String)> {
    let ids: Vec<&str> = ids.iter().map(|i| i.trim()).filter(|i| !i.is_empty()).take(50).collect();
    vec![("part", "snippet".into()), ("id", ids.join(",")), ("maxResults", "50".into())]
}

/// Copies YouTube's current title and picture from a channels.list answer onto the linked channels. Only channels in
/// the answer change, and never to an empty name or picture. True = something changed.
fn apply_snippets(list: &mut [crate::settings::ChannelEntry], resp: &Value) -> bool {
    let mut changed = false;
    for it in resp["items"].as_array().into_iter().flatten() {
        let Some(c) = it["id"].as_str().and_then(|id| list.iter_mut().find(|c| c.id == id)) else { continue };
        let sn = &it["snippet"];
        let title = sn["title"].as_str().unwrap_or("").trim();
        let th = &sn["thumbnails"];
        let thumb = ["default", "medium", "high"].iter().find_map(|k| th[k]["url"].as_str().filter(|u| u.starts_with("https://") && !u.contains(['"', '\'', '<', '>', ' ']))).unwrap_or("");
        if !title.is_empty() && c.title != title {
            c.title = title.to_string();
            changed = true;
        }
        if !thumb.is_empty() && c.thumb != thumb {
            c.thumb = thumb.to_string();
            changed = true;
        }
    }
    changed
}

/// A channel renamed (or given a new picture) on YouTube shows it here too: one channels.list call for every linked
/// channel, asked with the login of the active channel (or the first other one that works), and channels.json is
/// rewritten atomically only when something changed. Ok(true) = changed.
pub fn sync_channels() -> Result<bool> {
    let list = crate::settings::channels();
    if list.is_empty() {
        return Ok(false);
    }
    let ids: Vec<String> = list.iter().map(|c| c.id.clone()).collect();
    let query = snippet_query(&ids);
    let q: Vec<(&str, &str)> = query.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let active = crate::settings::active_channel();
    let mut order: Vec<&str> = list.iter().map(|c| c.id.as_str()).filter(|id| *id == active).collect();
    order.extend(list.iter().map(|c| c.id.as_str()).filter(|id| *id != active));
    let mut last = None;
    for id in order {
        let _pin = crate::settings::pin_channel(id);
        if !is_connected() {
            continue;
        }
        match get(&Settings::load(), "channels", &q) {
            Ok(resp) => return crate::settings::edit_channels(|fresh| apply_snippets(fresh, &resp)),
            Err(e) if e.to_string().contains("quota") => return Err(e),
            Err(e) => last = Some(e),
        }
    }
    match last {
        Some(e) => Err(e),
        None => Ok(false), // no channel is signed in: nothing to ask with
    }
}

/// One-time move from the single-channel layout: the old login, stats and settings become that channel's profile.
pub fn migrate_legacy() -> Result<()> {
    let legacy = config_dir().join("youtube_token.json");
    if !crate::settings::channels().is_empty() || !legacy.exists() {
        return Ok(());
    }
    let s = Settings::load(); // no active channel yet: these are the old single-channel settings
    let saved: Value = serde_json::from_str(&fs::read_to_string(&legacy)?)?;
    let refresh = saved["refresh_token"].as_str().context("old login is invalid")?;
    let (cid, secret) = client(&s)?;
    let tok: Value = ureq::post(TOKEN_URI)
        .send_form(&[("client_id", cid), ("client_secret", secret), ("refresh_token", refresh), ("grant_type", "refresh_token")])
        .map_err(http_err)?
        .into_json()?;
    let access = tok["access_token"].as_str().context("old login expired")?;
    let profile = crate::settings::ChannelProfile::from(&s);
    let (id, _) = register_channel(access)?;
    let dir = crate::settings::channel_dir();
    for f in ["youtube_token.json", "video_stats.json", "smart_picks.json", "auto_state.json", "analytics_history.json", "handled_comments.json", "cta_tuned_day.txt"] {
        if config_dir().join(f).exists() {
            fs::rename(config_dir().join(f), dir.join(f))?;
        }
    }
    crate::settings::write_atomic(&dir.join("profile.json"), &serde_json::to_string_pretty(&profile)?)?;
    // Existing shorts belong to that channel.
    for j in crate::pipeline::list_jobs_all() {
        if let Some(jid) = j["id"].as_str() {
            if let Ok(mut st) = crate::pipeline::load_state(jid) {
                if st.channel_id.is_empty() {
                    st.channel_id = id.clone();
                    let _ = crate::pipeline::save_state(jid, &st);
                }
            }
        }
    }
    Ok(())
}

/// Creates a public playlist (one per content pillar on a new channel). Returns its id.
pub fn create_playlist(s: &Settings, title: &str, description: &str) -> Result<String> {
    let body = json!({"snippet": {"title": title.chars().take(150).collect::<String>(), "description": description.chars().take(5000).collect::<String>()}, "status": {"privacyStatus": "public"}});
    let v = send(s, "POST", &format!("{API}/playlists?part=snippet,status"), &body)?;
    Ok(v["id"].as_str().unwrap_or_default().to_string())
}

/// Live sidebar numbers for the active channel: `cargo test live_stats_live -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore]
fn live_stats_live() {
    let _ = crate::settings::CONFIG_DIR.set(std::path::PathBuf::from(std::env::var("APPDATA").unwrap()).join("com.aiyt.studio"));
    let s = Settings::load();
    let t = std::time::Instant::now();
    println!("{} in {:.1}s", live_stats(&s).unwrap(), t.elapsed().as_secs_f64());
    let t = std::time::Instant::now();
    println!("{} in {:.1}s (cached upload list)", live_stats(&s).unwrap(), t.elapsed().as_secs_f64());
}

/// Real Shorts demand for a list of niches (NICHES="a|b|c"): `cargo test niche_scan_live -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore]
fn niche_scan_live() {
    let _ = crate::settings::CONFIG_DIR.set(std::path::PathBuf::from(std::env::var("APPDATA").unwrap()).join("com.aiyt.studio"));
    let s = Settings::load();
    for n in std::env::var("NICHES").unwrap().split('|') {
        let (videos, _) = match trending(&s, n) { Ok(v) => v, Err(e) => { println!("{n}: ERROR {e:#}"); continue; } };
        let mut views: Vec<u64> = videos.iter().filter_map(|v| v["views"].as_u64()).collect();
        views.sort_unstable_by(|a, b| b.cmp(a));
        let top10 = &views[..views.len().min(10)];
        let channels: std::collections::HashSet<&str> = videos.iter().filter_map(|v| v["channel"].as_str()).collect();
        println!("NICHE|{n}|found={}|median_top10={}|best={}|over1M={}|over100k={}|channels={}|ex={}", views.len(), top10.get(top10.len() / 2).copied().unwrap_or(0), views.first().copied().unwrap_or(0),
            views.iter().filter(|v| **v >= 1_000_000).count(), views.iter().filter(|v| **v >= 100_000).count(), channels.len(),
            videos.iter().take(3).map(|v| format!("{} ({})", v["title"].as_str().unwrap_or(""), v["views"])).collect::<Vec<_>>().join(" ;; "));
    }
}
/// Read-only check: every short the app recorded as uploaded is really on that channel's YouTube account.
/// `cargo test uploads_match_channels_live -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore]
fn uploads_match_channels_live() {
    let _ = crate::settings::CONFIG_DIR.set(std::path::PathBuf::from(std::env::var("APPDATA").unwrap()).join("com.aiyt.studio"));
    let _ = crate::settings::OUT_DIR.set(std::path::PathBuf::from(std::env::var("USERPROFILE").unwrap()).join("Videos").join("AIYT"));
    let jobs = crate::pipeline::list_jobs_all();
    let mut wrong = 0;
    for c in crate::settings::channels() {
        let _pin = crate::settings::pin_channel(&c.id);
        let s = Settings::load();
        let on_yt: Vec<String> = match analytics(&s) {
            Ok(a) => a["list"].as_array().into_iter().flatten().filter_map(|v| v["id"].as_str().map(String::from)).collect(),
            Err(e) => { println!("{}: could not read ({e:#})", c.title); continue; }
        };
        let mine: Vec<&Value> = jobs.iter().filter(|j| j["channel_id"] == c.id.as_str() && !j["video_id"].as_str().unwrap_or("").is_empty()).collect();
        let missing: Vec<String> = mine.iter().filter(|j| !on_yt.iter().any(|v| j["video_id"] == v.as_str())).map(|j| format!("{} ({})", j["topic"].as_str().unwrap_or(""), j["video_id"].as_str().unwrap_or(""))).collect();
        println!("{}: {} recorded, {} of the channel's latest 50 on YouTube, {} recorded but not found there", c.title, mine.len(), on_yt.len(), missing.len());
        for m in &missing { println!("   NOT FOUND: {m}"); }
        // The Published page's badge: YouTube says which account each video is on.
        let ids: Vec<String> = mine.iter().filter_map(|j| j["video_id"].as_str().map(String::from)).collect();
        let st = processing_status(&s, &ids).unwrap();
        let ok = st.as_object().unwrap().values().filter(|v| v["channel_ok"] == true).count();
        println!("   badge: {ok} of {} show ✓ {}", ids.len(), c.title);
        wrong += ids.len() - ok;
        wrong += missing.len();
    }
    println!("TOTAL NOT FOUND: {wrong}");
}
#[cfg(test)]
mod quota_tests {
    use super::*;

    #[test]
    fn quota_day_follows_pacific_time_across_daylight_saving() {
        let at = |y: i64, m: i64, d: i64, h: i64| (days_from_civil(y, m, d) * 86400 + h * 3600) as u64;
        // Summer (PDT, UTC-7): 06:59 UTC on 1 July is still 30 June in California; 07:00 is 1 July.
        assert_eq!(quota_day(at(2026, 7, 1, 6)), "2026-06-30");
        assert_eq!(quota_day(at(2026, 7, 1, 7)), "2026-07-01");
        // Winter (PST, UTC-8): 07:00 UTC on 1 December is still 30 November; 08:00 is 1 December.
        assert_eq!(quota_day(at(2026, 12, 1, 7)), "2026-11-30");
        assert_eq!(quota_day(at(2026, 12, 1, 8)), "2026-12-01");
        // 2026: DST starts Sunday 8 March, ends Sunday 1 November.
        assert_eq!(quota_day(at(2026, 3, 8, 7)), "2026-03-07"); // 23:00 PST, before the switch
        assert_eq!(quota_day(at(2026, 3, 9, 7)), "2026-03-09"); // 00:00 PDT (PST would still say 8 March)
        assert_eq!(quota_day(at(2026, 11, 1, 8)), "2026-11-01"); // 01:00 PDT, before the switch back
        assert_eq!(quota_day(at(2026, 11, 2, 7)), "2026-11-01"); // 23:00 PST (PDT would already say 2 November)
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(rfc3339(at(2024, 2, 29, 12)), "2024-02-29T12:00:00Z");
    }

    #[test]
    fn the_estimate_never_blocks_only_youtube_does() {
        let dir = std::env::temp_dir().join(format!("aiyt-ledger-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = crate::settings::CONFIG_DIR.set(dir);
        let day = quota_day(now_secs());
        crate::settings::write_atomic(&ledger_path(), &json!({"day": day, "units": QUOTA_LIMIT + 5000}).to_string()).unwrap();
        assert!(debit("reads", 1).is_ok(), "an over-full estimate must not stop calls");
        note_quota_error(&anyhow::anyhow!("HTTP 403: quotaExceeded"));
        assert!(debit("reads", 1).is_err(), "YouTube's own refusal stops calls until the reset");
    }
}

/// Explicitly pinned conversion transport. The caller checks the returned OAuth channel before every write.
pub(crate) fn brand_snapshot(s: &Settings) -> Result<Value> {
    let v = get(s, "channels", &[("part", "snippet,brandingSettings"), ("mine", "true")])?;
    let c = v["items"].as_array().and_then(|a| a.first()).context("OAuth token has no YouTube channel")?;
    Ok(json!({"channelId":c["id"],"title":c["snippet"]["title"],"handle":c["snippet"]["customUrl"],
        "description":c["brandingSettings"]["channel"]["description"].as_str().unwrap_or(""),
        "keywords":c["brandingSettings"]["channel"]["keywords"].as_str().unwrap_or(""),
        "banner":c["brandingSettings"]["image"]["bannerExternalUrl"].as_str().unwrap_or(""),
        "avatar":c["snippet"]["thumbnails"]["high"]["url"].as_str().or_else(||c["snippet"]["thumbnails"]["default"]["url"].as_str()).unwrap_or("")}))
}

pub(crate) fn brand_update_field(s: &Settings, field: &str, value: &Value, banner: &Path) -> Result<Value> {
    brand_update_field_with(&Live(s), &crate::settings::active_channel(), field, value, banner)
}

/// One branding field on the OAuth channel `id`. Returns what was sent (text) or the URL the banner upload reported.
pub(crate) fn brand_update_field_with(api: &dyn BrandingHttp, id: &str, field: &str, value: &Value, banner: &Path) -> Result<Value> {
    match field {
        "description" | "keywords" => {
            let text = value.as_str().context("branding text missing")?;
            let limit = if field == "description" { 1000 } else { 500 };
            if text.chars().count() > limit {
                bail!("{field} exceeds YouTube's limit");
            }
            let (now, current) = api.branding()?;
            if now != id {
                bail!("OAuth channel changed; branding write refused");
            }
            let b = if field == "description" { text_branding(&current, Some(text), None) } else { text_branding(&current, None, Some(text)) };
            api.put_branding(id, &b)?;
            Ok(value.clone())
        }
        "banner" => {
            if !banner.is_file() {
                bail!("saved banner image unavailable; restore manually in Studio");
            }
            let bytes = fs::read(banner)?;
            let mime = banner_mime(&bytes)?;
            let (now, _) = api.branding()?;
            if now != id {
                bail!("OAuth channel changed; branding write refused");
            }
            Ok(json!(api.insert_banner(&bytes, mime)?))
        }
        _ => bail!("unsupported API branding field"),
    }
}

/// The calls a branding write makes. A trait so their order and checks are tested without HTTP.
pub(crate) trait BrandingHttp {
    /// The OAuth channel's id and its current brandingSettings.
    fn branding(&self) -> Result<(String, Value)>;
    /// channels.update with part=brandingSettings.
    fn put_branding(&self, id: &str, branding: &Value) -> Result<()>;
    /// channelBanners.insert for the signed-in user's own channel; returns the URL it reports.
    fn insert_banner(&self, bytes: &[u8], mime: &str) -> Result<String>;
}

/// No `channelId`: that parameter is only for a delegate acting for another channel.
const BANNER_INSERT: &str = "https://www.googleapis.com/upload/youtube/v3/channelBanners/insert?uploadType=media";

struct Live<'a>(&'a Settings);
impl BrandingHttp for Live<'_> {
    fn branding(&self) -> Result<(String, Value)> {
        let v = get(self.0, "channels", &[("part", "brandingSettings"), ("mine", "true")])?;
        let c = &v["items"][0];
        let id = c["id"].as_str().context("this Google account has no YouTube channel")?;
        Ok((id.to_string(), c["brandingSettings"].clone()))
    }
    fn put_branding(&self, id: &str, branding: &Value) -> Result<()> {
        send(self.0, "PUT", &format!("{API}/channels?part=brandingSettings"), &json!({"id": id, "brandingSettings": branding}))?;
        Ok(())
    }
    fn insert_banner(&self, bytes: &[u8], mime: &str) -> Result<String> {
        debit("writes", 50)?;
        let r: Value = ureq::post(BANNER_INSERT)
            .timeout(API_TIMEOUT)
            .set("Authorization", &format!("Bearer {}", access_token(self.0)?))
            .set("Content-Type", mime)
            .send_bytes(bytes)
            .map_err(http_err)
            .inspect_err(note_quota_error)?
            .into_json()?;
        Ok(r["url"].as_str().unwrap_or("").to_string())
    }
}

/// The current brandingSettings with new text, minus `image` (the banner only changes through channelBanners.insert).
fn text_branding(current: &Value, description: Option<&str>, keywords: Option<&str>) -> Value {
    // brandingSettings is replaced as a whole on update, so start from the current one.
    let mut b = if current.is_object() { current.clone() } else { json!({}) };
    if let Some(o) = b.as_object_mut() {
        o.remove("image");
    }
    if !b["channel"].is_object() {
        b["channel"] = json!({});
    }
    if let Some(d) = description {
        b["channel"]["description"] = d.into();
    }
    if let Some(k) = keywords {
        b["channel"]["keywords"] = k.into();
    }
    b
}

/// The upload type from the picture's own bytes. YouTube takes JPEG or PNG banners up to 6 MiB.
pub(crate) fn banner_mime(bytes: &[u8]) -> Result<&'static str> {
    if bytes.len() > 6 * 1024 * 1024 {
        bail!("the banner is larger than YouTube's 6 MB limit");
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Ok("image/jpeg")
    } else {
        bail!("the banner must be a JPEG or PNG picture")
    }
}

#[cfg(test)]
mod branding_tests {
    use super::*;
    use std::cell::RefCell;

    /// Mocked YouTube: insert reports one URL, the channel then reads back another (as the real API does).
    struct Mock {
        id: &'static str,
        calls: RefCell<Vec<String>>,
        puts: RefCell<Vec<Value>>,
        banner: RefCell<String>,
        sticks: bool,
        fail_insert: bool,
    }
    fn mock() -> Mock {
        Mock { id: "UC_me", calls: RefCell::new(vec![]), puts: RefCell::new(vec![]), banner: RefCell::new("https://yt3.googleusercontent.com/old".into()), sticks: true, fail_insert: false }
    }
    impl BrandingHttp for Mock {
        fn branding(&self) -> Result<(String, Value)> {
            self.calls.borrow_mut().push("get".into());
            Ok((self.id.into(), json!({"channel": {"description": "old", "keywords": "old", "unsubscribedTrailer": "keep"}, "image": {"bannerExternalUrl": self.banner.borrow().clone()}})))
        }
        fn put_branding(&self, id: &str, b: &Value) -> Result<()> {
            self.calls.borrow_mut().push(format!("put {id}"));
            self.puts.borrow_mut().push(b.clone());
            Ok(())
        }
        fn insert_banner(&self, _: &[u8], mime: &str) -> Result<String> {
            self.calls.borrow_mut().push(format!("insert {mime}"));
            if self.fail_insert {
                bail!("HTTP 400: mock refusal");
            }
            if self.sticks {
                *self.banner.borrow_mut() = "https://yt3.googleusercontent.com/read-back-new".into();
            }
            Ok("https://yt3.googleusercontent.com/insert-returned".into())
        }
    }
    fn png_file(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("aiyt-banner-{name}-{}.png", std::process::id()));
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend(2560u32.to_be_bytes());
        b.extend(1440u32.to_be_bytes());
        fs::write(&p, b).unwrap();
        p
    }

    #[test]
    fn legacy_rebrand_writes_text_first_without_image_then_inserts() {
        let api = mock();
        let file = png_file("order");
        let warnings = apply_branding_with(&api, "new about", "a b", Some(&file)).unwrap();
        assert_eq!(*api.calls.borrow(), ["get", "put UC_me", "insert image/png", "get"]);
        let put = &api.puts.borrow()[0];
        assert!(put.get("image").is_none(), "the text update must not carry brandingSettings.image");
        assert_eq!(put["channel"]["description"], "new about");
        assert_eq!(put["channel"]["keywords"], "a b");
        assert_eq!(put["channel"]["unsubscribedTrailer"], "keep");
        // Insert and read-back URLs differ; a changed banner is enough.
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn legacy_unchanged_banner_is_a_warning_and_never_reverted() {
        let mut api = mock();
        api.sticks = false;
        let warnings = apply_branding_with(&api, "new", "k", Some(&png_file("stale"))).unwrap();
        assert_eq!(warnings.len(), 1);
        assert_eq!(api.calls.borrow().iter().filter(|c| c.starts_with("insert")).count(), 1);
        assert_eq!(api.puts.borrow().len(), 1);
    }

    #[test]
    fn legacy_failed_banner_upload_errors_after_text_is_saved() {
        let mut api = mock();
        api.fail_insert = true;
        let e = apply_branding_with(&api, "new", "k", Some(&png_file("fail"))).unwrap_err();
        assert!(format!("{e:#}").contains("description and keywords were saved"));
        assert_eq!(api.puts.borrow().len(), 1);
    }

    #[test]
    fn unsupported_banner_stops_before_any_write() {
        let api = mock();
        let p = std::env::temp_dir().join(format!("aiyt-banner-webp-{}.webp", std::process::id()));
        fs::write(&p, b"RIFF0000WEBPVP8 ").unwrap();
        assert!(apply_branding_with(&api, "new", "k", Some(&p)).is_err());
        assert!(api.calls.borrow().is_empty());
    }

    #[test]
    fn banner_insert_is_for_own_channel_and_typed_from_bytes() {
        assert!(!BANNER_INSERT.contains("channelId"));
        assert_eq!(banner_mime(b"\x89PNG\r\n\x1a\n....").unwrap(), "image/png");
        assert_eq!(banner_mime(&[0xff, 0xd8, 0xff, 0xe0]).unwrap(), "image/jpeg");
        assert!(banner_mime(b"GIF89a").is_err());
        let mut big = vec![0xff, 0xd8, 0xff];
        big.resize(6 * 1024 * 1024 + 1, 0);
        assert!(banner_mime(&big).is_err());
    }

    #[test]
    fn field_update_drops_image_and_checks_the_oauth_channel() {
        let api = mock();
        assert_eq!(brand_update_field_with(&api, "UC_me", "keywords", &json!("x y"), Path::new("")).unwrap(), json!("x y"));
        let put = &api.puts.borrow()[0];
        assert!(put.get("image").is_none());
        assert_eq!(put["channel"]["keywords"], "x y");
        assert_eq!(put["channel"]["description"], "old");
        assert!(brand_update_field_with(&api, "UC_other", "description", &json!("x"), Path::new("")).is_err());
        assert!(brand_update_field_with(&api, "UC_other", "banner", &json!(null), &png_file("other")).is_err());
        assert_eq!(api.puts.borrow().len(), 1);
        assert!(!api.calls.borrow().iter().any(|c| c.starts_with("insert")));
        let url = brand_update_field_with(&api, "UC_me", "banner", &json!(null), &png_file("field")).unwrap();
        assert_eq!(url, "https://yt3.googleusercontent.com/insert-returned");
    }
}
