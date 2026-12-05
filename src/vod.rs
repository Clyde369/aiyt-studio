//! Long videos and stream VODs (2-10 hours) into shorts. The best moments are found across the WHOLE video without an
//! AI, from timestamped signals (loudness, chat replay, captions or Whisper on a few windows, scene changes, HUD text read
//! by the OS's own OCR), then ranked by how well each would work as a short (the fit score). Only the chosen parts are
//! ever cut or downloaded. Every step is saved in the source's folder under _sources, so a stopped run picks up again.
//! Runs the same on a Mac (whisper-cli, VideoToolbox, Vision) and on Windows (FFmpeg's Whisper, NVENC, Windows OCR).
//!
//! Sources and rights are hard gates: a local file is the main source (your own recording, an official export of your
//! upload, or a file from a creator who authorized you); a link is downloaded only when it is on one of your linked
//! channels or YouTube marks it Creative Commons. A link never authorizes downloading someone else's video.

use crate::llm::{command, run};
use crate::pipeline::{self, stage, JobState};
use crate::settings::{out_dir, Settings};
use crate::vod_signals::{self as sig, reaction, top_third};
use crate::{clip_style, ledger, llm, media, tools};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

const HOP: usize = 5;
/// At most this many clips from one video (asked for 1-20, or Auto); Auto offers every viable moment up to AUTO_MAX.
pub const MAX_CLIPS: usize = 20;
pub const AUTO_MAX: usize = MAX_CLIPS;
/// The fit score (out of 100) a moment needs to be offered. Nothing below it is padded in to reach the count.
pub const VIABLE: u8 = 45;
/// The share of the fit score that comes from the crowd and reactions: with YouTube's Most replayed (the strongest crowd
/// signal), with timestamped comments only, and with neither.
const VIRAL_HEAT: f64 = 0.50;
const VIRAL_CROWD: f64 = 0.40;
const VIRAL_SOLO: f64 = 0.25;
/// How many windows of the whole video are looked at closely, and how many of a link are downloaded small to look at.
const LOOK: usize = 40;
const PROBES: usize = 24;
const PROBE_JOBS: usize = 4;
/// Chat reacts a few seconds after the moment it reacts to.
const CHAT_LAG: usize = 6;
/// Extra seconds fetched around each chosen part of a link, so the cut can start and end exactly.
const PAD: f64 = 3.0;
/// A pause in speech at least this long can take a narration line.
const GAP: f64 = 2.0;
/// The same format the normal clip download uses (up to 1080p).
const FORMAT: &str = "bv*[height<=1080][ext=mp4]+ba[ext=m4a]/b[ext=mp4][height<=1080]/bv*[height<=1080]+ba/b";
const VIDEO_EXT: [&str; 10] = ["mp4", "mkv", "mov", "webm", "flv", "ts", "m4v", "avi", "mts", "m2ts"];
/// The 60-90 s preset is never chosen by the app, only when asked for.
pub const LONG_CAVEAT: &str = "longer clips get extra YouTube copyright checks";

// ---------- the contract ----------

/// Where the video comes from and why it may be clipped. kind: "file" | "url"; rights: "own" | "ccby" | "authorized"
/// (a file from the creator; `authorized_by` says who and how). `channel_id`: the linked channel the clips are for.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct VodSource {
    pub kind: String,
    pub path_or_url: String,
    pub rights: String,
    pub authorized_by: Option<String>,
    pub channel_id: String,
}

/// count: 1-20, 0 = Auto (every viable moment, up to 20). length: "15-30" | "30-45" | "45-60" | "60-90".
/// layout: "crop" | "blur" | "split" (gameplay over the facecam corner: tl | tr | bl | br). profile: the format profile
/// {genre, format, notes, style: {hook_secs, pace, caption_density, payoff_secs, layouts}}.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct VodOpts {
    pub count: u32,
    pub length: String,
    pub layout: String,
    pub facecam: Option<String>,
    pub profile: Option<Value>,
    /// Caption/animation preset for these clips: gaming | bold | clean ("" = the channel's default).
    pub style: String,
}

/// One moment worth a short. start/end: the planned cut, in seconds of the source. commentary_plan: [{at, line}]
/// narration spots (at = seconds of the source; line "" until the writer fills it in). blocked: may not be made,
/// whatever it scores.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Candidate {
    pub start: f64,
    pub end: f64,
    pub fit_score: u8,
    pub evidence: Vec<String>,
    pub reasons: Vec<String>,
    pub cut_plan: String,
    pub commentary_plan: Vec<Value>,
    pub flags: Vec<String>,
    pub blocked: bool,
}

/// The analysis of one source, saved as report.json in its folder; `id` is that folder.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct VodReport {
    pub id: String,
    pub source: VodSource,
    pub duration: f64,
    pub candidates: Vec<Candidate>,
    pub notes: Vec<String>,
}

// ---------- what the analysis saw ----------

/// HUD text read in a frame. kind: "success" | "fail" | "kill" | "objective".
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Hud {
    pub t: f64,
    pub kind: String,
    pub text: String,
}

/// A candidate's window and what was found in it (windows.json, in the order of report.candidates).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Window {
    pub from: f64,
    pub to: f64,
    pub said: Vec<(f64, f64, String)>,
    pub hud: Vec<Hud>,
    /// Where text sits on screen (x, y, w, h of the source, 0-1 from the top left): captions keep clear of it.
    pub boxes: Vec<[f64; 4]>,
    /// You set start/end yourself: the writer keeps them.
    pub edited: bool,
}

/// A made batch, fixed at Make (picks-<batch>.json): everything its parts need.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct Batch {
    source: VodSource,
    title: String,
    channel: String,
    duration: f64,
    length: (f64, f64),
    picks: Vec<(Candidate, Window)>,
}

/// vod.json: the source's details and which download steps are done.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct Meta {
    title: String,
    channel: String,
    duration: f64,
    done: Vec<String>,
}

/// Everything the ranking looks at for one window. Per-second lists start at `from`.
#[derive(Clone, Debug, Default)]
pub struct Feat {
    pub from: f64,
    pub to: f64,
    pub peak: f64,
    pub excite: Vec<f64>,
    pub loud: Vec<f64>,
    pub chat: Vec<f64>,
    /// Transcript (seconds of the source); `heard` = there is a transcript for this window at all.
    pub said: Vec<(f64, f64, String)>,
    pub heard: bool,
    pub scenes: Vec<f64>,
    pub hud: Vec<Hud>,
    /// Mean OCR confidence of the text on screen; None = no frames were read.
    pub ocr_conf: Option<f64>,
    /// Scene changes were measured (the picture was looked at, not only the sound).
    pub video: bool,
    pub used: bool,
    /// Seconds to the nearest part of this source already made into a short.
    pub near_used: f64,
    /// The crowd, sound and word signals of this window (per-second lists start at `from`).
    pub sig: sig::Sig,
}

// ---------- small helpers ----------

/// "1:02:03" (or "2:03" under an hour).
pub fn hms(t: f64) -> String {
    let t = t.max(0.0).round() as u64;
    if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) } else { format!("{}:{:02}", t / 60, t % 60) }
}

/// Report ids come from the UI: only plain folder names inside _sources.
fn folder(id: &str) -> Result<PathBuf> {
    if !id.starts_with("vod-") || id.len() > 100 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("invalid report id");
    }
    Ok(out_dir().join("_sources").join(id))
}

fn read_json<T: for<'a> Deserialize<'a>>(p: &Path) -> Option<T> {
    fs::read_to_string(p).ok().and_then(|s| serde_json::from_str(&s).ok())
}

fn write_json<T: Serialize>(p: &Path, v: &T) -> Result<()> {
    Ok(fs::write(p, serde_json::to_string_pretty(v)?)?)
}

/// Seconds a clip may last for this preset; anything unknown is the default 30-45.
pub fn length_bounds(preset: &str) -> (f64, f64) {
    match preset {
        "15-30" => (15.0, 30.0),
        "45-60" => (45.0, 60.0),
        "60-90" => (60.0, 90.0),
        _ => (30.0, 45.0),
    }
}

fn first_words(t: &str, n: usize) -> String {
    t.split_whitespace().take(n).collect::<Vec<_>>().join(" ")
}

/// One plain line, at most 200 characters: it goes into descriptions.
fn clean_note(note: &str) -> String {
    note.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect::<String>().trim_end_matches('.').to_string()
}

fn add(list: &mut Vec<String>, s: &str) {
    if !list.iter().any(|x| x == s) {
        list.push(s.to_string());
    }
}

// ---------- rights ----------

/// The hard gates that need nothing downloaded. `linked`: the ids of your linked channels.
pub fn check_source(src: &VodSource, linked: &[String]) -> Result<()> {
    if src.channel_id.is_empty() || !linked.contains(&src.channel_id) {
        bail!("choose which of your linked channels these clips are for");
    }
    let who = src.authorized_by.as_deref().map(clean_note).unwrap_or_default();
    match (src.kind.as_str(), src.rights.as_str()) {
        (_, r) if !["own", "ccby", "authorized"].contains(&r) => bail!("choose why you may clip this video: your own, Creative Commons (CC BY), or a file the creator authorized"),
        ("file", "authorized") if who.chars().count() < 3 => bail!("say who authorized you and how (e.g. \"StreamerName, Discord message 3 May\")"),
        ("file", "ccby") => bail!("Creative Commons needs the YouTube link, so the licence can be checked and credited"),
        ("file", _) => Ok(()),
        ("url", "authorized") => bail!("a link only identifies someone else's video, it never authorizes downloading it: ask the creator for the file and add that"),
        ("url", r) => {
            let site = tools::check_clip_url(&src.path_or_url)?;
            if site != "youtube" {
                bail!("a {} link can't be checked as {}: download the VOD there and add the file instead", if site == "twitch" { "Twitch" } else { "Kick" }, if r == "own" { "yours" } else { "Creative Commons" });
            }
            Ok(())
        }
        _ => bail!("the source must be a video file or a YouTube link"),
    }
}

/// The link's own details must back the claim: own = on one of your linked channels; ccby = YouTube says Creative Commons.
fn verify_link(s: &Settings, src: &VodSource, info: &Value, linked: &[String]) -> Result<()> {
    let channel = info["channel"].as_str().or(info["uploader"].as_str()).unwrap_or("another channel");
    if src.rights == "own" {
        let id = info["channel_id"].as_str().unwrap_or("");
        if id.is_empty() || !linked.iter().any(|c| c == id) {
            bail!("this video is on {channel}, which is not one of your linked channels, so it can't be downloaded as yours");
        }
        return Ok(());
    }
    let id = info["id"].as_str().unwrap_or("");
    let api = if crate::youtube::is_connected() { crate::youtube::video_license(s, id).ok() } else { None };
    let cc = match api {
        Some(l) => l == "creativeCommon",
        // Without the API, only yt-dlp's licence field (YouTube's own, not the description) counts, and only exactly CC BY.
        None => info["license"].as_str() == Some("Creative Commons Attribution license (reuse allowed)"),
    };
    if !cc {
        bail!("YouTube does not mark this video Creative Commons (CC BY), so it can't be downloaded as CC");
    }
    Ok(())
}

/// Why a clip's narration falls short (None when every planned line was recorded and there was at least one).
fn narration_gap(planned: usize, recorded: usize) -> Option<String> {
    match (planned, recorded) {
        (0, _) => Some("no original narration was written for this clip, so it is close to a plain re-upload; add commentary or approve it yourself".into()),
        (p, r) if r < p => Some(format!("only {r} of {p} narration lines made it in (the voice failed, or a line did not fit before the clip ends); check it before posting")),
        _ => None,
    }
}

/// The description credit. The CC line is the one every CC clip already uses.
pub fn credit(src: &VodSource, title: &str, channel: &str) -> String {
    let url = &src.path_or_url;
    match src.rights.as_str() {
        "ccby" => format!("\n\nOriginal video: \"{title}\" by {channel}: {url}\nLicensed under Creative Commons Attribution (CC BY). Changes: trimmed, reframed, captioned and narrated."),
        "own" if src.kind == "url" => format!("\n\nFrom my own video \"{title}\": {url}"),
        "own" => format!("\n\nFrom my own stream \"{title}\"."),
        _ => format!("\n\nFootage used with the creator's permission ({}).", clean_note(src.authorized_by.as_deref().unwrap_or(""))),
    }
}

// ---------- signals ----------

/// ffmpeg's scene-change frames (select + metadata=print) -> their times, `offset` added.
pub fn parse_scenes(text: &str, offset: f64) -> Vec<f64> {
    text.lines().filter_map(|l| l.split("pts_time:").nth(1).and_then(|t| t.split_whitespace().next()).and_then(|x| x.parse::<f64>().ok())).map(|t| offset + t).collect()
}

/// Chat activity per second of the video (messages already moved back by the time chat takes to react). A message
/// counts 1, a laugh/hype one 2, a paid one 3.
fn chat_counts(msgs: &[sig::ChatMsg], secs: usize) -> Vec<f64> {
    let mut out = vec![0.0; secs];
    for m in msgs.iter().filter(|m| m.at < secs) {
        out[m.at] += if m.paid { 3.0 } else if sig::hype_tokens(&m.text) > 0 { 2.0 } else { 1.0 };
    }
    out
}

/// Laughter, cheering, shouting, hype words and questions answered in the captions, per second.
pub fn text_cues(segs: &[(f64, f64, String)], secs: usize) -> Vec<f64> {
    sig::word_cues(segs, secs).0
}

/// How far each value stands above what is typical for this video (robust: median and MAD), 0 to 4.
fn norm(xs: &[f64]) -> Vec<f64> {
    let n = xs.len();
    if n == 0 {
        return vec![];
    }
    let mid = |v: &mut Vec<f64>| {
        v.sort_by(|a, b| a.total_cmp(b));
        v[v.len() / 2]
    };
    let med = mid(&mut xs.to_vec());
    let mad = mid(&mut xs.iter().map(|x| (x - med).abs()).collect());
    let mean = xs.iter().sum::<f64>() / n as f64;
    let std = (xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n as f64).sqrt();
    let scale = (1.4826 * mad).max(0.25 * std);
    if scale < 1e-9 {
        return vec![0.0; n];
    }
    xs.iter().map(|x| ((x - med) / scale).clamp(0.0, 4.0)).collect()
}

/// Per-second excitement from every signal there is (loudness, chat, captions), plus each signal on its own. Loudness and
/// chat count against their own local level (the 3 minutes around), not the absolute level: a loud game or a busy chat
/// is normal for that stream, the jump is the moment. A missing signal (no chat replay, no captions) leaves the others to
/// decide. Only a first sift: the fit score decides.
pub fn combine(loud: &[(f64, f64)], chat: &[f64], text: &[f64]) -> (Vec<f64>, [Vec<f64>; 3]) {
    let secs = loud.len().max(chat.len()).max(text.len());
    let pad = |v: Vec<f64>| -> Vec<f64> {
        let mut v = v;
        v.resize(secs, 0.0);
        v
    };
    let rms = sig::rolling_spike(&loud.iter().map(|x| x.0).collect::<Vec<_>>(), 90);
    let peak = sig::rolling_spike(&loud.iter().map(|x| x.1).collect::<Vec<_>>(), 90);
    let l = pad(rms.iter().zip(&peak).map(|(r, p)| r.max(0.75 * p)).collect());
    // Chat is smoothed over 5 seconds: single messages are noise, a burst is a reaction.
    let c = pad(sig::rolling_spike(&sig::smooth(chat, 5), 90));
    let t = pad(norm(text));
    let has = |raw: bool, v: &[f64]| raw && v.iter().any(|x| *x > 0.0);
    let w = [
        if has(loud.iter().any(|x| x.0 > -90.0), &l) { 0.45 } else { 0.0 },
        if has(chat.iter().any(|x| *x > 0.0), &c) { 0.35 } else { 0.0 },
        if has(text.iter().any(|x| *x > 0.0), &t) { 0.20 } else { 0.0 },
    ];
    let sum: f64 = w.iter().sum();
    let comb = (0..secs).map(|i| if sum > 0.0 { (w[0] * l[i] + w[1] * c[i] + w[2] * t[i]) / sum } else { 0.0 }).collect();
    (comb, [l, c, t])
}

/// A window of the first sift: where, its strongest second and how exciting it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Win {
    pub from: f64,
    pub to: f64,
    pub peak: f64,
    pub score: f64,
}

/// Every window of the video, `win` seconds long, one every `hop` seconds.
pub fn windows(comb: &[f64], win: usize, hop: usize) -> Vec<Win> {
    let secs = comb.len();
    if secs == 0 {
        return vec![];
    }
    let win = win.min(secs);
    let mut out = vec![];
    let mut s = 0;
    loop {
        let r = s..(s + win).min(secs);
        let slice = &comb[r.clone()];
        let peak = s + slice.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|x| x.0).unwrap_or(0);
        out.push(Win { from: s as f64, to: r.end as f64, peak: peak as f64, score: top_third(slice) });
        if r.end >= secs {
            break;
        }
        s += hop;
    }
    out
}

fn excerpt(segs: &[(f64, f64, String)], a: f64, b: f64, max: usize) -> String {
    let text = segs.iter().filter(|s| s.1 > a && s.0 < b && !tools::is_cue(&s.2)).map(|s| s.2.as_str()).collect::<Vec<_>>().join(" ");
    text.chars().take(max).collect()
}

// ---------- HUD text (the OS's own OCR) ----------

/// One line of text the OCR read: where it is (0-1, from the top left) and how sure it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub conf: f64,
    pub bbox: [f64; 4],
}

/// The OCR's output (one JSON object per image: {file, lines: [{text, conf, x, y, w, h}]}) -> lines per image. Windows
/// PowerShell writes a single line as an object instead of a list; both are read.
pub fn parse_ocr(out: &str) -> Vec<(String, Vec<OcrLine>)> {
    let mut res = vec![];
    for line in out.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
        let Some(file) = v["file"].as_str() else { continue };
        let list: Vec<Value> = match &v["lines"] {
            Value::Array(a) => a.clone(),
            o @ Value::Object(_) => vec![o.clone()],
            _ => vec![],
        };
        let lines = list
            .iter()
            .filter_map(|l| {
                let text = l["text"].as_str()?.trim().to_string();
                let f = |k: &str| l[k].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
                (!text.is_empty()).then(|| OcrLine { text, conf: l["conf"].as_f64().unwrap_or(1.0), bbox: [f("x"), f("y"), f("w"), f("h")] })
            })
            .collect();
        res.push((file.to_string(), lines));
    }
    res
}

/// What a HUD line means: a menu/pause/loading screen, a mission result, a death, a kill or an objective. Letters only,
/// so "W A S T E D" or "MISSION  PASSED!" still match. A menu screen is never part of a clip.
pub fn hud_kind(text: &str) -> Option<&'static str> {
    let t = text.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
    let squeezed: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    let has = |w: &str| t.contains(w) || squeezed.contains(&w.replace(' ', ""));
    const KINDS: [(&str, &[&str]); 5] = [
        ("menu", &["paused", "pause menu", "resume game", "resume", "save and quit", "quit to main menu", "main menu", "exit to menu", "loading", "press any key", "press any button", "press start", "checkpoint", "skip cutscene", "hold to skip", "press to skip", "restart mission", "select difficulty", "graphics settings", "audio settings", "controls"]),
        ("fail", &["mission failed", "wasted", "busted", "you died", "game over", "defeat", "you were eliminated"]),
        ("success", &["mission passed", "mission complete", "victory", "you win", "winner", "level complete", "objective complete", "heist complete", "achievement unlocked", "new record"]),
        ("kill", &["headshot", "double kill", "triple kill", "multi kill", "killstreak", "eliminated", "killed"]),
        ("objective", &["objective", "lose the cops", "lose your wanted level", "go to the", "get to the", "deliver the"]),
    ];
    KINDS.iter().find(|(_, words)| words.iter().any(|w| has(w))).map(|(k, _)| *k)
}

/// A HUD event that can land a clip: a result, a death or a kill (not an objective line or a menu).
fn lands(kind: &str) -> bool {
    matches!(kind, "success" | "fail" | "kill")
}

/// When menu, pause or loading screens were read in this window.
fn menus(hud: &[Hud]) -> Vec<f64> {
    hud.iter().filter(|h| h.kind == "menu").map(|h| h.t).collect()
}

