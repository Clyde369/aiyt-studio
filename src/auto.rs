//! Daily automation schedule maths and state. The actual work (find topics, make, upload) runs from main.rs.

use crate::settings::{write_atomic, AutoPlan};
use serde_json::{json, Value};
use std::fs;

/// (local calendar day number, local minutes since midnight) right now.
pub fn local_now(tz_offset_min: i64) -> (i64, i64) {
    let local = crate::youtube::now_secs() as i64 - tz_offset_min * 60;
    (local.div_euclid(86400), local.rem_euclid(86400) / 60)
}

/// "HH:MM" -> minutes since midnight.
pub fn hhmm(t: &str) -> Option<i64> {
    let (h, m) = t.trim().split_once(':')?;
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some(h * 60 + m)
}

/// Publish times for `n` shorts: the user's times in order; any extras go 2 hours after the last one.
pub fn slot_minutes(plan: &AutoPlan, n: usize) -> Vec<i64> {
    let mut t: Vec<i64> = plan.times.iter().filter_map(|x| hhmm(x)).collect();
    t.sort();
    if t.is_empty() {
        t.push(12 * 60);
    }
    while t.len() < n {
        let last = *t.last().unwrap();
        t.push((last + 120).min(23 * 60 + 59));
    }
    t.truncate(n);
    t
}

/// Local day + minute -> UTC RFC 3339 for YouTube's publishAt.
pub fn slot_rfc3339(day: i64, minute: i64, tz_offset_min: i64) -> String {
    crate::youtube::to_rfc3339((day * 86400 + minute * 60 + tz_offset_min * 60).max(0) as u64)
}

