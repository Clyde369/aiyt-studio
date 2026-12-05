//! Chat and manual markers for a finished VOD: imported from a JSON or CSV file (or YouTube's chat replay), cleaned of
//! bots, commands and repeated alerts, and counted in 10-second bins against the activity around them. Chat reacts a
//! few seconds after the moment it reacts to: the offset (adjustable, or estimated from the sound) moves it back.
//! Nothing here is required: a VOD without chat is ranked by its sound, words and pictures.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Seconds per chat bin.
pub const BIN: f64 = 10.0;
/// Bins either side that make the "usual" level a bin is compared with (3 minutes each way).
const AROUND: usize = 18;
/// The offset used when it is neither set nor clear from the sound.
pub const DEFAULT_OFFSET: f64 = 6.0;
/// The largest lag the estimate considers.
pub const MAX_OFFSET: f64 = 20.0;

/// One chat message. `t`: seconds of the VOD as written in the file (before the offset). `user` may be empty.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Msg {
    pub t: f64,
    pub user: String,
    pub text: String,
    pub paid: bool,
}

/// A manual marker: a moment you noted yourself.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Marker {
    pub t: f64,
    pub label: String,
}

/// "1:02:03", "02:03", "1:02:03.5", "75", "75.25", "01:02:03,250" -> seconds.
pub fn parse_time(s: &str) -> Option<f64> {
    let s = s.trim().trim_matches('"').replace(',', ".");
    if s.is_empty() {
        return None;
    }
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let mut t = 0.0;
    for (k, p) in parts.iter().enumerate() {
        let v: f64 = p.trim().parse().ok()?;
        if !v.is_finite() || v < 0.0 || (k > 0 && v >= 60.0) {
            return None;
        }
        t = t * 60.0 + v;
    }
    Some(t)
}

fn time_of(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite() && *x >= 0.0),
        Value::String(s) => parse_time(s),
        _ => None,
    }
}

fn pick<'a>(o: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().map(|k| &o[*k]).find(|v| !v.is_null())
}

const TIME_KEYS: [&str; 7] = ["t", "time", "timestamp", "offset", "seconds", "content_offset_seconds", "at"];
const USER_KEYS: [&str; 6] = ["user", "username", "author", "name", "display_name", "commenter"];
const TEXT_KEYS: [&str; 5] = ["message", "text", "msg", "body", "content"];

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        // TwitchDownloader: {"message": {"body": "..."}}; {"commenter": {"display_name": "..."}}.
        Value::Object(_) => ["body", "text", "display_name", "name"].iter().find_map(|k| v[*k].as_str()).unwrap_or("").to_string(),
        _ => String::new(),
    }
}

/// The rows of a CSV file with a header (quoted fields and doubled quotes allowed).
fn csv_rows(text: &str) -> Vec<Vec<String>> {
    let mut rows = vec![];
    let (mut row, mut field, mut quoted) = (vec![], String::new(), false);
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            ('"', _) => quoted = !quoted,
            (',', false) => row.push(std::mem::take(&mut field)),
            ('\r', false) => {}
            ('\n', false) => {
                row.push(std::mem::take(&mut field));
                if row.iter().any(|f: &String| !f.trim().is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            _ => field.push(c),
        }
    }
    row.push(field);
    if row.iter().any(|f| !f.trim().is_empty()) {
        rows.push(row);
    }
    rows
}

/// A CSV table as JSON objects keyed by its (lower-case) header.
fn csv_objects(text: &str) -> Vec<Value> {
    let rows = csv_rows(text);
    let Some((head, body)) = rows.split_first() else { return vec![] };
    let head: Vec<String> = head.iter().map(|h| h.trim().to_lowercase()).collect();
    body.iter().map(|r| Value::Object(head.iter().cloned().zip(r.iter().map(|x| Value::String(x.trim().to_string()))).collect())).collect()
}

