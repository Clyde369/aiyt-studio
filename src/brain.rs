//! The autopilot's brain for one channel. Every short it makes is a "hit" (the proven formula), a "variant" (that
//! formula with exactly one thing changed, to see if it does better) or a "test" (a new idea). Once results are in it
//! scores each kind against the channel's normal, keeps changes that win, drops ones that lose, shifts the mix towards
//! what works, and writes down what it noticed and plans. All of it lives in the channel's brain.json.

use crate::settings::{channel_dir, write_atomic, Settings};
use crate::{auto, director, formula, llm, pipeline, youtube};
use anyhow::Result;
use serde_json::{json, Value};
use std::sync::{Mutex, MutexGuard};

pub const ARMS: [&str; 3] = ["hit", "variant", "test"];
const KEEP_JOURNAL: usize = 200;
const KEEP_EXPERIMENTS: usize = 300;
/// Results per kind before the mix moves, and per change before it is kept or dropped.
const ENOUGH: usize = 3;

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn fresh() -> Value {
    json!({"mix": {"hit": 60, "variant": 30, "test": 10}, "locked": false, "experiments": [], "journal": [], "adopted": [], "dropped": []})
}

pub fn load() -> Value {
    let mut v: Value = std::fs::read_to_string(channel_dir().join("brain.json")).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_else(fresh);
    for (k, d) in fresh().as_object().into_iter().flatten() {
        if v[k].is_null() {
            v[k] = d.clone();
        }
    }
    v
}

fn update<T>(f: impl FnOnce(&mut Value) -> T) -> Result<T> {
    let _l = lock();
    let mut v = load();
    let r = f(&mut v);
    write_atomic(&channel_dir().join("brain.json"), &v.to_string())?;
    Ok(r)
}

fn push(v: &mut Value, kind: &str, text: &str) {
    if let Some(a) = v["journal"].as_array_mut() {
        a.push(json!({"t": youtube::now_secs(), "kind": kind, "text": text}));
        let skip = a.len().saturating_sub(KEEP_JOURNAL);
        a.drain(..skip);
    }
}