/// HUD events from read frames (time, lines): sure lines only, one per kind and text within 6 seconds.
pub fn hud_events(frames: &[(f64, Vec<OcrLine>)]) -> Vec<Hud> {
    let mut out: Vec<Hud> = vec![];
    for (t, lines) in frames {
        for l in lines.iter().filter(|l| l.conf >= 0.4) {
            let Some(kind) = hud_kind(&l.text) else { continue };
            let text: String = l.text.chars().take(60).collect();
            if !out.iter().any(|h| h.kind == kind && h.text.eq_ignore_ascii_case(&text) && (h.t - t).abs() < 6.0) {
                out.push(Hud { t: *t, kind: kind.into(), text });
            }
        }
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out
}

/// macOS: Vision's text recognizer through JavaScript for Automation (built in, nothing to install).
const OCR_JXA: &str = r#"ObjC.import('Foundation'); ObjC.import('Vision');
function run(argv) {
  var out = [];
  for (var i = 0; i < argv.length; i++) {
    var lines = [];
    try {
      var req = $.VNRecognizeTextRequest.alloc.init;
      req.recognitionLevel = 0;
      req.usesLanguageCorrection = false;
      var h = $.VNImageRequestHandler.alloc.initWithURLOptions($.NSURL.fileURLWithPath(argv[i]), $({}));
      if (h.performRequestsError($([req]), null)) {
        var res = req.results;
        for (var k = 0; k < res.count; k++) {
          var o = res.objectAtIndex(k), c = o.topCandidates(1).objectAtIndex(0), l = { text: c.string.js, conf: c.confidence };
          try { var b = o.boundingBox; l.x = b.origin.x; l.y = 1 - b.origin.y - b.size.height; l.w = b.size.width; l.h = b.size.height; } catch (e) {}
          lines.push(l);
        }
      }
    } catch (e) {}
    out.push(JSON.stringify({ file: argv[i], lines: lines }));
  }
  return out.join('\n');
}"#;

/// Windows: Windows.Media.Ocr through Windows PowerShell (built in, nothing to install).
const OCR_PS1: &str = r#"Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTask = ([System.WindowsRuntimeSystemExtensions].GetMethods() | ? { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
function Await($op, [Type]$t) { $task = $asTask.MakeGenericMethod($t).Invoke($null, @($op)); $task.Wait(-1) | Out-Null; $task.Result }
[Windows.Storage.StorageFile, Windows.Storage, ContentType = WindowsRuntime] | Out-Null
[Windows.Media.Ocr.OcrEngine, Windows.Foundation, ContentType = WindowsRuntime] | Out-Null
[Windows.Graphics.Imaging.BitmapDecoder, Windows.Graphics, ContentType = WindowsRuntime] | Out-Null
$engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
foreach ($p in $args) {
  $lines = @()
  try {
    $file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($p)) ([Windows.Storage.StorageFile])
    $stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
    $dec = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
    $bmp = Await ($dec.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
    $res = Await ($engine.RecognizeAsync($bmp)) ([Windows.Media.Ocr.OcrResult])
    $W = [double]$dec.PixelWidth; $H = [double]$dec.PixelHeight
    foreach ($l in $res.Lines) {
      $r = $l.Words | % { $_.BoundingRect }
      $x = ($r | % { $_.X } | Measure-Object -Minimum).Minimum; $y = ($r | % { $_.Y } | Measure-Object -Minimum).Minimum
      $x2 = ($r | % { $_.X + $_.Width } | Measure-Object -Maximum).Maximum; $y2 = ($r | % { $_.Y + $_.Height } | Measure-Object -Maximum).Maximum
      $lines += @{ text = $l.Text; conf = 1; x = $x / $W; y = $y / $H; w = ($x2 - $x) / $W; h = ($y2 - $y) / $H }
    }
  } catch {}
  ConvertTo-Json -Compress -Depth 4 @{ file = $p; lines = @($lines) }
}"#;

/// Reads the text in these images with the OS's own OCR. Err = no built-in OCR here (the caller ranks without it).
fn ocr(files: &[PathBuf]) -> Result<String> {
    if files.is_empty() {
        return Ok(String::new());
    }
    let out = if cfg!(target_os = "macos") {
        run(command("osascript").args(["-l", "JavaScript", "-e", OCR_JXA]).args(files), "macOS text recognition")?
    } else if cfg!(windows) {
        let script = out_dir().join(".aiyt-tools").join("ocr.ps1");
        fs::create_dir_all(script.parent().context("no tools folder")?)?;
        fs::write(&script, OCR_PS1)?;
        run(command("powershell.exe").args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&script).args(files), "Windows text recognition")?
    } else {
        bail!("this system has no built-in text recognition");
    };
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Caption height (MarginV of the house style) that keeps clear of on-screen text in this layout. Captions sit in a band
/// about 220 px tall above that margin in the 1080x1920 short; the source is taken to be 16:9.
pub fn caption_margin(layout: &str, boxes: &[[f64; 4]]) -> u32 {
    let band = |margin: u32| -> Option<[f64; 4]> {
        let (y1, y0) = (1920.0 - margin as f64, 1920.0 - margin as f64 - 220.0);
        match layout {
            // Gameplay fills the top 1152 px (the middle 53% of its width); below it is the facecam.
            "split" => {
                let b = y1.min(1152.0);
                (y0 < b).then(|| [0.24, y0 / 1152.0, 0.76, b / 1152.0])
            }
            // Center crop: the middle 32% of the width, the full height.
            "crop" | "center" => Some([0.36, y0 / 1920.0, 0.64, y1 / 1920.0]),
            // Full frame: the 16:9 picture is 608 px tall in the middle (656-1264); around it is its blurred copy.
            _ => {
                let (a, b) = (y0.max(656.0), y1.min(1264.0));
                (a < b).then(|| [0.05, (a - 656.0) / 608.0, 0.95, (b - 656.0) / 608.0])
            }
        }
    };
    let clear = |m: u32| band(m).is_none_or(|b| !boxes.iter().any(|x| x[0] < b[2] && x[0] + x[2] > b[0] && x[1] < b[3] + 0.02 && x[1] + x[3] > b[1] - 0.02));
    [560, 420, 760, 960].into_iter().find(|m| clear(*m)).unwrap_or(560)
}

// ---------- ranking ----------

const STOP: [&str; 16] = ["with", "that", "this", "from", "your", "have", "about", "clips", "clip", "videos", "video", "channel", "shorts", "short", "into", "they"];

/// Words of the format profile (genre, format, notes) a fitting clip would show or say.
pub fn niche_words(profile: Option<&Value>) -> Vec<String> {
    let Some(p) = profile else { return vec![] };
    let text = ["genre", "format", "notes"].iter().filter_map(|k| p[*k].as_str()).collect::<Vec<_>>().join(" ").to_lowercase();
    let mut out: Vec<String> = vec![];
    for w in text.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() >= 4 && !STOP.contains(w)) {
        if out.len() < 20 {
            add(&mut out, w);
        }
    }
    out
}

/// The cut inside a window: from a clean opening to just after the payoff (the last HUD result, or the peak), within
/// the length preset, not ending mid-sentence when that can be helped.
pub fn plan_cut(f: &Feat, len: (f64, f64), tail: f64) -> (f64, f64) {
    let event = f.hud.iter().filter(|h| lands(&h.kind) && h.t >= f.from && h.t <= f.to).map(|h| h.t).reduce(f64::max).unwrap_or(f.peak);
    let room = f.to - f.from;
    let target = ((len.0 + len.1) / 2.0).min(room);
    let mut end = (event + tail).min(f.to).max(f.from + target);
    let mut start = (end - target).max(f.from);
    if let Some(t) = f.said.iter().map(|s| s.0).chain(f.scenes.iter().copied()).filter(|t| *t >= start && *t <= start + 3.0 && end - t >= len.0.min(room)).reduce(f64::min) {
        start = t;
    }
    if let Some(seg) = f.said.iter().find(|s| s.0 < end && s.1 > end) {
        if seg.1 - start <= len.1 && seg.1 <= f.to {
            end = seg.1;
        }
    }
    // Whole sentences: start on the hook's first word, end after the payoff's last.
    let (start, end) = sig::snap(&f.said, start, end, f.from, f.to, len);
    let (start, end) = (start.max(end - len.1), end);
    // Never a menu, pause or loading screen: the cut moves or shrinks to the stretch clear of them.
    match sig::clear_of(&menus(&f.hud), start, end, f.from, f.to, len) {
        Some((a, b)) if (a, b) != (start, end) => sig::snap(&f.said, a, b, a, b, len),
        _ => (start, end),
    }
}

/// The crowd and reaction half of the fit score for the cut [start, end): (0-1, whether the crowd spoke for this video,
/// evidence chips, reasons in plain words, whether it explains a loud stretch).
fn viral(f: &Feat, start: f64, end: f64, said: &[&(f64, f64, String)]) -> (f64, bool, Vec<&'static str>, Vec<String>, bool) {
    let g = &f.sig;
    let i = |t: f64| ((t - f.from).max(0.0) as usize).min(f.excite.len().max(g.heat.len()));
    let part = |v: &[f64]| -> Vec<f64> { v.get(i(start).min(v.len())..i(end).min(v.len())).map(|x| x.to_vec()).unwrap_or_default() };
    let peak_at = |v: &[f64]| part(v).iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(k, x)| (start + k as f64, *x)).unwrap_or((start, 0.0));
    let (mut chips, mut why) = (vec![], vec![]);
    // The crowd: YouTube's Most replayed, and comments that name a time in here.
    let heat = top_third(&part(&g.heat));
    let pct = part(&g.heat_pct).iter().copied().fold(0.0, f64::max);
    if !g.heat.is_empty() && heat >= 0.35 {
        chips.push("most replayed");
        why.push(format!("Viewers replay this part more than {:.0}% of the video (YouTube's Most replayed)", (pct * 100.0).min(99.0)));
    }
    let (n, likes, best) = sig::comments_in(&g.pointers, start, end);
    // Against this video's own most-pointed-at moment (1), so a 600-like comment outweighs three small ones.
    let cm = part(&g.comments).iter().copied().fold(0.0, f64::max);
    if n >= 2 || (n == 1 && likes >= 10) {
        chips.push("comments point here");
        let quote = best.map(|p| format!(", e.g. \"{}\"", p.text.chars().take(70).collect::<String>())).unwrap_or_default();
        why.push(format!("{n} timestamped comment{} here ({likes} like{}){quote}", if n == 1 { " points" } else { "s point" }, if likes == 1 { "" } else { "s" }));
    }
    let crowd = if g.heat.is_empty() { cm } else { 0.7 * heat + 0.3 * cm };
    // Reactions: chat laughing, laughter in the room, laughter in the captions.
    let hype = top_third(&part(&g.hype));
    if hype >= 1.5 {
        chips.push("chat hype");
        why.push("Chat filled with laughs and hype (LOL, KEKW, \"clip it\") well above its usual rate".into());
    }
    let (lt, laugh) = peak_at(&g.laugh);
    let heard_laugh = said.iter().find(|s| reaction(&s.2));
    if heard_laugh.is_some() || laugh >= 0.6 {
        chips.push("laughter");
        why.push(match heard_laugh {
            Some(s) => format!("Laughter in the captions at {}", hms(s.0)),
            None => format!("Laughter or excitement in the voice at {} (bursty, breathy sound)", hms(lt)),
        });
    }
    let reaction_score = (hype / 3.0).min(1.0).max(laugh).max(if heard_laugh.is_some() { 1.0 } else { 0.0 });
    // Setup -> payoff: said ("wait…" then "no way"), or heard (quiet, then a burst).
    let arc_said = g.arcs.iter().find(|a| a.setup >= start - 0.5 && a.payoff <= end);
    let (bt, burst) = peak_at(&g.burst);
    let arc = if let Some(a) = arc_said {
        why.push(format!("Sets up (\"{}\" at {}) and pays off (\"{}\" at {})", a.setup_words, hms(a.setup), a.payoff_words, hms(a.payoff)));
        1.0
    } else if burst >= 0.5 && bt >= start + 2.0 {
        why.push(format!("Goes quiet, then erupts at {}", hms(bt)));
        0.7
    } else {
        0.0
    };
    if arc > 0.0 {
        chips.push("setup → payoff");
    }
    let score = if g.crowd { 0.5 * crowd + 0.3 * reaction_score + 0.2 * arc } else { 0.6 * reaction_score + 0.4 * arc };
    let explains = crowd >= 0.5 || hype >= 1.5 || arc > 0.0;
    (score, g.crowd, chips, why, explains)
}

/// Ranks one window: its cut, fit score, evidence, reasons and flags. Loud alone never wins: shouting without speech,
/// HUD or chat to explain it costs points.
pub fn rank(f: &Feat, len: (f64, f64), niche: &[String], tail: f64) -> Candidate {
    rank_cut(f, plan_cut(f, len, tail), len, niche)
}

/// Ranks one window for a given cut (the planned one, or the AI's trim of it): fit score, evidence, reasons, flags.
fn rank_cut(f: &Feat, (start, end): (f64, f64), len: (f64, f64), niche: &[String]) -> Candidate {
    let dur = (end - start).max(1.0);
    let idx = |t: f64| ((t - f.from).max(0.0) as usize).min(f.excite.len());
    let part = |v: &[f64]| -> Vec<f64> { v.get(idx(start)..idx(end).max(idx(start))).map(|x| x.to_vec()).unwrap_or_default() };
    let (exc, loud, chat) = (top_third(&part(&f.excite)), top_third(&part(&f.loud)), top_third(&part(&f.chat)));
    let said: Vec<&(f64, f64, String)> = f.said.iter().filter(|s| s.1 > start && s.0 < end).collect();
    let words: usize = said.iter().filter(|s| !tools::is_cue(&s.2)).map(|s| s.2.split_whitespace().count()).sum();
    let hud: Vec<&Hud> = f.hud.iter().filter(|h| h.kind != "menu" && h.t >= start - 0.5 && h.t <= end).collect();
    let (mut ev, mut why, mut flags) = (vec![], vec![], vec![]);

    // A clear first 2 seconds.
    let speaks = said.iter().any(|s| s.0 >= start - 0.2 && s.0 <= start + 2.0 && !tools::is_cue(&s.2));
    let hud_open = hud.iter().any(|h| h.t <= start + 2.0);
    let cut_open = f.scenes.iter().any(|t| *t >= start && *t <= start + 2.0);
    let jumps = part(&f.loud).iter().take(2).any(|x| *x >= 1.5);
    let hook = if speaks || hud_open { 1.0 } else if cut_open || jumps { 0.7 } else { 0.0 };
    if hook >= 1.0 {
        add(&mut ev, "clear hook");
        why.push(if speaks { "Speech starts in the first 2 seconds".into() } else { "HUD text is on screen from the start".into() });
    }
    // A payoff the clip itself shows.
    let mut payoff: f64 = if let Some(h) = hud.iter().rev().find(|h| lands(&h.kind) && h.t >= start + 0.35 * dur) {
        why.push(format!("Pays off on screen: \"{}\" at {}", h.text, hms(h.t)));
        1.0
    } else if let Some(s) = said.iter().find(|s| s.0 >= start + 0.4 * dur && reaction(&s.2)) {
        why.push(format!("Ends on a reaction at {}", hms(s.0)));
        0.8
    } else {
        let e = part(&f.excite);
        let k = e.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|x| x.0).unwrap_or(0);
        let after: Vec<f64> = e.iter().skip(k + 1).take(3).copied().collect();
        let calm = !after.is_empty() && after.iter().sum::<f64>() / (after.len() as f64) < 0.6 * e.get(k).copied().unwrap_or(0.0);
        if k as f64 >= 0.4 * dur && calm { 0.5 } else { 0.0 }
    };
    if f.said.iter().any(|s| s.0 < end - 0.5 && s.1 > end + 0.5 && !tools::is_cue(&s.2)) {
        payoff = (payoff - 0.3).max(0.0);
        add(&mut flags, "ends mid-sentence");
    }
    if payoff >= 0.8 {
        add(&mut ev, "payoff");
    }
    let hud_ok = !hud.is_empty();
    if hud_ok {
        add(&mut ev, "HUD confirmed");
    }
    if chat >= 1.5 {
        add(&mut ev, "chat spike");
        why.push("Chat reacted well above its usual rate".into());
    }
    if said.iter().any(|s| reaction(&s.2)) || chat >= 2.5 {
        add(&mut ev, "strong reaction");
    }
    // Room for original narration: pauses in speech.
    let mut slots: Vec<Value> = vec![];
    let room = if f.heard {
        let (mut gaps, mut t) = (0.0, start);
        let mut spoken: Vec<(f64, f64)> = said.iter().filter(|s| !tools::is_cue(&s.2)).map(|s| (s.0.max(start), s.1.min(end))).collect();
        spoken.sort_by(|a, b| a.0.total_cmp(&b.0));
        spoken.push((end, end));
        for (a, b) in spoken {
            if a - t >= GAP {
                gaps += a - t;
                if slots.len() < 3 {
                    slots.push(json!({"at": ((t + 0.3) * 10.0).round() / 10.0, "line": ""}));
                }
            }
            t = t.max(b);
        }
        (gaps / 6.0).min(1.0)
    } else {
        slots.push(json!({"at": ((start + 0.3) * 10.0).round() / 10.0, "line": ""}));
        0.5
    };
    if room >= 0.6 {
        add(&mut ev, "room for narration");
    }
    // Niche fit from the format profile.
    let seen = format!("{} {}", said.iter().map(|s| s.2.as_str()).collect::<Vec<_>>().join(" "), hud.iter().map(|h| h.text.as_str()).collect::<Vec<_>>().join(" ")).to_lowercase();
    let hits = niche.iter().filter(|w| seen.contains(w.as_str())).count();
    let fit_niche = if niche.is_empty() { 0.5 } else { (hits as f64 / 2.0).min(1.0) };
    if hits > 0 {
        add(&mut ev, "fits your niche");
    }
    // A legible picture: not a blur of cuts, readable text.
    let cuts = f.scenes.iter().filter(|t| **t >= start && **t <= end).count() as f64 / dur * 10.0;
    let mut legible = if !f.video { 0.5 } else if cuts <= 1.5 { 1.0 } else if cuts <= 3.0 { 0.6 } else { 0.2 };
    if let Some(c) = f.ocr_conf {
        legible = (legible + c.clamp(0.0, 1.0)) / 2.0;
    }
    if f.video && cuts > 3.0 {
        add(&mut flags, "fast cuts");
    }
    // Different from what was already made.
    let fresh = if f.used {
        add(&mut flags, "already used in another short");
        0.0
    } else if f.near_used < 120.0 {
        add(&mut flags, "close to a clip already made");
        0.4
    } else {
        1.0
    };
    // What the crowd and the reactions say.
    let (vir, crowd, chips, vwhy, explained) = viral(f, start, end, &said);
    for c in chips {
        add(&mut ev, c);
    }
    why.extend(vwhy);
    let mut penalty = 0.0;
    if loud >= 2.0 && words < 8 && !hud_ok && chat < 1.5 && !explained {
        penalty += 0.25;
        add(&mut flags, "loud without context");
    }
    // Menu, pause or loading screens: a window with them is a worse bet; a cut that still shows one is never offered.
    let menu = menus(&f.hud);
    let menu_in_cut = menu.iter().any(|t| *t + sig::MENU_REACH > start && *t - sig::MENU_REACH < end);
    if !menu.is_empty() {
        penalty += 0.10;
        add(&mut flags, if menu_in_cut { "menu screen in the clip" } else { "menu screen" });
    }
    if len.1 > 60.0 {
        add(&mut flags, LONG_CAVEAT);
    }
    if !f.heard {
        add(&mut flags, "no transcript");
    }
    let base = 0.15 * (exc / 4.0).min(1.0) + 0.15 * hook + 0.20 * payoff + 0.15 * if hud_ok { 1.0 } else { 0.0 } + 0.10 * room + 0.10 * fit_niche + 0.08 * legible + 0.07 * fresh;
    // The crowd weighs most when it spoke for this video; otherwise reactions and setup -> payoff still count. (Measured:
    // a softer blend that spared moments without crowd evidence offered more of them but found half as many of the
    // video's most replayed moments.)
    let share = if !f.sig.heat.is_empty() { VIRAL_HEAT } else if crowd { VIRAL_CROWD } else { VIRAL_SOLO };
    let sum = (1.0 - share) * base + share * vir;
    let mut fit_score = ((sum - penalty) * 100.0).round().clamp(0.0, 100.0) as u8;
    if menu_in_cut {
        fit_score = fit_score.min(VIABLE - 1);
    }
    let opens = if speaks { "opens on speech" } else if hud_open || cut_open { "opens on a cut or HUD text" } else { "opens mid-action" };
    let lands = hud.iter().rev().find(|h| lands(&h.kind)).map(|h| format!("lands on \"{}\" at {}", h.text, hms(h.t))).unwrap_or_else(|| format!("builds to the peak at {}", hms(f.peak)));
    Candidate {
        start,
        end,
        fit_score,
        evidence: ev,
        reasons: why,
        cut_plan: format!("{} – {} ({:.0} s): {opens}, {lands}. Window {} – {}", hms(start), hms(end), end - start, hms(f.from), hms(f.to)),
        commentary_plan: slots,
        blocked: f.used,
        flags,
    }
}