/// The objects in a chat or marker file: a JSON list, an object holding one ("comments", "messages", "chat",
/// "markers"), one JSON object per line, or a CSV table.
fn objects(text: &str) -> Result<Vec<Value>> {
    let t = text.trim_start_matches('\u{feff}').trim();
    if t.is_empty() {
        return Ok(vec![]);
    }
    if t.starts_with('[') || t.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            return Ok(match v {
                Value::Array(a) => a,
                o => ["comments", "messages", "chat", "markers", "items"].iter().find_map(|k| o[*k].as_array().cloned()).unwrap_or_else(|| vec![o]),
            });
        }
        // One JSON object per line.
        let lines: Vec<Value> = t.lines().filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok()).collect();
        if !lines.is_empty() {
            return Ok(lines);
        }
        bail!("the file is not valid JSON");
    }
    Ok(csv_objects(t))
}

/// A chat file (JSON or CSV with t / time / timestamp, user, message) -> messages sorted by time. Rows without a
/// readable time are skipped; a file where none has one is an error.
pub fn parse_chat(text: &str) -> Result<Vec<Msg>> {
    let objs = objects(text)?;
    let mut out: Vec<Msg> = objs
        .iter()
        .filter_map(|o| {
            let t = pick(o, &TIME_KEYS).and_then(time_of)?;
            let user = pick(o, &USER_KEYS).map(text_of).unwrap_or_default().trim().to_string();
            let text = pick(o, &TEXT_KEYS).map(text_of).unwrap_or_default().trim().to_string();
            let paid = ["paid", "bits", "amount"].iter().any(|k| match &o[*k] {
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64().unwrap_or(0.0) > 0.0,
                Value::String(s) => s.trim().parse::<f64>().is_ok_and(|x| x > 0.0) || s.eq_ignore_ascii_case("true"),
                _ => false,
            });
            Some(Msg { t, user, text, paid })
        })
        .collect();
    if out.is_empty() && !objs.is_empty() {
        bail!("no chat line has a time: the file needs a t, time or timestamp column (seconds or hh:mm:ss)");
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    Ok(out)
}

/// A markers file (JSON or CSV with t and an optional label) -> markers sorted by time.
pub fn parse_markers(text: &str) -> Result<Vec<Marker>> {
    let objs = objects(text)?;
    let mut out: Vec<Marker> = objs
        .iter()
        .filter_map(|o| {
            let t = match o {
                Value::Number(_) | Value::String(_) => time_of(o),
                _ => pick(o, &TIME_KEYS).and_then(time_of),
            }?;
            let label = pick(o, &["label", "name", "note", "title", "text"]).map(text_of).unwrap_or_default();
            Some(Marker { t, label: label.chars().take(80).collect() })
        })
        .collect();
    if out.is_empty() && !objs.is_empty() {
        bail!("no marker has a time: the file needs a t or time column (seconds or hh:mm:ss)");
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    Ok(out)
}

/// yt-dlp's live_chat.json (YouTube's chat replay) -> messages with their authors.
pub fn from_live_chat(jsonl: &str) -> Vec<Msg> {
    let mut out = vec![];
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let replay = &v["replayChatItemAction"];
        let ms = replay["videoOffsetTimeMsec"].as_str().and_then(|x| x.parse::<i64>().ok()).or(replay["videoOffsetTimeMsec"].as_i64());
        let Some(ms) = ms.filter(|m| *m >= 0) else { continue };
        for a in replay["actions"].as_array().into_iter().flatten() {
            let item = &a["addChatItemAction"]["item"];
            let (m, paid) = match (&item["liveChatTextMessageRenderer"], &item["liveChatPaidMessageRenderer"]) {
                (m, _) if m.is_object() => (m, false),
                (_, m) if m.is_object() => (m, true),
                _ => continue,
            };
            let text = m["message"]["runs"].as_array().into_iter().flatten().map(|r| r["text"].as_str().map(String::from).unwrap_or_else(|| r["emoji"]["shortcuts"][0].as_str().unwrap_or("").to_string())).collect::<Vec<_>>().join(" ");
            let user = m["authorName"]["simpleText"].as_str().unwrap_or("").to_string();
            out.push(Msg { t: ms as f64 / 1000.0, user, text, paid });
        }
    }
    out
}

// ---------- cleaning ----------

/// Bots that post alerts, commands' answers and timers.
const BOTS: [&str; 14] = ["nightbot", "streamelements", "streamlabs", "moobot", "fossabot", "wizebot", "sery_bot", "soundalerts", "botrixoficial", "kofistreambot", "pretzelrocks", "commanderroot", "streamstickers", "blerp"];

/// Words of a subscription, gift, raid, follow or tip alert.
const ALERTS: [&str; 18] = [
    "subscribed", "resubscribed", "gifted a", "gifted ", "is gifting", "gift sub", "gifted sub", "subs to", "sub to", "raiding", "has raided", "raided", "just followed", "new follower",
    "thank you for the sub", "thanks for the sub", "tier 1", "cheered",
];

/// Why a message does not count as a reaction: a bot, a command ("!gamble"), an alert, or None.
pub fn noise(m: &Msg) -> Option<&'static str> {
    let user = m.user.to_lowercase();
    let text = m.text.trim().to_lowercase();
    if BOTS.contains(&user.as_str()) || (user.len() > 3 && user.ends_with("bot")) {
        return Some("bot");
    }
    if text.starts_with('!') {
        return Some("command");
    }
    if ALERTS.iter().any(|a| text.contains(a)) || text.contains("prime gaming") || (text.contains("hype train") && !m.paid) {
        return Some("alert");
    }
    None
}

