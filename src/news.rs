//! News: what is happening on every channel. Events (a video taking off, a burst of comments, a milestone) are found by
//! `growth::check` and kept in news.json; what the app itself did (made, uploaded, held, failed) is read from the jobs.

use crate::settings::{self, write_atomic};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::sync::{Mutex, MutexGuard};

const KEEP: usize = 300;
static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn list() -> Vec<Value> {
    std::fs::read_to_string(settings::config_dir().join("news.json")).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_default()
}

fn save(list: &[Value]) -> Result<()> {
    write_atomic(&settings::config_dir().join("news.json"), &serde_json::to_string(list)?)
}

/// Adds new events, newest first. An event whose `key` is already there is dropped, unless it has `again` (seconds) and
/// the latest one is at least that old. Returns the ones added.
fn merge(list: &mut Vec<Value>, found: Vec<Value>, now: u64) -> Vec<Value> {
    let mut added: Vec<Value> = vec![];
    for mut e in found {
        let again = e["again"].as_u64().unwrap_or(u64::MAX);
        if list.iter().any(|x| x["key"] == e["key"] && now.saturating_sub(x["t"].as_u64().unwrap_or(0)) < again) {
            continue;
        }
        e["t"] = now.into();
        e["id"] = format!("{now:x}-{:x}", list.iter().filter(|x| x["t"] == now).count()).into();
        e["status"] = "new".into();
        list.insert(0, e.clone());
        added.push(e);
    }
    list.truncate(KEEP);
    added
}

pub fn add(found: Vec<Value>) -> Result<Vec<Value>> {
    if found.is_empty() {
        return Ok(vec![]);
    }
    let _lock = lock();
    let mut all = list();
    let added = merge(&mut all, found, crate::youtube::now_secs());
    save(&all)?;
    Ok(added)
}

pub fn get(id: &str) -> Result<Value> {
    list().into_iter().find(|e| e["id"] == id).context("that news item is gone")
}

/// Changes one event's status, but only if it still is `from`: two presses can never both start the same video.
pub fn set_status(id: &str, from: &str, to: &str) -> Result<bool> {
    let _lock = lock();
    let mut all = list();
    let Some(e) = all.iter_mut().find(|e| e["id"] == id && e["status"] == from) else { return Ok(false) };
    e["status"] = to.into();
    save(&all)?;
    Ok(true)
}

/// Everything up to this time has been seen.
pub fn seen(until: u64) -> Result<()> {
    let _lock = lock();
    let mut all = list();
    let new = |e: &Value| e["seen"] != true && e["t"].as_u64().unwrap_or(0) <= until;
    if all.iter().any(new) {
        all.iter_mut().filter(|e| new(e)).for_each(|e| e["seen"] = true.into());
        save(&all)?;
    }
    Ok(())
}

/// A start of the app: nothing is being made from the news any more (it was closed half-way), so it can be tried again.
pub fn unstick() {
    let _lock = lock();
    let mut all = list();
    if all.iter().any(|e| e["status"] == "making") {
        all.iter_mut().filter(|e| e["status"] == "making").for_each(|e| e["status"] = "new".into());
        let _ = save(&all);
    }
}

/// What the app did in the last three days, newest first: one line per short, for every channel.
pub fn activity(jobs: &[Value], now: u64) -> Vec<Value> {
    let mut out: Vec<Value> = jobs
        .iter()
        .filter_map(|j| {
            let text = |k: &str| j[k].as_str().unwrap_or("");
            let num = |k: &str| j[k].as_u64().unwrap_or(0);
            let short = |x: &str| x.chars().take(200).collect::<String>();
            let live = crate::youtube::parse_rfc3339(text("publish_at")).filter(|t| *t <= now);
            let (t, kind, note) = match text("status") {
                "scheduled" if live.is_none() => (num("uploaded_at"), "scheduled", text("publish_at").to_string()),
                "scheduled" => (live.unwrap_or(0), "live", String::new()),
                "uploaded" => (live.unwrap_or(0).max(num("uploaded_at")), if text("privacy") == "public" { "live" } else { "uploaded" }, String::new()),
                "generating" => (now, "making", text("stage").to_string()),
                "failed" => (num("created"), "failed", short(text("error"))),
                "draft" if j["pending_upload"] == true => (num("created"), "waiting", short(text("error"))),
                "draft" => (num("created"), if held(j) { "held" } else { "ready" }, j["quality"]["total"].as_u64().map(|q| format!("scored {q} of 100")).unwrap_or_default()),
                _ => return None,
            };
            (now.saturating_sub(t) < 3 * 86400).then(|| json!({"t": t, "kind": kind, "note": note, "title": j["title"], "channel": j["channel_id"], "id": j["id"], "video_id": j["video_id"]}))
        })
        .collect();
    out.sort_by_key(|x| std::cmp::Reverse(x["t"].as_u64().unwrap_or(0)));
    out.truncate(60);
    out
}

/// Not posted by itself: a pre-flight blocker, or it scored under the minimum.
pub fn held(script: &Value) -> bool {
    crate::director::has_blocker(script) || script["quality"]["total"].as_u64().is_some_and(|q| q < crate::director::MIN_QUALITY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_news_is_told_once() {
        let mut list = vec![];
        let ev = |k: &str, again: Option<u64>| json!({"key": k, "again": again});
        assert_eq!(merge(&mut list, vec![ev("a", Some(100)), ev("b", None)], 1000).len(), 2);
        assert_ne!(list[0]["id"], list[1]["id"]);
        assert!(merge(&mut list, vec![ev("a", Some(100)), ev("b", None)], 1050).is_empty());
        assert_eq!(merge(&mut list, vec![ev("a", Some(100)), ev("b", None)], 1100).len(), 1); // a is still going; b never again
        assert_eq!(list[0]["key"], "a");
    }

    #[test]
    fn activity_says_what_each_short_is_doing() {
        let now = 1_000_000;
        let jobs = [
            json!({"status": "draft", "created": now - 10, "quality": {"total": 72}}),
            json!({"status": "draft", "created": now - 20, "quality": {"total": 91}}),
            json!({"status": "scheduled", "uploaded_at": now - 30, "publish_at": "2099-01-01T00:00:00Z"}),
            json!({"status": "failed", "created": now - 40, "error": "x"}),
            json!({"status": "uploaded", "uploaded_at": 1, "privacy": "public"}),
            json!({"status": "flow", "created": now}),
        ];
        let kinds: Vec<String> = activity(&jobs, now).iter().map(|x| x["kind"].as_str().unwrap().to_string()).collect();
        assert_eq!(kinds, ["held", "ready", "scheduled", "failed"]);
    }
}
