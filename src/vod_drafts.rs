//! Clips → Long video, review before rendering: one draft per pick (its opening shot, source in/out, layout, captions and
//! an optional original analysis), checked here and saved next to the analysis (drafts.json); and Export selected drafts,
//! which renders only the ticked drafts through the clip build into a folder you choose: a 1080x1920 MP4 with an .srt
//! (and a .txt with the credit) beside it. Nothing here uploads or publishes anything.
//!
//! The analysis (Agent E's engine) adds to each candidate in report.json: sourceIn/sourceOut, firstShot {at, len, kind},
//! beats {setup, reveal, reaction}, lines [{t0, t1, text, conf, low}], layouts and facecamBox. They are read here as plain
//! JSON, so this file builds and works with reports that do not have them yet.
//!
//! How a draft reaches the build (`export_one`): a clip job is made like Make does (channel, rights, layout), then its
//! folder is filled before the existing `pipeline::build_job` runs: script.json (the plain local moment with the draft's
//! times, no writer), cut.words.srt / cut.srt (your captions, so Whisper does not replace them) and, when the opening shot
//! plays before the clip, cut.mp4 (opening shot + clip, from the video file). The build then lays out, captions, mixes and
//! renders as for any clip. The job folder is removed afterwards, so an export never sits in the Library to be posted.

use crate::clip_style;
use crate::settings::{out_dir, Settings};
use crate::{llm, media, pipeline, vod};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// A short lasts 5-90 s (the same cap as a trimmed pick), the opening shot included.
pub const MIN_LEN: f64 = 5.0;
pub const MAX_LEN: f64 = 90.0;
/// An opening shot lasts 0.5-5 s; a teaser (from outside the clip) at most 3 s.
pub const SHOT_MIN: f64 = 0.5;
pub const SHOT_MAX: f64 = 5.0;
pub const TEASER_MAX: f64 = 3.0;
/// Caption lines: at most this many characters each, and this many lines.
pub const CAPTION_MAX: usize = 120;
pub const CAPTIONS_MAX: usize = 300;
pub const ANALYSIS_MAX: usize = 600;
/// Your hook text: at most this many words and characters (the engine's limit), no caption codes.
pub const HOOK_WORDS: usize = 7;
pub const HOOK_CHARS: usize = 60;
/// .srt lines wrap at this many characters (two balanced lines when it fits).
pub const SRT_WIDTH: usize = 42;
/// Frame thumbnails for choosing the opening shot: at most this many, this tall.
const FRAMES_MAX: usize = 10;
const FRAME_H: u32 = 216;

/// The opening shot: `at` (seconds of the source) for `len` seconds.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Shot {
    pub at: f64,
    pub len: f64,
    /// "action" (opens in order at the in point) | "reaction" (a shot from inside the clip first) | "teaser"; set on save.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// One caption line (seconds of the source). `low`: Whisper was unsure of it (kept as it was flagged, never rewritten).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Line {
    pub t0: f64,
    pub t1: f64,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conf: Option<f64>,
    pub low: bool,
}

/// Your edit of one pick before it is rendered. `teaser` (useTeaser): the opening shot may come from outside the clip
/// (never showing the punchline). layout: "gameplay" (the whole frame) | "facecam" (gameplay over the facecam). hook: your
/// hook text ("" = the automatic one). Saved in drafts.json in the engine's format (vod::Draft: keyed by the pick's
/// window start, the same field names), so Make and Build read the same draft; `analysis` is this page's own field.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Draft {
    pub source_in: f64,
    pub source_out: f64,
    pub first_shot: Shot,
    #[serde(rename = "useTeaser")]
    pub teaser: bool,
    pub layout: String,
    pub captions: Vec<Line>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hook: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub analysis: String,
}

/// What a draft is checked against: the source's length, the punchline (beats.reveal), whether a facecam was found, and
/// whether the source is a file here (a link's other parts are never downloaded, so its opening shot is the clip's start).
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    pub duration: f64,
    pub reveal: Option<f64>,
    pub facecam: bool,
    pub local: bool,
}

impl Draft {
    /// Seconds of opening shot played before the clip (0 when the clip simply starts with it).
    pub fn lead(&self) -> f64 {
        if (self.first_shot.at - self.source_in).abs() > 0.05 { self.first_shot.len } else { 0.0 }
    }

    /// Length of the finished short.
    pub fn length(&self) -> f64 {
        self.source_out - self.source_in + self.lead()
    }
}

fn ms(t: f64) -> f64 {
    (t * 1000.0).round() / 1000.0
}