/// The ranked list: the viable moments (fit score >= VIABLE, not blocked), best first, as many as asked for and never
/// padded; then up to 3 blocked strong ones, so you can see why they are not offered. Returns the kept indexes and notes.
pub fn finalize(cands: &[Candidate], count: u32, looked_at: usize) -> (Vec<usize>, Vec<String>) {
    let want = if count == 0 { AUTO_MAX } else { (count as usize).min(MAX_CLIPS) };
    let mut order: Vec<usize> = (0..cands.len()).collect();
    order.sort_by(|a, b| cands[*b].fit_score.cmp(&cands[*a].fit_score).then(cands[*a].start.total_cmp(&cands[*b].start)));
    let viable: Vec<usize> = order.iter().copied().filter(|i| !cands[*i].blocked && cands[*i].fit_score >= VIABLE).take(want).collect();
    let blocked: Vec<usize> = order.iter().copied().filter(|i| cands[*i].blocked && cands[*i].fit_score >= VIABLE).take(3).collect();
    let mut notes = vec![];
    if viable.is_empty() {
        let best = order.first().map(|i| cands[*i].fit_score).unwrap_or(0);
        notes.push(if looked_at == 0 {
            "No viable clips: the video is too short or silent to find any moment in.".to_string()
        } else {
            format!("No viable clips: none of the {looked_at} moments looked at reached a fit score of {VIABLE} (best {best}). Loud parts without a clear hook or payoff are not offered as filler.")
        });
    } else if viable.len() < want && count != 0 {
        notes.push(format!("Only {} moment{} cleared a fit score of {VIABLE}, so {} offered instead of {want}: no filler.", viable.len(), if viable.len() == 1 { "" } else { "s" }, if viable.len() == 1 { "one is" } else { "they are" }));
    }
    if let Some(b) = blocked.first() {
        notes.push(format!("{} strong moment{} blocked: {}.", blocked.len(), if blocked.len() == 1 { " is" } else { "s are" }, cands[*b].flags.iter().find(|f| f.contains("already used")).cloned().unwrap_or_else(|| "see its flags".into())));
    }
    (viable.into_iter().chain(blocked).collect(), notes)
}

/// Two moments that say nearly the same words are one moment told twice: the weaker one is kept out of the offer (and says
/// why). So are moments whose cuts overlap after trimming, or follow each other within ADJACENT seconds (one fight cut in
/// two).
pub fn dedupe(feats: &[Feat], ranked: &mut [Candidate]) {
    let words: Vec<String> = ranked.iter().zip(feats).map(|(c, f)| f.said.iter().filter(|s| s.1 > c.start && s.0 < c.end).map(|s| s.2.as_str()).collect::<Vec<_>>().join(" ")).collect();
    let mut order: Vec<usize> = (0..ranked.len()).collect();
    order.sort_by(|a, b| ranked[*b].fit_score.cmp(&ranked[*a].fit_score));
    for (n, &k) in order.iter().enumerate() {
        let twin = order[..n].iter().copied().find(|&j| {
            let (a, b) = (&ranked[j], &ranked[k]);
            a.fit_score >= VIABLE && (a.start < b.end + ADJACENT && b.start < a.end + ADJACENT || sig::near_duplicate(&words[j], &words[k]))
        });
        if let Some(j) = twin {
            let c = &mut ranked[k];
            if c.fit_score >= VIABLE {
                c.fit_score = VIABLE - 1;
                let at = hms(feats[j].from);
                add(&mut c.flags, &format!("repeats the moment at {at}"));
            }
        }
    }
}

/// Cuts closer than this (seconds) are one moment.
const ADJACENT: f64 = 10.0;

/// Only the strongest candidates get the AI's look: anything well below the bar would not be offered anyway.
const RERANK_MIN: u8 = 30;
const RERANK_MAX: usize = 24;
const RERANK_BATCH: usize = 8;
/// How much of the fit score the AI's look decides. It reads words and signals, not the picture or the sound, so it
/// underrates a scream or a visual gag (measured: alone it lowered agreement with the held-out heatmap).
const AI_SHARE: f64 = 0.3;

/// The AI's verdict on one candidate, applied: its trim only when it lies inside the window (snapped to whole sentences),
/// its score blended into the fit score (AI_SHARE), its reason in plain words.
pub fn apply_verdict(c: &mut Candidate, f: &Feat, v: &sig::Verdict, len: (f64, f64), niche: &[String]) {
    if let Some((a, b)) = accept_range(v.start, v.end, f.from, f.to, len).and_then(|(a, b)| sig::clear_of(&menus(&f.hud), a, b, f.from, f.to, len)) {
        let (a, b) = sig::snap(&f.said, a, b, f.from, f.to, len);
        let (a, b) = sig::clear_of(&menus(&f.hud), a, b, f.from, f.to, len).unwrap_or((a, b));
        if b - a >= len.0.min(f.to - f.from) - 0.5 && ((a - c.start).abs() >= 1.0 || (b - c.end).abs() >= 1.0) {
            // The AI's cut is scored and explained afresh: evidence, reasons and narration spots are about it.
            *c = rank_cut(f, (a, b), len, niche);
            c.cut_plan = format!("{} – {} ({:.0} s), trimmed by the AI inside its window {} – {}", hms(a), hms(b), b - a, hms(f.from), hms(f.to));
        }
    }
    c.fit_score = ((1.0 - AI_SHARE) * c.fit_score as f64 + AI_SHARE * v.score).round().clamp(0.0, 100.0) as u8;
    let why = clean_note(&v.why);
    c.reasons.push(format!("AI review {:.0}/100 (hook {:.0}, payoff {:.0}, clear without context {:.0}, shareable {:.0}){}", v.score, v.hook, v.payoff, v.clarity, v.share, if why.is_empty() { String::new() } else { format!(": {why}") }));
}

/// The AI's careful look at the strongest candidates, in batches of 8 (all batches at once): from each one's timestamped
/// words and signal summary it scores hook, payoff, emotional peak, clarity without context and shareability, and may
/// trim only inside the window. Returns how many it scored; Err when it scored none (the signals alone then decide).
fn rerank(s: &Settings, title: &str, channel_id: &str, feats: &[Feat], ranked: &mut [Candidate], len: (f64, f64), niche: &[String], log: &dyn Fn(&str)) -> Result<usize> {
    let mut order: Vec<usize> = (0..ranked.len()).filter(|i| !ranked[*i].blocked && ranked[*i].fit_score >= RERANK_MIN).collect();
    order.sort_by(|a, b| ranked[*b].fit_score.cmp(&ranked[*a].fit_score));
    order.truncate(RERANK_MAX);
    if order.is_empty() {
        return Ok(0);
    }
    llm::check_cancel()?;
    log(&format!("The AI is looking closely at the {} strongest moments…", order.len()));
    let batches: Vec<Vec<usize>> = order.chunks(RERANK_BATCH).map(|c| c.to_vec()).collect();
    let prompts: Vec<String> = batches
        .iter()
        .map(|b| {
            let looks: Vec<sig::Look> = b
                .iter()
                .map(|&i| {
                    let (f, c) = (&feats[i], &ranked[i]);
                    let mut best: Vec<&sig::Pointer> = f.sig.pointers.iter().filter(|p| !p.text.is_empty()).collect();
                    best.sort_by(|a, b| b.likes.cmp(&a.likes));
                    sig::Look {
                        from: f.from,
                        to: f.to,
                        start: c.start,
                        end: c.end,
                        fit: c.fit_score,
                        evidence: c.evidence.clone(),
                        said: f.said.clone(),
                        hud: f.hud.iter().map(|h| format!("\"{}\" at {}", h.text, hms(h.t))).collect(),
                        quotes: best.iter().take(3).map(|p| format!("{} ({} likes)", p.text, p.likes)).collect(),
                    }
                })
                .collect();
            sig::rerank_prompt(title, &looks, len)
        })
        .collect();
    let answers: Vec<Result<Value>> = std::thread::scope(|sc| {
        let hs: Vec<_> = prompts
            .iter()
            .map(|p| {
                sc.spawn(move || {
                    let _pin = crate::settings::pin_channel(channel_id);
                    llm::generate_json(s, "clips", p)
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(anyhow::anyhow!("the AI call crashed")))).collect()
    });
    let (mut scored, mut errs) = (0, vec![]);
    for (b, ans) in batches.iter().zip(answers) {
        let v = match ans {
            Ok(v) => v,
            Err(e) => {
                errs.push(format!("{e:#}"));
                continue;
            }
        };
        for (k, verdict) in sig::parse_rerank(&v, b.len()).into_iter().enumerate() {
            if let Some(vd) = verdict {
                apply_verdict(&mut ranked[b[k]], &feats[b[k]], &vd, len, niche);
                scored += 1;
            }
        }
    }
    llm::check_cancel()?;
    if scored == 0 {
        bail!("{}", errs.first().cloned().unwrap_or_else(|| "it scored none of them".into()));
    }
    Ok(scored)
}

// ---------- the writer ----------

/// The writer's range for a pick, if it lies inside the pick's deterministic window: clamped to the window and the length
/// preset. A range outside the window is rejected (None) and the planned cut stays.
pub fn accept_range(start: Option<f64>, end: Option<f64>, from: f64, to: f64, len: (f64, f64)) -> Option<(f64, f64)> {
    let (s, e) = (start?, end?);
    if !(s.is_finite() && e.is_finite()) || e <= s || e <= from || s >= to {
        return None;
    }
    let s = s.max(from);
    let e = e.min(to).min(s + len.1);
    if e - s < len.0.min(to - from) - 0.5 {
        return None;
    }
    Some((s, e))
}

/// Narration lines the writer gave for this cut: inside it, short, at most 3.
fn accept_lines(lines: &Value, start: f64, end: f64) -> Vec<Value> {
    lines
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| {
            let (at, line) = (l["at"].as_f64()?, l["line"].as_str()?.trim());
            let words = line.split_whitespace().count();
            if at < start || at >= end || line.is_empty() || words > 18 {
                return None;
            }
            // A line placed too late to be said before the clip ends starts earlier instead (about 3 words a second).
            let at = at.min(end - (words as f64 / 3.0 + 0.6));
            (at >= start).then(|| json!({"at": at, "line": line}))
        })
        .take(3)
        .collect()
}

/// A plain short from a pick without any AI: the planned cut, titled from the HUD or what was said, no narration.
pub fn fallback_moment(c: &Candidate, w: &Window, src_title: &str) -> Value {
    let said = w.said.iter().filter(|s| s.1 > c.start && s.0 < c.end && !tools::is_cue(&s.2)).map(|s| s.2.clone()).collect::<Vec<_>>().join(" ");
    let sentence = said.split(['.', '?', '!']).map(str::trim).find(|x| x.split_whitespace().count() >= 3).unwrap_or("").to_string();
    let hud = w.hud.iter().rev().find(|h| h.t >= c.start && h.t <= c.end && lands(&h.kind)).map(|h| h.text.to_uppercase());
    let title: String = match (&hud, sentence.is_empty()) {
        (Some(h), _) => format!("{h} in {src_title}"),
        (None, false) => sentence.clone(),
        (None, true) => format!("{src_title} at {}", hms(c.start)),
    }
    .chars()
    .take(70)
    .collect();
    let hook = hud.unwrap_or_else(|| if sentence.is_empty() { "Watch this".into() } else { first_words(&sentence, 6) });
    json!({
        "start": c.start, "end": c.end, "hook": hook, "intro": "", "title": title,
        "description": format!("A moment from \"{src_title}\" at {}.\n#shorts #gaming #clips", hms(c.start)),
        "tags": ["shorts", "gaming", "clips"], "thumbnail_text": first_words(&title, 3).to_uppercase(),
        "comment": "Which moment should be next?", "commentary": [], "cta_line": "", "fallback": true,
    })
}

/// One short per pick. The writer may only trim inside each pick's window (a range outside it is rejected and the planned
/// cut stays; a range you set yourself is kept) and write the words; a pick it skipped, or a failed writer, gets a plain short.
pub fn merge_moments(raw: &[Value], picks: &[(Candidate, Window)], len: (f64, f64), src_title: &str) -> Vec<Value> {
    picks
        .iter()
        .enumerate()
        .map(|(i, (c, w))| {
            let found = raw.iter().find(|m| m["candidate"].as_u64() == Some(i as u64) && m["title"].as_str().is_some_and(|t| !t.trim().is_empty()));
            let Some(m) = found else { return fallback_moment(c, w, src_title) };
            // Inside the window and clear of menu screens, or the planned cut stays.
            let (start, end) = if w.edited {
                (c.start, c.end)
            } else {
                accept_range(m["start"].as_f64(), m["end"].as_f64(), w.from, w.to, len).and_then(|(a, b)| sig::clear_of(&menus(&w.hud), a, b, w.from, w.to, len)).unwrap_or((c.start, c.end))
            };
            let mut m = m.clone();
            let title: String = m["title"].as_str().unwrap_or("").chars().take(100).collect();
            (m["start"], m["end"], m["title"]) = (start.into(), end.into(), title.clone().into());
            m["commentary"] = accept_lines(&m["commentary"], start, end).into();
            if m["hook"].as_str().unwrap_or("").trim().is_empty() {
                m["hook"] = first_words(&title, 6).into();
            }
            if !m["tags"].is_array() {
                m["tags"] = json!([]);
            }
            for k in ["description", "thumbnail_text", "comment"] {
                if !m[k].is_string() {
                    m[k] = "".into();
                }
            }
            // An optional spoken line before the clip's first second, and an optional end-card line: short, one line.
            let short = |v: &Value, words: usize| -> String {
                let t = v.as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>();
                if t.len() > words { String::new() } else { t.join(" ") }
            };
            m["intro"] = short(&m["intro"], 15).into();
            m["cta_line"] = short(&m["cta_line"], 6).into();
            m
        })
        .collect()
}

fn writer_prompt(b: &Batch, profile: &str, formula: &str) -> String {
    let list: String = b
        .picks
        .iter()
        .enumerate()
        .map(|(i, (c, w))| {
            let said = excerpt(&w.said, w.from, w.to, 500);
            let hud = w.hud.iter().filter(|h| h.kind != "menu").map(|h| format!("\"{}\" at {:.0}s", h.text, h.t)).collect::<Vec<_>>().join(", ");
            let menu = menus(&w.hud).iter().map(|t| format!("{t:.0}s")).collect::<Vec<_>>().join(", ");
            let spots = c.commentary_plan.iter().filter_map(|x| x["at"].as_f64()).map(|t| format!("{t:.0}s")).collect::<Vec<_>>().join(", ");
            format!(
                "#{i}: window {:.0}-{:.0}s, planned cut {:.0}-{:.0}s, fit {} ({}). HUD: {}.{} Pauses for narration at: {}. Said: {}\n",
                w.from,
                w.to,
                c.start,
                c.end,
                c.fit_score,
                c.evidence.join(", "),
                if hud.is_empty() { "none read" } else { &hud },
                if menu.is_empty() { String::new() } else { format!(" Menu/pause screen at {menu}: the cut must stay 3 s clear of it.") },
                if spots.is_empty() { "none" } else { &spots },
                if said.is_empty() { "(no transcript)" } else { &said }
            )
        })
        .collect();
    let formula = if formula.trim().is_empty() { String::new() } else { format!("This channel's proven formula. Write titles, hooks and thumbnail text in its patterns:\n{}\n", formula.trim()) };
    let profile = if profile.is_empty() { String::new() } else { format!("Channel format profile: {profile}\n") };
    format!(
        "You turn long gameplay streams and videos into YouTube Shorts with original commentary, so each short is transformative and not a re-upload. \
         The channel is faceless: narration is a voice over the footage.\nSource: \"{}\" by {} ({:.0} seconds long).\n{profile}{formula}\
         These moments were found from the video's sound, chat, captions, scene changes and on-screen HUD text. Seconds are from the start of the video:\n{list}\
         Make one short from EACH moment. You may only trim INSIDE its window: start and end must stay within it, {:.0}-{:.0} seconds long, opening on something clear in the first 2 seconds and ending just after the payoff. \
         EVERY short MUST have 1-3 original narration lines (max 15 words each) with \"at\" inside its cut, placed in the pauses, adding context or a take, never describing what is plainly visible: \
         a short without narration is a re-upload and is not posted. Optionally an intro (a spoken line before the clip's first second, max 12 words) and a cta_line (an end-card line, max 6 words). \
         Return ONLY JSON: {{\"moments\": [{{\"candidate\": the moment's # number, \"start\": seconds, \"end\": seconds, \"hook\": on-screen headline, max 7 words, \
         \"commentary\": [{{\"at\": seconds from the start of the video, \"line\": text}}], \"intro\": text or \"\", \"cta_line\": text or \"\", \"title\": max 70 characters, \"description\": 2 sentences then 3-5 hashtags including #shorts, \
         \"tags\": [10-15 tags], \"thumbnail_text\": 2-4 words in ALL CAPS, \"comment\": a first comment that sparks replies, max 150 characters}}]}}",
        b.title, b.channel, b.duration, b.length.0, b.length.1
    )
}

/// The picks whose short would have no narration: the writer skipped them, or gave no usable line inside the cut.
pub fn missing_commentary(raw: &[Value], picks: &[(Candidate, Window)], len: (f64, f64), src_title: &str) -> Vec<usize> {
    merge_moments(raw, picks, len, src_title).iter().enumerate().filter(|(_, m)| m["commentary"].as_array().is_none_or(|a| a.is_empty())).map(|(i, _)| i).collect()
}

/// The writer's second answer (commentary only) merged into its first: per candidate, its lines replace the empty ones.
pub fn add_commentary(raw: &mut [Value], extra: &Value) {
    for e in extra["moments"].as_array().into_iter().flatten() {
        let (Some(k), Some(lines)) = (e["candidate"].as_u64(), e["commentary"].as_array()) else { continue };
        if let Some(m) = raw.iter_mut().find(|m| m["candidate"].as_u64() == Some(k)) {
            m["commentary"] = Value::Array(lines.clone());
        }
    }
}

/// The writer's moments for a batch, asked once more (commentary only) when any short would have no narration: those
/// are held for review instead of posted. A failed writer gives none (each pick then gets a plain short).
fn write_moments(s: &Settings, b: &Batch, profile: &str, formula: &str, log: &dyn Fn(&str)) -> Result<Vec<Value>> {
    let prompt = writer_prompt(b, profile, formula);
    let mut raw = match llm::generate_json(s, "clips", &prompt) {
        Ok(v) => v["moments"].as_array().cloned().unwrap_or_default(),
        Err(e) => {
            llm::check_cancel()?;
            log(&format!("  the writer failed ({e:#}): plain titles, no narration"));
            return Ok(vec![]);
        }
    };
    let missing: Vec<usize> = missing_commentary(&raw, &b.picks, b.length, &b.title).into_iter().filter(|i| raw.iter().any(|m| m["candidate"].as_u64() == Some(*i as u64))).collect();
    if !missing.is_empty() {
        log(&format!("  asking the writer again for narration on {} short(s)", missing.len()));
        let ask = format!(
            "{prompt}\n\nYour answer gave no usable narration for moment(s) {}. Each needs 1-3 original lines (max 15 words each) with \"at\" inside its cut. \
             Return ONLY JSON: {{\"moments\": [{{\"candidate\": the # number, \"commentary\": [{{\"at\": seconds from the start of the video, \"line\": text}}]}}]}} for those moments only.",
            missing.iter().map(|i| format!("#{i}")).collect::<Vec<_>>().join(", ")
        );
        match llm::generate_json(s, "clips", &ask) {
            Ok(v) => add_commentary(&mut raw, &v),
            Err(e) => {
                llm::check_cancel()?;
                log(&format!("  no narration on the second try ({e:#})"));
            }
        }
    }
    Ok(raw)
}

// ---------- downloads and files ----------

fn ytdlp(dir: &Path, args: &[&str], log: &dyn Fn(&str)) -> Result<()> {
    tools::run_ytdlp(dir, args, log)
}

/// yt-dlp that gives up after `secs` seconds (an optional extra, like the comments, must never hold up the analysis).
fn ytdlp_within(dir: &Path, args: &[&str], secs: u64, log: &dyn Fn(&str)) -> Result<()> {
    let prog = tools::yt_dlp(log)?;
    llm::run_within(command(&prog).current_dir(dir).args(tools::js_runtime_args()).args(args), "yt-dlp", secs).map(|_| ())
}

/// yt-dlp arguments for just [start, end] of the video (seconds), up to 1080p, as section.mp4.
pub fn section_args(url: &str, start: f64, end: f64) -> Vec<String> {
    ["--no-playlist", "-f", FORMAT, "--merge-output-format", "mp4", "--download-sections", &format!("*{start:.2}-{end:.2}"), "-o", "section.%(ext)s", "--", url].map(String::from).to_vec()
}

/// yt-dlp arguments for small copies (480p at most, no sound) of a few windows, to look at their scene changes and HUD.
pub fn probe_args(url: &str, wins: &[(f64, f64)]) -> Vec<String> {
    let mut a: Vec<String> = ["--no-playlist", "-f", "bv*[height<=480]/b[height<=480]", "-o", "probe-%(section_start)d.%(ext)s"].map(String::from).to_vec();
    for (s, e) in wins {
        a.extend(["--download-sections".to_string(), format!("*{:.0}-{:.0}", s.floor(), e.ceil())]);
    }
    a.extend(["--".to_string(), url.to_string()]);
    a
}

/// Where `start` is inside a section asked for from `a` to `b`: a section cut without re-encoding may begin at the
/// keyframe before `a`, which makes it longer by that much.
pub fn section_offset(start: f64, a: f64, b: f64, got: f64) -> f64 {
    (start - a).max(0.0) + (got - (b - a)).clamp(0.0, 10.0)
}

fn find(dir: &Path, prefix: &str) -> Option<String> {
    let mut names: Vec<String> = fs::read_dir(dir).ok()?.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
    names.sort();
    names.into_iter().find(|n| n.starts_with(prefix) && !n.ends_with(".part") && !n.ends_with(".ytdl") && !n.contains(".temp") && !n.ends_with(".json"))
}

fn captions(dir: &Path) -> Vec<(f64, f64, String)> {
    let mut srts: Vec<String> = fs::read_dir(dir).into_iter().flatten().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with("source.") && n.ends_with(".srt")).collect();
    srts.sort_by_key(|n| (n != "source.en.srt", n.clone()));
    srts.first().map(|n| sig::unroll(tools::parse_srt(&fs::read_to_string(dir.join(n)).unwrap_or_default()))).unwrap_or_default()
}