/// The messages that count, and how many were set aside by kind. A user repeating themselves within 20 s counts once;
/// the same long message from many users within 30 s (a pasted alert or copypasta, over 24 characters) counts once.
pub fn clean(msgs: &[Msg]) -> (Vec<Msg>, HashMap<&'static str, usize>) {
    let mut dropped: HashMap<&'static str, usize> = HashMap::new();
    let mut last_by_user: HashMap<String, (f64, String)> = HashMap::new();
    let mut paste: HashMap<String, f64> = HashMap::new();
    let mut out = vec![];
    for m in msgs {
        if let Some(k) = noise(m) {
            *dropped.entry(k).or_default() += 1;
            continue;
        }
        let norm: String = m.text.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
        if !m.user.is_empty() {
            if let Some((t, prev)) = last_by_user.get(&m.user.to_lowercase()) {
                if *prev == norm && m.t - t < 20.0 {
                    *dropped.entry("repeat").or_default() += 1;
                    continue;
                }
            }
            last_by_user.insert(m.user.to_lowercase(), (m.t, norm.clone()));
        }
        if norm.chars().count() > 24 {
            if paste.get(&norm).is_some_and(|t| m.t - t < 30.0) {
                *dropped.entry("repeat").or_default() += 1;
                continue;
            }
            paste.insert(norm, m.t);
        }
        out.push(m.clone());
    }
    (out, dropped)
}

// ---------- counting ----------

/// One 10-second bin: messages, distinct chatters (None when the file names nobody), the usual count around it, and
/// how far it stands above that (0 = not above).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Bin {
    pub count: usize,
    pub unique: Option<usize>,
    pub baseline: f64,
    pub lift: f64,
}

/// The chat of one VOD, counted with an offset: bins start at 0 s of the VOD (after moving messages back by `offset`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Series {
    pub offset: f64,
    pub bins: Vec<Bin>,
    pub named: bool,
}

fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// Counts cleaned messages per 10 s (moved back by `offset`) against the median of the bins around each one (3 minutes
/// either side, the bin itself left out). A bin's lift counts only when enough different people took part: with names,
/// at least 3 chatters and half the messages from distinct people.
pub fn series(msgs: &[Msg], offset: f64, total: f64) -> Series {
    let n = ((total / BIN).ceil() as usize).max(1);
    let mut count = vec![0usize; n];
    let mut users: Vec<HashSet<String>> = vec![HashSet::new(); n];
    let named = msgs.iter().any(|m| !m.user.is_empty());
    for m in msgs {
        let t = m.t - offset;
        if t < 0.0 || t >= total.max(BIN) {
            continue;
        }
        let b = ((t / BIN) as usize).min(n - 1);
        count[b] += if m.paid { 2 } else { 1 };
        if !m.user.is_empty() {
            users[b].insert(m.user.to_lowercase());
        }
    }
    let bins = (0..n)
        .map(|i| {
            let mut near: Vec<f64> = (i.saturating_sub(AROUND)..(i + AROUND + 1).min(n)).filter(|j| *j != i).map(|j| count[j] as f64).collect();
            let baseline = median(&mut near);
            let unique = named.then(|| users[i].len());
            let c = count[i] as f64;
            let crowd_ok = unique.is_none_or(|u| u >= 3 && u as f64 >= 0.5 * c.min(40.0));
            let lift = if crowd_ok && c >= baseline + 3.0 && c >= 1.8 * baseline { ((c - baseline) / (baseline + 2.0).sqrt()).min(8.0) } else { 0.0 };
            Bin { count: count[i], unique, baseline, lift }
        })
        .collect();
    Series { offset, bins, named }
}

impl Series {
    /// The strongest bin that mostly lies in [a, b] (at least half of it, or half of [a, b] when that is shorter): its
    /// start time and the bin. A bin that only grazes the edge belongs to the next moment.
    pub fn best_in(&self, a: f64, b: f64) -> Option<(f64, &Bin)> {
        let need = (BIN / 2.0).min((b - a) / 2.0);
        let lo = (a.max(0.0) / BIN) as usize;
        let hi = ((b.max(0.0) / BIN) as usize).min(self.bins.len().saturating_sub(1));
        (lo..=hi)
            .filter(|i| (b.min((*i as f64 + 1.0) * BIN) - a.max(*i as f64 * BIN)) >= need - 1e-9)
            .filter_map(|i| self.bins.get(i).map(|x| (i as f64 * BIN, x)))
            .max_by(|x, y| x.1.lift.total_cmp(&y.1.lift).then(x.1.count.cmp(&y.1.count)))
    }

    /// Lift per second (each second takes its bin's value): for nominating moments.
    pub fn per_second(&self, secs: usize) -> Vec<f64> {
        (0..secs).map(|i| self.bins.get((i as f64 / BIN) as usize).map(|b| b.lift).unwrap_or(0.0)).collect()
    }
}

