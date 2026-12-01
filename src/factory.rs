//! Video Factory: where the video clips of a short come from, what Google Flow costs, and bringing finished Flow clips in
//! from the Downloads folder. Flow has no API for a Google AI plan and nothing in Google's terms permits driving its page,
//! so the person presses Generate there; this app does everything before and after.

use crate::settings::{config_dir, write_atomic};
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------- models ----------

/// From Google's help pages (support.google.com/flow/answer/16526234 and 16352836), read on 2026-12-01. Flow offers no list
/// an app may read, so this can be replaced without an update by `flow_models.json` in the settings folder.
fn built_in_models() -> Value {
    json!([
        {"id": "veo-3.1-lite", "name": "Veo 3.1 Lite (720p)", "per_clip_8s": 10, "use": "best value: sharp enough for every clip"},
        {"id": "omni-1.2-360", "name": "Omni Flash 1.2 (360p, free 1080p upscale)", "per_clip_8s": 8, "use": "cheapest: upscale each clip in Flow before downloading"},
        {"id": "omni-1.2-720", "name": "Omni Flash 1.2 (720p)", "per_clip_8s": 24, "use": "for a shot that needs more detail or movement"},
        {"id": "veo-3.1-fast", "name": "Veo 3.1 Fast", "per_clip_8s": 20, "use": "", "retired": "2026-12-05"},
        {"id": "veo-3.1-quality", "name": "Veo 3.1 Quality", "per_clip_8s": 100, "use": "", "retired": "2026-12-05"}
    ])
}

/// Models on offer today (retired ones are left out).
pub fn models(now: u64) -> Vec<Value> {
    let own: Option<Value> = fs::read_to_string(config_dir().join("flow_models.json")).ok().and_then(|x| serde_json::from_str(&x).ok()).filter(|v: &Value| v.is_array());
    let today = crate::youtube::to_rfc3339(now)[..10].to_string();
    let ok = |m: &Value| m["id"].is_string() && m["name"].is_string() && m["per_clip_8s"].as_u64().is_some_and(|c| c <= 1000);
    own.unwrap_or_else(built_in_models).as_array().into_iter().flatten().filter(|m| ok(m) && m["retired"].as_str().is_none_or(|r| r > today.as_str())).cloned().collect()
}

pub fn estimate(model: &str, clips: u64, now: u64) -> Result<u64> {
    let m = models(now).into_iter().find(|m| m["id"] == model).context("that model is not available any more; choose another")?;
    Ok(m["per_clip_8s"].as_u64().unwrap_or(0) * clips)
}

// ---------- credits ----------

fn credit_path() -> PathBuf {
    config_dir().join("flow_credits.json")
}