/// The folder for a source: the link's video, or the file (its path, size and date: another recording is another source).
fn report_id(src: &VodSource) -> Result<String> {
    if src.kind == "url" {
        let key: String = ledger::source_key(&src.path_or_url).chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).take(80).collect();
        return Ok(format!("vod-{key}"));
    }
    use sha2::{Digest, Sha256};
    let m = fs::metadata(&src.path_or_url)?;
    let stamp = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    let h = Sha256::digest(format!("{}|{}|{stamp}", src.path_or_url, m.len()));
    Ok(format!("vod-file-{}", h.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>()))
}

/// The local file to read: an existing video file.
fn local_file(src: &VodSource) -> Result<PathBuf> {
    let p = PathBuf::from(src.path_or_url.trim());
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !VIDEO_EXT.contains(&ext.as_str()) {
        bail!("choose a video file ({})", VIDEO_EXT.join(", "));
    }
    if !p.is_file() {
        bail!("the video file was not found on this computer: {}", p.display());
    }
    Ok(fs::canonicalize(p)?)
}

fn linked() -> Vec<String> {
    crate::settings::channels().into_iter().map(|c| c.id).collect()
}

fn mark(dir: &Path, meta: &mut Meta, step: &str) -> Result<()> {
    add(&mut meta.done, step);
    write_json(&dir.join("vod.json"), meta)
}

/// What Whisper heard in [a, b] of `input` (the file or the downloaded audio). Cached per window; None when it can't run.
fn hear(s: &Settings, dir: &Path, input: &str, a: f64, b: f64, log: &dyn Fn(&str)) -> Option<Vec<(f64, f64, String)>> {
    let base = format!("win-{a:.0}");
    let srt = format!("{base}.srt");
    if !dir.join(&srt).exists() {
        let wav = format!("{base}.wav");
        media::ffmpeg(dir, &["-ss", &format!("{a:.2}"), "-i", input, "-t", &format!("{:.2}", b - a), "-vn", "-ar", "16000", "-ac", "1", &wav]).ok()?;
        // Run two folders deep (_sources/<source>), so the model sits two levels up.
        let r = tools::transcribe_with(dir, &wav, &srt, "../../.aiyt-tools/ggml-base.bin", &s.caption_language, log);
        let _ = fs::remove_file(dir.join(&wav));
        if let Err(e) = r {
            log(&format!("  Whisper skipped {} ({e:#})", hms(a)));
            return None;
        }
    }
    Some(tools::parse_srt(&fs::read_to_string(dir.join(&srt)).unwrap_or_default()).into_iter().map(|(x, y, t)| (x + a, y + a, t)).collect())
}

/// Scene changes in [a, b] of `input` (keyframes only: quick even on hours of 1080p).
fn scenes(dir: &Path, input: &str, a: f64, b: f64, offset: f64) -> Vec<f64> {
    let name = format!("scene-{:.0}.txt", a + offset);
    if !dir.join(&name).exists() {
        let vf = format!("scale=320:-2,select='gt(scene\\,0.3)',metadata=print:file={name}");
        if media::ffmpeg(dir, &["-skip_frame", "nokey", "-ss", &format!("{a:.2}"), "-t", &format!("{:.2}", b - a), "-i", input, "-vf", &vf, "-an", "-f", "null", "-"]).is_err() {
            return vec![];
        }
    }
    parse_scenes(&fs::read_to_string(dir.join(&name)).unwrap_or_default(), a + offset)
}

/// Black bars baked into the source (a 4:3 game inside a 16:9 video, or letterboxing): the crop that removes them,
/// when they take up enough of the picture to matter.
fn bars(dir: &Path, input: &str, at: f64, len: f64) -> Option<String> {
    let name = "bars.txt";
    let _ = fs::remove_file(dir.join(name));
    let vf = format!("cropdetect=limit=24:round=2:reset=0,metadata=print:file={name}");
    media::ffmpeg(dir, &["-ss", &format!("{at:.2}"), "-t", &format!("{:.2}", len.min(8.0)), "-i", input, "-vf", &vf, "-an", "-f", "null", "-"]).ok()?;
    let text = fs::read_to_string(dir.join(name)).ok()?;
    let _ = fs::remove_file(dir.join(name));
    parse_bars(&text)
}

/// The last crop cropdetect settled on, as an ffmpeg crop filter, if the bars are at least 4% of the width or height.
fn parse_bars(text: &str) -> Option<String> {
    let last = |k: &str| text.lines().rev().find_map(|l| l.trim().strip_prefix(&format!("lavfi.cropdetect.{k}=")).and_then(|v| v.trim().parse::<i64>().ok()));
    let (w, h, x, y) = (last("w")?, last("h")?, last("x")?, last("y")?);
    let (full_w, full_h) = (w + 2 * x, h + 2 * y);
    if w <= 0 || h <= 0 || (x * 2 < full_w * 4 / 100 && y * 2 < full_h * 4 / 100) {
        return None;
    }
    Some(format!("crop={w}:{h}:{x}:{y}"))
}

// ---------- analyze ----------

/// What the analysis may use: everything, normally. The eval holds the heatmap out to check the ranking against it.
#[derive(Clone, Debug)]
pub struct Tune {
    pub heatmap: bool,
    pub comments: bool,
    pub rerank: bool,
    /// Keep the small copies of a link's windows (the eval looks at them).
    pub keep_probes: bool,
}

impl Default for Tune {
    fn default() -> Self {
        Tune { heatmap: true, comments: true, rerank: true, keep_probes: false }
    }
}

/// Find clips: rights -> details -> (link: captions, chat, top comments, audio only, the Most replayed heatmap) -> the
/// whole video's sound -> the 40 strongest windows, spread out -> transcript, scene changes and HUD text in those
/// windows -> fit scores -> an AI's careful look at the strongest (it may only trim inside a window) -> no near-duplicates.
pub fn analyze(s: &Settings, src: &VodSource, o: &VodOpts, log: &dyn Fn(&str)) -> Result<VodReport> {
    analyze_tuned(s, src, o, &Tune::default(), log)
}

pub fn analyze_tuned(s: &Settings, src: &VodSource, o: &VodOpts, tune: &Tune, log: &dyn Fn(&str)) -> Result<VodReport> {
    let mine = linked();
    check_source(src, &mine)?;
    let file = if src.kind == "file" { Some(local_file(src)?) } else { None };
    let mut src = src.clone();
    if let Some(f) = &file {
        src.path_or_url = f.to_string_lossy().into();
    }
    let id = report_id(&src)?;
    let dir = folder(&id)?;
    fs::create_dir_all(&dir)?;
    let mut meta: Meta = read_json(&dir.join("vod.json")).unwrap_or_default();
    let mut notes: Vec<String> = vec![];
    let len = length_bounds(&o.length);
    let url = src.path_or_url.clone();

    // Details; for a link, the rights check comes before anything else is fetched.
    let input: String = if let Some(f) = &file {
        meta.title = f.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "Stream".into());
        meta.channel = crate::settings::channels().into_iter().find(|c| c.id == src.channel_id).map(|c| c.title).unwrap_or_default();
        meta.duration = media::duration(f)?;
        url.clone()
    } else {
        if !dir.join("source.info.json").exists() {
            log("Reading the video's details…");
            ytdlp(&dir, &["--no-playlist", "--skip-download", "--write-info-json", "-o", "source.%(ext)s", "--", &url], log)?;
        }
        let info: Value = read_json(&dir.join("source.info.json")).context("yt-dlp saved no details for this video")?;
        if info["is_live"] == true || ["is_live", "is_upcoming", "post_live"].contains(&info["live_status"].as_str().unwrap_or("")) {
            bail!("this stream is still live or processing: find clips once YouTube has finished the VOD");
        }
        verify_link(s, &src, &info, &mine)?;
        meta.title = info["title"].as_str().unwrap_or("Stream").into();
        meta.channel = info["channel"].as_str().or(info["uploader"].as_str()).unwrap_or("").into();
        meta.duration = info["duration"].as_f64().filter(|d| *d > 0.0).context("could not read how long this video is")?;
        write_json(&dir.join("vod.json"), &meta)?;
        if !meta.done.iter().any(|d| d == "captions") {
            llm::check_cancel()?;
            log("Fetching captions…");
            // Time-boxed: when YouTube rate-limits subtitles, yt-dlp would retry for a long time; Whisper fills in.
            if let Err(e) = ytdlp_within(&dir, &["--no-playlist", "--skip-download", "--write-subs", "--write-auto-subs", "--sub-langs", "en.*,en", "--convert-subs", "srt", "-o", "source.%(ext)s", "--", &url], 120, log) {
                llm::check_cancel()?;
                log(&format!("  no captions ({e:#})"));
            }
            mark(&dir, &mut meta, "captions")?;
        }
        if (info["was_live"] == true || info["live_status"] == "was_live") && !meta.done.iter().any(|d| d == "chat") {
            llm::check_cancel()?;
            log("Fetching the live chat replay (a few minutes for a long stream)…");
            if let Err(e) = ytdlp_within(&dir, &["--no-playlist", "--skip-download", "--write-subs", "--sub-langs", "live_chat", "-o", "source.%(ext)s", "--", &url], 900, log) {
                llm::check_cancel()?;
                log(&format!("  no chat replay ({e:#})"));
            }
            mark(&dir, &mut meta, "chat")?;
        }
        if !meta.done.iter().any(|d| d == "comments") {
            llm::check_cancel()?;
            log("Reading the top comments for timestamps viewers point at…");
            let args = ["--no-playlist", "--skip-download", "--write-comments", "--extractor-args", "youtube:max_comments=400,all,0;comment_sort=top", "-o", "comments.%(ext)s", "--", &url];
            // Only each comment's time, likes and words are kept: the raw file (it names who wrote them) goes on every
            // way out of this step, an error included.
            let raw = RawComments(dir.join("comments.info.json"));
            let got = ytdlp_within(&dir, &args, 150, log).map(|()| read_json::<Value>(&raw.0).map(|c| sig::pointers(&c, meta.duration)).unwrap_or_default());
            raw.remove()?;
            match got {
                Ok(found) => {
                    log(&format!("  {} timestamped comment{}", found.len(), if found.len() == 1 { "" } else { "s" }));
                    write_json(&dir.join("pointers.json"), &found)?;
                }
                Err(e) => {
                    llm::check_cancel()?;
                    log(&format!("  no comments ({e:#})"));
                }
            }
            mark(&dir, &mut meta, "comments")?;
        }
        if find(&dir, "audio.").is_none() {
            llm::check_cancel()?;
            log(&format!("Downloading the audio only (about {:.0} MB)…", meta.duration / 3600.0 * 22.0 + 1.0));
            ytdlp(&dir, &["--no-playlist", "-f", "ba[ext=m4a][abr<=72]/ba[ext=m4a]/ba", "-o", "audio.%(ext)s", "--", &url], log)?;
        }
        find(&dir, "audio.").context("yt-dlp found no audio-only version of this video")?
    };
    write_json(&dir.join("vod.json"), &meta)?;
    let total = meta.duration;
    log(&format!("“{}” ({}): {}", meta.title, hms(total), match src.rights.as_str() { "own" => "your own", "ccby" => "Creative Commons (CC BY)", _ => "authorized by the creator" }));

    if !dir.join("sound-full.txt").exists() || !dir.join("sound-hf.txt").exists() {
        llm::check_cancel()?;
        log("Listening to the whole video (loudness, laughter, quiet then loud)…");
        let fc = sig::sound_filter("sound-full.tmp", "sound-hf.tmp");
        media::ffmpeg(&dir, &["-i", &input, "-vn", "-filter_complex", &fc, "-map", "[o1]", "-f", "null", "-", "-map", "[o2]", "-f", "null", "-"])?;
        fs::rename(dir.join("sound-full.tmp"), dir.join("sound-full.txt"))?;
        fs::rename(dir.join("sound-hf.tmp"), dir.join("sound-hf.txt"))?;
    }
    let secs = total.ceil() as usize;
    let frames_n = (total / sig::FRAME).ceil() as usize + 1;
    let full = sig::parse_frames(&fs::read_to_string(dir.join("sound-full.txt"))?, frames_n);
    let hf: Vec<f64> = sig::parse_frames(&fs::read_to_string(dir.join("sound-hf.txt"))?, frames_n).into_iter().map(|x| x.0).collect();
    let sound = sig::sound(&full, &hf, secs);
    let msgs = sig::chat_messages(&fs::read_to_string(dir.join("source.live_chat.json")).unwrap_or_default(), CHAT_LAG);
    let chat = chat_counts(&msgs, secs);
    let caps = captions(&dir);
    let info: Option<Value> = if file.is_none() { read_json(&dir.join("source.info.json")) } else { None };
    let heat = info.as_ref().filter(|_| tune.heatmap).map(|i| sig::heatmap(i, secs)).unwrap_or_default();
    let pointers: Vec<sig::Pointer> = if tune.comments { read_json(&dir.join("pointers.json")).unwrap_or_default() } else { vec![] };
    let g = sig::Sig::build(&heat, pointers, sig::chat_hype(&msgs, secs), &sound, &caps, secs);
    let (_, parts) = combine(&sound.loud, &chat, &text_cues(&caps, secs));
    let comb = sig::mix(&sig::Mix { loud: &parts[0], chat: &parts[1], text: &parts[2], sig: &g });
    let short = sig::nms(&windows(&comb, (len.1 + 15.0) as usize, HOP), LOOK, total, len.1);
    let used = ledger::used_ranges(&ledger::source_key(&url));
    let mut signals = vec!["loudness against its local level".to_string()];
    if !heat.is_empty() {
        signals.push("YouTube's Most replayed".into());
    }
    if !g.pointers.is_empty() {
        signals.push(format!("{} timestamped comments", g.pointers.len()));
    }
    if chat.iter().any(|x| *x > 0.0) {
        signals.push("chat replay and its laughs".into());
    }
    signals.push(if caps.is_empty() { "Whisper on the moments".into() } else { "captions".into() });

    // Pictures: the file itself, or small copies of the strongest windows of a link.
    if file.is_none() {
        let probes: Vec<(f64, f64)> = short.iter().take(PROBES).map(|w| (w.from, w.to)).collect();
        if !probes.iter().all(|(a, _)| find(&dir, &format!("probe-{a:.0}.")).is_some()) {
            llm::check_cancel()?;
            log(&format!("Downloading small copies of the {} strongest moments to look at…", probes.len()));
            // YouTube paces each download, so 4 run side by side (each takes every 4th window still missing).
            let missing: Vec<(f64, f64)> = probes.iter().copied().filter(|(a, _)| find(&dir, &format!("probe-{a:.0}.")).is_none()).collect();
            let groups: Vec<Vec<(f64, f64)>> = (0..PROBE_JOBS).map(|k| missing.iter().copied().skip(k).step_by(PROBE_JOBS).collect::<Vec<_>>()).filter(|g| !g.is_empty()).collect();
            let errs: Vec<String> = std::thread::scope(|sc| {
                let hs: Vec<_> = groups
                    .iter()
                    .map(|g| {
                        let (dir, url) = (&dir, &url);
                        sc.spawn(move || {
                            // A stalled section must not hold up the analysis: what arrived in time is used.
                            let args = probe_args(url, g);
                            ytdlp_within(dir, &args.iter().map(String::as_str).collect::<Vec<_>>(), 60 + 40 * g.len() as u64, &|_| {}).err().map(|e| format!("{e:#}"))
                        })
                    })
                    .collect();
                hs.into_iter().filter_map(|h| h.join().unwrap_or_else(|_| Some("crashed".into()))).collect()
            });
            llm::check_cancel()?;
            let got = probes.iter().filter(|(a, _)| find(&dir, &format!("probe-{a:.0}.")).is_some()).count();
            if got < probes.len() {
                notes.push(format!("Scene and HUD checks skipped for {} of {} moments: their small copies did not arrive in time ({}).", probes.len() - got, probes.len(), errs.first().map(|e| clean_note(e)).unwrap_or_default()));
            }
        }
    }
    let picture = |w: &Win| -> Option<(String, f64)> {
        if file.is_some() {
            return Some((input.clone(), 0.0));
        }
        find(&dir, &format!("probe-{:.0}.", w.from)).map(|p| (p, w.from))
    };

    log(&format!("Looking closely at {} moments…", short.len()));
    let mut feats: Vec<Feat> = vec![];
    let mut frames: Vec<(usize, f64, PathBuf)> = vec![];
    for (k, w) in short.iter().enumerate() {
        llm::check_cancel()?;
        let r = (w.from as usize).min(secs)..(w.to as usize).min(secs);
        let (said, heard) = if !caps.is_empty() {
            (caps.iter().filter(|c| c.1 > w.from && c.0 < w.to).cloned().collect(), true)
        } else {
            match hear(s, &dir, &input, w.from, w.to, log) {
                Some(v) => (v, true),
                None => (vec![], false),
            }
        };
        // Captions don't exist for a file: the words heard here give this window its setup -> payoff.
        let mut wsig = g.slice(r.start, r.end);
        if caps.is_empty() && heard {
            let (_, arc) = sig::word_cues(&said.iter().map(|x| (x.0 - w.from, x.1 - w.from, x.2.clone())).collect::<Vec<_>>(), r.len());
            wsig.arc = arc;
            wsig.arcs = sig::arcs(&said);
        }
        let mut f = Feat { from: w.from, to: w.to, peak: w.peak, excite: comb[r.clone()].to_vec(), loud: parts[0][r.clone()].to_vec(), chat: parts[1][r].to_vec(), said, heard, sig: wsig, ..Default::default() };
        if let Some((pic, off)) = picture(w) {
            let (a, b) = if off > 0.0 { (0.0, w.to - w.from) } else { (w.from, w.to) };
            f.scenes = scenes(&dir, &pic, a, b, off);
            f.video = true;
            // One pass over the window: a frame every 4 seconds from 1 s in (at most 15), for the OCR.
            let stem = format!("frame-{:.0}-", w.from);
            let pattern = format!("{stem}%02d.jpg");
            if !dir.join(format!("{stem}01.jpg")).exists() {
                let _ = media::ffmpeg(&dir, &["-ss", &format!("{:.2}", w.from + 1.0 - off), "-t", &format!("{:.2}", w.to - w.from - 1.0), "-i", &pic, "-vf", "fps=1/4:start_time=0,scale=1280:-2", "-frames:v", "15", "-q:v", "3", &pattern]);
            }
            for n in 1..=15 {
                let name = dir.join(format!("{stem}{n:02}.jpg"));
                if name.exists() {
                    frames.push((k, w.from + 1.0 + 4.0 * (n - 1) as f64, name));
                }
            }
        }
        f.used = ledger::overlaps_used(&used, (w.from, w.to));
        f.near_used = used.iter().map(|u| if u.1 < w.from { w.from - u.1 } else if u.0 > w.to { u.0 - w.to } else { 0.0 }).fold(f64::INFINITY, f64::min);
        feats.push(f);
    }
    let mut boxes: Vec<Vec<[f64; 4]>> = vec![vec![]; feats.len()];
    if !frames.is_empty() {
        signals.push("scene changes".into());
        llm::check_cancel()?;
        log(&format!("Reading HUD text in {} frames…", frames.len()));
        match ocr(&frames.iter().map(|f| f.2.clone()).collect::<Vec<_>>()) {
            Ok(out) => {
                let read = parse_ocr(&out);
                for (k, f) in feats.iter_mut().enumerate() {
                    let seen: Vec<(f64, Vec<OcrLine>)> = frames.iter().filter(|x| x.0 == k).filter_map(|x| read.iter().find(|r| Path::new(&r.0) == x.2).map(|r| (x.1, r.1.clone()))).collect();
                    let all: Vec<&OcrLine> = seen.iter().flat_map(|m| m.1.iter()).collect();
                    f.ocr_conf = (!seen.is_empty()).then(|| if all.is_empty() { 0.5 } else { all.iter().map(|l| l.conf).sum::<f64>() / all.len() as f64 });
                    f.hud = hud_events(&seen);
                    boxes[k] = all.iter().filter(|l| l.conf >= 0.4).map(|l| l.bbox).collect();
                }
                signals.push("HUD text".into());
            }
            Err(e) => notes.push(format!("HUD text check unavailable on this computer ({e:#}); ranked without it.")),
        }
    }

    let niche = niche_words(o.profile.as_ref());
    let tail = o.profile.as_ref().and_then(|p| p["style"]["payoff_secs"].as_f64()).unwrap_or(3.0).clamp(1.0, 8.0);
    let mut ranked: Vec<Candidate> = feats.iter().map(|f| rank(f, len, &niche, tail)).collect();
    if tune.rerank {
        match rerank(s, &meta.title, &src.channel_id, &feats, &mut ranked, len, &niche, log) {
            Ok(0) => {}
            Ok(n) => signals.push(format!("an AI's careful look at the top {n}")),
            Err(e) => notes.push(format!("The AI's careful look was skipped ({}); ranked by the signals alone.", clean_note(&format!("{e:#}")))),
        }
    }
    dedupe(&feats, &mut ranked);
    let all: Vec<Value> = feats.iter().zip(&ranked).map(|(f, c)| json!({"from": f.from, "to": f.to, "candidate": c})).collect();
    write_json(&dir.join("ranked.json"), &all)?;
    let (keep, more) = finalize(&ranked, o.count, ranked.len());
    let wins: Vec<Window> = keep.iter().map(|k| Window { from: feats[*k].from, to: feats[*k].to, said: feats[*k].said.clone(), hud: feats[*k].hud.clone(), boxes: boxes[*k].clone(), edited: false }).collect();
    notes.insert(0, format!("Signals: {}. {} moments looked at. The fit score says how well a moment works as a short for this channel, not how many views it will get.", signals.join(", "), ranked.len()));
    notes.extend(more);
    let report = VodReport { id, source: src, duration: total, candidates: keep.iter().map(|k| ranked[*k].clone()).collect(), notes };
    write_json(&dir.join("report.json"), &report)?;
    write_json(&dir.join("windows.json"), &wins)?;
    for e in fs::read_dir(&dir).into_iter().flatten().filter_map(|e| e.ok()) {
        let n = e.file_name().to_string_lossy().to_string();
        if n.starts_with("frame-") || (n.starts_with("probe-") && !tune.keep_probes) {
            let _ = fs::remove_file(e.path());
        }
    }
    let n = report.candidates.iter().filter(|c| !c.blocked).count();
    log(&format!("{n} clip{} worth making", if n == 1 { "" } else { "s" }));
    Ok(report)
}