fn state() -> Value {
    fs::read_to_string(crate::settings::channel_dir().join("auto_state.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!({"last_day": -1, "history": []}))
}

/// Is today's batch due? (Plan on, within its days, not done today, past the "make at" time.)
pub fn due(plan: &AutoPlan) -> Option<i64> {
    if !plan.enabled || plan.per_day == 0 {
        return None;
    }
    let (day, minute) = local_now(plan.tz_offset_min);
    let in_range = day >= plan.start_day && day < plan.start_day + plan.days as i64;
    let done = state()["last_day"].as_i64() == Some(day);
    (in_range && !done && minute >= hhmm(&plan.make_at).unwrap_or(0)).then_some(day)
}

/// Mark a day as started before working on it, so a crash or restart never makes the same day twice.
pub fn started(day: i64) -> bool {
    state()["last_day"].as_i64() == Some(day)
}

pub fn mark_started(day: i64) {
    let mut st = state();
    st["last_day"] = day.into();
    let _ = write_atomic(&crate::settings::channel_dir().join("auto_state.json"), &st.to_string());
}

pub fn record(day: i64, made: usize, uploaded: usize, note: &str) {
    let mut st = state();
    let mut h = st["history"].as_array().cloned().unwrap_or_default();
    h.insert(0, json!({"day": day, "made": made, "uploaded": uploaded, "note": note, "at": crate::youtube::now_secs()}));
    h.truncate(60);
    st["history"] = h.into();
    let _ = write_atomic(&crate::settings::channel_dir().join("auto_state.json"), &st.to_string());
}

/// For the UI: where the plan stands.
pub fn status(plan: &AutoPlan) -> Value {
    let (day, _) = local_now(plan.tz_offset_min);
    let st = state();
    json!({
        "today": day, "day_of_plan": day - plan.start_day + 1, "days_left": (plan.start_day + plan.days as i64 - day).max(0),
        "done_today": st["last_day"].as_i64() == Some(day), "history": st["history"]
    })
}

// ---------- full autopilot ----------

/// Work hours "02:00-07:00, 20:00-00:00" -> minute ranges ("24:00" = midnight). None if any part is not a range.
pub fn parse_hours(hours: &str) -> Option<Vec<(i64, i64)>> {
    hours
        .split(',')
        .filter(|r| !r.trim().is_empty())
        .map(|r| {
            let (a, b) = r.split_once('-')?;
            Some((hhmm(a)?, if b.trim() == "24:00" { 0 } else { hhmm(b)? }))
        })
        .collect()
}

/// Is local `minute` inside the hours? A range ending at or before its start runs past midnight.
pub fn in_hours(hours: &str, minute: i64) -> bool {
    parse_hours(hours).unwrap_or_default().iter().any(|&(a, b)| if a < b { a <= minute && minute < b } else { minute >= a || minute < b })
}

/// The posting window "07:00-22:00" as minutes, if it is one range within a day.
pub fn post_window(post_hours: &str) -> Option<(i64, i64)> {
    match parse_hours(post_hours)?.as_slice() {
        [(a, b)] if a < b => Some((*a, *b)),
        _ => None,
    }
}

/// Outside the autopilot's making hours: only light work (uploads, check-ins, comments); no AI research or making.
pub fn quiet(ap: &crate::settings::Autopilot) -> bool {
    ap.enabled && !in_hours(&ap.hours, local_now(ap.tz_offset_min).1)
}

/// The first posting time (Unix seconds) after `after`: `per_day` a day, spread evenly over the posting window.
pub fn next_post(per_day: u32, after: u64, tz_offset_min: i64, post_hours: &str) -> u64 {
    let n = per_day.max(1) as i64;
    let (a, b) = post_window(post_hours).unwrap_or((7 * 60, 22 * 60));
    let minutes: Vec<i64> = if n == 1 { vec![(a + b) / 2] } else { (0..n).map(|i| a + i * (b - a) / (n - 1)).collect() };
    let day = (after as i64 - tz_offset_min * 60).div_euclid(86400);
    (day..day + 2).flat_map(|d| minutes.iter().map(move |m| d * 86400 + m * 60 + tz_offset_min * 60)).find(|&t| t > after as i64).unwrap_or(after as i64 + 3600) as u64
}

fn pilot_path() -> std::path::PathBuf {
    crate::settings::channel_dir().join("autopilot.json")
}

/// This channel's autopilot state: {"todo": [job ids not on YouTube yet], "tries": {id: failed uploads}, "fails":
/// {"day", "n"}, "paused_day", "last"}.
pub fn pilot() -> Value {
    fs::read_to_string(pilot_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!({"todo": []}))
}

pub fn save_pilot(v: &Value) {
    let _ = write_atomic(&pilot_path(), &v.to_string());
}

/// Three failed turns in a local day pause the autopilot for this channel until tomorrow (never loops on a broken AI).
pub fn pilot_failed(tz_offset_min: i64) {
    let (day, _) = local_now(tz_offset_min);
    let mut v = pilot();
    let n = if v["fails"]["day"].as_i64() == Some(day) { v["fails"]["n"].as_u64().unwrap_or(0) + 1 } else { 1 };
    v["fails"] = json!({"day": day, "n": n});
    if n >= 3 {
        v["paused_day"] = day.into();
    }
    save_pilot(&v);
}

/// The PC's autopilot plan for the pinned channel, as a screen last copied it: {on, target, making_hours, posting_hours,
/// running, auto_publish, story, tz_offset_min, at}. A screen whose PC is off automates only by this, never by its own
/// (stale) settings.
pub fn pc_plan() -> Option<Value> {
    fs::read_to_string(crate::settings::channel_dir().join("pc_plan.json")).ok().and_then(|x| serde_json::from_str(&x).ok()).filter(plan_ok)
}

/// Keeps the PC's plan for the pinned channel. Only a complete, valid plan replaces the copy here.
pub fn keep_pc_plan(v: &Value) -> anyhow::Result<bool> {
    keep_plan_at(&crate::settings::channel_dir().join("pc_plan.json"), v)
}

static PLAN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn keep_plan_at(path: &std::path::Path, v: &Value) -> anyhow::Result<bool> {
    if !plan_ok(v) {
        return Ok(false);
    }
    let keys = ["on", "target", "making_hours", "posting_hours", "running", "auto_publish", "story", "tz_offset_min", "faceless"];
    let mut plan = json!({});
    for k in keys {
        plan[k] = v[k].clone();
    }
    let _l = PLAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let here: Option<Value> = fs::read_to_string(path).ok().and_then(|x| serde_json::from_str(&x).ok());
    if here.as_ref().is_some_and(|h| keys.iter().all(|k| h[*k] == plan[*k])) {
        return Ok(false);
    }
    plan["at"] = crate::youtube::now_secs().into();
    write_atomic(path, &plan.to_string())?;
    Ok(true)
}

fn plan_ok(v: &Value) -> bool {
    let flags = ["on", "running", "auto_publish", "story"].iter().all(|k| v[*k].is_boolean());
    flags
        && v["target"].as_u64().is_some_and(|n| n <= 20)
        && parse_hours(v["making_hours"].as_str().unwrap_or("")).is_some_and(|h| !h.is_empty())
        && post_window(v["posting_hours"].as_str().unwrap_or("")).is_some()
        && v["tz_offset_min"].as_i64().is_some_and(|t| (-840..=840).contains(&t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_pc_plan_is_kept() {
        let dir = std::env::temp_dir().join(format!("aiyt-plan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let p = dir.join("pc_plan.json");
        let good = json!({"on": true, "target": 4, "making_hours": "02:00-07:00, 20:00-00:00", "posting_hours": "07:00-22:00", "running": true,
            "auto_publish": true, "story": false, "tz_offset_min": -120, "mix": "ignored"});
        assert!(keep_plan_at(&p, &good).unwrap());
        assert!(!keep_plan_at(&p, &good).unwrap(), "unchanged: not written again");
        for bad in [json!(null), json!({}), json!({"on": true}), { let mut b = good.clone(); b["making_hours"] = "soon".into(); b }, { let mut b = good.clone(); b["target"] = 99.into(); b }] {
            assert!(!keep_plan_at(&p, &bad).unwrap(), "{bad}");
        }
        let kept: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
        assert!(plan_ok(&kept) && kept["target"] == 4 && kept["mix"].is_null() && kept["at"].is_u64());
        let mut off = good.clone();
        off["on"] = false.into();
        assert!(keep_plan_at(&p, &off).unwrap(), "a real change replaces it");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn autopilot_hours_and_posts() {
        let h = "02:00-07:00, 20:00-00:00";
        assert!(in_hours(h, 2 * 60) && in_hours(h, 6 * 60 + 59) && in_hours(h, 20 * 60) && in_hours(h, 23 * 60 + 59));
        assert!(!in_hours(h, 7 * 60) && !in_hours(h, 12 * 60) && !in_hours(h, 19 * 60 + 59) && !in_hours(h, 0) && !in_hours(h, 60));
        assert!(in_hours("22:00-03:00", 60) && !in_hours("22:00-03:00", 4 * 60)); // past midnight
        assert!(in_hours("20:00-24:00", 23 * 60) && !in_hours("", 600));
        assert_eq!(parse_hours("2am-7am"), None);
        // SAST: 10 a day from 07:00 to 22:00 local = every 100 minutes; 2026-11-27 is day 20784.
        let day = 1_795_795_200i64 / 86400;
        let at = |m: i64| (day * 86400 + m * 60 - 120 * 60) as u64;
        let p = "07:00-22:00";
        assert_eq!(next_post(10, at(3 * 60), -120, p), at(7 * 60));
        assert_eq!(next_post(10, at(7 * 60), -120, p), at(8 * 60 + 40));
        assert_eq!(next_post(10, at(22 * 60), -120, p), at(24 * 60 + 7 * 60)); // tomorrow 07:00
        assert_eq!(next_post(1, at(0), -120, p), at(14 * 60 + 30)); // one a day: the middle of the window
        assert_eq!(next_post(3, at(0), -120, "08:00-20:00"), at(8 * 60)); // 08:00, 14:00, 20:00
        assert_eq!(next_post(3, at(8 * 60), -120, "08:00-20:00"), at(14 * 60));
        assert_eq!((post_window("07:00-22:00"), post_window("22:00-02:00"), post_window("07:00-09:00, 18:00-20:00")), (Some((420, 1320)), None, None));
    }

    #[test]
    fn schedule_maths() {
        assert_eq!(hhmm("06:30"), Some(390));
        assert_eq!(hhmm("24:00"), None);
        let plan = AutoPlan { times: vec!["18:00".into(), "09:00".into()], ..Default::default() };
        assert_eq!(slot_minutes(&plan, 3), vec![540, 1080, 1200]); // sorted, extra 2 h after the last
        assert_eq!(slot_minutes(&plan, 1), vec![540]);
        // SAST (UTC+2, offset -120): local 2026-11-27 12:00 = 10:00 UTC
        let day = 1_795_795_200 / 86400; // 2026-11-27
        assert_eq!(slot_rfc3339(day, 12 * 60, -120), "2026-11-27T10:00:00Z");
    }
}