/// The formula as script instructions, with every change this channel's results proved (`v` is the brain).
pub fn proven_brief(f: &Value, v: &Value) -> String {
    let adopted: Vec<String> = v["adopted"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
    format!("{}{}", formula::brief(f), if adopted.is_empty() { String::new() } else { format!("\nAlso proven on this channel: {}", adopted.join("; ")) })
}

/// The PC's lessons (what it adopted and dropped) for the pinned channel, kept on this screen so shorts it makes while
/// the PC is off follow them too. Nothing else in the brain changes, and an answer without them changes nothing.
pub fn keep_lessons(pc: &Value) -> Result<bool> {
    if !take_lessons(&mut load(), pc) {
        return Ok(false);
    }
    update(|v| take_lessons(v, pc))
}

/// An empty list from the PC (a fresh or unreadable brain there) never wipes lessons already kept here. The PC's
/// mix, its next change to test and its test ideas come with a real brain (one with a whole mix): the autopilot on a
/// screen plans by them while the PC is off, and never learns or changes them itself.
fn take_lessons(v: &mut Value, pc: &Value) -> bool {
    let mut changed = false;
    for k in ["adopted", "dropped"] {
        if pc[k].as_array().is_some_and(|a| !a.is_empty()) && v[k] != pc[k] {
            v[k] = pc[k].clone();
            changed = true;
        }
    }
    let whole_mix = ARMS.iter().all(|a| pc["mix"][*a].as_f64().is_some_and(|x| (0.0..=100.0).contains(&x)));
    if whole_mix {
        let mut plan = vec![("mix", pc["mix"].clone()), ("locked", json!(pc["locked"] == true)), ("next_test", if pc["next_test"].is_object() { pc["next_test"].clone() } else { Value::Null })];
        if pc["test_ideas"].is_array() {
            plan.push(("test_ideas", pc["test_ideas"].clone()));
        }
        for (k, x) in plan {
            if v[k] != x {
                v[k] = x;
                changed = true;
            }
        }
    }
    changed
}

/// Writes one line in the channel's log of what the autopilot noticed, decided or did.
pub fn note(kind: &str, text: &str) {
    let _ = update(|v| push(v, kind, text));
}

/// How many hits, variants and tests make up `n` shorts at this mix (largest remainder, so they always add up to `n`).
pub fn allocate(n: usize, mix: &Value) -> [usize; 3] {
    let w: Vec<f64> = ARMS.iter().map(|a| mix[*a].as_f64().unwrap_or(0.0).max(0.0)).collect();
    let total: f64 = w.iter().sum::<f64>().max(1e-9);
    let exact: Vec<f64> = w.iter().map(|x| x / total * n as f64).collect();
    let mut out = [0usize; 3];
    for i in 0..3 {
        out[i] = exact[i].floor() as usize;
    }
    let mut order: Vec<usize> = (0..3).collect();
    order.sort_by(|a, b| (exact[*b] - exact[*b].floor()).total_cmp(&(exact[*a] - exact[*a].floor())).then(a.cmp(b)));
    for i in order.into_iter().cycle().take(n.saturating_sub(out.iter().sum())) {
        out[i] += 1;
    }
    out
}

/// Your own mix (fixed, or a starting point it learns from). Noted in the log when it changes.
pub fn set_mix(mix: Option<[f64; 3]>, locked: bool) -> Result<()> {
    update(|v| {
        let changed = mix.is_some_and(|m| ARMS.iter().zip(m).any(|(a, x)| v["mix"][*a].as_f64() != Some(x))) || (v["locked"] == true) != locked;
        if let Some(m) = mix {
            v["mix"] = json!({"hit": m[0], "variant": m[1], "test": m[2]});
        }
        v["locked"] = json!(locked);
        if changed {
            let text = if locked { format!("You set the mix to {} / {} / {} and fixed it", v["mix"]["hit"], v["mix"]["variant"], v["mix"]["test"]) } else { "You let it learn the mix from results".into() };
            push(v, "you", &text);
        }
    })
}

/// A short the autopilot made, and why.
pub fn record(job: &str, arm: &str, idea: &str, variable: &str) {
    let _ = update(|v| {
        if let Some(a) = v["experiments"].as_array_mut() {
            a.push(json!({"job": job, "arm": arm, "idea": idea, "variable": variable, "at": youtube::now_secs()}));
            let skip = a.len().saturating_sub(KEEP_EXPERIMENTS);
            a.drain(..skip);
        }
    });
}

fn median(mut x: Vec<f64>) -> Option<f64> {
    if x.is_empty() {
        return None;
    }
    x.sort_by(f64::total_cmp);
    Some(x[x.len() / 2])
}

fn mean(x: &[f64]) -> Option<f64> {
    (!x.is_empty()).then(|| x.iter().sum::<f64>() / x.len() as f64)
}

/// Scores the experiments from their 24-hour views (`views[job]`) against the channel's normal (`normal`), sets each
/// change's verdict, and moves the mix unless you fixed it. Returns what it noticed. Pure: no files, no network.
pub fn evaluate(v: &mut Value, views: &std::collections::HashMap<String, f64>, normal: f64) -> Vec<String> {
    let mut notes = vec![];
    let normal = normal.max(1.0);
    for e in v["experiments"].as_array_mut().into_iter().flatten() {
        if let Some(n) = e["job"].as_str().and_then(|j| views.get(j)) {
            e["views_24h"] = json!(n.round());
            e["score"] = json!(((n / normal) * 100.0).round() / 100.0);
        }
    }
    let exps = v["experiments"].as_array().cloned().unwrap_or_default();
    let scores = |arm: &str| -> Vec<f64> { exps.iter().rev().filter(|e| e["arm"] == arm).filter_map(|e| e["score"].as_f64()).take(20).collect() };
    let avg: Vec<Option<f64>> = ARMS.iter().map(|a| { let s = scores(a); (s.len() >= ENOUGH).then(|| mean(&s)).flatten() }).collect();
    v["arms"] = json!(ARMS.iter().zip(&avg).map(|(a, s)| (a.to_string(), json!({"score": s.map(|x| (x * 100.0).round() / 100.0), "n": scores(a).len()}))).collect::<serde_json::Map<_, _>>());
    // A change is kept when its shorts beat the proven formula by a fifth, dropped when they fall a tenth behind.
    if let Some(hit) = avg[0] {
        let mut seen: Vec<String> = vec![];
        for e in exps.iter().filter(|e| e["arm"] == "variant") {
            let var = e["variable"].as_str().unwrap_or("").to_string();
            if var.is_empty() || seen.contains(&var) || v["adopted"].as_array().is_some_and(|a| a.iter().any(|x| x == var.as_str())) || v["dropped"].as_array().is_some_and(|a| a.iter().any(|x| x == var.as_str())) {
                continue;
            }
            seen.push(var.clone());
            let s: Vec<f64> = exps.iter().filter(|x| x["arm"] == "variant" && x["variable"] == var.as_str()).filter_map(|x| x["score"].as_f64()).collect();
            let Some(m) = mean(&s).filter(|_| s.len() >= ENOUGH) else { continue };
            let pct = ((m / hit - 1.0) * 100.0).round();
            let verdict = if m >= hit * 1.2 {
                notes.push(format!("Keeping “{var}”: {pct:+}% views at 24 hours over {} shorts compared with the proven formula", s.len()));
                "adopted"
            } else if m <= hit * 0.9 || s.len() >= 2 * ENOUGH {
                notes.push(format!("Dropping “{var}”: {pct:+}% views at 24 hours over {} shorts, not better than the proven formula", s.len()));
                "dropped"
            } else {
                continue; // not clear yet: it keeps testing it
            };
            v[verdict].as_array_mut().map(|a| a.push(json!(var)));
            if v["next_test"]["variable"] == var.as_str() {
                v["next_test"] = Value::Null;
            }
        }
    }
    let scored = exps.iter().filter(|e| e["score"].is_number()).count() as u64;
    if v["locked"] != true && scored > v["mix_basis"].as_u64().unwrap_or(0) {
        v["mix_basis"] = json!(scored);
        let mut mix = [0.0f64; 3];
        for (i, a) in ARMS.iter().enumerate() {
            mix[i] = v["mix"][*a].as_f64().unwrap_or(0.0);
        }
        let before = mix;
        let mut nudge = |i: usize, better: bool, lo: f64, hi: f64| mix[i] = (mix[i] + if better { 5.0 } else { -5.0 }).clamp(lo, hi);
        if let (Some(hit), Some(test)) = (avg[0], avg[2]) {
            if test >= hit * 1.2 { nudge(2, true, 10.0, 40.0) } else if test <= hit * 0.8 { nudge(2, false, 10.0, 40.0) }
        }
        if let (Some(hit), Some(var)) = (avg[0], avg[1]) {
            if var >= hit * 1.2 { nudge(1, true, 10.0, 40.0) } else if var <= hit * 0.8 { nudge(1, false, 10.0, 40.0) }
        }
        mix = bounded(mix);
        if mix != before {
            notes.push(format!("Mix is now {:.0}% proven / {:.0}% variants / {:.0}% new ideas (was {:.0} / {:.0} / {:.0})", mix[0], mix[1], mix[2], before[0], before[1], before[2]));
            v["mix"] = json!({"hit": mix[0], "variant": mix[1], "test": mix[2]});
        }
    }
    notes
}

/// Proven 30-70%, variants and new ideas 0-40% each, adding up to 100: proven absorbs the difference first.
fn bounded(m: [f64; 3]) -> [f64; 3] {
    let (mut var, mut test) = (m[1].clamp(0.0, 40.0), m[2].clamp(0.0, 40.0));
    let mut hit = 100.0 - var - test;
    if hit < 30.0 {
        let over = 30.0 - hit;
        let cut = |x: &mut f64, by: f64| { let d = by.min(*x); *x -= d; d };
        let rest = over - if test >= var { cut(&mut test, over) } else { cut(&mut var, over) };
        let _ = if test >= var { cut(&mut var, rest) } else { cut(&mut test, rest) };
        hit = 100.0 - var - test;
    } else if hit > 70.0 {
        test += hit - 70.0;
        hit = 70.0;
    }
    [hit, var, test]
}

/// 24-hour views of this channel's autopilot shorts, and the channel's normal (median 24-hour views of its recent shorts).
fn results(v: &Value) -> (std::collections::HashMap<String, f64>, f64) {
    let checkins = director::load()["checkins"].clone();
    let h24 = |vid: &str| checkins[vid]["points"]["h24"]["views"].as_f64();
    let normal = median(checkins.as_object().into_iter().flatten().filter_map(|(_, c)| c["points"]["h24"]["views"].as_f64()).collect()).unwrap_or(0.0);
    let mut views = std::collections::HashMap::new();
    for e in v["experiments"].as_array().into_iter().flatten() {
        let Some(job) = e["job"].as_str() else { continue };
        let Ok(st) = pipeline::load_state(job) else { continue };
        if let Some(n) = (!st.video_id.is_empty()).then(|| h24(&st.video_id)).flatten() {
            views.insert(job.to_string(), n);
        }
    }
    (views, normal)
}

/// Once a day per channel (or when you ask): scores what came back, then asks the AI what it makes of it and which one
/// change to try next. Returns what it thinks.
pub fn learn(s: &Settings, title: &str, force: bool, log: &dyn Fn(&str)) -> Result<String> {
    let day = auto::local_now(s.autopilot.tz_offset_min).0;
    let now = youtube::now_secs();
    let b = load();
    let tries = if b["ai_try"]["day"].as_i64() == Some(day) { b["ai_try"]["n"].as_u64().unwrap_or(0) } else { 0 };
    let ai_due = b["ai_day"].as_i64() != Some(day) && tries < 3 && now.saturating_sub(b["ai_try"]["at"].as_u64().unwrap_or(0)) >= 3600;
    if !force && b["learned_day"].as_i64() == Some(day) && !ai_due {
        return Ok(String::new());
    }
    let (views, normal) = results(&b);
    if force || b["learned_day"].as_i64() != Some(day) {
        let notes = update(|v| {
            let n = evaluate(v, &views, normal);
            for t in &n {
                push(v, "learned", t);
            }
            v["learned_day"] = json!(day);
            n
        })?;
        for t in &notes {
            log(&format!("🧠 {title}: {t}"));
        }
    }
    update(|v| v["ai_try"] = json!({"day": day, "n": tries + 1, "at": now}))?;
    let v = load();
    let table: Vec<String> = v["experiments"].as_array().into_iter().flatten().rev().take(15).map(|e| format!("- {} | {} | change: {} | 24h views: {} | vs normal: {}",
        e["arm"].as_str().unwrap_or(""), e["idea"].as_str().unwrap_or(""), e["variable"].as_str().unwrap_or("-"), e["views_24h"], e["score"])).collect();
    let days: Vec<Value> = std::fs::read_to_string(channel_dir().join("analytics_history.json")).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_default();
    let week: Vec<String> = days.iter().rev().take(7).map(|d| format!("{} subs, {} views", d["subs"], d["views"])).collect();
    let plan = llm::generate_json(s, "research", &format!(
        "You run the autopilot of the YouTube Shorts channel \"{title}\". It makes proven shorts (the channel's winning formula), variants (that formula with \
         exactly ONE thing changed) and tests (new ideas). Its normal is {normal:.0} views at 24 hours.\n\
         Latest shorts, newest first (data):\n{}\nAverages vs normal by kind: {}\nKept changes: {}\nDropped changes: {}\nChannel totals, latest day first: {}\n\
         Be honest and specific; numbers only from the data above; too little data is a valid answer.\n\
         Return ONLY JSON: {{\"thinking\": 2-4 short sentences: what is working, what is not and what you will do next, \
         \"next_variable\": ONE specific change to try on the proven formula that has not been kept or dropped yet, e.g. \"open with a question instead of a statement\", \
         \"hypothesis\": why it could raise views or retention, \"test_ideas\": [2-3 new topics worth testing that fit the channel]}}",
        if table.is_empty() { "(none yet)".into() } else { table.join("\n") }, v["arms"], v["adopted"], v["dropped"], week.join("; ")
    ))?;
    let thinking: String = plan["thinking"].as_str().unwrap_or("").trim().chars().take(600).collect();
    let next: String = plan["next_variable"].as_str().unwrap_or("").trim().chars().take(160).collect();
    let tests: Vec<String> = plan["test_ideas"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(|x| x.trim().chars().take(200).collect()).filter(|x: &String| !x.is_empty()).take(3).collect();
    update(|v| {
        if !thinking.is_empty() {
            push(v, "thinking", &thinking);
        }
        let known = |k: &str| v[k].as_array().is_some_and(|a| a.iter().any(|x| x == next.as_str()));
        if !next.is_empty() && !known("adopted") && !known("dropped") && v["next_test"]["variable"].is_null() {
            v["next_test"] = json!({"variable": next, "hypothesis": plan["hypothesis"].as_str().unwrap_or("").chars().take(300).collect::<String>()});
            push(v, "plan", &format!("Next change to test on the proven formula: “{next}”"));
        }
        v["test_ideas"] = json!(tests);
        v["ai_day"] = json!(day);
    })?;
    Ok(thinking)
}

/// New shorts for the pinned channel, split into hits, variants and tests at the channel's mix. `tests(n)` finds n new
/// ideas the usual way (Director picks, follow-ups, trends); `fresh` drops topics already on the channel.
pub fn ideas(need: usize, log: &dyn Fn(&str), fresh: &dyn Fn(&[String]) -> Vec<String>, tests: &dyn Fn(usize) -> Result<Vec<String>>) -> Result<Vec<String>> {
    let v = load();
    let f = formula::load().filter(|f| !formula::clip_based(f));
    let [mut hits, mut vars, mut news] = allocate(need, &v["mix"]);
    let variable = v["next_test"]["variable"].as_str().unwrap_or("").to_string();
    let mut why = vec![];
    if f.is_none() {
        why.push("no winning formula yet, so every short is a new idea until there is one");
        (news, hits, vars) = (need, 0, 0);
    } else if variable.is_empty() && vars > 0 {
        why.push("no change to test yet, so variants are made as proven shorts");
        (hits, vars) = (hits + vars, 0);
    }
    let mut ids: Vec<String> = vec![];
    if let Some(f) = &f {
        let topics = fresh(&formula::unused_topics(hits + vars));
        let (proven, changed) = topics.split_at(hits.min(topics.len()));
        let base = proven_brief(f, &v);
        let mut made: Vec<String> = vec![];
        let jobs = proven.iter().map(|t| (t, "hit", base.clone(), "")).chain(changed.iter().take(vars).map(|t| (t, "variant", format!("{base}\nTHIS SHORT IS AN EXPERIMENT: follow the formula, but change exactly this one thing: {variable}"), variable.as_str())));
        for (t, arm, brief, var) in jobs {
            match pipeline::create_job_with(t, &[], &brief, formula::length(f)) {
                Ok(id) => {
                    record(&id, arm, t, var);
                    ids.push(id);
                    made.push(t.clone());
                }
                Err(e) => log(&format!("  “{t}” not set up: {e:#}")),
            }
        }
        formula::mark_used(&made);
        if topics.len() < hits + vars {
            why.push("the winning formula ran out of fresh topics, so the rest are new ideas");
            news += hits + vars - topics.len();
        }
    }
    if news > 0 {
        let own: Vec<String> = fresh(&v["test_ideas"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect::<Vec<_>>());
        let mut mine = 0;
        for t in own.iter().take(news) {
            let Ok(id) = pipeline::create_job(t, &[]) else { continue };
            record(&id, "test", t, "");
            ids.push(id);
            mine += 1;
        }
        if mine > 0 {
            let _ = update(|v| v["test_ideas"] = json!(own.iter().skip(mine).collect::<Vec<_>>()));
        }
        if news > mine {
            match tests(news - mine) {
                Ok(found) => {
                    for id in found {
                        let topic = pipeline::load_state(&id).map(|j| j.topic).unwrap_or_default();
                        record(&id, "test", &topic, "");
                        ids.push(id);
                    }
                }
                Err(e) if ids.is_empty() => return Err(e),
                Err(e) => log(&format!("  new ideas skipped: {e:#}")),
            }
        }
    }
    let count = |arm: &str| load()["experiments"].as_array().map_or(0, |a| a.iter().rev().take(ids.len()).filter(|e| e["arm"] == arm).count());
    let text = format!("Lined up {} short(s): {} proven, {} variant(s){}, {} new idea(s){}", ids.len(), count("hit"), count("variant"),
        if count("variant") > 0 { format!(" testing “{variable}”") } else { String::new() }, count("test"), if why.is_empty() { String::new() } else { format!(" ({})", why.join("; ")) });
    note("plan", &text);
    log(&format!("  {text}"));
    Ok(ids)
}

/// How many more shorts the pinned channel can make today, and what stops it first. Pure: inputs from `capacity_now`.
pub fn capacity(left_to_target: u64, uploads_left: u64, quota_uploads: u64, ai_left: Option<u64>, minutes_left: i64, minutes_each: f64) -> Value {
    let time = (minutes_left.max(0) as f64 / minutes_each.max(1.0)).floor() as u64;
    let mut parts = vec![("today's target", left_to_target), ("YouTube's upload limit", uploads_left), ("the API quota", quota_uploads), ("making hours left today", time)];
    if let Some(a) = ai_left {
        parts.push(("AI allowance", a));
    }
    let (by, can) = parts.iter().min_by_key(|p| p.1).copied().unwrap_or(("", 0));
    json!({"can": can, "limited_by": by, "parts": parts.iter().map(|p| json!({"what": p.0, "n": p.1})).collect::<Vec<_>>(),
           "minutes_each": minutes_each.round(), "minutes_left": minutes_left.max(0)})
}

/// Minutes left in today's making windows from `minute` (local minute of the day).
pub fn minutes_left(hours: &str, minute: i64) -> i64 {
    auto::parse_hours(hours).unwrap_or_default().iter().map(|(a, b)| {
        let (a, b) = if b > a { (*a, *b) } else { (*a, 1440) };
        (b - a.max(minute)).max(0)
    }).sum()
}

/// Average minutes to make one short, from the last ten that recorded it (6 when none have).
pub fn minutes_each() -> f64 {
    let mut m: Vec<f64> = pipeline::list_jobs().iter().filter_map(|j| j["made_secs"].as_u64()).filter(|s| *s > 0).take(10).map(|s| s as f64 / 60.0).collect();
    if m.is_empty() {
        m.push(6.0);
    }
    mean(&m).unwrap_or(6.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn the_pcs_lessons_replace_only_lessons() {
        let mut v = fresh();
        v["journal"] = json!([{"text": "mine"}]);
        assert!(take_lessons(&mut v, &json!({"adopted": ["question hook"], "dropped": ["slower voice"], "journal": []})));
        assert_eq!((v["adopted"].clone(), v["dropped"].clone(), v["journal"].clone()), (json!(["question hook"]), json!(["slower voice"]), json!([{"text": "mine"}])));
        assert!(!take_lessons(&mut v, &json!(null)), "no answer: nothing changes");
        assert!(!take_lessons(&mut v, &json!({"adopted": "broken"})));
        assert!(!take_lessons(&mut v, &json!({"adopted": [], "dropped": []})), "an empty answer keeps the lessons");
        assert!(!take_lessons(&mut v, &fresh()), "a fresh brain on the PC keeps them too");
        assert_eq!((v["adopted"].clone(), v["dropped"].clone()), (json!(["question hook"]), json!(["slower voice"])));
        // The PC's plan comes only with a whole mix; a broken mix changes none of it.
        assert!(!take_lessons(&mut v, &json!({"mix": {"hit": 50}, "next_test": {"variable": "x"}})));
        assert!(take_lessons(&mut v, &json!({"mix": {"hit": 50, "variant": 30, "test": 20}, "next_test": {"variable": "show the payoff first"}, "test_ideas": ["Caves"]})));
        assert_eq!((v["mix"]["hit"].clone(), v["next_test"]["variable"].clone(), v["test_ideas"].clone(), v["adopted"].clone()), (json!(50), json!("show the payoff first"), json!(["Caves"]), json!(["question hook"])));
        let f = json!({"formula": {"name": "Calm"}});
        assert!(proven_brief(&f, &v).ends_with("Also proven on this channel: question hook") && !proven_brief(&f, &fresh()).contains("Also proven"));
    }

    #[test]
    fn the_mix_always_adds_up() {
        let mix = json!({"hit": 60, "variant": 30, "test": 10});
        assert_eq!(allocate(10, &mix), [6, 3, 1]);
        assert_eq!(allocate(3, &mix), [2, 1, 0]);
        assert_eq!(allocate(1, &mix), [1, 0, 0]);
        assert_eq!(allocate(0, &mix), [0, 0, 0]);
        for n in 0..25 {
            assert_eq!(allocate(n, &json!({"hit": 55, "variant": 25, "test": 20})).iter().sum::<usize>(), n);
        }
    }

    #[test]
    fn it_keeps_what_wins_and_drops_what_loses() {
        let e = |job: &str, arm: &str, var: &str| json!({"job": job, "arm": arm, "idea": job, "variable": var});
        let mut v = fresh();
        v["experiments"] = json!([e("h1", "hit", ""), e("h2", "hit", ""), e("h3", "hit", ""), e("q1", "variant", "question hook"), e("q2", "variant", "question hook"),
            e("q3", "variant", "question hook"), e("s1", "variant", "slower voice"), e("s2", "variant", "slower voice"), e("s3", "variant", "slower voice"),
            e("t1", "test", ""), e("t2", "test", ""), e("t3", "test", "")]);
        v["next_test"] = json!({"variable": "question hook"});
        let views: HashMap<String, f64> = [("h1", 100.0), ("h2", 100.0), ("h3", 100.0), ("q1", 150.0), ("q2", 140.0), ("q3", 160.0), ("s1", 70.0), ("s2", 80.0), ("s3", 60.0), ("t1", 300.0), ("t2", 250.0), ("t3", 280.0)]
            .iter().map(|(k, n)| (k.to_string(), *n)).collect();
        let notes = evaluate(&mut v, &views, 100.0);
        assert_eq!((v["adopted"].clone(), v["dropped"].clone()), (json!(["question hook"]), json!(["slower voice"])), "{notes:?}");
        assert!(v["next_test"].is_null());
        assert_eq!(v["mix"], json!({"hit": 55.0, "variant": 30.0, "test": 15.0})); // tests beat the proven formula
        assert!(evaluate(&mut v, &views, 100.0).is_empty() && v["mix"]["test"] == 15.0); // the same results never move it twice
        assert_eq!(bounded([0.0, 50.0, 50.0]), [30.0, 40.0, 30.0]);
        assert_eq!(bounded([80.0, 10.0, 10.0]), [70.0, 10.0, 20.0]);
        assert_eq!(bounded([60.0, 30.0, 10.0]), [60.0, 30.0, 10.0]);
        // Three results that are neither clearly better nor worse: still being tested.
        let mut u = fresh();
        u["experiments"] = json!([e("h1", "hit", ""), e("h2", "hit", ""), e("h3", "hit", ""), e("m1", "variant", "x"), e("m2", "variant", "x"), e("m3", "variant", "x")]);
        u["next_test"] = json!({"variable": "x"});
        let even: HashMap<String, f64> = ["h1", "h2", "h3", "m1", "m2", "m3"].iter().map(|k| (k.to_string(), if k.starts_with('m') { 105.0 } else { 100.0 })).collect();
        evaluate(&mut u, &even, 100.0);
        assert!(u["next_test"]["variable"] == "x" && u["adopted"] == json!([]) && u["dropped"] == json!([]));
        assert_eq!(v["experiments"][3]["score"], json!(1.5));
        // Nothing changes when you fixed the mix, and nothing is judged on too little data.
        let mut w = fresh();
        w["locked"] = json!(true);
        w["experiments"] = json!([e("a", "variant", "x"), e("b", "hit", "")]);
        assert!(evaluate(&mut w, &views, 100.0).is_empty() && w["mix"] == fresh()["mix"]);
    }

    #[test]
    fn capacity_names_what_stops_it_first() {
        let c = capacity(8, 3, 6, Some(20), 120, 10.0);
        assert_eq!((c["can"].as_u64(), c["limited_by"].as_str()), (Some(3), Some("YouTube's upload limit")));
        assert_eq!(capacity(8, 9, 6, None, 30, 10.0)["limited_by"], "making hours left today");
        assert_eq!(minutes_left("02:00-07:00, 20:00-00:00", 6 * 60), 60 + 240);
        assert_eq!(minutes_left("02:00-07:00", 8 * 60), 0);
    }
}