/// {limits: {daily, monthly, batch}, verified: {credits, t}, log: [{t, job, kind, credits, model}]}; a limit of 0 = no limit.
fn load() -> Result<Value> {
    let path = credit_path();
    let v = match fs::read_to_string(&path) {
        // A damaged record must not look like "nothing spent yet".
        Ok(x) => serde_json::from_str(&x).with_context(|| format!("the credit record is damaged: {}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({"limits": {"daily": 50, "monthly": 1000, "batch": 100}, "log": []})),
        Err(e) => return Err(e.into()),
    };
    if !sound(&v) {
        bail!("the credit record is damaged: {}", path.display());
    }
    Ok(v)
}

fn sound(v: &Value) -> bool {
    let entry = |e: &Value| e["t"].is_u64() && e["job"].is_string() && e["credits"].is_u64() && ["reserved", "spent", "released"].contains(&e["kind"].as_str().unwrap_or(""));
    ["daily", "monthly", "batch"].iter().all(|k| v["limits"][*k].is_u64()) && v["log"].as_array().is_some_and(|a| a.iter().all(entry))
        && (v["verified"].is_null() || v["verified"]["credits"].is_u64() && v["verified"]["t"].is_u64())
}

fn save(v: &Value) -> Result<()> {
    write_atomic(&credit_path(), &serde_json::to_string(v)?)
}

/// Credits still reserved for each job: what was approved, less what was spent or given back.
fn open(log: &[Value], job: &str) -> u64 {
    let sum = |kinds: &[&str]| log.iter().filter(|e| e["job"] == job && kinds.contains(&e["kind"].as_str().unwrap_or(""))).filter_map(|e| e["credits"].as_u64()).sum::<u64>();
    sum(&["reserved"]).saturating_sub(sum(&["spent", "released"]))
}

/// Spent since `from` plus everything still reserved.
fn committed(log: &[Value], from: u64) -> u64 {
    let spent: u64 = log.iter().filter(|e| e["kind"] == "spent" && e["t"].as_u64().unwrap_or(0) >= from).filter_map(|e| e["credits"].as_u64()).sum();
    let mut jobs: Vec<&str> = log.iter().filter(|e| e["kind"] == "reserved").filter_map(|e| e["job"].as_str()).collect();
    jobs.sort();
    jobs.dedup();
    spent + jobs.into_iter().map(|j| open(log, j)).sum::<u64>()
}

fn starts(now: u64, tz_offset_min: i64) -> (u64, u64) {
    let local = now as i64 - tz_offset_min * 60;
    let day = local.div_euclid(86400) * 86400 + tz_offset_min * 60;
    (day.max(0) as u64, now.saturating_sub(30 * 86400))
}

/// What is known about the credits. `verified` is what you read off Flow yourself; the rest is this app's own count.
pub fn credits(now: u64, tz_offset_min: i64) -> Result<Value> {
    let mut v = load()?;
    free_gone(&mut v, now, &job_exists);
    let log = v["log"].as_array().cloned().unwrap_or_default();
    let (day, month) = starts(now, tz_offset_min);
    let verified = v["verified"]["credits"].as_u64().map(|c| {
        let since = v["verified"]["t"].as_u64().unwrap_or(0);
        json!({"credits": c, "t": since, "estimated_now": c.saturating_sub(committed(&log, since))})
    });
    let skip = log.len().saturating_sub(30);
    Ok(json!({"limits": v["limits"], "verified": verified, "today": committed(&log, day), "month": committed(&log, month), "log": log[skip..].iter().rev().collect::<Vec<_>>()}))
}

pub fn set_limits(daily: u64, monthly: u64, batch: u64) -> Result<()> {
    let _l = lock();
    let mut v = load()?;
    v["limits"] = json!({"daily": daily.min(100_000), "monthly": monthly.min(1_000_000), "batch": batch.min(100_000)});
    save(&v)
}

pub fn set_verified(credits: u64, now: u64) -> Result<()> {
    let _l = lock();
    let mut v = load()?;
    v["verified"] = json!({"credits": credits.min(1_000_000), "t": now});
    save(&v)
}

fn within(v: &Value, cost: u64, now: u64, tz_offset_min: i64) -> Result<()> {
    let log = v["log"].as_array().cloned().unwrap_or_default();
    let (day, month) = starts(now, tz_offset_min);
    for (k, used, words) in [("batch", 0, "one batch"), ("daily", committed(&log, day), "today"), ("monthly", committed(&log, month), "the last 30 days")] {
        let limit = v["limits"][k].as_u64().unwrap_or(0);
        if limit > 0 && used + cost > limit {
            bail!("{cost} credits would go over your limit for {words} ({used} of {limit} used). Change the limit or choose a shorter short");
        }
    }
    let since = v["verified"]["t"].as_u64().unwrap_or(0);
    if let Some(c) = v["verified"]["credits"].as_u64().filter(|_| now.saturating_sub(since) < 86400) {
        if committed(&log, since) + cost > c {
            bail!("the balance you entered does not cover {cost} more credits. Check it in Flow and enter it again");
        }
    }
    Ok(())
}

fn push(v: &mut Value, now: u64, job: &str, kind: &str, credits: u64, model: &str, sha: &str) {
    if let Some(a) = v["log"].as_array_mut() {
        a.push(json!({"t": now, "job": job, "kind": kind, "credits": credits, "model": model, "sha": sha}));
    }
}

/// What was set aside for a short that no longer exists is free again.
fn free_gone(v: &mut Value, now: u64, exists: &dyn Fn(&str) -> bool) {
    let log = v["log"].as_array().cloned().unwrap_or_default();
    let mut jobs: Vec<String> = log.iter().filter(|e| e["kind"] == "reserved").filter_map(|e| e["job"].as_str().map(String::from)).collect();
    jobs.sort();
    jobs.dedup();
    for j in jobs.iter().filter(|j| open(&log, j) > 0 && !exists(j)) {
        push(v, now, j, "released", open(&log, j), "", "");
    }
}

fn job_exists(job: &str) -> bool {
    crate::pipeline::job_dir(job).is_ok_and(|d| d.exists())
}

/// Your approval: the credits are set aside. Once per short.
pub fn reserve(job: &str, cost: u64, model: &str, now: u64, tz_offset_min: i64) -> Result<()> {
    let _l = lock();
    let mut v = load()?;
    free_gone(&mut v, now, &job_exists);
    if v["log"].as_array().is_some_and(|a| open(a, job) > 0) {
        bail!("already approved");
    }
    within(&v, cost, now, tz_offset_min)?;
    push(&mut v, now, job, "reserved", cost, model, "");
    save(&v)
}

/// A clip arrived: its credits were used, once per clip. A clip made again for the same place did cost credits again.
pub fn spend(job: &str, sha: &str, cost: u64, model: &str, now: u64) -> Result<()> {
    let _l = lock();
    let mut v = load()?;
    if cost == 0 || v["log"].as_array().is_some_and(|a| a.iter().any(|e| e["kind"] == "spent" && e["job"] == job && e["sha"] == sha)) {
        return Ok(());
    }
    push(&mut v, now, job, "spent", cost, model, sha);
    save(&v)
}

/// The short was deleted or made: what it did not use is free again.
pub fn release(job: &str, now: u64) -> Result<()> {
    let _l = lock();
    let mut v = load()?;
    let left = v["log"].as_array().map_or(0, |a| open(a, job));
    if left > 0 {
        push(&mut v, now, job, "released", left, "", "");
        save(&v)?;
    }
    Ok(())
}

// ---------- the same clip is never used twice ----------

fn imports_path() -> PathBuf {
    config_dir().join("flow_imports.json")
}

pub fn fingerprint(file: &Path) -> Result<String> {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    std::io::copy(&mut fs::File::open(file)?, &mut h)?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn imports() -> Result<Vec<Value>> {
    let list: Vec<Value> = match fs::read_to_string(imports_path()) {
        Ok(x) => serde_json::from_str(&x).with_context(|| format!("the record of used clips is damaged: {}", imports_path().display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e.into()),
    };
    // A deleted short gives its clips back.
    Ok(list.into_iter().filter(|e| e["job"].as_str().is_some_and(job_exists)).collect())
}

fn taken(list: &[Value], sha: &str, job: &str, n: usize) -> Result<()> {
    if let Some(e) = list.iter().find(|e| e["sha"] == sha && !(e["job"] == job && e["n"] == n)) {
        bail!("that clip is already clip {} of {}", e["n"], if e["job"] == job { "this short" } else { "another short" });
    }
    Ok(())
}

/// Refuses a clip that is already in another place.
pub fn check_free(sha: &str, job: &str, n: usize) -> Result<()> {
    taken(&imports()?, sha, job, n)
}

/// Records a clip as clip `n` of a short.
pub fn claim_clip(sha: &str, job: &str, n: usize) -> Result<()> {
    let _l = lock();
    let mut list = imports()?;
    if list.iter().any(|e| e["sha"] == sha && e["job"] == job && e["n"] == n) {
        return Ok(());
    }
    taken(&list, sha, job, n)?;
    list.retain(|e| !(e["job"] == job && e["n"] == n));
    list.push(json!({"sha": sha, "job": job, "n": n}));
    write_atomic(&imports_path(), &serde_json::to_string(&list)?)
}

pub fn known() -> Vec<String> {
    imports().unwrap_or_default().iter().filter_map(|e| e["sha"].as_str().map(String::from)).collect()
}

// ---------- the Downloads folder of the computer you are sitting at ----------

const MAX_BYTES: u64 = 400 << 20;
type Files = std::collections::BTreeMap<String, (u64, u128, String)>;
/// Files the last look offered (name -> (size, modified, fingerprint)): only these can be read, as they were then.
static OFFERED: Mutex<Files> = Mutex::new(Files::new());
/// The file being read: its name and bytes, checked against its fingerprint, so what is sent is what was offered.
static READING: Mutex<Option<(String, Vec<u8>)>> = Mutex::new(None);

fn downloads() -> Result<PathBuf> {
    let home = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).context("no home folder")?;
    Ok(fs::canonicalize(Path::new(&home).join("Downloads"))?)
}

fn modified(m: &fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// Finished videos that arrived in `dir` since `since`, oldest first.
pub(crate) fn scan_in(dir: &Path, since: u64, now: u64) -> Result<Vec<Value>> {
    let mut out: Vec<(u64, Value)> = vec![];
    let mut offered = OFFERED.lock().unwrap_or_else(|e| e.into_inner());
    let mut seen = Files::new();
    for e in fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(meta) = fs::symlink_metadata(e.path()) else { continue };
        let video = [".mp4", ".mov", ".webm"].iter().any(|x| name.to_lowercase().ends_with(x));
        let t = modified(&meta);
        // A file still being written is left for the next look.
        if !video || !meta.is_file() || meta.len() == 0 || meta.len() > MAX_BYTES || t < since || t + 3 > now {
            continue;
        }
        let exact = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        let sha = match offered.get(&name) {
            Some((len, at, sha)) if *len == meta.len() && *at == exact => sha.clone(),
            _ => {
                let mut head = [0u8; 12];
                if fs::File::open(e.path()).and_then(|mut f| f.read_exact(&mut head)).is_err() || !crate::flow::is_video(&head) {
                    continue;
                }
                let Ok(sha) = fingerprint(&e.path()) else { continue };
                sha
            }
        };
        out.push((t, json!({"name": name, "size": meta.len(), "t": t, "sha": sha})));
        seen.insert(name, (meta.len(), exact, sha));
    }
    out.sort_by_key(|x| x.0);
    out.truncate(50);
    seen.retain(|k, _| out.iter().any(|x| x.1["name"] == k.as_str()));
    *offered = seen;
    Ok(out.into_iter().map(|x| x.1).collect())
}

pub fn scan(since: u64, now: u64) -> Result<Vec<Value>> {
    scan_in(&downloads()?, since.max(now.saturating_sub(3 * 86400)), now)
}

/// One megabyte of a file a scan offered.
pub(crate) fn read_in(dir: &Path, name: &str, offset: u64) -> Result<String> {
    let mut reading = READING.lock().unwrap_or_else(|e| e.into_inner());
    if offset == 0 || reading.as_ref().is_none_or(|r| r.0 != name) {
        let (len, _, sha) = OFFERED.lock().unwrap_or_else(|e| e.into_inner()).get(name).cloned().context("that file was not offered")?;
        let mut bytes = vec![];
        fs::File::open(dir.join(name))?.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        use sha2::Digest;
        let now: String = sha2::Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        if bytes.len() as u64 != len || now != sha {
            bail!("that file changed; it will be offered again");
        }
        *reading = Some((name.into(), bytes));
    }
    let Some((_, bytes)) = reading.as_ref() else { bail!("that file was not offered") };
    let from = (offset as usize).min(bytes.len());
    let to = (from + (1 << 20)).min(bytes.len());
    let piece = B64.encode(&bytes[from..to]);
    if to == bytes.len() {
        *reading = None;
    }
    Ok(piece)
}

pub fn read(name: &str, offset: u64) -> Result<String> {
    read_in(&downloads()?, name, offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credits_are_set_aside_spent_and_given_back() {
        let mut v = json!({"limits": {"daily": 50, "monthly": 1000, "batch": 40}, "log": []});
        let now = 10 * 86400 + 3600;
        assert!(within(&v, 41, now, 0).is_err()); // over one batch
        assert!(within(&v, 40, now, 0).is_ok());
        push(&mut v, now, "a", "reserved", 30, "m", "");
        assert!(within(&v, 30, now, 0).is_err()); // 30 set aside + 30 > 50 today
        push(&mut v, now, "a", "spent", 10, "m", "s1");
        let log = |v: &Value| v["log"].as_array().unwrap().clone();
        assert_eq!((open(&log(&v), "a"), committed(&log(&v), 0)), (20, 30)); // spending does not count twice
        push(&mut v, now, "b", "reserved", 5, "m", "");
        free_gone(&mut v, now, &|j| j == "a"); // b was deleted
        assert_eq!(open(v["log"].as_array().unwrap(), "b"), 0);
        push(&mut v, now, "a", "released", 20, "", "");
        assert_eq!((open(&log(&v), "a"), committed(&log(&v), 0)), (0, 10));
        assert!(within(&v, 40, now, 0).is_ok());
        assert!(within(&v, 40, now + 86400, 0).is_ok()); // a new day
        assert!(sound(&v));
        for (k, bad) in [("log", json!(null)), ("log", json!([{"t": 1}])), ("limits", json!({})), ("verified", json!({"credits": -1, "t": 0}))] {
            let mut d = v.clone();
            d[k] = bad;
            assert!(!sound(&d), "{k}"); // damaged: blocks, never "nothing spent"
        }
        v["verified"] = json!({"credits": 25, "t": now + 10});
        assert!(within(&v, 30, now + 20, 0).is_err()); // your own balance is respected
    }

    #[test]
    fn retired_models_are_not_offered() {
        let list: Vec<Value> = built_in_models().as_array().unwrap().clone();
        let left = |day: &str| list.iter().filter(|m| m["retired"].as_str().is_none_or(|r| r > day)).count();
        assert_eq!((left("2026-12-01"), left("2026-12-05")), (5, 3));
    }

    #[test]
    fn only_finished_videos_are_offered_and_read() {
        let dir = std::env::temp_dir().join(format!("aiyt-dl-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let dir = fs::canonicalize(dir).unwrap();
        let mp4 = |x: u8| [&[0, 0, 0, 24][..], b"ftypmp42", &[x; 2000]].concat();
        fs::write(dir.join("flow a.mp4"), mp4(1)).unwrap();
        fs::write(dir.join("notes.txt"), "x").unwrap();
        fs::write(dir.join("fake.mp4"), "#EXTM3U\nfile:///etc/passwd").unwrap();
        fs::write(dir.join("half.mp4.crdownload"), mp4(2)).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hosts", dir.join("link.mp4")).unwrap();
        let now = crate::youtube::now_secs();
        assert!(scan_in(&dir, 0, now).unwrap().is_empty()); // written this second: maybe still arriving
        let found = scan_in(&dir, 0, now + 10).unwrap();
        assert_eq!(found.iter().map(|f| f["name"].as_str().unwrap()).collect::<Vec<_>>(), ["flow a.mp4"]);
        assert_eq!(B64.decode(read_in(&dir, "flow a.mp4", 0).unwrap()).unwrap(), mp4(1));
        for bad in ["notes.txt", "fake.mp4", "link.mp4", "../x.mp4", "/etc/passwd"] {
            assert!(read_in(&dir, bad, 0).is_err(), "{bad}");
        }
        fs::write(dir.join("flow a.mp4"), mp4(9)).unwrap(); // the same size, other contents
        assert!(read_in(&dir, "flow a.mp4", 0).is_err()); // not the file that was offered
        assert!(scan_in(&dir, now + 100, now + 200).unwrap().is_empty()); // from before
        fs::remove_dir_all(&dir).unwrap();
    }
}