/// A saved report.
pub fn load_report(id: &str) -> Result<VodReport> {
    read_json(&folder(id)?.join("report.json")).context("that analysis is gone: press Find clips again")
}

/// Ten seconds of the source's sound from `at`, to hear a moment before choosing it. Returns the file's path.
pub fn preview(id: &str, at: f64) -> Result<String> {
    let dir = folder(id)?;
    let r = load_report(id)?;
    let input = if r.source.kind == "file" { local_file(&r.source)?.to_string_lossy().to_string() } else { find(&dir, "audio.").context("this video's audio is gone: press Find clips again")? };
    let at = at.max(0.0).floor();
    let name = format!("preview-{at:.0}.m4a");
    if !dir.join(&name).exists() {
        media::ffmpeg(&dir, &["-ss", &format!("{at:.0}"), "-i", &input, "-t", "10", "-vn", "-c:a", "aac", "-b:a", "64k", &name])?;
    }
    Ok(dir.join(name).to_string_lossy().into())
}

/// You moved a pick's start or end: kept within 15 s of its window and 5-90 s long, saved in the report.
pub fn trim(id: &str, index: usize, start: f64, end: f64) -> Result<Candidate> {
    let dir = folder(id)?;
    let mut r = load_report(id)?;
    let mut wins: Vec<Window> = read_json(&dir.join("windows.json")).unwrap_or_default();
    let (Some(c), Some(w)) = (r.candidates.get_mut(index), wins.get_mut(index)) else { bail!("that moment is not in the analysis") };
    let (s, e) = clamp_edit(start, end, w.from, w.to, r.duration);
    if let Some(t) = menus(&w.hud).into_iter().find(|t| *t >= s && *t <= e) {
        bail!("that range shows a menu, pause or loading screen at {}: move the start or end past it", hms(t));
    }
    (c.start, c.end, w.edited) = (s, e, true);
    c.cut_plan = format!("{} – {} ({:.0} s), set by you. Window {} – {}", hms(s), hms(e), e - s, hms(w.from), hms(w.to));
    let out = c.clone();
    write_json(&dir.join("report.json"), &r)?;
    write_json(&dir.join("windows.json"), &wins)?;
    Ok(out)
}

/// An edited range: within 15 s of the window, inside the video, 5-90 s long.
pub fn clamp_edit(start: f64, end: f64, from: f64, to: f64, total: f64) -> (f64, f64) {
    let lo = (from - 15.0).max(0.0);
    let hi = (to + 15.0).min(if total > 0.0 { total } else { f64::MAX });
    let s = start.clamp(lo, (hi - 5.0).max(lo));
    let e = end.clamp(s + 5.0, (s + 90.0).min(hi).max(s + 5.0));
    (s, e)
}

// ---------- make ----------

/// One clip job per pick (indexes into the report), pinned to the source's channel. The writer runs when the first is made.
pub fn make(s: &Settings, report: &VodReport, picks: &[usize], o: &VodOpts, log: &dyn Fn(&str)) -> Result<Vec<String>> {
    let saved = load_report(&report.id)?;
    let src = &saved.source;
    check_source(src, &linked())?;
    if src.kind == "file" {
        local_file(src)?;
    }
    let dir = folder(&saved.id)?;
    let wins: Vec<Window> = read_json(&dir.join("windows.json")).unwrap_or_default();
    let meta: Meta = read_json(&dir.join("vod.json")).unwrap_or_default();
    let len = length_bounds(&o.length);
    let used = ledger::used_ranges(&ledger::source_key(&src.path_or_url));
    let mut chosen: Vec<(Candidate, Window)> = vec![];
    for i in picks {
        let (Some(c), Some(w)) = (saved.candidates.get(*i), wins.get(*i)) else { continue };
        if c.blocked || ledger::overlaps_used(&used, (c.start, c.end)) || chosen.iter().any(|p| p.0.start == c.start) {
            log(&format!("  skipped {}: blocked or already used", hms(c.start)));
            continue;
        }
        let mut c = c.clone();
        if !w.edited {
            c.end = c.end.min(c.start + len.1);
        }
        chosen.push((c, w.clone()));
    }
    chosen.truncate(MAX_CLIPS);
    if chosen.is_empty() {
        bail!("pick at least one moment that is not blocked");
    }
    let _pin = crate::settings::pin_channel(&src.channel_id);
    let formula = crate::formula::load().map(|f| crate::formula::brief(&f)).unwrap_or_default();
    let layout = if ["crop", "blur", "split"].contains(&o.layout.as_str()) { o.layout.clone() } else { "blur".into() };
    let corner = o.facecam.clone().filter(|c| ["tl", "tr", "bl", "br"].contains(&c.as_str())).unwrap_or_else(|| "br".into());
    let key = ledger::source_key(&src.path_or_url);
    let parts = chosen.len() as u32;
    let mut ids: Vec<String> = vec![];
    for (k, (c, _)) in chosen.iter().enumerate() {
        let label = format!("{} at {}", meta.title, hms(c.start));
        let id = pipeline::create_job_with(&label, &[], &formula, 0)?;
        let mut st = pipeline::load_state(&id)?;
        (st.source_url, st.source_title, st.source_channel) = (src.path_or_url.clone(), meta.title.clone(), meta.channel.clone());
        (st.group, st.part, st.parts) = (ids.first().cloned().unwrap_or_else(|| id.clone()), k as u32 + 1, parts);
        (st.vod, st.layout, st.corner, st.rights, st.permission) = (saved.id.clone(), layout.clone(), corner.clone(), src.rights.clone(), src.authorized_by.clone().unwrap_or_default());
        st.channel_id = src.channel_id.clone();
        st.clip_style = crate::clip_style::preset_name(&o.style).to_string(); // clip look (Agent R)
        pipeline::save_state(&id, &st)?;
        ledger::reserve(&key, c.start, c.end, &id, &label)?;
        ids.push(id);
    }
    let profile: String = o.profile.as_ref().map(|p| p.to_string().chars().take(800).collect()).unwrap_or_default();
    let batch = Batch { source: src.clone(), title: meta.title.clone(), channel: meta.channel.clone(), duration: saved.duration, length: len, picks: chosen };
    write_json(&dir.join(format!("picks-{}.json", ids[0])), &batch)?;
    fs::write(dir.join(format!("profile-{}.txt", ids[0])), profile)?;
    log(&format!("{} clip{} queued; the writer is {}", ids.len(), if ids.len() == 1 { "" } else { "s" }, s.pick("clips").0));
    Ok(ids)
}

/// The batch's shorts, written once for all its parts by the writer (only trimming inside each pick's window), or plainly
/// if the writer fails. Saved as moments-<batch>.json.
fn moments(s: &Settings, id: &str, st: &JobState, log: &dyn Fn(&str)) -> Result<Vec<Value>> {
    let dir = folder(&st.vod)?;
    let batch_id = if st.group.is_empty() { id.to_string() } else { st.group.clone() };
    let path = dir.join(format!("moments-{batch_id}.json"));
    if let Some(m) = read_json(&path) {
        return Ok(m);
    }
    let b: Batch = read_json(&dir.join(format!("picks-{batch_id}.json"))).context("this batch's moments are missing: press Find clips again and make them anew")?;
    let profile = fs::read_to_string(dir.join(format!("profile-{batch_id}.txt"))).unwrap_or_default();
    stage(id, 2, 7, &format!("AI is trimming and writing {} short(s)…", b.picks.len()), log);
    let raw = write_moments(s, &b, &profile, &st.formula, log)?;
    let credit = credit(&b.source, &b.title, &b.channel);
    let mut out = merge_moments(&raw, &b.picks, b.length, &b.title);
    let key = ledger::source_key(&b.source.path_or_url);
    for (k, m) in out.iter_mut().enumerate() {
        m["description"] = format!("{}{credit}", m["description"].as_str().unwrap_or("")).into();
        m["hud_boxes"] = json!(b.picks[k].1.boxes);
        if let Some(t) = payoff_at(&b.picks[k].1.hud, m["start"].as_f64().unwrap_or(0.0), m["end"].as_f64().unwrap_or(0.0)) {
            m["payoff"] = t.into(); // the punch-in lands here
        }
        let part = pipeline::list_jobs_all().into_iter().find(|j| (j["group"] == batch_id.as_str() || j["id"] == batch_id.as_str()) && j["part"].as_u64().unwrap_or(1) == k as u64 + 1);
        if let Some(job) = part.as_ref().and_then(|j| j["id"].as_str()) {
            ledger::reserve(&key, m["start"].as_f64().unwrap_or(0.0), m["end"].as_f64().unwrap_or(0.0), job, m["title"].as_str().unwrap_or(""))?;
        }
    }
    write_json(&path, &out)?;
    Ok(out)
}

/// The payoff of a cut (seconds of the source): the first HUD success / fail / kill read inside it.
fn payoff_at(hud: &[Hud], start: f64, end: f64) -> Option<f64> {
    hud.iter().find(|h| h.t >= start && h.t <= end && h.kind != "objective").map(|h| h.t)
}

/// cut.mp4 for one clip: straight from the file, or only its part of the link (up to 1080p, a little padding).
fn cut(s: &Settings, id: &str, dir: &Path, script: &Value, st: &JobState, log: &dyn Fn(&str)) -> Result<()> {
    let (start, end) = (script["start"].as_f64().unwrap_or(0.0), script["end"].as_f64().unwrap_or(45.0));
    let len = format!("{:.2}", end - start);
    if !st.source_url.starts_with("https://") {
        let file = PathBuf::from(&st.source_url);
        if !file.is_file() {
            bail!("the video file is gone: {}", file.display());
        }
        stage(id, 3, 7, &format!("Cutting {} – {}…", hms(start), hms(end)), log);
        let (ss, input) = (format!("{start:.2}"), file.to_string_lossy().to_string());
        let crop = bars(dir, &input, start, end - start);
        return media::encode(s, dir, ["-ss", &ss, "-i", &input, "-t", &len].map(String::from).to_vec(), &cut_post(crop.as_deref()));
    }
    let total = read_json::<Meta>(&folder(&st.vod)?.join("vod.json")).map(|m| m.duration).unwrap_or(0.0);
    let (a, b) = ((start - PAD).max(0.0), if total > 0.0 { (end + PAD).min(total) } else { end + PAD });
    // A part can come back cut short or unreadable when YouTube throttles: check it and fetch it once more.
    let mut sec_len = None;
    for attempt in 0..2 {
        if find(dir, "section.").is_none() {
            stage(id, 3, 7, &format!("Downloading only {} – {} of the video…", hms(a), hms(b)), log);
            let args = section_args(&st.source_url, a, b);
            ytdlp(dir, &args.iter().map(String::as_str).collect::<Vec<_>>(), log)?;
        }
        let sec = find(dir, "section.").context("yt-dlp did not save that part of the video")?;
        match media::duration(&dir.join(&sec)) {
            Ok(d) if section_complete(d, b - a) => {
                sec_len = Some((sec, d));
                break;
            }
            got => {
                let _ = fs::remove_file(dir.join(&sec));
                if attempt == 1 {
                    bail!("YouTube sent that part of the video broken or cut short twice ({}); try again later", got.map(|d| format!("{d:.0} of {:.0} s", b - a)).unwrap_or_else(|e| format!("{e:#}")));
                }
                log("  that part came back broken or cut short; downloading it again…");
            }
        }
    }
    let (sec, sec_dur) = sec_len.context("yt-dlp did not save that part of the video")?;
    let off = section_offset(start, a, b, sec_dur);
    stage(id, 3, 7, &format!("Cutting {} – {}…", hms(start), hms(end)), log);
    let crop = bars(dir, &sec, off, end - start);
    let cut = media::encode(s, dir, ["-ss", &format!("{off:.2}"), "-i", &sec, "-t", &len].map(String::from).to_vec(), &cut_post(crop.as_deref()));
    let _ = fs::remove_file(dir.join(sec)); // also when cutting failed or was cancelled
    cut
}

/// A narration line starting at `at` (clip seconds) and lasting `len` ends before the clip does.
fn line_fits(at: f64, len: f64, dur: f64) -> bool {
    at >= 0.0 && at + len <= dur - 0.3
}

/// yt-dlp's comments file names the people who wrote them: removed as soon as their timestamps are read, and on drop
/// (an early return, a panic) as well.
struct RawComments(PathBuf);

impl RawComments {
    fn remove(&self) -> Result<()> {
        match fs::remove_file(&self.0) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).context("could not delete the downloaded comments file"),
            _ => Ok(()),
        }
    }
}