/// Text as typed, on one line: control characters dropped, runs of spaces and line breaks made one space.
fn one_line(t: &str) -> String {
    t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The draft, tidied (times to the millisecond, captions in time order, empty lines dropped) or why it can't be saved.
pub fn validate(d: &Draft, c: &Ctx) -> Result<Draft> {
    let mut d = d.clone();
    let nums = [d.source_in, d.source_out, d.first_shot.at, d.first_shot.len];
    if nums.iter().chain(d.captions.iter().flat_map(|l| [&l.t0, &l.t1])).any(|x| !x.is_finite()) {
        bail!("a time is not a number");
    }
    let total = if c.duration > 0.0 { c.duration } else { f64::MAX };
    (d.source_in, d.source_out, d.first_shot.at, d.first_shot.len) = (ms(d.source_in), ms(d.source_out), ms(d.first_shot.at), ms(d.first_shot.len));
    if d.source_in < 0.0 || d.source_out > total + 0.05 {
        bail!("the clip must be inside the video (0:00 – {})", vod::hms(c.duration));
    }
    if d.source_out - d.source_in < MIN_LEN {
        bail!("the clip must last at least {MIN_LEN:.0} s");
    }
    let s = &d.first_shot;
    if !(SHOT_MIN..=SHOT_MAX).contains(&s.len) {
        bail!("the opening shot lasts {SHOT_MIN}-{SHOT_MAX:.0} s");
    }
    if d.teaser {
        if s.len > TEASER_MAX {
            bail!("a teaser lasts at most {TEASER_MAX:.0} s");
        }
        if s.at < 0.0 || s.at + s.len > total + 0.05 {
            bail!("the teaser must be inside the video");
        }
        if let Some(r) = c.reveal.filter(|r| *r >= s.at && *r < s.at + s.len) {
            bail!("a teaser never shows the punchline ({}): pick a shot before it, or the reaction after it", vod::hms(r));
        }
    } else if s.at < d.source_in - 0.01 || s.at + s.len > d.source_out + 0.01 {
        bail!("the opening shot must be inside the clip ({} – {}); switch on Use teaser for a shot from elsewhere", vod::hms(d.source_in), vod::hms(d.source_out));
    }
    if d.lead() > 0.0 && !c.local {
        bail!("an opening shot apart from the clip's start needs the video file (only the clip's own part of a link is downloaded)");
    }
    if d.length() > MAX_LEN + 0.01 {
        bail!("the short would last {:.0} s, over the {MAX_LEN:.0} s cap (opening shot included)", d.length());
    }
    d.layout = match d.layout.as_str() {
        "" | "gameplay" => "gameplay".into(),
        "facecam" if c.facecam => "facecam".into(),
        "facecam" => bail!("no facecam was found in this moment: use the gameplay layout"),
        _ => bail!("the layout is gameplay or facecam"),
    };
    if d.captions.len() > CAPTIONS_MAX {
        bail!("at most {CAPTIONS_MAX} caption lines");
    }
    let mut caps = vec![];
    for (k, l) in d.captions.iter().enumerate() {
        let text = one_line(&clip_style::strip_censor(&l.text));
        if text.is_empty() {
            continue; // a line you emptied is gone; nothing is written in its place
        }
        if text.chars().count() > CAPTION_MAX {
            bail!("caption line {} is over {CAPTION_MAX} characters: split it", k + 1);
        }
        let (t0, t1) = (ms(l.t0), ms(l.t1));
        if t1 <= t0 {
            bail!("caption line {} ends before it starts", k + 1);
        }
        if t0 < d.source_in - 0.01 || t1 > d.source_out + 0.01 {
            bail!("caption line {} ({}) is outside the clip", k + 1, vod::hms(t0));
        }
        caps.push(Line { t0, t1, text, conf: l.conf, low: l.low });
    }
    caps.sort_by(|a, b| a.t0.total_cmp(&b.t0));
    d.captions = no_overlap(caps);
    let hook = one_line(&clip_style::strip_censor(&d.hook));
    if hook.contains(['{', '}', '\\']) {
        bail!("the hook can't contain {{ }} or \\ (they are caption codes)");
    }
    if hook.split_whitespace().count() > HOOK_WORDS || hook.chars().count() > HOOK_CHARS {
        bail!("the hook is at most {HOOK_WORDS} words ({HOOK_CHARS} characters)");
    }
    d.hook = hook;
    let lead = d.lead();
    d.first_shot.kind = (if d.teaser { "teaser" } else if lead > 0.0 { "reaction" } else { "action" }).into();
    if d.first_shot.reason.trim().is_empty() {
        d.first_shot.reason = format!("Chosen by you at {}", vod::hms(d.first_shot.at));
    }
    d.analysis = d.analysis.trim().to_string();
    if d.analysis.chars().count() > ANALYSIS_MAX {
        bail!("the analysis is over {ANALYSIS_MAX} characters");
    }
    Ok(d)
}

/// Caption lines (in time order) that never overlap, so the burned-in captions are never drawn on top of each other: a
/// line that starts before the one before it ends cuts that one short when it keeps at least MIN_SHOWN on screen;
/// otherwise the two are merged into one line (both texts, the wider span; unclear if either was).
pub fn no_overlap(lines: Vec<Line>) -> Vec<Line> {
    const MIN_SHOWN: f64 = 0.3;
    let mut out: Vec<Line> = vec![];
    for l in lines {
        match out.last_mut() {
            Some(p) if l.t0 < p.t1 - 0.001 && l.t0 - p.t0 >= MIN_SHOWN => {
                p.t1 = l.t0;
                out.push(l);
            }
            Some(p) if l.t0 < p.t1 - 0.001 => {
                p.text = format!("{} {}", p.text, l.text);
                p.t1 = p.t1.max(l.t1);
                p.low |= l.low;
                p.conf = match (p.conf, l.conf) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
            _ => out.push(l),
        }
    }
    out
}

// ---------- SRT ----------

/// "00:01:02,345".
pub fn srt_time(t: f64) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// A caption's text for an .srt: one paragraph (a blank line would end the cue), nothing a player reads as markup or a
/// timing line (`<b>`, `{\an8}`, `-->`), wrapped to two balanced lines of at most SRT_WIDTH characters when it fits.
pub fn srt_text(text: &str) -> String {
    let t = one_line(text).replace("-->", "→").replace('<', "‹").replace('>', "›").replace('{', "(").replace('}', ")");
    let n = t.chars().count();
    if n <= SRT_WIDTH {
        return t;
    }
    // The space nearest the middle that leaves both halves short enough.
    let spaces: Vec<usize> = t.char_indices().filter(|(_, c)| *c == ' ').map(|(i, _)| i).collect();
    let best = spaces.iter().copied().filter(|&i| t[..i].chars().count() <= SRT_WIDTH && t[i + 1..].chars().count() <= SRT_WIDTH).min_by_key(|&i| (t[..i].chars().count() as i64 - n as i64 / 2).abs());
    if let Some(i) = best {
        return format!("{}\n{}", &t[..i], &t[i + 1..]);
    }
    // Too long for two lines: greedy lines of SRT_WIDTH.
    let mut lines: Vec<String> = vec![String::new()];
    for w in t.split(' ') {
        let last = lines.last_mut().unwrap();
        if !last.is_empty() && last.chars().count() + 1 + w.chars().count() > SRT_WIDTH {
            lines.push(w.to_string());
        } else {
            if !last.is_empty() {
                last.push(' ');
            }
            last.push_str(w);
        }
    }
    lines.join("\n")
}

/// The draft's captions in the short's own time (the opening shot first, then the clip from its in point), inside the
/// short; numbered from 1.
pub fn clip_lines(d: &Draft) -> Vec<(f64, f64, String)> {
    let (shift, end) = (d.lead() - d.source_in, d.length());
    d.captions
        .iter()
        .filter_map(|l| {
            let (a, b) = ((l.t0 + shift).max(0.0), (l.t1 + shift).min(end));
            (b - a >= 0.05 && !l.text.trim().is_empty()).then(|| (a, b, l.text.clone()))
        })
        .collect()
}

pub fn srt(d: &Draft) -> String {
    clip_lines(d).iter().enumerate().map(|(i, (a, b, x))| format!("{}\n{} --> {}\n{}\n\n", i + 1, srt_time(*a), srt_time(*b), srt_text(x))).collect()
}

// ---------- storage ----------

/// The analysis folder of a report id (the same rule as the analysis: plain folder names inside _sources).
fn source_dir(id: &str) -> Result<PathBuf> {
    if !id.starts_with("vod-") || id.len() > 100 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("invalid report id");
    }
    Ok(out_dir().join("_sources").join(id))
}

fn read(p: &Path) -> Option<Value> {
    fs::read_to_string(p).ok().and_then(|s| serde_json::from_str(&s).ok())
}

fn report(id: &str) -> Result<Value> {
    read(&source_dir(id)?.join("report.json")).context("that analysis is gone: press Find clips again")
}

fn candidate(r: &Value, index: usize) -> Result<&Value> {
    r["candidates"].get(index).filter(|c| c.is_object()).context("that moment is not in the analysis")
}

/// What a draft of this pick is checked against.
pub fn ctx_of(r: &Value, c: &Value) -> Ctx {
    let src = &r["source"];
    Ctx {
        duration: r["duration"].as_f64().unwrap_or(0.0),
        reveal: c["beats"]["reveal"].as_f64(),
        facecam: c["layouts"].as_array().is_some_and(|l| l.iter().any(|x| x == "facecam")) || c["facecamBox"].as_array().is_some_and(|b| b.len() == 4),
        local: src["kind"] == "file" && src["pathOrUrl"].as_str().is_some_and(|p| Path::new(p.trim()).is_file()),
    }
}

/// A pick's draft as the analysis suggests it (before you change anything): its in/out, opening shot (at the in point
/// when a suggested one does not fit, or the source is a link), transcript lines and the gameplay layout.
pub fn default_draft(c: &Value, local: bool) -> Draft {
    let f = |v: &Value| v.as_f64().filter(|x| x.is_finite());
    let (a, b) = (f(&c["start"]).unwrap_or(0.0), f(&c["end"]).unwrap_or(0.0));
    let fs = &c["firstShot"];
    let teaser = local && fs["kind"] == "teaser";
    let len = f(&fs["len"]).unwrap_or(1.5).clamp(SHOT_MIN, if teaser { TEASER_MAX } else { SHOT_MAX });
    let mut at = f(&fs["at"]).filter(|_| local).unwrap_or(a);
    if !teaser && (at < a || at + len > b) {
        at = a;
    }
    let captions = c["lines"].as_array().map(|ls| ls.iter().filter_map(|l| serde_json::from_value::<Line>(l.clone()).ok()).filter(|l| l.t1 > a && l.t0 < b).map(|l| Line { t0: l.t0.max(a), t1: l.t1.min(b), ..l }).collect()).unwrap_or_default();
    Draft { source_in: a, source_out: b, first_shot: Shot { at, len, ..Default::default() }, teaser, layout: "gameplay".into(), captions, ..Default::default() }
}

/// A saved entry (this page's, or the engine's, whose fields may be missing or null) over the pick's default draft.
fn from_saved(v: &Value, c: &Value, local: bool) -> Draft {
    let mut d = default_draft(c, local);
    let num = |k: &str| v[k].as_f64().filter(|x| x.is_finite());
    if let Some(x) = num("sourceIn") {
        d.source_in = x;
    }
    if let Some(x) = num("sourceOut") {
        d.source_out = x;
    }
    if v["firstShot"].is_object() {
        if let Ok(s) = serde_json::from_value::<Shot>(v["firstShot"].clone()) {
            d.teaser = s.kind == "teaser";
            d.first_shot = s;
        }
    }
    if let Some(t) = v["useTeaser"].as_bool() {
        d.teaser = t;
    }
    if let Some(l) = v["layout"].as_str() {
        d.layout = l.into();
    }
    if let Some(caps) = v["captions"].as_array() {
        d.captions = caps.iter().filter_map(|l| serde_json::from_value(l.clone()).ok()).collect();
    }
    d.hook = v["hook"].as_str().unwrap_or("").into();
    d.analysis = v["analysis"].as_str().unwrap_or("").into();
    // No opening saved (the engine's trim keeps only in/out): one at the old in point, or now outside, moves to the new one.
    let fs = &mut d.first_shot;
    if !v["firstShot"].is_object() && !d.teaser && ((fs.at - c["start"].as_f64().unwrap_or(fs.at)).abs() < 0.05 || fs.at < d.source_in || fs.at + fs.len > d.source_out) {
        fs.at = d.source_in;
    }
    d
}

/// The drafts.json key of each pick: its window's start, as the engine keys them (so a re-score keeps them); the pick's
/// index when there is no window list.
fn keys(id: &str, n: usize) -> Vec<String> {
    let wins: Vec<Value> = source_dir(id).ok().and_then(|d| read(&d.join("windows.json"))).and_then(|v| v.as_array().cloned()).unwrap_or_default();
    (0..n).map(|i| wins.get(i).and_then(|w| w["from"].as_f64()).map_or_else(|| i.to_string(), |f| format!("{f:.0}"))).collect()
}

fn raw_drafts(id: &str) -> serde_json::Map<String, Value> {
    source_dir(id).ok().and_then(|d| read(&d.join("drafts.json"))).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// Every saved draft of a report, by pick index.
pub fn all(id: &str) -> BTreeMap<usize, Draft> {
    let Ok(r) = report(id) else { return BTreeMap::new() };
    let cands = r["candidates"].as_array().cloned().unwrap_or_default();
    let raw = raw_drafts(id);
    let local = local_video(&r).is_some();
    keys(id, cands.len()).into_iter().enumerate().filter_map(|(i, k)| Some((i, from_saved(raw.get(&k)?, &cands[i], local)))).collect()
}

/// The saved draft of one pick (the build side reads it here).
pub fn get(id: &str, index: usize) -> Option<Draft> {
    all(id).remove(&index)
}

/// Checks and saves a pick's draft; returns it as saved. Fields the engine keeps in the same entry (a title) stay.
pub fn set(id: &str, index: usize, d: &Draft) -> Result<Draft> {
    let r = report(id)?;
    let c = candidate(&r, index)?;
    let d = validate(d, &ctx_of(&r, c))?;
    let key = keys(id, r["candidates"].as_array().map_or(0, Vec::len)).swap_remove(index);
    let mut raw = raw_drafts(id);
    let entry = raw.entry(key).or_insert_with(|| json!({}));
    if !entry.is_object() {
        *entry = json!({});
    }
    let obj = entry.as_object_mut().unwrap();
    for k in ["hook", "analysis"] {
        obj.remove(k); // cleared fields are not written, so an old value must not stay
    }
    if let Value::Object(mine) = serde_json::to_value(&d)? {
        obj.extend(mine);
    }
    fs::write(source_dir(id)?.join("drafts.json"), serde_json::to_string_pretty(&raw)?)?;
    Ok(d)
}

// ---------- re-score after an edit ----------

/// What an edited range cuts that the analysis found (B14): a beat (setup, reveal, reaction) outside the new in/out, or
/// a line that carries the moment (the punchline, or a line marked hook / payoff) cut off or cut in the middle.
pub fn cut_warnings(c: &Value, a: f64, b: f64) -> Vec<String> {
    let out_of = |t: f64| t < a - 0.05 || t > b + 0.05;
    let quote = |t: &str| {
        let t = one_line(t);
        if t.chars().count() > 40 { format!("{}…", t.chars().take(39).collect::<String>()) } else { t }
    };
    let mut w: Vec<String> = vec![];
    for (k, label) in [("setup", "setup"), ("reveal", "reveal (punchline)"), ("reaction", "reaction")] {
        if let Some(t) = c["beats"][k].as_f64().filter(|t| out_of(*t)) {
            w.push(format!("cuts the {label} at {}", vod::hms(t)));
        }
    }
    let lines: Vec<&Value> = c["lines"].as_array().map(|l| l.iter().collect()).unwrap_or_default();
    let punch = c["punchline"].as_array().and_then(|p| Some((p.first()?.as_f64()?, p.get(1)?.as_f64()?)));
    let mut key_lines: Vec<(f64, f64, String, &str)> = vec![];
    if let Some((p0, p1)) = punch {
        let text = lines.iter().find(|l| l["t0"].as_f64().is_some_and(|t| (t - p0).abs() < 0.05)).and_then(|l| l["text"].as_str()).unwrap_or("");
        key_lines.push((p0, p1, text.into(), "punchline"));
    }
    for l in &lines {
        let role = l["role"].as_str().or(l["mark"].as_str()).unwrap_or("");
        if let ("hook" | "payoff", Some(t0), Some(t1)) = (role, l["t0"].as_f64(), l["t1"].as_f64()) {
            if !key_lines.iter().any(|k| (k.0 - t0).abs() < 0.05) {
                key_lines.push((t0, t1, l["text"].as_str().unwrap_or("").into(), role));
            }
        }
    }
    for (t0, t1, text, role) in key_lines {
        let said = if text.is_empty() { String::new() } else { format!(" \"{}\"", quote(&text)) };
        if t1 <= a + 0.05 || t0 >= b - 0.05 {
            w.push(format!("cuts the {role} line{said} ({})", vod::hms(t0)));
        } else if t0 < a - 0.05 || t1 > b + 0.05 {
            w.push(format!("cuts the {role} line{said} in the middle"));
        }
    }
    w
}

/// The engine's re-score of an edited range (Agent E's function plugs in here once merged: it returns the pick's new
/// editorial score, evidence and reasons for in/out). None = this build has no re-score, so the old score stays, marked.
fn engine_rescore(id: &str, index: usize, a: f64, b: f64) -> Option<Value> {
    // The engine's own scoring of the edited range (reads the saved analysis, writes nothing).
    crate::vod::rescore_range(id, index, a, b).ok().and_then(|c| serde_json::to_value(c).ok())
}

/// vod_rescore: the warnings for an edited in/out, and the score for it (re-scored by the engine when it can, else the
/// analysed score marked "not re-scored").
pub fn rescore(id: &str, index: usize, a: f64, b: f64) -> Result<Value> {
    if !(a.is_finite() && b.is_finite()) || b <= a {
        bail!("the clip needs an in point before its out point");
    }
    let r = report(id)?;
    let c = candidate(&r, index)?;
    let warnings = cut_warnings(c, a, b);
    Ok(match engine_rescore(id, index, a, b) {
        Some(v) => json!({"warnings": warnings, "rescored": true, "editorial": v["editorial"], "reasons": v["reasons"], "note": ""}),
        None => json!({"warnings": warnings, "rescored": false, "editorial": c["editorial"], "note": "not re-scored: the score is the analysed range's"}),
    })
}

/// Where exports go unless you choose a folder: "AIYT Drafts" next to the app's output folder (~/Movies on a Mac).
pub fn default_folder() -> PathBuf {
    out_dir().parent().map(|p| p.join("AIYT Drafts")).unwrap_or_else(|| out_dir().join("Drafts"))
}

/// An AI writer for the optional analysis: the clips writer, when it is installed (or the Gemini key is set). Nothing
/// else needs one; without it the analysis is yours to write.
pub fn writer_ready(s: &Settings) -> bool {
    match s.pick("clips").0.as_str() {
        "" => false,
        "gemini" => !s.gemini_key.trim().is_empty(),
        w => crate::on_path(w),
    }
}

/// The review page's extra state: saved drafts, the platform safe zones (for the preview overlay), whether an AI writer
/// can draft the analysis, and the default export folder.
pub fn state(s: &Settings, id: &str) -> Result<Value> {
    source_dir(id)?;
    let drafts: BTreeMap<String, Draft> = all(id).into_iter().map(|(k, d)| (k.to_string(), d)).collect();
    Ok(json!({"drafts": drafts, "safe": clip_style::safe_zones(), "writer": writer_ready(s), "folder": default_folder()}))
}

// ---------- frames for the opening shot ----------

/// The file of a "file" source, when it is still there.
fn local_video(r: &Value) -> Option<PathBuf> {
    let p = PathBuf::from(r["source"]["pathOrUrl"].as_str()?.trim());
    (r["source"]["kind"] == "file" && p.is_file()).then_some(p)
}

/// Times worth a thumbnail (seconds of the source, labelled): the clip's start, the opening shot and each beat, each
/// with the second after it; quarters of the clip when there are no beats. Close ones are merged; at most FRAMES_MAX.
pub fn frame_times(c: &Value, d: Option<&Draft>, duration: f64) -> Vec<(f64, String)> {
    let f = |v: &Value| v.as_f64().filter(|x| x.is_finite());
    let (a, b) = match d {
        Some(d) => (d.source_in, d.source_out),
        None => (f(&c["sourceIn"]).or(f(&c["start"])).unwrap_or(0.0), f(&c["sourceOut"]).or(f(&c["end"])).unwrap_or(0.0)),
    };
    let mut anchors: Vec<(f64, &str)> = vec![(a, "start")];
    if let Some(at) = d.map(|d| d.first_shot.at).or(f(&c["firstShot"]["at"])) {
        anchors.push((at, "opening"));
    }
    let beats: Vec<(f64, &str)> = ["setup", "reveal", "reaction"].iter().filter_map(|k| Some((f(&c["beats"][*k])?, *k))).collect();
    if beats.is_empty() && b > a {
        anchors.extend([0.25, 0.5, 0.75].map(|q| (a + (b - a) * q, "")));
    }
    anchors.extend(beats);
    let top = if duration > 0.0 { duration - 0.1 } else { f64::MAX };
    let mut out: Vec<(f64, String)> = vec![];
    for (t, label) in anchors.into_iter().flat_map(|(t, l)| [(t, l), (t + 1.0, "")]) {
        let t = ms(t.clamp(0.0, top.max(0.0)));
        if out.iter().any(|(x, _)| (x - t).abs() < 0.4) {
            continue;
        }
        out.push((t, label.to_string()));
    }
    out.truncate(FRAMES_MAX);
    out.sort_by(|x, y| x.0.total_cmp(&y.0));
    out
}

/// Small frames of the video file around a pick's beats, made with ffmpeg here (kept in the analysis folder):
/// [{t, path, label}]. A link's frames are not kept, so it has none.
pub fn frames(id: &str, index: usize) -> Result<Vec<Value>> {
    let r = report(id)?;
    let c = candidate(&r, index)?;
    let Some(video) = local_video(&r) else { bail!("frames come from the video file, and this video is a link (only its clips are downloaded)") };
    let dir = source_dir(id)?.join("frames");
    fs::create_dir_all(&dir)?;
    let d = get(id, index);
    let mut out = vec![];
    for (t, label) in frame_times(c, d.as_ref(), r["duration"].as_f64().unwrap_or(0.0)) {
        let name = format!("f-{}.jpg", (t * 1000.0).round() as u64);
        if !dir.join(&name).exists() {
            let vf = format!("scale=-2:{FRAME_H}");
            if media::ffmpeg(&dir, &["-ss", &format!("{t:.3}"), "-i", &video.to_string_lossy(), "-frames:v", "1", "-vf", &vf, "-q:v", "6", &name]).is_err() || !dir.join(&name).exists() {
                continue; // past the end of the file, or an unreadable spot
            }
        }
        out.push(json!({"t": t, "path": dir.join(&name), "label": label}));
    }
    Ok(out)
}

// ---------- original analysis ----------

/// One or two sentences of original analysis by the AI writer, from the clip's transcript lines (only when a writer is
/// set up; you edit or clear it before export).
pub fn draft_analysis(s: &Settings, id: &str, index: usize) -> Result<String> {
    if !writer_ready(s) {
        bail!("no AI writer is set up: write the analysis yourself, or leave it empty");
    }
    let r = report(id)?;
    let c = candidate(&r, index)?;
    let d = get(id, index);
    let said: Vec<String> = match &d {
        Some(d) => d.captions.iter().map(|l| l.text.clone()).collect(),
        None => c["lines"].as_array().map(|l| l.iter().filter_map(|x| x["text"].as_str().map(String::from)).collect()).unwrap_or_default(),
    };
    let reasons: Vec<&str> = c["reasons"].as_array().map(|r| r.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let prompt = format!(
        "Write ONE or TWO short sentences of original analysis to post with a short clip from a stream. Say why the moment \
         works or what to notice (the decision, the timing, the reaction); do NOT describe what is on screen, do NOT quote \
         anything that is not in the transcript, and do not invent events. Plain text only, no hashtags, under 300 \
         characters.\n\nWhy it was picked: {}\nTranscript of the clip (may contain recognition errors):\n{}",
        reasons.join("; "),
        said.join("\n").chars().take(3000).collect::<String>()
    );
    let text = one_line(&llm::generate(s, "clips", &prompt)?);
    Ok(text.trim_matches('"').chars().take(ANALYSIS_MAX).collect())
}

// ---------- export ----------

/// A file name from a title: lower-case letters, digits and dashes.
fn slug(t: &str) -> String {
    let s: String = t.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    let s = s.split('-').filter(|x| !x.is_empty()).collect::<Vec<_>>().join("-");
    let s: String = s.chars().take(60).collect();
    if s.is_empty() { "clip".into() } else { s }
}

/// The facecam corner for the split layout, from the facecam box (x, y, w, h, 0-1): the corner its centre is in.
pub fn corner(bx: Option<[f64; 4]>) -> &'static str {
    match bx {
        Some([x, y, w, h]) => match (x + w / 2.0 < 0.5, y + h / 2.0 < 0.5) {
            (true, true) => "tl",
            (false, true) => "tr",
            (true, false) => "bl",
            (false, false) => "br",
        },
        None => "br",
    }
}

/// The job folder goes when the export is done (or fails): exports never wait in the Library to be posted.
struct Scratch(String);
impl Drop for Scratch {
    fn drop(&mut self) {
        if let Ok(d) = pipeline::job_dir(&self.0) {
            let _ = fs::remove_dir_all(d);
        }
    }
}

/// Renders the ticked drafts (pick indexes) into `folder` (default_folder() when empty): <name>.mp4 (1080x1920), <name>.srt
/// and <name>.txt (title, your analysis, the credit). One failing draft does not stop the others.
pub fn export(s: &Settings, id: &str, picks: &[usize], folder: &str, log: &dyn Fn(&str)) -> Result<Value> {
    let linked: Vec<String> = crate::settings::channels().into_iter().map(|c| c.id).collect();
    export_with(s, id, picks, folder, &linked, log)
}

pub fn export_with(s: &Settings, id: &str, picks: &[usize], folder: &str, linked: &[String], log: &dyn Fn(&str)) -> Result<Value> {
    if picks.is_empty() {
        bail!("tick at least one draft to export");
    }
    let folder = if folder.trim().is_empty() { default_folder() } else { PathBuf::from(folder.trim()) };
    if !folder.is_absolute() {
        bail!("choose a full folder path for the export");
    }
    fs::create_dir_all(&folder).with_context(|| format!("could not make the folder {}", folder.display()))?;
    let mut picks = picks.to_vec();
    picks.sort_unstable();
    picks.dedup();
    let (mut done, mut failed) = (vec![], vec![]);
    for (k, i) in picks.iter().enumerate() {
        llm::check_cancel()?;
        log(&format!("▶ Export {}/{}: draft {}", k + 1, picks.len(), i + 1));
        match export_one(s, id, *i, &folder, linked, log) {
            Ok(v) => {
                log(&format!("  saved {}", v["mp4"].as_str().unwrap_or("")));
                done.push(v);
            }
            Err(e) if llm::cancelled() => return Err(e),
            Err(e) => {
                log(&format!("✖ draft {}: {e:#}", i + 1));
                failed.push(json!({"index": i, "error": format!("{e:#}")}));
            }
        }
    }
    Ok(json!({"folder": folder, "exported": done, "failed": failed}))
}

fn export_one(s: &Settings, id: &str, index: usize, folder: &Path, linked: &[String], log: &dyn Fn(&str)) -> Result<Value> {
    let r = report(id)?;
    let c = candidate(&r, index)?;
    let typed = vod::load_report(id)?;
    let src = typed.source.clone();
    vod::check_source(&src, linked)?; // the same rights gate as Make
    if c["blocked"] == true {
        bail!("this moment is blocked");
    }
    let saved = get(id, index).context("this pick has no saved draft: open Edit and save it first")?;
    let ctx = ctx_of(&r, c);
    let d = validate(&saved, &ctx)?;
    let dir = source_dir(id)?;
    let meta = read(&dir.join("vod.json")).unwrap_or(Value::Null);
    let (title, channel) = (meta["title"].as_str().unwrap_or("").to_string(), meta["channel"].as_str().unwrap_or("").to_string());
    let title = if title.is_empty() { src.path_or_url.rsplit(['/', '\\']).next().unwrap_or("video").to_string() } else { title };
    let wins: Vec<vod::Window> = read(&dir.join("windows.json")).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    let win = wins.get(index).cloned().unwrap_or_default();
    let mut cand = typed.candidates.get(index).cloned().context("that moment is not in the analysis")?;
    (cand.start, cand.end) = (d.source_in, d.source_out);

    // The job, set up as Make sets one up; held for posting by hand, and removed when done.
    let _pin = crate::settings::pin_channel(&src.channel_id);
    let label = format!("{title} at {} (export)", vod::hms(d.source_in));
    let job = pipeline::create_job_with(&label, &[], "", 0)?;
    let _scratch = Scratch(job.clone());
    let mut st = pipeline::load_state(&job)?;
    (st.source_url, st.source_title, st.source_channel) = (src.path_or_url.clone(), title.clone(), channel.clone());
    (st.group, st.part, st.parts, st.vod) = (job.clone(), 1, 1, id.to_string());
    let bx: Option<[f64; 4]> = serde_json::from_value(c["facecamBox"].clone()).ok();
    (st.layout, st.corner) = if d.layout == "facecam" { ("split".into(), corner(bx).into()) } else { ("blur".into(), "br".into()) };
    (st.rights, st.permission, st.channel_id, st.by_hand) = (src.rights.clone(), src.authorized_by.clone().unwrap_or_default(), src.channel_id.clone(), true);
    pipeline::save_state(&job, &st)?;
    let jd = pipeline::job_dir(&job)?;

    // The draft applied: the plain local moment with your times and words (no writer), your captions, the opening shot.
    let lead = d.lead();
    let mut script = vod::fallback_moment(&cand, &win, &title);
    let credit = vod::credit(&src, &title, &channel);
    let about = if d.analysis.is_empty() { String::new() } else { format!("{}\n\n", d.analysis) };
    let auto_hook = clip_style::strip_censor(script["hook"].as_str().unwrap_or(""));
    script["hook"] = json!(if d.hook.is_empty() { auto_hook } else { d.hook.clone() });
    script["title"] = json!(clip_style::strip_censor(script["title"].as_str().unwrap_or("")));
    script["start"] = json!(d.source_in - lead);
    script["end"] = json!(d.source_out);
    script["description"] = json!(format!("{about}{}{credit}", script["description"].as_str().unwrap_or("")));
    script["hud_boxes"] = json!(win.boxes);
    script["draft"] = json!(true);
    if let Some(t) = ctx.reveal.filter(|t| *t > d.source_in && *t < d.source_out) {
        script["payoff"] = json!(t); // the punch-in lands on the punchline
    }
    fs::write(jd.join("script.json"), serde_json::to_string_pretty(&script)?)?;
    fs::write(jd.join("cut.words.srt"), clip_style::to_srt(&clip_lines(&d)))?;
    let srt_text = srt(&d);
    fs::write(jd.join("cut.srt"), &srt_text)?;
    if lead > 0.0 {
        let video = local_video(&r).context("the video file is gone")?;
        log(&format!("  opening shot {} ({:.1} s), then {} – {}", vod::hms(d.first_shot.at), lead, vod::hms(d.source_in), vod::hms(d.source_out)));
        opener_cut(s, &jd, &video, &d)?;
    }
    pipeline::build_job(s, &job, log)?;

    // Next to each other in the folder, never over an earlier export.
    let base = slug(&format!("{title} {}", vod::hms(d.source_in)));
    let name = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).find(|n| !folder.join(format!("{n}.mp4")).exists()).unwrap_or(base);
    let (mp4, srt_path, txt) = (folder.join(format!("{name}.mp4")), folder.join(format!("{name}.srt")), folder.join(format!("{name}.txt")));
    fs::copy(jd.join("short.mp4"), &mp4).context("the render made no short.mp4")?;
    fs::write(&srt_path, srt_text)?;
    let shown = script["title"].as_str().unwrap_or(&title).to_string();
    fs::write(&txt, format!("{shown}\n\n{about}{}\n", credit.trim()))?;
    Ok(json!({"index": index, "mp4": mp4, "srt": srt_path, "txt": txt, "seconds": d.length()}))
}

/// cut.mp4 when the opening shot plays first: that shot, then the clip, both from the video file.
fn opener_cut(s: &Settings, jd: &Path, video: &Path, d: &Draft) -> Result<()> {
    let v = video.to_string_lossy().to_string();
    let audio = media::has_audio(video.parent().unwrap_or(Path::new(".")), &v);
    let filter = if audio { "[0:v][0:a][1:v][1:a]concat=n=2:v=1:a=1[v][a]" } else { "[0:v][1:v]concat=n=2:v=1:a=0[v]" };
    let pre: Vec<String> = [
        "-ss", &format!("{:.3}", d.first_shot.at), "-t", &format!("{:.3}", d.first_shot.len), "-i", &v,
        "-ss", &format!("{:.3}", d.source_in), "-t", &format!("{:.3}", d.source_out - d.source_in), "-i", &v,
        "-filter_complex", filter, "-map", "[v]",
    ]
    .map(String::from)
    .to_vec();
    let mut post = vec![];
    if audio {
        post.extend(["-map", "[a]", "-c:a", "aac"]);
    }
    post.push("cut.mp4");
    media::encode(s, jd, pre, &post)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Ctx {
        Ctx { duration: 600.0, reveal: Some(130.0), facecam: false, local: true }
    }

    fn draft() -> Draft {
        Draft {
            source_in: 106.0,
            source_out: 143.0,
            first_shot: Shot { at: 106.0, len: 1.5, ..Default::default() },
            teaser: false,
            layout: "gameplay".into(),
            captions: vec![Line { t0: 120.0, t1: 122.5, text: "  look at  that\ntan ".into(), low: false, conf: None }, Line { t0: 110.0, t1: 112.0, text: "first".into(), low: true, conf: None }],
            hook: String::new(),
            analysis: "".into(),
        }
    }

    #[test]
    fn a_good_draft_is_tidied_not_changed() {
        let d = validate(&draft(), &ctx()).unwrap();
        assert_eq!(d.captions.len(), 2);
        assert_eq!(d.captions[0].text, "first", "in time order");
        assert!(d.captions[0].low, "the low flag is kept");
        assert_eq!(d.captions[1].text, "look at that tan", "spaces and line breaks made one space, words unchanged");
        assert_eq!(d.length(), 37.0);
    }

    #[test]
    fn times_must_be_inside_the_source() {
        let bad = |f: &dyn Fn(&mut Draft)| {
            let mut d = draft();
            f(&mut d);
            validate(&d, &ctx()).unwrap_err().to_string()
        };
        assert!(bad(&|d| d.source_in = -1.0).contains("inside the video"));
        assert!(bad(&|d| d.source_out = 700.0).contains("inside the video"));
        assert!(bad(&|d| d.source_out = 108.0).contains("at least 5"));
        assert!(bad(&|d| d.source_out = f64::NAN).contains("not a number"));
        assert!(bad(&|d| (d.source_in, d.source_out, d.first_shot.at) = (100.0, 195.0, 100.0)).contains("over the 90 s cap"));
    }

    #[test]
    fn the_opening_shot_is_inside_the_clip_or_a_truthful_teaser() {
        let mut d = draft();
        d.first_shot = Shot { at: 100.0, len: 1.5, ..Default::default() };
        assert!(validate(&d, &ctx()).unwrap_err().to_string().contains("inside the clip"));
        d.first_shot = Shot { at: 141.0, len: 3.0, ..Default::default() };
        assert!(validate(&d, &ctx()).unwrap_err().to_string().contains("inside the clip"), "it must end inside the clip too");
        d.first_shot = Shot { at: 125.0, len: 2.0, ..Default::default() };
        assert_eq!(validate(&d, &ctx()).unwrap().lead(), 2.0, "a shot from inside plays first");
        d.teaser = true;
        d.first_shot = Shot { at: 129.0, len: 2.0, ..Default::default() };
        assert!(validate(&d, &ctx()).unwrap_err().to_string().contains("punchline"));
        d.first_shot = Shot { at: 131.0, len: 2.0, ..Default::default() };
        assert!(validate(&d, &ctx()).is_ok(), "the reaction after the punchline may tease");
        d.first_shot = Shot { at: 50.0, len: 4.0, ..Default::default() };
        assert!(validate(&d, &ctx()).unwrap_err().to_string().contains("at most 3"));
        d.first_shot = Shot { at: 50.0, len: 0.2, ..Default::default() };
        assert!(validate(&d, &ctx()).unwrap_err().to_string().contains("0.5-5"));
        d.first_shot = Shot { at: 50.0, len: 2.0, ..Default::default() };
        assert!(validate(&d, &Ctx { local: false, ..ctx() }).unwrap_err().to_string().contains("needs the video file"));
        d.first_shot = Shot { at: 106.0, len: 2.0, ..Default::default() };
        assert!(validate(&d, &Ctx { local: false, ..ctx() }).is_ok(), "a link's clip may simply start with its shot");
        // The cap counts the opening shot.
        let mut d = draft();
        (d.source_in, d.source_out, d.teaser, d.first_shot) = (100.0, 189.0, true, Shot { at: 50.0, len: 2.0, ..Default::default() });
        assert!(validate(&d, &ctx()).unwrap_err().to_string().contains("over the 90 s cap"));
    }

    #[test]
    fn facecam_only_when_one_was_found() {
        let mut d = draft();
        d.layout = "facecam".into();
        assert!(validate(&d, &ctx()).unwrap_err().to_string().contains("no facecam"));
        assert_eq!(validate(&d, &Ctx { facecam: true, ..ctx() }).unwrap().layout, "facecam");
        d.layout = "split".into();
        assert!(validate(&d, &ctx()).is_err());
        d.layout = String::new();
        assert_eq!(validate(&d, &ctx()).unwrap().layout, "gameplay");
        assert_eq!(corner(Some([0.7, 0.05, 0.25, 0.25])), "tr");
        assert_eq!(corner(Some([0.02, 0.7, 0.25, 0.25])), "bl");
        assert_eq!(corner(None), "br");
    }

    #[test]
    fn captions_are_checked_never_written() {
        let mut d = draft();
        d.captions.push(Line { t0: 130.0, t1: 131.0, text: "   ".into(), low: true, conf: None });
        assert_eq!(validate(&d, &ctx()).unwrap().captions.len(), 2, "an emptied line is dropped, nothing put in its place");
        d.captions.push(Line { t0: 130.0, t1: 131.0, text: "x".repeat(CAPTION_MAX + 1), low: false, conf: None });
        assert!(validate(&d, &ctx()).unwrap_err().to_string().contains("over 120 characters"));
        d.captions.pop();
        d.captions.push(Line { t0: 131.0, t1: 130.0, text: "back".into(), low: false, conf: None });
        assert!(validate(&d, &ctx()).unwrap_err().to_string().contains("ends before it starts"));
        d.captions.pop();
        d.captions.push(Line { t0: 140.0, t1: 150.0, text: "late".into(), low: false, conf: None });
        assert!(validate(&d, &ctx()).unwrap_err().to_string().contains("outside the clip"));
        d.captions.pop();
        d.analysis = "a".repeat(ANALYSIS_MAX + 1);
        assert!(validate(&d, &ctx()).unwrap_err().to_string().contains("analysis"));
        let mut many = draft();
        many.captions = vec![Line { t0: 110.0, t1: 111.0, text: "a".into(), low: false, conf: None }; CAPTIONS_MAX + 1];
        assert!(validate(&many, &ctx()).is_err());
    }

    #[test]
    fn srt_timing_format() {
        assert_eq!(srt_time(0.0), "00:00:00,000");
        assert_eq!(srt_time(3725.5004), "01:02:05,500");
        assert_eq!(srt_time(59.9996), "00:01:00,000");
        assert_eq!(srt_time(-2.0), "00:00:00,000");
        let mut d = validate(&draft(), &ctx()).unwrap();
        let s = srt(&d);
        assert_eq!(s, "1\n00:00:04,000 --> 00:00:06,000\nfirst\n\n2\n00:00:14,000 --> 00:00:16,500\nlook at that tan\n\n");
        // The opening shot plays first: every line moves later by its length.
        (d.teaser, d.first_shot) = (true, Shot { at: 50.0, len: 2.0, ..Default::default() });
        assert!(srt(&d).starts_with("1\n00:00:06,000 --> 00:00:08,000\nfirst\n"), "{}", srt(&d));
        // Lines are clamped to the short.
        d.captions = vec![Line { t0: 106.0, t1: 143.0, text: "whole".into(), low: false, conf: None }];
        assert!(srt(&d).contains("00:00:02,000 --> 00:00:39,000"), "{}", srt(&d));
    }

    #[test]
    fn srt_wraps_and_escapes() {
        assert_eq!(srt_text("short line"), "short line");
        let w = srt_text("this caption is quite a lot longer than forty two characters");
        let lines: Vec<&str> = w.lines().collect();
        assert_eq!(lines.len(), 2, "{w}");
        assert!(lines.iter().all(|l| l.chars().count() <= SRT_WIDTH), "{w}");
        assert!((lines[0].len() as i64 - lines[1].len() as i64).abs() <= 12, "balanced: {w}");
        let long = srt_text(&"word ".repeat(40));
        assert!(long.lines().count() >= 3 && long.lines().all(|l| l.chars().count() <= SRT_WIDTH), "{long}");
        assert_eq!(srt_text("a --> b <i>x</i> {\\an8}\n\nnext"), "a → b ‹i›x‹/i› (\\an8) next");
        assert!(!srt_text("one\r\n\r\ntwo").contains('\n'), "a blank line would end the cue");
        assert_eq!(srt_text("héllo wörld ünïcode ✓").chars().count(), 21, "unicode is kept");
    }

    #[test]
    fn thumbnails_sit_around_the_beats() {
        let c = json!({"start": 100.0, "end": 140.0, "firstShot": {"at": 104.0}, "beats": {"setup": 110.0, "reveal": 120.0, "reaction": 122.0}});
        let t = frame_times(&c, None, 600.0);
        let at: Vec<f64> = t.iter().map(|x| x.0).collect();
        for want in [100.0, 104.0, 110.0, 120.0, 122.0] {
            assert!(at.contains(&want), "{want} in {at:?}");
        }
        assert!(at.windows(2).all(|w| w[1] - w[0] >= 0.4), "{at:?}");
        assert!(t.len() <= FRAMES_MAX);
        assert_eq!(t.iter().find(|x| x.0 == 120.0).unwrap().1, "reveal");
        // No beats: quarters of the clip; never past the end of the video.
        let t = frame_times(&json!({"start": 0.0, "end": 40.0}), None, 40.0);
        assert!(t.iter().any(|x| x.0 == 20.0) && t.iter().all(|x| x.0 <= 39.9), "{t:?}");
    }

    #[test]
    fn hook_text_is_short_and_has_no_caption_codes() {
        let with = |h: &str| validate(&Draft { hook: h.into(), ..draft() }, &ctx());
        assert_eq!(with("  Wait   for the tan ").unwrap().hook, "Wait for the tan");
        assert_eq!(with("").unwrap().hook, "", "empty = the automatic hook");
        assert!(with("one two three four five six seven eight").unwrap_err().to_string().contains("at most 7 words"));
        assert!(with(&"x".repeat(61)).unwrap_err().to_string().contains("at most 7 words"));
        for bad in [r"{\an8}hi", "a } b", r"back\slash", r"\N new line"] {
            assert!(with(bad).unwrap_err().to_string().contains("caption codes"), "{bad}");
        }
        assert_eq!(with(r"Holy [\h__\h] bro").unwrap().hook, "Holy bro", "censor marks go before the check");
    }

    #[test]
    fn censor_marks_leave_captions() {
        let mut d = draft();
        d.captions = vec![
            Line { t0: 110.0, t1: 112.0, text: r"Holy [\h__\h] bro".into(), conf: None, low: false },
            Line { t0: 113.0, t1: 114.0, text: "[__]".into(), conf: None, low: true },
        ];
        let v = validate(&d, &ctx()).unwrap();
        assert_eq!(v.captions.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Holy bro"], "a line that was only a mark is gone");
        assert!(!srt(&v).contains("__"));
    }

    #[test]
    fn caption_lines_never_overlap() {
        let l = |t0: f64, t1: f64, text: &str| Line { t0, t1, text: text.into(), conf: Some(0.9), low: false };
        // Shift: the earlier line ends where the next starts.
        let out = no_overlap(vec![l(110.0, 113.0, "first"), l(112.0, 114.0, "second")]);
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].t1, out[1].t0), (112.0, 112.0));
        // Merge: the next starts almost with it (it would show for under 0.3 s).
        let mut low = l(110.1, 112.0, "same time");
        (low.low, low.conf) = (true, Some(0.4));
        let out = no_overlap(vec![l(110.0, 111.5, "both"), low, l(112.0, 113.0, "after")]);
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!((out[0].text.as_str(), out[0].t1, out[0].low, out[0].conf), ("both same time", 112.0, true, Some(0.4)));
        // Through validate and the .srt: in order, never overlapping.
        let mut d = draft();
        d.captions = vec![l(120.0, 124.0, "c"), l(110.0, 115.0, "a"), l(114.0, 118.0, "b")];
        let v = validate(&d, &ctx()).unwrap();
        assert!(v.captions.windows(2).all(|w| w[0].t1 <= w[1].t0), "{:?}", v.captions);
        let cl = clip_lines(&v);
        assert!(cl.windows(2).all(|w| w[0].1 <= w[1].0), "{cl:?}");
    }

    #[test]
    fn an_edit_that_cuts_the_story_is_flagged() {
        let c = json!({"start": 100.0, "end": 140.0, "beats": {"setup": 104.0, "reveal": 120.0, "reaction": 123.0}, "punchline": [119.5, 121.5],
            "lines": [{"t0": 101.0, "t1": 103.0, "text": "get in the bed", "role": "hook"}, {"t0": 119.5, "t1": 121.5, "text": "So it's a deep tan."}]});
        assert!(cut_warnings(&c, 100.0, 140.0).is_empty(), "the analysed range cuts nothing");
        let w = cut_warnings(&c, 105.0, 140.0);
        assert!(w.iter().any(|x| x.starts_with("cuts the setup at 1:44")), "{w:?}");
        assert!(w.iter().any(|x| x.contains("hook line \"get in the bed\"")), "{w:?}");
        let w = cut_warnings(&c, 100.0, 121.0);
        assert!(w.iter().any(|x| x.contains("reaction at 2:03")), "{w:?}");
        assert!(w.iter().any(|x| x == "cuts the punchline line \"So it's a deep tan.\" in the middle"), "{w:?}");
        let w = cut_warnings(&c, 100.0, 118.0);
        assert!(w.iter().any(|x| x.contains("reveal (punchline)")) && w.iter().any(|x| x.starts_with("cuts the punchline line") && !x.contains("middle")), "{w:?}");
        // Without beats or lines (an older report): nothing to warn about.
        assert!(cut_warnings(&json!({"start": 1.0, "end": 9.0}), 2.0, 8.0).is_empty());
    }

    #[test]
    fn drafts_share_the_engines_file() {
        let _ = crate::settings::OUT_DIR.set(std::env::temp_dir().join("aiyt-drafts-unit"));
        let id = "vod-file-unit-shared";
        let dir = out_dir().join("_sources").join(id);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cand = |s: f64| json!({"start": s, "end": s + 30.0, "beats": {"reveal": s + 20.0}, "firstShot": {"at": s + 22.0, "len": 1.5, "kind": "reaction"},
            "lines": [{"t0": s + 2.0, "t1": s + 4.0, "text": "hi", "conf": 0.9, "low": false}]});
        fs::write(dir.join("report.json"), json!({"id": id, "source": {"kind": "url", "pathOrUrl": "https://youtu.be/x", "rights": "own"}, "duration": 4000.0, "candidates": [cand(1000.0), cand(2000.0)]}).to_string()).unwrap();
        fs::write(dir.join("windows.json"), json!([{"from": 995.0, "to": 1040.0}, {"from": 1995.2, "to": 2040.0}]).to_string()).unwrap();
        // What the engine's trim writes: only in/out, the rest null, keyed by the window start; plus its own title.
        fs::write(dir.join("drafts.json"), json!({"1995": {"sourceIn": 2001.0, "sourceOut": 2029.0, "firstShot": null, "useTeaser": null, "layout": null, "captions": null, "hook": null, "title": "Mine"}}).to_string()).unwrap();
        let all = all(id);
        assert_eq!(all.keys().copied().collect::<Vec<_>>(), [1], "keyed by window start, read back by index");
        let d = &all[&1];
        assert_eq!((d.source_in, d.source_out, d.layout.as_str(), d.captions.len()), (2001.0, 2029.0, "gameplay", 1), "missing fields come from the pick");
        assert_eq!(d.first_shot.at, 2001.0, "a link opens at its in point");
        let saved = set(id, 1, &Draft { hook: "Deep tan".into(), ..d.clone() }).unwrap();
        assert_eq!(saved.first_shot.kind, "action");
        let raw: Value = serde_json::from_str(&fs::read_to_string(dir.join("drafts.json")).unwrap()).unwrap();
        let e = &raw["1995"];
        assert_eq!((e["title"].as_str(), e["hook"].as_str(), e["useTeaser"].as_bool(), e["firstShot"]["kind"].as_str()), (Some("Mine"), Some("Deep tan"), Some(false), Some("action")), "{raw}");
        assert_eq!(e["captions"][0]["conf"], 0.9, "the engine's confidence is kept");
        assert!(e.get("teaser").is_none());
        set(id, 1, &Draft { hook: String::new(), ..saved }).unwrap();
        let raw: Value = serde_json::from_str(&fs::read_to_string(dir.join("drafts.json")).unwrap()).unwrap();
        assert!(raw["1995"].get("hook").is_none(), "a cleared hook is gone");
        set(id, 0, &default_draft(&cand(1000.0), false)).unwrap();
        assert!(fs::read_to_string(dir.join("drafts.json")).unwrap().contains("\"995\""));
        let r = rescore(id, 1, 2001.0, 2015.0).unwrap();
        assert_eq!((r["rescored"].as_bool(), r["note"].as_str().unwrap().starts_with("not re-scored")), (Some(false), true));
        assert!(r["warnings"][0].as_str().unwrap().contains("reveal"), "{r}");
        assert!(rescore(id, 1, 20.0, 10.0).is_err());
    }

    #[test]
    fn slugs_are_plain_file_names() {
        assert_eq!(slug("GTA 6: Heist / Night? 1:00:02"), "gta-6-heist-night-1-00-02");
        assert_eq!(slug("///"), "clip");
        assert!(!slug(&"..".repeat(50)).contains('.'));
    }
}