/// How many seconds chat lags the sound: the lag (0-20 s) at which chat activity per second lines up best with the
/// reactions heard (`react`, per second). None when chat and sound don't line up clearly enough to say.
pub fn estimate_offset(msgs: &[Msg], react: &[f64]) -> Option<f64> {
    let secs = react.len();
    if secs < 120 || msgs.len() < 30 {
        return None;
    }
    let mut chat = vec![0.0; secs];
    for m in msgs {
        if m.t >= 0.0 && (m.t as usize) < secs {
            chat[m.t as usize] += 1.0;
        }
    }
    let z = |v: &[f64]| -> Vec<f64> {
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        let sd = (v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / v.len() as f64).sqrt().max(1e-9);
        v.iter().map(|x| (x - mean) / sd).collect()
    };
    let smooth = |v: &[f64]| -> Vec<f64> { (0..v.len()).map(|i| v[i.saturating_sub(2)..(i + 3).min(v.len())].iter().sum::<f64>() / 5.0).collect() };
    let (c, r) = (z(&smooth(&chat)), z(&smooth(react)));
    let corr = |lag: usize| -> f64 { (0..secs - lag).map(|i| r[i] * c[i + lag]).sum::<f64>() / (secs - lag) as f64 };
    let all: Vec<(usize, f64)> = (0..=MAX_OFFSET as usize).map(|l| (l, corr(l))).collect();
    let (best, val) = all.iter().copied().max_by(|a, b| a.1.total_cmp(&b.1))?;
    let mean = all.iter().map(|x| x.1).sum::<f64>() / all.len() as f64;
    (val >= 0.08 && val >= mean + 0.04).then_some(best as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(t: f64, user: &str, text: &str) -> Msg {
        Msg { t, user: user.into(), text: text.into(), paid: false }
    }

    #[test]
    fn times_read_as_seconds_or_clock() {
        assert_eq!(parse_time("75"), Some(75.0));
        assert_eq!(parse_time("75.25"), Some(75.25));
        assert_eq!(parse_time("1:15"), Some(75.0));
        assert_eq!(parse_time("01:01:15"), Some(3675.0));
        assert_eq!(parse_time("0:00:02,500"), Some(2.5));
        assert_eq!(parse_time("1:75"), None);
        assert_eq!(parse_time("abc"), None);
        assert_eq!(parse_time("-3"), None);
    }

    #[test]
    fn csv_and_json_chat_both_parse() {
        let csv = "t,user,message\n00:00:05,amy,\"hello, chat\"\n12.5,bob,LOL\n0:01:00,cara,\"she said \"\"no\"\"\"\nnot-a-time,dan,skip\n";
        let a = parse_chat(csv).unwrap();
        assert_eq!(a.len(), 3);
        assert_eq!(a[0], m(5.0, "amy", "hello, chat"));
        assert_eq!(a[1].t, 12.5);
        assert_eq!(a[2].text, "she said \"no\"");
        // timestamp column, other casing, Windows line ends.
        let csv2 = "Timestamp,User,Message\r\n1:02:03,Zed,gg\r\n";
        assert_eq!(parse_chat(csv2).unwrap(), vec![m(3723.0, "Zed", "gg")]);
        let json = r#"[{"t": 5, "user": "amy", "message": "hi"}, {"timestamp": "0:00:12", "author": "bob", "text": "LOL"}]"#;
        let b = parse_chat(json).unwrap();
        assert_eq!((b[0].t, b[1].t, b[1].user.as_str(), b[1].text.as_str()), (5.0, 12.0, "bob", "LOL"));
        // TwitchDownloader's shape.
        let td = r#"{"comments": [{"content_offset_seconds": 61.5, "commenter": {"display_name": "Kai"}, "message": {"body": "KEKW"}}]}"#;
        assert_eq!(parse_chat(td).unwrap(), vec![m(61.5, "Kai", "KEKW")]);
        // One object per line.
        let jsonl = "{\"t\": \"0:10\", \"user\": \"a\", \"message\": \"x\"}\n{\"t\": 20, \"user\": \"b\", \"message\": \"y\"}";
        assert_eq!(parse_chat(jsonl).unwrap().len(), 2);
        assert!(parse_chat("user,message\nbob,hi\n").is_err());
        assert!(parse_chat("").unwrap().is_empty());
        // Markers: CSV with a label, JSON numbers or objects.
        assert_eq!(parse_markers("t,label\n1:00,big fail\n30,\n").unwrap(), vec![Marker { t: 30.0, label: "".into() }, Marker { t: 60.0, label: "big fail".into() }]);
        assert_eq!(parse_markers("[90, {\"time\": \"0:02:00\", \"label\": \"reveal\"}]").unwrap().len(), 2);
    }

    #[test]
    fn bots_commands_alerts_and_repeats_are_set_aside() {
        let msgs = vec![
            m(1.0, "Nightbot", "Follow the stream!"),
            m(2.0, "amy", "!gamble 500"),
            m(3.0, "StreamElements", "bob just subscribed with Prime"),
            m(4.0, "cara", "dan gifted a Tier 1 sub to eve!"),
            m(5.0, "xx_alertbot", "thanks"),
            m(6.0, "amy", "LOL"),
            m(7.0, "amy", "LOL"),
            m(8.0, "bob", "this copypasta is long enough to count once only"),
            m(9.0, "cara", "this copypasta is long enough to count once only"),
            m(10.0, "dan", "KEKW"),
            m(11.0, "eve", "KEKW"),
        ];
        let (kept, why) = clean(&msgs);
        assert_eq!(kept.iter().map(|x| x.t).collect::<Vec<_>>(), vec![6.0, 8.0, 10.0, 11.0]);
        assert_eq!((why["bot"], why["command"], why["alert"], why["repeat"]), (3, 1, 1, 2));
    }

    fn crowd(at: f64, n: usize, text: &str) -> Vec<Msg> {
        (0..n).map(|k| m(at + (k as f64 * 0.3) % 9.0, &format!("u{k}"), text)).collect()
    }

    fn background(total: f64) -> Vec<Msg> {
        (0..(total as usize / 5)).map(|k| m(k as f64 * 5.0 + 1.0, &format!("bg{}", k % 7), "chatting")).collect()
    }

    #[test]
    fn ten_second_counts_against_the_local_baseline_with_unique_chatters() {
        let total = 600.0;
        let mut msgs = background(total);
        msgs.extend(crowd(300.0, 20, "LUL"));
        msgs.sort_by(|a, b| a.t.total_cmp(&b.t));
        let s = series(&msgs, 0.0, total);
        assert_eq!(s.bins.len(), 60);
        let b = &s.bins[30];
        assert_eq!((b.count, b.unique, b.baseline), (22, Some(22), 2.0));
        assert!(b.lift > 5.0, "{b:?}");
        assert!(s.bins.iter().enumerate().filter(|(i, _)| *i != 30).all(|(_, x)| x.lift == 0.0));
        // One person flooding the same bin is not a crowd.
        let mut solo = background(total);
        solo.extend((0..20).map(|k| m(300.0 + k as f64 * 0.4, "spammer", &format!("hey {k}"))));
        let s = series(&solo, 0.0, total);
        assert_eq!((s.bins[30].unique, s.bins[30].lift), (Some(3), 0.0));
        // No names: counts alone decide.
        let anon: Vec<Msg> = msgs.iter().map(|x| Msg { user: String::new(), ..x.clone() }).collect();
        let s = series(&anon, 0.0, total);
        assert!(!s.named && s.bins[30].unique.is_none() && s.bins[30].lift > 5.0);
        assert_eq!(s.best_in(290.0, 320.0).map(|x| x.0), Some(300.0));
    }

    #[test]
    fn the_offset_moves_chat_back_to_the_moment() {
        let total = 600.0;
        let mut msgs = background(total);
        msgs.extend(crowd(312.0, 20, "OMEGALUL")); // the moment is at 300 s; chat reacts 12 s late
        let late = series(&msgs, 0.0, total);
        let fixed = series(&msgs, 12.0, total);
        assert!(late.bins[30].lift == 0.0 && late.bins[31].lift > 5.0);
        assert!(fixed.bins[30].lift > 5.0, "{:?}", fixed.bins[30]);
        assert_eq!(fixed.offset, 12.0);
        // The lag is found from the sound: reactions at 100, 300 and 500 s, chat 12 s after each.
        let mut react = vec![0.0; 600];
        let mut msgs = background(total);
        for at in [100usize, 300, 500] {
            react[at] = 4.0;
            msgs.extend((0..25).map(|k| m(at as f64 + 12.0 + k as f64 * 0.03, &format!("u{k}"), "LUL")));
        }
        assert_eq!(estimate_offset(&msgs, &react), Some(12.0));
        assert_eq!(estimate_offset(&msgs[..10], &react), None);
    }

    #[test]
    fn a_sub_train_and_bot_spam_make_no_spike() {
        let total = 600.0;
        let mut msgs = background(total);
        for k in 0..30 {
            msgs.push(m(300.0 + k as f64 * 0.3, "StreamElements", &format!("user{k} just subscribed!")));
            msgs.push(m(300.1 + k as f64 * 0.3, &format!("v{k}"), "!gamble all"));
            msgs.push(m(300.2 + k as f64 * 0.3, &format!("w{k}"), &format!("w{k} gifted a Tier 1 sub to someone")));
        }
        msgs.sort_by(|a, b| a.t.total_cmp(&b.t));
        let raw = series(&msgs, 0.0, total);
        assert!(raw.bins[30].lift > 5.0); // uncleaned, it would look like the biggest moment
        let (kept, _) = clean(&msgs);
        assert!(series(&kept, 0.0, total).bins.iter().all(|b| b.lift == 0.0));
    }
}