impl Drop for RawComments {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Raw comments files left by a crash in any source folder are removed (at start-up and before an analysis).
pub fn forget_raw_comments() {
    let Ok(rd) = fs::read_dir(out_dir().join("_sources")) else { return };
    for d in rd.filter_map(|e| e.ok()) {
        let _ = fs::remove_file(d.path().join("comments.info.json"));
    }
}

/// A downloaded part is usable when it holds at least 90% of what was asked for (yt-dlp cuts on keyframes, so a little
/// less is normal).
fn section_complete(got: f64, want: f64) -> bool {
    got.is_finite() && got >= want * 0.9 - 0.5
}

/// Output arguments for cut.mp4, with the black-bar crop when the source has bars.
fn cut_post(crop: Option<&str>) -> Vec<&str> {
    let mut a = vec![];
    if let Some(c) = crop {
        a.extend(["-vf", c]);
    }
    a.extend(["-c:a", "aac", "cut.mp4"]);
    a
}

/// Every clip of this source has been cut: the downloaded audio and listening files go (the analysis stays, so another
/// Find clips only downloads the audio again).
fn tidy(id: &str) {
    let Ok(dir) = folder(id) else { return };
    let pending = pipeline::list_jobs_all().iter().any(|j| j["vod"] == id && j["id"].as_str().and_then(|i| pipeline::job_dir(i).ok()).is_some_and(|d| !d.join("cut.mp4").exists()));
    if pending {
        return;
    }
    for e in fs::read_dir(&dir).into_iter().flatten().filter_map(|e| e.ok()) {
        let n = e.file_name().to_string_lossy().to_string();
        if n.starts_with("audio.") || n.starts_with("preview-") || (n.starts_with("win-") && n.ends_with(".wav")) || n == "source.live_chat.json" {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Builds one VOD clip: its words (the writer, once per batch), the cut, Whisper subtitles of the clip, the narration lines
/// in the channel's voice over the ducked source sound, the layout, captions clear of the HUD, and a thumbnail.
pub fn build(s: &Settings, id: &str, log: &dyn Fn(&str)) -> Result<()> {
    let st = pipeline::load_state(id)?;
    let dir = pipeline::job_dir(id)?;
    let script_path = dir.join("script.json");
    if !script_path.exists() {
        let all = moments(s, id, &st, log)?;
        let m = all.get(st.part.max(1) as usize - 1).context("this part has no moment; delete it")?;
        write_json(&script_path, m)?;
    }
    let script: Value = read_json(&script_path).context("script.json is unreadable")?;
    log(&format!("Moment: “{}”", script["title"].as_str().unwrap_or("")));
    if !dir.join("cut.mp4").exists() {
        cut(s, id, &dir, &script, &st, log)?;
        tidy(&st.vod);
    }
    let dur = media::duration(&dir.join("cut.mp4"))?;
    // Every word with its time (Whisper, one word per piece); cut.srt (segments) is kept for the other steps.
    let words_path = dir.join("cut.words.srt");
    if !words_path.exists() {
        stage(id, 4, 7, "Writing subtitles (Whisper, word by word, this clip only)…", log);
        if let Err(e) = clip_style::hear_words(&dir, "cut.mp4", "cut.words.srt", &s.caption_language) {
            log(&format!("  word timing unavailable ({e:#}): subtitles by segment"));
            if let Err(e) = tools::transcribe(&dir, "cut.mp4", "cut.srt", &s.caption_language, log) {
                log(&format!("  subtitles skipped: {e:#}"));
            }
            let segs = tools::parse_srt(&fs::read_to_string(dir.join("cut.srt")).unwrap_or_default());
            if !segs.is_empty() {
                let _ = fs::write(&words_path, clip_style::to_srt(&segs)); // else tried again next time
            }
        }
    }
    let pieces = tools::parse_srt(&fs::read_to_string(&words_path).unwrap_or_default());
    let mut speech = clip_style::speech_words(&pieces);
    if speech.iter().any(|w| w.text.split_whitespace().count() > 1) {
        speech = clip_style::split_words(&pieces); // segment fallback: spread each segment's words over it
    }
    if !dir.join("cut.srt").exists() {
        let _ = fs::write(dir.join("cut.srt"), clip_style::to_srt(&clip_style::segments(&speech)));
    }
    let energy = clip_style::energy(&dir, "cut.mp4");
    let start = script["start"].as_f64().unwrap_or(0.0);
    let lines = script["commentary"].as_array().cloned().unwrap_or_default();
    // An intro line from the writer is spoken over the very start; the commentary lines where they were planned.
    let mut todo: Vec<(f64, String, bool)> = vec![];
    if let Some(intro) = script["intro"].as_str().filter(|t| !t.trim().is_empty()) {
        todo.push((0.0, intro.trim().to_string(), true));
    }
    for l in &lines {
        let (Some(at), Some(text)) = (l["at"].as_f64(), l["line"].as_str()) else { continue };
        let rel = at - start;
        if rel < 0.0 || rel > dur - 1.0 || text.trim().is_empty() {
            continue;
        }
        todo.push((rel, text.trim().to_string(), false));
    }
    if !todo.is_empty() {
        stage(id, 5, 7, &format!("Recording {} narration line(s)…", todo.len()), log);
    }
    // Clip commentary is read a touch quicker than story narration (unless the channel set its own pace).
    let voice_s = Settings { kokoro_pace: clip_style::kokoro_pace(s.kokoro_pace), ..s.clone() };
    let mut made: Vec<(f64, f64, String, String, bool)> = vec![]; // (wanted start, length, file, text, intro)
    for (k, (rel, text, intro)) in todo.iter().enumerate() {
        let sub = dir.join(format!("nar-{k}"));
        let (wav, paced) = (sub.join("voice.wav"), sub.join("line.wav"));
        if !wav.exists() {
            fs::create_dir_all(&sub)?;
            fs::write(sub.join("narration.txt"), text)?;
            if let Err(e) = media::voice(&voice_s, &sub, log) {
                llm::check_cancel()?;
                log(&format!("  narration line skipped: {e:#}"));
                continue;
            }
        }
        if !paced.exists() {
            // Natural pace (a dragging or rushed line is brought into range) and no dead air at the end.
            let tempo = clip_style::fit_tempo(text.split_whitespace().count(), media::duration(&wav).unwrap_or(0.0));
            let af = format!("atempo={tempo:.3},areverse,silenceremove=start_periods=1:start_threshold=-50dB:start_silence=0.08,areverse");
            if media::ffmpeg(&sub, &["-i", "voice.wav", "-af", &af, "line.wav"]).is_err() {
                fs::copy(&wav, &paced)?;
            }
        }
        // Its real length: a line is moved to fit, never cut off at the end of the clip.
        let d = media::duration(&paced).unwrap_or(0.0);
        if d > 0.0 {
            made.push((*rel, d, format!("nar-{k}/line.wav"), text.clone(), *intro));
        }
    }
    // Into the quieter gaps of the source speech (up to ±1.5 s); an intro stays at the start.
    let free: Vec<(f64, f64)> = made.iter().filter(|m| !m.4).map(|m| (m.0, m.1)).collect();
    let mut placed = clip_style::place_lines(&free, &speech, &energy, dur).into_iter();
    let mut voices: Vec<(f64, String)> = vec![];
    let mut said: Vec<Vec<clip_style::Word>> = vec![];
    let mut fitted = 0;
    for (rel, d, file, text, intro) in &made {
        let at = if *intro { 0.0 } else { placed.next().unwrap_or(*rel) };
        if !line_fits(at, *d, dur) {
            log(&format!("  narration line skipped: it is {d:.1}s long and does not fit before the clip ends: \"{}\"", first_words(text, 5)));
            continue;
        }
        if !*intro {
            fitted += 1;
        }
        if (at - rel).abs() > 0.05 {
            log(&format!("  narration moved {:+.1}s into a quieter gap: \"{}\"", at - rel, first_words(text, 5)));
        }
        voices.push((at, file.clone()));
        said.push(clip_style::narration_words(text, at, *d));
    }
    let planned = lines.iter().filter(|l| l["line"].as_str().is_some_and(|t| !t.trim().is_empty()) && l["at"].as_f64().is_some_and(|at| at - start >= 0.0 && at - start <= dur - 1.0)).count();
    let recorded = fitted;
    if let Some(why) = narration_gap(planned, recorded) {
        // An unnarrated clip is close to a plain re-upload: it waits for the user instead of posting by itself.
        log(&format!("  held for review: {why}"));
        let mut held = script.clone();
        let mut issues = held["issues"].as_array().cloned().unwrap_or_default();
        issues.retain(|i| i["kind"] != "narration");
        issues.push(json!({"severity": "blocker", "kind": "narration", "reason": why}));
        held["issues"] = issues.into();
        if said.is_empty() {
            if let Some(d) = held["description"].as_str() {
                held["description"] = d.replace("trimmed, reframed, captioned and narrated", "trimmed, reframed and captioned").into();
            }
        }
        write_json(&script_path, &held)?;
    }
    let boxes: Vec<[f64; 4]> = serde_json::from_value(script["hud_boxes"].clone()).unwrap_or_default();
    let style = if st.clip_style.is_empty() { s.clip_style.as_str() } else { st.clip_style.as_str() };
    let mut look = clip_style::Look::new(s, style, script["hook"].as_str().unwrap_or(""), caption_margin(&st.layout, &boxes), dur);
    look.payoff = clip_style::payoff(&script, start, dur, &energy);
    look.cta = script["cta_line"].as_str().unwrap_or("").to_string();
    look.progress = s.clip_progress;
    if st.layout == "blur" {
        // Full frame: the captions go in the blurred band under the picture, where no HUD or hotbar can be (whatever the
        // picture's shape: 4:3 sources stand taller than 16:9 ones).
        if let Some((w, h)) = media::video_size(&dir, "cut.mp4").filter(|(w, h)| *w > 0 && *h > 0 && h * 5 <= w * 4) {
            look.margin_v = 420;
            look.below_picture(960.0 + 540.0 * h as f64 / w as f64);
        }
    }
    log(&format!("  look: {}{}", look.preset.name, look.payoff.map_or(String::new(), |t| format!(", punch-in at {t:.1}s"))));
    fs::write(dir.join("captions.ass"), clip_style::clip_ass(&look, &speech, &said))?;
    stage(id, 6, 7, "Mixing the sound…", log);
    let lufs = media::mix_clip_audio(&dir, dur, &voices)?;
    log(&format!("  sound: {lufs:.1} LUFS"));
    stage(id, 6, 7, "Rendering the short…", log);
    media::render_styled(s, &dir, dur, &media::frame(&st.layout, &st.corner), look.payoff.map(|t| (t, look.preset.zoom)))?;
    stage(id, 7, 7, "Making thumbnail…", log);
    media::thumbnail(&dir, script["thumbnail_text"].as_str().unwrap_or(""))?;
    log("Clip ready ✔");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet_hud_clip() -> Feat {
        Feat {
            from: 0.0,
            to: 60.0,
            peak: 30.0,
            excite: vec![0.2; 60],
            loud: vec![0.3; 60],
            chat: vec![0.0; 60],
            said: vec![(6.0, 9.0, "okay we need to lose the police first".into()), (20.0, 23.0, "go go go".into()), (44.0, 46.0, "yes".into())],
            heard: true,
            scenes: vec![4.5],
            hud: vec![Hud { t: 40.0, kind: "success".into(), text: "MISSION PASSED".into() }],
            ocr_conf: Some(0.9),
            video: true,
            near_used: f64::INFINITY,
            ..Default::default()
        }
    }

    fn loud_filler() -> Feat {
        Feat { from: 0.0, to: 60.0, peak: 30.0, excite: vec![3.5; 60], loud: vec![3.5; 60], chat: vec![0.0; 60], said: vec![(10.0, 11.0, "AAAH".into())], heard: true, video: true, near_used: f64::INFINITY, ..Default::default() }
    }

    #[test]
    fn a_quiet_hud_confirmed_payoff_outranks_loud_filler() {
        let len = length_bounds("30-45");
        let quiet = rank(&quiet_hud_clip(), len, &[], 3.0);
        let loud = rank(&loud_filler(), len, &[], 3.0);
        assert!(quiet.fit_score > loud.fit_score, "{quiet:?}\n{loud:?}");
        assert!(quiet.fit_score >= VIABLE && loud.fit_score < VIABLE, "{} {}", quiet.fit_score, loud.fit_score);
        assert_eq!((quiet.start, quiet.end), (6.0, 43.0)); // opens on speech, ends 3 s after MISSION PASSED
        for e in ["clear hook", "payoff", "HUD confirmed", "room for narration"] {
            assert!(quiet.evidence.contains(&e.to_string()), "{e}: {quiet:?}");
        }
        assert!(quiet.reasons.iter().any(|r| r.contains("MISSION PASSED")) && quiet.cut_plan.contains("MISSION PASSED"));
        assert!(!quiet.blocked && quiet.flags.is_empty(), "{quiet:?}");
        assert!(quiet.commentary_plan.iter().all(|c| c["at"].as_f64().unwrap() >= quiet.start && c["line"] == ""));
        assert!(loud.flags.contains(&"loud without context".to_string()) && !loud.evidence.contains(&"payoff".to_string()));
        // Already made: blocked whatever it scores, and never offered.
        let used = rank(&Feat { used: true, near_used: 0.0, ..quiet_hud_clip() }, len, &[], 3.0);
        assert!(used.blocked && used.flags.contains(&"already used in another short".to_string()));
        let (keep, notes) = finalize(&[used.clone(), loud.clone()], 3, 2);
        assert_eq!(keep, vec![0]); // shown, but only as blocked
        assert!(notes[0].starts_with("No viable clips") && notes[1].contains("already used"), "{notes:?}");
        // Long clips carry the copyright caveat.
        assert!(rank(&quiet_hud_clip(), length_bounds("60-90"), &[], 3.0).flags.contains(&LONG_CAVEAT.to_string()));
    }

    /// A talky window the crowd pointed at: replayed most, comments on it, chat laughing, a setup and a payoff.
    fn crowd_moment() -> Feat {
        let secs = 60;
        let mut heat = vec![0.05; secs];
        heat.iter_mut().skip(20).take(20).for_each(|v| *v = 1.0);
        let said = vec![
            (1.0, 4.0, "Okay wait, watch this.".to_string()),
            (5.0, 9.0, "I am going to jump the whole gap.".to_string()),
            (21.0, 23.0, "No way! It worked!".to_string()),
            (24.0, 27.0, "[Laughter]".to_string()),
            (28.0, 31.0, "I can not believe that.".to_string()),
        ];
        let pointers = vec![sig::Pointer { t: 21.0, likes: 649, text: "the jump lol".into() }, sig::Pointer { t: 22.0, likes: 12, text: "".into() }];
        let mut hype = vec![0.0; secs];
        hype.iter_mut().skip(22).take(8).for_each(|v| *v = 3.0);
        let mut g = sig::Sig::build(&heat, pointers, vec![], &sig::Sound::default(), &said, secs);
        g.hype = hype;
        Feat { from: 0.0, to: 60.0, peak: 22.0, excite: vec![0.5; secs], loud: vec![1.0; secs], chat: vec![0.5; secs], said, heard: true, video: true, ocr_conf: Some(0.9), near_used: f64::INFINITY, sig: g, ..Default::default() }
    }

    #[test]
    fn the_crowd_and_reactions_explain_and_lift_a_moment() {
        let len = length_bounds("30-45");
        let c = rank(&crowd_moment(), len, &[], 3.0);
        for e in ["most replayed", "comments point here", "chat hype", "laughter", "setup → payoff"] {
            assert!(c.evidence.contains(&e.to_string()), "{e}: {c:?}");
        }
        let why = c.reasons.join(" | ");
        assert!(why.contains("Most replayed") && why.contains("2 timestamped comments point here (661 likes), e.g. \"the jump lol\""), "{why}");
        assert!(why.contains("Sets up (\"wait\" at 0:01) and pays off (\"no way\" at 0:21)") && why.contains("Laughter in the captions at 0:24"), "{why}");
        assert!(c.fit_score >= 70 && c.start == 1.0, "{c:?}");
        // The same window without its crowd scores lower; the old quiet HUD clip still clears the bar and loud filler
        // still does not (shouting without context is never filler).
        let bare = Feat { sig: sig::Sig::default(), ..crowd_moment() };
        assert!(rank(&bare, len, &[], 3.0).fit_score < c.fit_score);
        // Loud, few words, no HUD: penalized without context, not when the crowd replays it (a jump scare is the clip).
        let mut loud = Feat { loud: vec![3.5; 60], excite: vec![3.5; 60], said: vec![(10.0, 11.0, "AAAH".into())], ..crowd_moment() };
        loud.sig.arcs.clear();
        loud.sig.pointers.clear();
        loud.sig.comments.clear();
        loud.sig.hype = vec![0.0; 60];
        assert!(!rank(&loud, len, &[], 3.0).flags.contains(&"loud without context".to_string()));
        loud.sig.heat = vec![];
        assert!(rank(&loud, len, &[], 3.0).flags.contains(&"loud without context".to_string()));
    }

    #[test]
    fn the_ai_rerank_may_only_trim_inside_a_window() {
        let len = length_bounds("30-45");
        let f = crowd_moment();
        let base = rank(&f, len, &[], 3.0);
        let verdict = |start: f64, end: f64, score: f64| sig::Verdict { hook: 8.0, payoff: 9.0, peak: 7.0, clarity: 6.0, share: 9.0, score, start: Some(start), end: Some(end), why: "A clean jump that lands.".into() };
        // Outside the window: the trim is ignored, the score still counts.
        let mut c = base.clone();
        apply_verdict(&mut c, &f, &verdict(500.0, 540.0, 90.0), len, &[]);
        assert_eq!((c.start, c.end), (base.start, base.end));
        assert_eq!(c.fit_score, ((1.0 - AI_SHARE) * base.fit_score as f64 + AI_SHARE * 90.0).round() as u8);
        assert!(c.reasons.last().unwrap().starts_with("AI review 90/100") && c.reasons.last().unwrap().ends_with("A clean jump that lands"));
        // Inside: kept, snapped to whole sentences, and its narration spots moved inside it.
        let mut c = base.clone();
        apply_verdict(&mut c, &f, &verdict(6.0, 40.0, 40.0), len, &[]); // 6 s is mid-sentence: back to its start
        assert_eq!((c.start, c.end), (5.0, 40.0));
        assert!(c.cut_plan.contains("trimmed by the AI inside its window") && c.commentary_plan.iter().all(|x| x["at"].as_f64().unwrap() >= 5.0));
        // Its reasons are about the new cut: the setup at 0:01 is no longer in it.
        assert!(!c.reasons.iter().any(|r| r.contains("at 0:01")) && c.reasons.iter().any(|r| r.starts_with("AI review")), "{:?}", c.reasons);
        assert!(c.fit_score < base.fit_score); // a weak AI score pulls it down
        // Half outside: clamped to the window by accept_range, never beyond it.
        let mut c = base.clone();
        apply_verdict(&mut c, &f, &verdict(-20.0, 30.0, 80.0), len, &[]);
        assert!(c.start >= f.from && c.end <= f.to, "{c:?}");
    }

    #[test]
    fn near_duplicate_moments_are_not_offered_twice() {
        let words = "so the boss jumps out of the closet and everybody screams at the same time";
        let f = |from: f64| Feat { from, to: from + 60.0, said: vec![(from + 5.0, from + 9.0, words.into())], ..Default::default() };
        let feats = vec![f(0.0), f(1000.0), Feat { from: 2000.0, to: 2060.0, said: vec![(2005.0, 2009.0, "a totally different story about the shop and its owner who sings".into())], ..Default::default() }];
        let c = |start: f64, fit: u8| Candidate { start, end: start + 40.0, fit_score: fit, ..Default::default() };
        let mut ranked = vec![c(2.0, 70), c(1002.0, 80), c(2002.0, 60)];
        dedupe(&feats, &mut ranked);
        assert_eq!(ranked.iter().map(|x| x.fit_score).collect::<Vec<_>>(), vec![VIABLE - 1, 80, 60]);
        assert_eq!(ranked[0].flags, vec!["repeats the moment at 16:40".to_string()]);
        let (keep, _) = finalize(&ranked, 3, 3);
        assert_eq!(keep, vec![1, 2]);
        // One fight cut in two back-to-back clips: the weaker half is not offered.
        let f2 = |from: f64, w: &str| Feat { from, to: from + 60.0, said: vec![(from + 5.0, from + 9.0, w.into())], ..Default::default() };
        let feats = vec![f2(2700.0, "first half of the fight words here and more"), f2(2750.0, "completely other second half different talk entirely")];
        let mut ranked = vec![Candidate { start: 2714.0, end: 2750.0, fit_score: 55, ..Default::default() }, Candidate { start: 2751.0, end: 2790.0, fit_score: 53, ..Default::default() }];
        dedupe(&feats, &mut ranked);
        assert_eq!((ranked[0].fit_score, ranked[1].fit_score), (55, VIABLE - 1));
    }

    #[test]
    fn menu_and_pause_screens_are_never_in_a_clip() {
        for t in ["PAUSED", "RESUME GAME", "SAVE AND QUIT", "Loading...", "PRESS ANY KEY TO CONTINUE", "Checkpoint", "Hold to skip"] {
            assert_eq!(hud_kind(t), Some("menu"), "{t}");
        }
        assert_eq!(hud_kind("MISSION PASSED"), Some("success"));
        // The Black Ops case: a pause menu read at 40 s inside a window whose loudest moment is at 30 s.
        let menu = |t: f64| Hud { t, kind: "menu".into(), text: "PAUSED".into() };
        let f = Feat { hud: vec![menu(40.0), menu(44.0)], ..quiet_hud_clip() };
        let len = length_bounds("15-30");
        let (s, e) = plan_cut(&f, len, 3.0);
        assert!(e <= 40.0 - sig::MENU_REACH && e - s >= 15.0 - 0.5, "{s} {e}");
        let c = rank(&f, len, &[], 3.0);
        assert!(c.flags.contains(&"menu screen".to_string()), "{c:?}");
        // A window that is all menu: whatever it scores, it is never offered.
        let all = Feat { hud: (0..15).map(|k| menu(2.0 + 4.0 * k as f64)).collect(), ..quiet_hud_clip() };
        let c = rank(&all, len, &[], 3.0);
        assert!(c.flags.contains(&"menu screen in the clip".to_string()) && c.fit_score < VIABLE, "{c:?}");
        // The writer's trim into a menu is refused; one clear of it is kept.
        let w = Window { from: 0.0, to: 60.0, hud: vec![menu(40.0)], ..Default::default() };
        let cand = Candidate { start: 5.0, end: 35.0, ..Default::default() };
        let raw = |a: f64, b: f64| vec![json!({"candidate": 0, "start": a, "end": b, "title": "T", "commentary": [{"at": 20.0, "line": "x"}]})];
        let into = merge_moments(&raw(20.0, 50.0), &[(cand.clone(), w.clone())], len, "S");
        assert!(into[0]["end"].as_f64().unwrap() <= 37.5, "{}", into[0]);
        let clear = merge_moments(&raw(8.0, 36.0), &[(cand, w)], len, "S");
        assert_eq!((clear[0]["start"].as_f64(), clear[0]["end"].as_f64()), (Some(8.0), Some(36.0)));
    }

    #[test]
    fn the_writer_always_narrates_and_keeps_intro_and_cta() {
        let len = (30.0, 45.0);
        let pick = |from: f64| (Candidate { start: from + 5.0, end: from + 40.0, ..Default::default() }, Window { from, to: from + 60.0, ..Default::default() });
        let picks = vec![pick(100.0), pick(500.0)];
        let mut raw = vec![
            json!({"candidate": 0, "start": 105.0, "end": 140.0, "title": "One", "commentary": [{"at": 110.0, "line": "He has no idea."}], "intro": "Watch his left hand", "cta_line": "Follow for part two"}),
            json!({"candidate": 1, "start": 505.0, "end": 540.0, "title": "Two", "commentary": [], "intro": "this intro line is far too long to be spoken before a clip starts at all really", "cta_line": "a cta line that is much too long"}),
        ];
        assert_eq!(missing_commentary(&raw, &picks, len, "S"), vec![1]);
        let out = merge_moments(&raw, &picks, len, "S");
        assert_eq!((out[0]["intro"].as_str(), out[0]["cta_line"].as_str()), (Some("Watch his left hand"), Some("Follow for part two")));
        assert_eq!((out[1]["intro"].as_str(), out[1]["cta_line"].as_str()), (Some(""), Some(""))); // too long: dropped
        // The second answer fills the gap; lines outside the cut still do not count.
        add_commentary(&mut raw, &json!({"moments": [{"candidate": 1, "commentary": [{"at": 510.0, "line": "This is where it turns."}, {"at": 900.0, "line": "outside"}]}, {"candidate": 7, "commentary": []}]}));
        assert!(missing_commentary(&raw, &picks, len, "S").is_empty());
        assert_eq!(merge_moments(&raw, &picks, len, "S")[1]["commentary"], json!([{"at": 510.0, "line": "This is where it turns."}]));
        // A skipped pick is a plain short: counted as missing narration too.
        assert_eq!(missing_commentary(&raw[..1], &picks, len, "S"), vec![1]);
        assert_eq!(fallback_moment(&picks[1].0, &picks[1].1, "S")["cta_line"], "");
    }

    #[test]
    fn cuts_open_clean_and_never_end_mid_sentence() {
        let mut f = quiet_hud_clip();
        f.said.push((40.0, 44.5, "and that is how it is done".into()));
        let (s, e) = plan_cut(&f, (30.0, 45.0), 3.0);
        assert_eq!((s, e), (6.0, 44.5));
        // No HUD: the cut ends after the loudest second; never longer than the preset.
        let g = Feat { hud: vec![], said: vec![], scenes: vec![], peak: 50.0, ..quiet_hud_clip() };
        let (s, e) = plan_cut(&g, (15.0, 30.0), 3.0);
        assert!((e - 53.0).abs() < 1e-9 && (e - s - 22.5).abs() < 1e-9, "{s} {e}");
        // A window shorter than the preset gives the whole window.
        let tiny = Feat { to: 12.0, peak: 5.0, hud: vec![], said: vec![], scenes: vec![], ..quiet_hud_clip() };
        assert_eq!(plan_cut(&tiny, (30.0, 45.0), 3.0), (0.0, 12.0));
    }

    #[test]
    fn no_viable_clips_gives_an_empty_explained_report() {
        let low = |fit: u8, start: f64| Candidate { fit_score: fit, start, end: start + 30.0, ..Default::default() };
        let (keep, notes) = finalize(&[low(30, 0.0), low(44, 100.0), low(12, 200.0)], 5, 3);
        assert!(keep.is_empty());
        assert_eq!(notes, vec!["No viable clips: none of the 3 moments looked at reached a fit score of 45 (best 44). Loud parts without a clear hook or payoff are not offered as filler.".to_string()]);
        let (keep, notes) = finalize(&[], 3, 0);
        assert!(keep.is_empty() && notes[0].contains("too short or silent"));
        // Only one clears the bar: one is offered, and the notes say so (no filler).
        let (keep, notes) = finalize(&[low(30, 0.0), low(81, 100.0), low(20, 200.0)], 3, 3);
        assert_eq!(keep, vec![1]);
        assert!(notes[0].starts_with("Only 1 moment cleared") && notes[0].contains("one is offered instead of 3"), "{notes:?}");
        // Auto takes every viable one (up to 20), best first, and adds no note.
        let many: Vec<Candidate> = (0..14).map(|i| low(50 + i as u8, i as f64 * 100.0)).collect();
        let (keep, notes) = finalize(&many, 0, 14);
        assert_eq!(keep.len(), 14);
        assert_eq!(keep[0], 13);
        assert!(notes.is_empty());
        let lots: Vec<Candidate> = (0..30).map(|i| low(50 + i as u8, i as f64 * 100.0)).collect();
        assert_eq!(finalize(&lots, 0, 30).0.len(), AUTO_MAX);
        // Any count from 1 to 20 is honoured; more than 20 is 20.
        assert_eq!(finalize(&lots, 1, 30).0, vec![29]);
        assert_eq!(finalize(&lots, 17, 30).0.len(), 17);
        assert_eq!(finalize(&lots, 50, 30).0.len(), MAX_CLIPS);
        // Auto still never pads: 3 viable among 30 looked at gives 3.
        let few: Vec<Candidate> = (0..30).map(|i| low(if i < 3 { 60 } else { 20 }, i as f64 * 100.0)).collect();
        assert_eq!(finalize(&few, 0, 30).0.len(), 3);
    }

    #[test]
    fn the_writer_may_only_trim_inside_a_window() {
        let len = (30.0, 45.0);
        assert_eq!(accept_range(Some(500.0), Some(540.0), 100.0, 160.0, len), None); // invented: rejected
        assert_eq!(accept_range(Some(90.0), Some(200.0), 100.0, 160.0, len), Some((100.0, 145.0))); // clamped
        assert_eq!(accept_range(Some(110.0), Some(115.0), 100.0, 160.0, len), None); // too short
        assert_eq!(accept_range(Some(150.0), Some(140.0), 100.0, 160.0, len), None);
        assert_eq!(accept_range(None, Some(140.0), 100.0, 160.0, len), None);
        let c = Candidate { start: 106.0, end: 143.0, fit_score: 80, ..Default::default() };
        let w = Window { from: 100.0, to: 160.0, ..Default::default() };
        let raw = vec![json!({"candidate": 0, "start": 500.0, "end": 540.0, "title": "Invented", "hook": "x",
            "commentary": [{"at": 110.0, "line": "Watch the left lane."}, {"at": 520.0, "line": "outside"}, {"at": 120.0, "line": ""}]})];
        let out = merge_moments(&raw, &[(c.clone(), w.clone())], len, "GTA 6 stream");
        assert_eq!((out[0]["start"].as_f64(), out[0]["end"].as_f64(), out[0]["title"].as_str()), (Some(106.0), Some(143.0), Some("Invented")));
        assert_eq!(out[0]["commentary"], json!([{"at": 110.0, "line": "Watch the left lane."}]));
        assert_eq!(out[0]["intro"], "");
        // Inside the window: trimmed as the writer said. Edited by you: kept as you set it.
        let ok = vec![json!({"candidate": 0, "start": 112.0, "end": 150.0, "title": "Fits"})];
        assert_eq!(merge_moments(&ok, &[(c.clone(), w.clone())], len, "T")[0]["start"].as_f64(), Some(112.0));
        let mine = Window { edited: true, ..w.clone() };
        assert_eq!(merge_moments(&ok, &[(c.clone(), mine)], len, "T")[0]["start"].as_f64(), Some(106.0));
    }

    #[test]
    fn a_failed_writer_still_gives_one_short_per_pick() {
        let len = (30.0, 45.0);
        let picks = vec![
            (Candidate { start: 600.0, end: 640.0, ..Default::default() }, Window { from: 590.0, to: 660.0, said: vec![(601.0, 604.0, "NO WAY he just did that. Clip it!".into())], hud: vec![], ..Default::default() }),
            (Candidate { start: 7000.0, end: 7040.0, ..Default::default() }, Window { from: 6990.0, to: 7050.0, hud: vec![Hud { t: 7030.0, kind: "fail".into(), text: "Wasted".into() }], ..Default::default() }),
            (Candidate { start: 3.0, end: 40.0, ..Default::default() }, Window::default()),
        ];
        let out = merge_moments(&[], &picks, len, "GTA 6 stream");
        assert_eq!(out.len(), 3);
        assert_eq!((out[0]["title"].as_str(), out[0]["hook"].as_str()), (Some("NO WAY he just did that"), Some("NO WAY he just did that")));
        assert_eq!((out[1]["title"].as_str(), out[1]["hook"].as_str()), (Some("WASTED in GTA 6 stream"), Some("WASTED")));
        assert_eq!(out[2]["title"], "GTA 6 stream at 0:03");
        for (m, (c, _)) in out.iter().zip(&picks) {
            assert_eq!((m["start"].as_f64(), m["end"].as_f64()), (Some(c.start), Some(c.end)));
            assert!(m["fallback"] == true && m["commentary"] == json!([]) && m["tags"].is_array());
        }
        // A writer answer without a title counts as no answer.
        assert_eq!(merge_moments(&[json!({"candidate": 0, "start": 600.0, "end": 640.0})], &picks[..1], len, "T")[0]["fallback"], true);
    }

    #[test]
    fn hud_text_is_read_from_both_oses_and_scored() {
        let out = r#"{"file":"/tmp/s/frame-1000.png","lines":[{"text":"MISSION PASSED","conf":0.98,"x":0.3,"y":0.4,"w":0.4,"h":0.08},{"text":"$1,250","conf":0.5,"x":0.8,"y":0.05,"w":0.1,"h":0.04}]}
osascript: some warning
{"lines":{"h":0.05,"text":"W A S T E D","w":0.3,"y":0.45,"x":0.35,"conf":1},"file":"C:\\aiyt\\frame-1030.png"}
{"file":"/tmp/s/frame-1060.png","lines":[]}
{"file":"/tmp/s/frame-1090.png","lines":[{"text":"MISSION FAILED","conf":0.2},{"text":"  "}]}"#;
        let r = parse_ocr(out);
        assert_eq!(r.len(), 4);
        assert_eq!(r[0].1[0], OcrLine { text: "MISSION PASSED".into(), conf: 0.98, bbox: [0.3, 0.4, 0.4, 0.08] });
        assert_eq!((r[1].0.as_str(), r[1].1[0].text.as_str(), r[1].1[0].conf), ("C:\\aiyt\\frame-1030.png", "W A S T E D", 1.0));
        assert!(r[2].1.is_empty() && r[3].1.len() == 1);
        for (t, k) in [("MISSION PASSED", Some("success")), ("W A S T E D", Some("fail")), ("BUSTED!", Some("fail")), ("PlayerX killed PlayerY", Some("kill")), ("Lose the cops.", Some("objective")), ("$1,250", None), ("Respect +", None)] {
            assert_eq!(hud_kind(t), k, "{t}");
        }
        let frames: Vec<(f64, Vec<OcrLine>)> = vec![(100.0, r[0].1.clone()), (103.0, r[0].1.clone()), (103.0, r[1].1.clone()), (109.0, r[3].1.clone())];
        let ev = hud_events(&frames);
        assert_eq!(ev, vec![Hud { t: 100.0, kind: "success".into(), text: "MISSION PASSED".into() }, Hud { t: 103.0, kind: "fail".into(), text: "W A S T E D".into() }]);
    }

    #[test]
    fn captions_keep_clear_of_hud_text() {
        assert_eq!(caption_margin("blur", &[]), 560);
        let bottom_centre = [0.3, 0.85, 0.4, 0.1]; // mission text at the bottom of the game picture
        assert_eq!(caption_margin("blur", &[bottom_centre]), 420); // below the picture instead
        assert_eq!(caption_margin("crop", &[[0.4, 0.6, 0.2, 0.1]]), 960);
        assert_eq!(caption_margin("crop", &[[0.02, 0.6, 0.2, 0.1]]), 560); // a corner HUD is outside the crop
        assert_eq!(caption_margin("split", &[[0.4, 0.9, 0.2, 0.08]]), 420);
    }

    #[test]
    fn rights_are_hard_gates() {
        let linked = vec!["UC1".to_string()];
        let src = |kind: &str, p: &str, rights: &str, who: Option<&str>, ch: &str| VodSource { kind: kind.into(), path_or_url: p.into(), rights: rights.into(), authorized_by: who.map(String::from), channel_id: ch.into() };
        let err = |s: VodSource| format!("{:#}", check_source(&s, &linked).unwrap_err());
        assert!(check_source(&src("file", "/v/a.mp4", "own", None, "UC1"), &linked).is_ok());
        assert!(check_source(&src("file", "/v/a.mp4", "authorized", Some("StreamerX, Discord 3 May"), "UC1"), &linked).is_ok());
        assert!(check_source(&src("url", "https://www.youtube.com/watch?v=x", "own", None, "UC1"), &linked).is_ok());
        assert!(check_source(&src("url", "https://youtu.be/x", "ccby", None, "UC1"), &linked).is_ok());
        assert!(err(src("file", "/v/a.mp4", "own", None, "")).contains("linked channels"));
        assert!(err(src("file", "/v/a.mp4", "own", None, "UC9")).contains("linked channels"));
        assert!(err(src("file", "/v/a.mp4", "authorized", Some(" "), "UC1")).contains("who authorized"));
        assert!(err(src("file", "/v/a.mp4", "authorized", None, "UC1")).contains("who authorized"));
        assert!(err(src("file", "/v/a.mp4", "ccby", None, "UC1")).contains("needs the YouTube link"));
        assert!(err(src("url", "https://www.youtube.com/watch?v=x", "authorized", Some("Them"), "UC1")).contains("never authorizes"));
        assert!(err(src("url", "https://www.twitch.tv/videos/1", "own", None, "UC1")).contains("add the file"));
        assert!(err(src("url", "https://kick.com/x", "ccby", None, "UC1")).contains("add the file"));
        assert!(check_source(&src("url", "http://youtube.com/watch?v=x", "own", None, "UC1"), &linked).is_err());
        assert!(err(src("file", "/v/a.mp4", "", None, "UC1")).contains("choose why"));
        assert!(credit(&src("url", "https://youtu.be/x", "ccby", None, "UC1"), "T", "C").contains("Licensed under Creative Commons Attribution (CC BY)"));
        assert_eq!(credit(&src("file", "/v/a.mp4", "authorized", Some("StreamerX,\n Discord."), "UC1"), "T", "C"), "\n\nFootage used with the creator's permission (StreamerX, Discord).");
        assert_eq!(credit(&src("file", "/v/a.mp4", "own", None, "UC1"), "My stream", ""), "\n\nFrom my own stream \"My stream\".");
        let _ = crate::settings::OUT_DIR.set(std::env::temp_dir());
        assert!(folder("vod-file-ab12").is_ok() && folder("../x").is_err() && folder("vod-../x").is_err() && folder("abc").is_err());
        let file = src("file", "/nope/a.txt", "own", None, "UC1");
        assert!(format!("{:#}", local_file(&file).unwrap_err()).contains("choose a video file"));
        assert!(format!("{:#}", local_file(&VodSource { path_or_url: "/nope/a.mp4".into(), ..file }).unwrap_err()).contains("not found"));
    }

    #[test]
    fn the_contract_speaks_camel_case() {
        let s: VodSource = serde_json::from_value(json!({"kind": "file", "pathOrUrl": "/v/a.mp4", "rights": "authorized", "authorizedBy": "X", "channelId": "UC1"})).unwrap();
        assert_eq!((s.path_or_url.as_str(), s.authorized_by.as_deref(), s.channel_id.as_str()), ("/v/a.mp4", Some("X"), "UC1"));
        let o: VodOpts = serde_json::from_value(json!({"count": 0, "length": "60-90", "layout": "split", "facecam": "tr", "profile": {"genre": "GTA"}})).unwrap();
        assert_eq!((o.count, o.facecam.as_deref(), o.profile.unwrap()["genre"].as_str()), (0, Some("tr"), Some("GTA")));
        let c = serde_json::to_value(Candidate::default()).unwrap();
        let mut keys: Vec<&str> = c.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["blocked", "commentaryPlan", "cutPlan", "end", "evidence", "fitScore", "flags", "reasons", "start"]);
        let r = serde_json::to_value(VodReport::default()).unwrap();
        assert!(["id", "source", "duration", "candidates", "notes"].iter().all(|k| r.get(*k).is_some()));
        assert_eq!(length_bounds("15-30"), (15.0, 30.0));
        assert_eq!(length_bounds("anything"), (30.0, 45.0));
    }

    #[test]
    fn loudness_and_scenes_lines_become_times() {
        let txt = "frame:0    pts:0       pts_time:0\nlavfi.astats.Overall.Peak_level=-37.3\nlavfi.astats.Overall.RMS_level=-41.0\n\
                   frame:1    pts:800     pts_time:0.1\nlavfi.astats.Overall.Peak_level=-inf\nlavfi.astats.Overall.RMS_level=-inf\n\
                   frame:2    pts:1600    pts_time:0.2\nlavfi.astats.Overall.Peak_level=-3.3\nlavfi.astats.Overall.RMS_level=-15.0\n\
                   frame:9    pts:7200    pts_time:0.9\nlavfi.astats.Overall.RMS_level=-1.0\n";
        assert_eq!(sig::parse_frames(txt, 4), vec![(-41.0, -37.3), (-90.0, -90.0), (-15.0, -3.3), (-90.0, -90.0)]);
        let sc = "frame:0    pts:1001    pts_time:2.002\nlavfi.scene_score=0.51\nframe:1    pts:9009    pts_time:18.018\nlavfi.scene_score=0.9\n";
        assert_eq!(parse_scenes(sc, 100.0), vec![102.002, 118.018]);
    }

    #[test]
    fn windows_score_loud_and_chat_moments_and_spread_out() {
        let secs = 1200;
        let mut loud: Vec<(f64, f64)> = (0..secs).map(|i| (-30.0 + (i % 7) as f64 * 0.3, -18.0 + (i % 5) as f64 * 0.2)).collect();
        loud.iter_mut().take(215).skip(200).for_each(|x| *x = (-8.0, 0.0));
        let mut chat: Vec<f64> = (0..secs).map(|i| if i % 3 == 0 { 1.0 } else { 0.0 }).collect();
        chat.iter_mut().take(820).skip(800).for_each(|x| *x = 12.0);
        let (comb, parts) = combine(&loud, &chat, &[]);
        assert_eq!((comb.len(), parts[1].len()), (secs, secs));
        let w = windows(&comb, 45, HOP);
        assert_eq!((w[0].from, w[0].to, w.last().unwrap().to), (0.0, 45.0, secs as f64));
        let top = sig::nms(&w, 2, secs as f64, 0.0);
        assert!(top.iter().any(|c| c.peak >= 200.0 && c.peak < 215.0) && top.iter().any(|c| c.peak >= 800.0 && c.peak < 820.0), "{top:?}");
        assert!(w.iter().find(|c| c.from == 500.0).unwrap().score < top[1].score);
        // Captions alone also find a moment.
        let text = text_cues(&[(1000.0, 1004.0, "[Laughter] NO WAY that just happened!".into())], secs);
        let flat: Vec<(f64, f64)> = (0..secs).map(|i| (-30.0 + (i % 7) as f64 * 0.3, -18.0)).collect();
        let (comb, _) = combine(&flat, &[], &text);
        let best = sig::nms(&windows(&comb, 45, HOP), 1, secs as f64, 0.0);
        assert!(best[0].from <= 1000.0 && best[0].to >= 1004.0, "{best:?}");
        // Bunched strong windows: never overlapping, at most 3 from one stretch while others have some.
        let mut c: Vec<Win> = (0..24).map(|k| Win { from: k as f64 * 5.0, to: k as f64 * 5.0 + 45.0, peak: k as f64 * 5.0 + 20.0, score: 9.0 - k as f64 * 0.01 }).collect();
        c.extend((0..10).map(|k| Win { from: 600.0 + k as f64 * 300.0, to: 645.0 + k as f64 * 300.0, peak: 610.0 + k as f64 * 300.0, score: 2.0 + k as f64 * 0.1 }));
        let p = sig::nms(&c, 6, 3600.0, 0.0);
        assert_eq!(p.len(), 6);
        assert!(p.iter().enumerate().all(|(i, a)| p[i + 1..].iter().all(|b| a.to <= b.from || b.to <= a.from)));
        assert!(p.iter().filter(|x| x.peak < 600.0).count() <= 3);
        let few: Vec<Win> = (0..6).map(|k| Win { from: k as f64 * 50.0, to: k as f64 * 50.0 + 45.0, peak: k as f64 * 50.0, score: 5.0 }).collect();
        assert_eq!(sig::nms(&few, 4, 3600.0, 0.0).len(), 4); // the spread cap gives way rather than returning fewer
    }

    #[test]
    fn live_chat_lines_become_a_rate_per_second() {
        let msg = |ms: &str, text: &str| format!(r#"{{"replayChatItemAction":{{"actions":[{{"addChatItemAction":{{"item":{{"liveChatTextMessageRenderer":{{"message":{{"runs":[{{"text":"{text}"}}]}},"timestampUsec":"1"}}}}}}}}],"videoOffsetTimeMsec":"{ms}"}},"isLive":true}}"#);
        let emoji = r#"{"replayChatItemAction":{"actions":[{"addChatItemAction":{"item":{"liveChatTextMessageRenderer":{"message":{"runs":[{"emoji":{"emojiId":"x","shortcuts":[":face-with-tears-of-joy:"]}}]}}}}}],"videoOffsetTimeMsec":"16500"}}"#;
        let paid = r#"{"replayChatItemAction":{"actions":[{"addChatItemAction":{"item":{"liveChatPaidMessageRenderer":{"message":{"runs":[{"text":"gg"}]}}}}}],"videoOffsetTimeMsec":"20000"}}"#;
        let ticker = r#"{"replayChatItemAction":{"actions":[{"addLiveChatTickerItemAction":{"item":{}}}],"videoOffsetTimeMsec":"16000"}}"#;
        let lines = [msg("16100", "hello"), msg("16900", "LMAO"), emoji.into(), paid.into(), ticker.into(), msg("-5000", "early"), "not json".into(), msg("99000", "after the end")];
        let rate = chat_counts(&sig::chat_messages(&lines.join("\n"), CHAT_LAG), 30);
        assert_eq!(rate[16 - CHAT_LAG], 5.0); // a plain message, a hype one and a laughing emoji
        assert_eq!(rate[20 - CHAT_LAG], 3.0); // paid
        assert_eq!(rate.iter().sum::<f64>(), 8.0);
    }

    #[test]
    fn only_the_chosen_parts_are_downloaded() {
        let u = "https://www.youtube.com/watch?v=abc";
        assert_eq!(section_args(u, 3723.456, 3780.0), ["--no-playlist", "-f", FORMAT, "--merge-output-format", "mp4", "--download-sections", "*3723.46-3780.00", "-o", "section.%(ext)s", "--", u]);
        let p = probe_args(u, &[(100.0, 160.0), (900.5, 960.2)]);
        assert_eq!(p[..5], ["--no-playlist", "-f", "bv*[height<=480]/b[height<=480]", "-o", "probe-%(section_start)d.%(ext)s"]);
        assert_eq!(p[5..], ["--download-sections", "*100-160", "--download-sections", "*900-961", "--", u]);
        assert_eq!(section_offset(100.0, 97.0, 150.0, 53.0), 3.0);
        assert_eq!(section_offset(100.0, 97.0, 150.0, 55.5), 5.5); // began 2.5 s early, at a keyframe
    }

    #[test]
    fn profile_words_mark_niche_fit_and_edits_stay_near_their_window() {
        let p = json!({"genre": "GTA 6 heists", "format": "funny fails", "notes": "police chases, with clips"});
        assert_eq!(niche_words(Some(&p)), ["heists", "funny", "fails", "police", "chases"]);
        assert!(niche_words(None).is_empty());
        let c = rank(&quiet_hud_clip(), (30.0, 45.0), &niche_words(Some(&p)), 3.0);
        assert!(c.evidence.contains(&"fits your niche".to_string()));
        assert_eq!(clamp_edit(50.0, 300.0, 100.0, 160.0, 170.0), (85.0, 170.0));
        assert_eq!(clamp_edit(120.0, 121.0, 100.0, 160.0, 170.0), (120.0, 125.0));
        assert_eq!((hms(59.4), hms(3725.0)), ("0:59".to_string(), "1:02:05".to_string()));
    }
}

/// The steps after the cut on made-up video (ffmpeg only, nothing fetched, no AI): a local file is cut at the right second,
/// a narration line is mixed over the ducked sound, and every layout renders 1080x1920. `cargo test vod_cut_render -- --ignored`
#[cfg(test)]
#[test]
#[ignore]
fn vod_cut_render() {
    let tmp = std::env::temp_dir().join("aiyt-vod-render");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let _ = crate::settings::OUT_DIR.set(tmp.clone());
    let s = Settings::default();
    let src = tmp.join("stream.mp4");
    media::ffmpeg(&tmp, &["-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=30:d=60", "-f", "lavfi", "-i", "sine=frequency=440:duration=60", "-shortest", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "stream.mp4"]).unwrap();
    for layout in ["crop", "blur", "split"] {
        let id = format!("render-{layout}");
        let dir = pipeline::job_dir(&id).unwrap();
        fs::create_dir_all(dir.join("nar-0")).unwrap();
        let st = JobState { vod: "vod-test".into(), source_url: src.to_string_lossy().into(), layout: layout.into(), corner: "tr".into(), ..Default::default() };
        cut(&s, &id, &dir, &json!({"start": 10.0, "end": 40.0}), &st, &|m| println!("{m}")).unwrap();
        let dur = media::duration(&dir.join("cut.mp4")).unwrap();
        assert!((dur - 30.0).abs() < 0.5, "{dur}");
        media::ffmpeg(&dir, &["-f", "lavfi", "-i", "sine=frequency=880:duration=2", "nar-0/voice.wav"]).unwrap();
        let voices = vec![(5.0, "nar-0/voice.wav".to_string())];
        let margin = caption_margin(layout, &[[0.3, 0.85, 0.4, 0.1]]);
        let mut look = clip_style::Look::new(&s, "gaming", "Hook here", margin, dur);
        (look.payoff, look.cta) = (Some(20.0), "Follow for part 2".into());
        let speech = clip_style::split_words(&[(1.0, 3.0, "hello there".into())]);
        fs::write(dir.join("captions.ass"), clip_style::clip_ass(&look, &speech, &[clip_style::narration_words("Watch the left lane", 5.0, 2.0)])).unwrap();
        let lufs = media::mix_clip_audio(&dir, dur, &voices).unwrap();
        assert!((lufs - clip_style::TARGET_LUFS).abs() < 1.0, "{layout}: {lufs}");
        media::render_styled(&s, &dir, dur, &media::frame(layout, "tr"), Some((20.0, 1.08))).unwrap();
        let probe = |what: &str| String::from_utf8_lossy(&run(command("ffprobe").args(["-v", "error", "-select_streams", what, "-show_entries", "stream=width,height,codec_type", "-of", "csv=p=0"]).arg(dir.join("short.mp4")), "ffprobe").unwrap()).trim().to_string();
        assert_eq!(probe("v:0"), "video,1080,1920", "{layout}");
        assert_eq!(probe("a:0"), "audio", "{layout}");
        let d = media::duration(&dir.join("short.mp4")).unwrap();
        assert!(d < 60.0 && (d - 30.0).abs() < 0.5, "{layout}: {d}");
        media::ffmpeg(&dir, &["-ss", "5.5", "-i", "short.mp4", "-frames:v", "1", &format!("../{layout}.jpg")]).unwrap();
    }
}

/// The OS's own OCR on a made-up HUD frame: `cargo test vod_ocr_live -- --ignored --nocapture` (runs Vision on a Mac,
/// Windows.Media.Ocr on Windows).
#[cfg(test)]
#[test]
#[ignore]
fn vod_ocr_live() {
    let tmp = std::env::temp_dir().join("aiyt-vod-ocr");
    fs::create_dir_all(&tmp).unwrap();
    let _ = crate::settings::OUT_DIR.set(tmp.clone());
    media::ffmpeg(&tmp, &["-f", "lavfi", "-i", "color=c=0x202020:s=1280x720:d=1", "-vf", "drawtext=text='MISSION PASSED':fontsize=96:fontcolor=yellow:x=(w-tw)/2:y=(h-th)/2", "-frames:v", "1", "hud.png"]).unwrap();
    let out = ocr(&[tmp.join("hud.png")]).unwrap();
    println!("{out}");
    let read = parse_ocr(&out);
    assert!(read[0].1.iter().any(|l| hud_kind(&l.text) == Some("success")), "{read:?}");
}

/// The whole flow on a short real CC BY video: `cargo test vod_live -- --ignored --nocapture`. Downloads from YouTube,
/// runs Whisper, OCR and the writer: only when that is wanted.
#[cfg(test)]
#[test]
#[ignore]
fn vod_live() {
    let tmp = std::env::temp_dir().join("aiyt-vod-live");
    let _ = crate::settings::OUT_DIR.set(tmp.join("out"));
    let _ = crate::settings::CONFIG_DIR.set(tmp.join("cfg"));
    fs::create_dir_all(out_dir()).unwrap();
    fs::create_dir_all(tmp.join("cfg")).unwrap();
    crate::settings::save_channels(&[crate::settings::ChannelEntry { id: "UCtest".into(), title: "Test".into(), ..Default::default() }]).unwrap();
    let s = Settings { writer: "claude".into(), voice: "local".into(), ..Default::default() };
    let log = |m: &str| println!("{m}");
    let src = VodSource { kind: "url".into(), path_or_url: "https://www.youtube.com/watch?v=aqz-KE-bpKQ".into(), rights: "ccby".into(), authorized_by: None, channel_id: "UCtest".into() };
    let o = VodOpts { count: 3, length: "30-45".into(), layout: "blur".into(), ..Default::default() };
    let r = analyze(&s, &src, &o, &log).unwrap();
    println!("{}", serde_json::to_string_pretty(&r).unwrap());
    if r.candidates.is_empty() {
        assert!(r.notes.iter().any(|n| n.starts_with("No viable clips")));
        return;
    }
    assert!(preview(&r.id, r.candidates[0].start).is_ok());
    let ids = make(&s, &r, &[0], &o, &log).unwrap();
    pipeline::build_job(&s, &ids[0], &log).unwrap();
    let dir = pipeline::job_dir(&ids[0]).unwrap();
    let script: Value = read_json(&dir.join("script.json")).unwrap();
    assert!(script["description"].as_str().unwrap().contains("Creative Commons"));
    assert!(media::duration(&dir.join("short.mp4")).unwrap() < 60.0 && dir.join("thumbnail.jpg").exists());
    assert_eq!(pipeline::load_state(&ids[0]).unwrap().channel_id, "UCtest");
}

#[cfg(test)]
#[test]
fn cc_without_the_api_needs_youtubes_exact_licence() {
    // Runs alone too: a config folder of its own (no channel is signed in there, so the API is never asked).
    let _ = crate::settings::CONFIG_DIR.set(std::env::temp_dir().join(format!("aiyt-cc-test-{}", std::process::id())));
    let s = Settings::default();
    let src = VodSource { kind: "url".into(), path_or_url: "https://www.youtube.com/watch?v=x".into(), rights: "ccby".into(), authorized_by: None, channel_id: "UCme".into() };
    let info = |l: &str| json!({"id": "x", "channel": "Them", "license": l});
    assert!(verify_link(&s, &src, &info("Creative Commons Attribution license (reuse allowed)"), &[]).is_ok());
    assert!(verify_link(&s, &src, &info("Creative Commons, honest"), &[]).is_err());
    assert!(verify_link(&s, &src, &json!({"id": "x", "description": "Creative Commons Attribution license (reuse allowed)"}), &[]).is_err());
}

#[cfg(test)]
#[test]
fn black_bars_are_cropped_only_when_they_matter() {
    let frame = |w: i64, h: i64, x: i64, y: i64| format!("frame:1\nlavfi.cropdetect.w={w}\nlavfi.cropdetect.h={h}\nlavfi.cropdetect.x={x}\nlavfi.cropdetect.y={y}\n");
    assert_eq!(parse_bars(&frame(1440, 1080, 240, 0)).as_deref(), Some("crop=1440:1080:240:0")); // 4:3 inside 16:9
    assert_eq!(parse_bars(&frame(1920, 800, 0, 140)).as_deref(), Some("crop=1920:800:0:140")); // letterboxed
    assert_eq!(parse_bars(&frame(1916, 1080, 2, 0)), None); // a sliver: leave it
    assert_eq!(parse_bars(""), None);
}

#[cfg(test)]
#[test]
fn clips_without_their_narration_wait_for_the_user() {
    assert!(narration_gap(0, 0).is_some());
    assert!(narration_gap(3, 0).unwrap().contains("0 of 3"));
    assert!(narration_gap(3, 2).is_some());
    assert!(narration_gap(2, 2).is_none());
    assert!(crate::director::has_blocker(&json!({"issues": [{"severity": "blocker", "kind": "narration", "reason": "x"}]})));
}

/// Before/after look of VOD clips on real footage (no download, no writer): every job folder in AIYT_STYLE_SRC (cut.mp4,
/// script.json, job.json, nar-N/narration.txt) is built again from its cut, timed, and saved as AIYT_STYLE_OUT/<tag>-<name>.mp4.
/// `AIYT_STYLE_SRC=… AIYT_STYLE_OUT=… AIYT_STYLE_TAG=after cargo test clip_style_demo -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore]
fn clip_style_demo() {
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
    let tmp = PathBuf::from(env("AIYT_STYLE_TMP", "/tmp/clipstyle/run"));
    let (src, out, tag) = (PathBuf::from(env("AIYT_STYLE_SRC", "/tmp/clipstyle/src")), PathBuf::from(env("AIYT_STYLE_OUT", "/tmp/clipstyle/style")), env("AIYT_STYLE_TAG", "after"));
    let _ = crate::settings::OUT_DIR.set(tmp.join("out"));
    let _ = crate::settings::CONFIG_DIR.set(tmp.join("cfg"));
    fs::create_dir_all(&out).unwrap();
    let s = Settings::load();
    for e in fs::read_dir(&src).unwrap().filter_map(|e| e.ok()).filter(|e| e.path().join("cut.mp4").exists()) {
        let name = e.file_name().to_string_lossy().to_string();
        let id = format!("style-{name}");
        let dir = pipeline::job_dir(&id).unwrap();
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for f in ["cut.mp4", "script.json", "job.json"] {
            fs::copy(e.path().join(f), dir.join(f)).unwrap();
        }
        for k in 0..8 {
            let n = e.path().join(format!("nar-{k}/narration.txt"));
            if n.exists() {
                fs::create_dir_all(dir.join(format!("nar-{k}"))).unwrap();
                fs::copy(&n, dir.join(format!("nar-{k}/narration.txt"))).unwrap();
            }
        }
        let t0 = std::time::Instant::now();
        let marks = std::sync::Mutex::new(vec![]);
        let log = |m: &str| {
            println!("[{:6.2}s] {m}", t0.elapsed().as_secs_f64());
            marks.lock().unwrap().push((t0.elapsed().as_secs_f64(), m.to_string()));
        };
        build(&s, &id, &log).unwrap();
        let marks = marks.into_inner().unwrap();
        let at = |p: &str| marks.iter().find(|m| m.1.contains(p)).map(|m| m.0).unwrap_or(0.0);
        let render = at("Making thumbnail") - at("Rendering the short");
        println!("STYLE {tag}-{name}: build {:.1}s, render {render:.1}s, clip {:.1}s", t0.elapsed().as_secs_f64(), media::duration(&dir.join("short.mp4")).unwrap());
        fs::copy(dir.join("short.mp4"), out.join(format!("{tag}-{name}.mp4"))).unwrap();
        fs::copy(dir.join("captions.ass"), out.join(format!("{tag}-{name}.ass"))).unwrap();
    }
}

#[cfg(test)]
#[test]
fn a_part_cut_short_is_fetched_again() {
    assert!(section_complete(44.0, 46.0));
    assert!(section_complete(41.0, 46.0));
    assert!(!section_complete(12.0, 46.0));
    assert!(!section_complete(f64::NAN, 46.0));
}

/// The viral-moment eval on real CC BY videos whose inputs were fetched beforehand (info JSON with the heatmap,
/// captions, chat replay, comments, audio): `AIYT_EVAL_DATA=/tmp/vv-eval/data AIYT_EVAL_IDS=id1,id2
/// AIYT_EVAL_OUT=/tmp/vv-eval/new AIYT_EVAL_VARIANTS=full,noheat cargo test vod_viral_eval -- --ignored --nocapture`.
/// Each variant's ranked.json, report.json and timing go to AIYT_EVAL_OUT/<id>/<variant>/. Downloads only the small
/// copies of the windows (and runs Whisper when a video has no captions, and the writer for the AI's look).
#[cfg(test)]
#[test]
#[ignore]
fn vod_viral_eval() {
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
    let data = PathBuf::from(env("AIYT_EVAL_DATA", "/tmp/vv-eval/data"));
    let out = PathBuf::from(env("AIYT_EVAL_OUT", "/tmp/vv-eval/new"));
    let work = out.join("work");
    let _ = crate::settings::OUT_DIR.set(work.join("out"));
    let _ = crate::settings::CONFIG_DIR.set(work.join("cfg"));
    fs::create_dir_all(out_dir().join(".aiyt-tools")).unwrap();
    fs::create_dir_all(work.join("cfg")).unwrap();
    crate::settings::save_channels(&[crate::settings::ChannelEntry { id: "UCeval".into(), title: "Eval".into(), ..Default::default() }]).unwrap();
    let s = Settings { writer: env("AIYT_EVAL_WRITER", "claude"), caption_language: "en".into(), ..Default::default() };
    for id in env("AIYT_EVAL_IDS", "").split(',').filter(|x| !x.is_empty()) {
        for variant in env("AIYT_EVAL_VARIANTS", "full,noheat").split(',') {
            let tune = match variant {
                "noheat" => Tune { heatmap: false, keep_probes: true, ..Default::default() },
                "noheat-norerank" => Tune { heatmap: false, rerank: false, keep_probes: true, ..Default::default() },
                "nocrowd" => Tune { heatmap: false, comments: false, rerank: false, keep_probes: true, ..Default::default() },
                "norerank" => Tune { rerank: false, keep_probes: true, ..Default::default() },
                _ => Tune { keep_probes: true, ..Default::default() },
            };
            let dir = out_dir().join("_sources").join(format!("vod-yt-{id}"));
            fs::create_dir_all(&dir).unwrap();
            // AIYT_EVAL_FRESH=1: nothing prefilled, every download timed (the performance run).
            let fresh = std::env::var("AIYT_EVAL_FRESH").is_ok();
            for e in fs::read_dir(data.join(id)).unwrap().filter_map(|e| e.ok()).filter(|_| !fresh) {
                let n = e.file_name().to_string_lossy().to_string();
                if n == "comments.info.json" {
                    let ps = sig::pointers(&read_json::<Value>(&e.path()).unwrap(), read_json::<Value>(&data.join(id).join("source.info.json")).unwrap()["duration"].as_f64().unwrap());
                    write_json(&dir.join("pointers.json"), &ps).unwrap();
                } else if !dir.join(&n).exists() {
                    fs::copy(e.path(), dir.join(&n)).unwrap();
                }
            }
            if !fresh {
                write_json(&dir.join("vod.json"), &json!({"done": ["captions", "chat", "comments"]})).unwrap();
            }
            let src = VodSource { kind: "url".into(), path_or_url: format!("https://www.youtube.com/watch?v={id}"), rights: "ccby".into(), authorized_by: None, channel_id: "UCeval".into() };
            let o = VodOpts { count: 10, length: "30-45".into(), layout: "blur".into(), ..Default::default() };
            let t0 = std::time::Instant::now();
            let r = analyze_tuned(&s, &src, &o, &tune, &|m| println!("[{id} {variant} {:>4.0}s] {m}", t0.elapsed().as_secs_f64())).unwrap();
            let secs = t0.elapsed().as_secs_f64();
            let to = out.join(id).join(variant);
            fs::create_dir_all(&to).unwrap();
            fs::copy(dir.join("ranked.json"), to.join("ranked.json")).unwrap();
            write_json(&to.join("report.json"), &r).unwrap();
            fs::write(to.join("seconds.txt"), format!("{secs:.1}")).unwrap();
            println!("[{id} {variant}] {} offered in {secs:.0} s", r.candidates.len());
        }
    }
}

#[cfg(test)]
#[test]
fn the_raw_comments_file_never_outlives_its_step() {
    let dir = std::env::temp_dir().join(format!("aiyt-rawc-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let f = dir.join("comments.info.json");
    fs::write(&f, b"{\"comments\": [{\"author\": \"someone\"}]}").unwrap();
    {
        let _raw = RawComments(f.clone()); // an early return: dropped
    }
    assert!(!f.exists());
    fs::write(&f, b"{}").unwrap();
    RawComments(f.clone()).remove().unwrap();
    assert!(!f.exists());
    assert!(RawComments(f.clone()).remove().is_ok()); // already gone is fine
}

#[cfg(test)]
#[test]
fn narration_is_never_cut_off_at_the_end() {
    // The writer put a 14-word line 2 s before the end of a 32 s clip: it starts early enough to be said in full.
    let kept = accept_lines(&json!([{"at": 1110.0, "line": "one two three four five six seven eight nine ten eleven twelve thirteen fourteen"}]), 1080.0, 1112.0);
    let at = kept[0]["at"].as_f64().unwrap();
    assert!(at <= 1112.0 - 14.0 / 3.0 - 0.5 && at >= 1080.0, "{at}");
    // A line that cannot be moved inside the clip is dropped (and the clip is then held for review).
    assert!(accept_lines(&json!([{"at": 1081.0, "line": "word ".repeat(17)}]), 1080.0, 1084.0).is_empty());
    assert!(line_fits(28.0, 3.5, 32.0));
    assert!(!line_fits(29.8, 4.4, 32.0));
}