/// A real export, end to end: a 60 s test video as your own file, a draft with a teaser and edited captions, exported to a
/// temp folder through the clip build: `cargo test vod_draft_export_live -- --ignored --nocapture`. Uses ffmpeg only
/// (no Whisper: the captions are the draft's; no writer; no voice).
#[cfg(test)]
#[test]
#[ignore]
fn vod_draft_export_live() {
    let tmp = std::env::temp_dir().join("aiyt-draft-export");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("out/_sources/vod-file-test")).unwrap();
    let _ = crate::settings::OUT_DIR.set(tmp.join("out"));
    let src = tmp.join("stream.mp4");
    media::ffmpeg(&tmp, &["-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=30:d=60", "-f", "lavfi", "-i", "sine=frequency=440:duration=60", "-shortest", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "stream.mp4"]).unwrap();
    let dir = tmp.join("out/_sources/vod-file-test");
    let cand = json!({"start": 10.0, "end": 35.0, "fitScore": 70, "editorial": {"hook": 20, "clarity": 18, "payoff": 22, "readability": 10, "total": 70},
        "beats": {"setup": 12.0, "reveal": 25.0, "reaction": 27.0}, "firstShot": {"at": 27.0, "len": 1.5, "kind": "teaser"},
        "lines": [{"t0": 12.0, "t1": 14.0, "text": "here we go", "conf": 0.9, "low": false}], "layouts": ["gameplay", "facecam"], "facecamBox": [0.75, 0.7, 0.2, 0.25]});
    let report = json!({"id": "vod-file-test", "source": {"kind": "file", "pathOrUrl": src, "rights": "own", "channelId": "c1"}, "duration": 60.0, "candidates": [cand]});
    fs::write(dir.join("report.json"), report.to_string()).unwrap();
    fs::write(dir.join("vod.json"), json!({"title": "Test stream", "channel": "Me", "duration": 60.0}).to_string()).unwrap();
    let d = Draft {
        source_in: 10.0,
        source_out: 35.0,
        first_shot: Shot { at: 27.0, len: 1.5, ..Default::default() },
        teaser: true,
        layout: "facecam".into(),
        captions: vec![Line { t0: 12.0, t1: 14.0, text: "here we go, my edit".into(), low: false, conf: None }, Line { t0: 20.0, t1: 23.0, text: "typed by me".into(), low: true, conf: None }, Line { t0: 22.0, t1: 24.0, text: r"no [\h__\h] way".into(), low: false, conf: None }],
        hook: "Wait for it".into(),
        analysis: "The timing is the whole joke.".into(),
    };
    assert!(set("vod-file-test", 0, &Draft { first_shot: Shot { at: 24.5, len: 1.5, ..Default::default() }, ..d.clone() }).is_err(), "a teaser over the punchline is refused");
    set("vod-file-test", 0, &d).unwrap();
    let frames = frames("vod-file-test", 0).unwrap();
    assert!(frames.len() >= 5 && frames.iter().all(|f| Path::new(f["path"].as_str().unwrap()).is_file()), "{frames:?}");
    let out = tmp.join("exports");
    let s = Settings::default();
    let r = export_with(&s, "vod-file-test", &[0], &out.to_string_lossy(), &["c1".into()], &|m| println!("{m}")).unwrap();
    println!("{r:#}");
    assert_eq!(r["exported"].as_array().unwrap().len(), 1, "{r}");
    let mp4 = PathBuf::from(r["exported"][0]["mp4"].as_str().unwrap());
    let probe = String::from_utf8_lossy(&llm::run(llm::command("ffprobe").args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0"]).arg(&mp4), "ffprobe").unwrap()).trim().to_string();
    assert_eq!(probe, "1080,1920");
    let dur = media::duration(&mp4).unwrap();
    assert!((dur - 26.5).abs() < 0.6, "teaser 1.5 s + clip 25 s: {dur}");
    let srt = fs::read_to_string(mp4.with_extension("srt")).unwrap();
    assert!(srt.starts_with("1\n00:00:03,500 --> 00:00:05,500\nhere we go, my edit\n"), "{srt}");
    // B7 / B13: the overlapping line cut the one before it short; the censor mark is gone.
    assert!(srt.contains("2\n00:00:11,500 --> 00:00:13,500\ntyped by me\n\n3\n00:00:13,500 --> 00:00:15,500\nno way\n"), "{srt}");
    assert!(!srt.contains("__"), "{srt}");
    assert!(fs::read_to_string(mp4.with_extension("txt")).unwrap().contains("The timing is the whole joke."));
    assert!(fs::read_dir(tmp.join("out")).unwrap().filter_map(|e| e.ok()).all(|e| e.file_name() == "_sources"), "the job folder is gone");
    media::ffmpeg(&out, &["-ss", "4", "-i", &mp4.to_string_lossy(), "-frames:v", "1", "frame-4s.jpg"]).unwrap();
}

/// The same export on a real cut you name (copied to temp first; the original is only read):
/// `AIYT_REAL_CUT=/path/cut.mp4 AIYT_REAL_SRT=/path/cut.srt cargo test vod_draft_export_real -- --ignored --nocapture`.
/// The draft opens on the reaction after the punchline (a teaser), keeps the lines of the cut's own .srt and ends after
/// the reaction; the punchline line must arrive whole in the .srt.
#[cfg(test)]
#[test]
#[ignore]
fn vod_draft_export_real() {
    let (Ok(cut), Ok(srt_in)) = (std::env::var("AIYT_REAL_CUT"), std::env::var("AIYT_REAL_SRT")) else { panic!("set AIYT_REAL_CUT and AIYT_REAL_SRT") };
    let tmp = std::env::temp_dir().join("aiyt-draft-real");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("out/_sources/vod-file-real")).unwrap();
    let _ = crate::settings::OUT_DIR.set(tmp.join("out"));
    let src = tmp.join("source.mp4");
    fs::copy(&cut, &src).unwrap();
    let dur = media::duration(&src).unwrap();
    let said = crate::tools::parse_srt(&fs::read_to_string(&srt_in).unwrap());
    let reveal = said.iter().find(|l| l.2.to_lowercase().contains("deep tan")).map(|l| l.0).expect("the punchline line");
    let (a, b) = (5.9_f64, (reveal + 9.0).min(dur));
    let dir = tmp.join("out/_sources/vod-file-real");
    let c = json!({"start": a, "end": b, "beats": {"reveal": reveal}, "layouts": ["gameplay"]});
    fs::write(dir.join("report.json"), json!({"id": "vod-file-real", "source": {"kind": "file", "pathOrUrl": src, "rights": "own", "channelId": "c1"}, "duration": dur, "candidates": [c]}).to_string()).unwrap();
    fs::write(dir.join("vod.json"), json!({"title": "Tanning bed", "channel": "Me", "duration": dur}).to_string()).unwrap();
    let captions: Vec<Line> = said.iter().filter(|l| l.0 >= a && l.1 <= b).map(|l| Line { t0: l.0, t1: l.1, text: l.2.clone(), low: l.2.contains('-'), conf: None }).collect();
    let d = Draft { source_in: a, source_out: b, first_shot: Shot { at: reveal + 3.0, len: 2.0, ..Default::default() }, teaser: true, layout: "gameplay".into(), captions, hook: String::new(), analysis: String::new() };
    set("vod-file-real", 0, &d).unwrap();
    let out = tmp.join("exports");
    let started = std::time::Instant::now();
    let r = export_with(&Settings::default(), "vod-file-real", &[0], &out.to_string_lossy(), &["c1".into()], &|m| println!("{m}")).unwrap();
    println!("{r:#}\nexport took {:.1} s", started.elapsed().as_secs_f64());
    let mp4 = PathBuf::from(r["exported"][0]["mp4"].as_str().expect("exported"));
    let probe = String::from_utf8_lossy(&llm::run(llm::command("ffprobe").args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0"]).arg(&mp4), "ffprobe").unwrap()).trim().to_string();
    assert_eq!(probe, "1080,1920");
    let got = fs::read_to_string(mp4.with_extension("srt")).unwrap();
    println!("{got}");
    assert!(got.contains("deep tan."), "the punchline line arrives whole");
    for (k, t) in [(1.0, "teaser"), (2.0 + (reveal - a) + 1.0, "punchline")] {
        media::ffmpeg(&out, &["-ss", &format!("{k:.2}"), "-i", &mp4.to_string_lossy(), "-frames:v", "1", "-vf", "scale=360:-2", &format!("{t}.jpg")]).unwrap();
    }
}
