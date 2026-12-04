//! Channel setup → "Convert selected channel to Faceless VOD Creator". One project per YouTube channel, locked to its
//! verified channel id in channels/<id>/faceless.json: every command names the channel, nothing reads the channel picked
//! in the app. A draft until you apply it; cancel leaves nothing applied. Fully automatic mode is the existing autopilot
//! making VOD Shorts from cleared sources for this one channel.
pub mod rank;
pub mod style;
pub mod vod_adapter;

use crate::settings::{self, Settings};
use crate::{auto, pipeline, remote, youtube};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter};
use vod_adapter::{Engine, VodOpts, VodReport, VodSource};

pub const PILOT: usize = 5;
pub const PREVIEWS: usize = 3;
/// Moments below this fit are filler: never made, in a draft or by the autopilot.
pub const FIT_THRESHOLD: f64 = 60.0;
const VIDEO_EXT: [&str; 6] = ["mp4", "mov", "mkv", "webm", "m4v", "avi"];

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Source {
    pub id: String,
    /// file | url
    pub kind: String,
    pub path_or_url: String,
    /// own | ccby | authorized | none (a link that only identifies a source)
    pub rights: String,
    pub authorized_by: String,
    pub title: String,
    pub genre: String,
    pub duration: f64,
    /// YouTube confirmed a link's rights (its channel is one of yours, or its licence is CC BY).
    pub verified: bool,
    pub cleared: bool,
    pub note: String,
    /// you | watch | own_channel | ccby_search
    pub from: String,
    pub added: u64,
    /// The engine refused it or failed on it (Unix seconds): tried again a day later, not every turn.
    pub failed_at: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Watch {
    pub path: String,
    pub rights: String,
    pub authorized_by: String,
    pub genre: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Direction {
    pub genre: String,
    pub format: String,
    pub notes: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Pick {
    pub report: String,
    pub index: usize,
    pub source: String,
    pub start: f64,
    pub end: f64,
    pub fit: f64,
    pub reasons: Vec<Value>,
    pub evidence: Vec<Value>,
    pub commentary: Vec<Value>,
    pub cut: Value,
    pub job: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Project {
    /// The locked YouTube channel id (UC…): the only channel this project ever writes to.
    pub channel_id: String,
    pub channel_title: String,
    pub handle: String,
    /// When YouTube last confirmed this channel's login answers as `channel_id` (0 = not yet).
    pub verified_at: u64,
    /// draft | applied | canceled
    pub status: String,
    pub created: u64,
    pub updated: u64,
    pub applied_at: u64,
    pub sources: Vec<Source>,
    pub watch: Option<Watch>,
    /// One of your linked channels whose new long uploads (streams) become own-footage sources in Fully automatic.
    pub own_channel: String,
    pub references: Vec<style::Reference>,
    pub style: Value,
    pub scorecard: Value,
    pub direction: Option<Direction>,
    pub length: String,
    pub layout: String,
    pub fit_threshold: f64,
    pub reports: Vec<VodReport>,
    pub notes: Vec<String>,
    pub pilot_plan: Vec<Pick>,
    pub previews: Vec<String>,
    pub pilot: Vec<String>,
    pub pilot_started: u64,
    /// Moments already made (source, start, end): never made twice.
    pub used: Vec<(String, f64, f64)>,
    pub concept_id: String,
    pub brand_report: Value,
    /// "" (not chosen) | auto (Fully automatic) | manual
    pub mode: String,
    /// Approved Shorts are scheduled into the channel's posting hours instead of going live at once.
    pub scheduled: bool,
    pub evaluation: Value,
    pub last_own: u64,
    pub last_ccby: u64,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            channel_id: String::new(), channel_title: String::new(), handle: String::new(), verified_at: 0, status: "draft".into(), created: 0, updated: 0,
            applied_at: 0, sources: vec![], watch: None, own_channel: String::new(), references: vec![], style: Value::Null, scorecard: Value::Null,
            direction: None, length: "30-45".into(), layout: "crop".into(), fit_threshold: FIT_THRESHOLD, reports: vec![], notes: vec![], pilot_plan: vec![],
            previews: vec![], pilot: vec![], pilot_started: 0, used: vec![], concept_id: String::new(), brand_report: Value::Null, mode: String::new(),
            scheduled: false, evaluation: Value::Null, last_own: 0, last_ccby: 0,
        }
    }
}

impl Project {
    pub fn auto_on(&self) -> bool {
        self.status == "applied" && self.mode == "auto"
    }

    /// A brand update that reported a failure keeps publishing and automation off.
    pub fn brand_failed(&self) -> bool {
        self.brand_report.is_object() && self.brand_report["ok"] != true
    }

    fn opts(&self, count: usize) -> VodOpts {
        let d = self.direction.clone().unwrap_or_default();
        VodOpts { count: count as u32, length: self.length.clone(), layout: self.layout.clone(), facecam: None,
            profile: Some(json!({"genre": d.genre, "format": d.format, "notes": d.notes, "style": self.style})) }
    }
}

fn now() -> u64 {
    youtube::now_secs()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn project_path(root: &Path, id: &str) -> Result<PathBuf> {
    if !valid_id(id) {
        bail!("invalid channel id");
    }
    Ok(root.join("channels").join(id).join("faceless.json"))
}

pub fn load(root: &Path, id: &str) -> Option<Project> {
    let p: Project = serde_json::from_str(&std::fs::read_to_string(project_path(root, id).ok()?).ok()?).ok()?;
    (p.channel_id == id).then_some(p)
}

fn save(root: &Path, id: &str, p: &Project) -> Result<()> {
    if p.channel_id != id {
        bail!("this project belongs to channel {}, not {id}", p.channel_id);
    }
    settings::write_atomic(&project_path(root, id)?, &serde_json::to_string_pretty(p)?)
}

static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Read, change and save one channel's project under a lock (a changed lock id is refused).
pub fn update<T>(root: &Path, id: &str, f: impl FnOnce(&mut Project) -> Result<T>) -> Result<(T, Project)> {
    let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut p = load(root, id).context("no faceless project for this channel yet: start one in Channel setup")?;
    let t = f(&mut p)?;
    if p.channel_id != id {
        bail!("a project can't move to another channel");
    }
    p.updated = now();
    save(root, id, &p)?;
    Ok((t, p))
}

/// Starts (or reopens) the draft for `id`. A canceled one starts over clean.
pub fn start(root: &Path, id: &str, title: &str, handle: &str, verified: bool) -> Result<Project> {
    let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut p = load(root, id).filter(|p| p.status != "canceled").unwrap_or_else(|| Project { channel_id: id.into(), created: now(), ..Default::default() });
    (p.channel_title, p.handle) = (title.into(), handle.into());
    if verified {
        p.verified_at = now();
    }
    p.updated = now();
    save(root, id, &p)?;
    Ok(p)
}

fn confirm(id: &str, confirm_id: &str) -> Result<()> {
    if confirm_id != id {
        bail!("the channel you approved ({confirm_id}) is not this project's channel ({id}): nothing was changed");
    }
    Ok(())
}

/// Whether a source may be cut into Shorts, and why not.
pub fn clearance(s: &Source) -> (bool, String) {
    match (s.kind.as_str(), s.rights.as_str()) {
        (_, "authorized") if s.authorized_by.trim().chars().count() < 3 => (false, "Authorized by whom? Add the creator and where they agreed".into()),
        ("file", "ccby") => (false, "Creative Commons needs the YouTube link, so the licence can be checked and credited".into()),
        ("file", "own" | "authorized") => (true, String::new()),
        ("url", "own" | "ccby") if video_id(&s.path_or_url).is_none() => (false, "Only YouTube links can be checked: download the VOD (Twitch, Kick…) and add the file instead".into()),
        ("url", "own") if s.verified => (true, String::new()),
        ("url", "own") => (false, "Not confirmed as a video on one of your linked channels".into()),
        ("url", "ccby") if s.verified => (true, String::new()),
        ("url", "ccby") => (false, "YouTube has not confirmed a CC BY licence for it".into()),
        ("url", "authorized") => (false, "Needs the creator's file: a link only identifies it".into()),
        _ => (false, "Identifies the source only: needs a cleared file (your recording, an official export, or an authorized creator's file)".into()),
    }
}

fn add_source(p: &mut Project, mut s: Source) -> Result<Source> {
    if s.path_or_url.trim().is_empty() {
        bail!("add a file or a link");
    }
    if !["file", "url"].contains(&s.kind.as_str()) {
        bail!("a source is a file or a link");
    }
    if p.sources.iter().any(|x| x.path_or_url == s.path_or_url) {
        bail!("that source is already in the library");
    }
    if !["own", "ccby", "authorized", "none"].contains(&s.rights.as_str()) {
        s.rights = "none".into();
    }
    if s.id.is_empty() {
        s.id = format!("s{}-{}", now(), p.sources.len());
    }
    s.added = now();
    (s.cleared, s.note) = clearance(&s);
    p.sources.push(s.clone());
    Ok(s)
}

fn matches_genre(s: &Source, g: &str) -> bool {
    let g = g.trim().to_lowercase();
    if g.is_empty() {
        return true;
    }
    let sg = s.genre.trim().to_lowercase();
    if !sg.is_empty() {
        return sg.contains(&g) || g.contains(&sg);
    }
    s.title.to_lowercase().contains(&g) || s.path_or_url.to_lowercase().contains(&g)
}

/// Cleared footage for a genre: analyzed sources count their viable moments, the rest about one per 5 minutes.
pub fn supply(p: &Project, genre: &str) -> rank::Supply {
    let mut out = rank::Supply::default();
    let mut fits = vec![];
    for s in p.sources.iter().filter(|s| matches_genre(s, genre)) {
        if !s.cleared {
            out.identify_only += 1;
            continue;
        }
        out.cleared += 1;
        out.local_files += (s.kind == "file") as usize;
        out.very_long += (s.duration > 3.0 * 3600.0) as usize;
        match p.reports.iter().find(|r| r.source.path_or_url == s.path_or_url) {
            Some(r) => {
                let ok: Vec<f64> = r.candidates.iter().filter(|c| !c.gated() && c.fit() >= p.fit_threshold).map(|c| c.fit()).collect();
                out.moments += ok.len();
                fits.extend(ok);
            }
            None => out.moments += if s.duration > 0.0 { ((s.duration / 300.0) as usize).max(1) } else { 1 },
        }
    }
    if !fits.is_empty() {
        fits.sort_by(|a, b| b.total_cmp(a));
        let top = &fits[..fits.len().min(5)];
        out.analyzed_fit = Some(top.iter().sum::<f64>() / top.len() as f64);
    }
    out
}

fn overlaps(used: &[(String, f64, f64)], src: &str, a: f64, b: f64) -> bool {
    used.iter().any(|(s, x, y)| s == src && a < *y && *x < b)
}

/// Viable moments across the analyzed cleared sources, best first: no gated moment, nothing under the fit threshold,
/// nothing already made, no two overlapping. Fewer than asked is fine: no filler.
pub fn viable(p: &Project) -> Vec<Pick> {
    let cleared: Vec<&str> = p.sources.iter().filter(|s| s.cleared).map(|s| s.path_or_url.as_str()).collect();
    let mut all: Vec<Pick> = p.reports.iter().filter(|r| cleared.contains(&r.source.path_or_url.as_str())).flat_map(|r| {
        r.candidates.iter().enumerate().filter(|(_, c)| !c.gated() && c.fit() >= p.fit_threshold && c.end > c.start).map(|(i, c)| Pick {
            report: r.id.clone(), index: i, source: r.source.path_or_url.clone(), start: c.start, end: c.end, fit: c.fit(), reasons: c.reasons.clone(),
            evidence: c.evidence.clone(), commentary: c.commentary_plan.clone(), cut: c.cut_plan.clone(), job: String::new(),
        }).collect::<Vec<_>>()
    }).collect();
    all.sort_by(|a, b| b.fit.total_cmp(&a.fit));
    let mut taken: Vec<(String, f64, f64)> = p.used.clone();
    all.into_iter().filter(|k| {
        if overlaps(&taken, &k.source, k.start, k.end) {
            return false;
        }
        taken.push((k.source.clone(), k.start, k.end));
        true
    }).collect()
}

fn vod_source(p: &Project, s: &Source) -> VodSource {
    VodSource { kind: s.kind.clone(), path_or_url: s.path_or_url.clone(), rights: s.rights.clone(),
        authorized_by: (!s.authorized_by.is_empty()).then(|| s.authorized_by.clone()), channel_id: p.channel_id.clone() }
}

/// Analyzes up to `max` cleared sources not analyzed yet. Returns the errors (per source).
fn analyze_new(p: &mut Project, s: &Settings, engine: &dyn Engine, max: usize, log: &dyn Fn(&str)) -> Vec<String> {
    let t = now();
    let todo: Vec<Source> = p.sources.iter().filter(|x| x.cleared && t >= x.failed_at + 86400 && !p.reports.iter().any(|r| r.source.path_or_url == x.path_or_url))
        .filter(|x| x.kind != "file" || Path::new(&x.path_or_url).exists()).take(max).cloned().collect();
    let mut errs = vec![];
    for src in todo {
        log(&format!("  analyzing “{}”…", if src.title.is_empty() { &src.path_or_url } else { &src.title }));
        match engine.analyze(s, &vod_source(p, &src), &p.opts(0), log) {
            // The engine's report is pinned to this project's channel, whatever it returns.
            Ok(mut r) => {
                r.source = vod_source(p, &src);
                p.reports.push(r);
            }
            Err(e) => {
                if let Some(x) = p.sources.iter_mut().find(|x| x.id == src.id) {
                    (x.failed_at, x.note) = (t, format!("{e:#}"));
                }
                errs.push(format!("{}: {e:#}", src.title.chars().take(60).collect::<String>()));
            }
        }
    }
    errs
}

/// Makes the picks (grouped by report), recording each made moment and its job.
fn make_picks(p: &mut Project, s: &Settings, engine: &dyn Engine, picks: &mut [Pick], log: &dyn Fn(&str)) -> Result<Vec<String>> {
    let mut ids = vec![];
    let reports: Vec<String> = picks.iter().map(|k| k.report.clone()).fold(vec![], |mut v, r| {
        if !v.contains(&r) {
            v.push(r);
        }
        v
    });
    for rid in reports {
        let Some(report) = p.reports.iter().find(|r| r.id == rid).cloned() else { continue };
        let idx: Vec<usize> = picks.iter().filter(|k| k.report == rid).map(|k| k.index).collect();
        let made = engine.make(s, &report, &idx, &p.opts(idx.len()), log)?;
        for (k, job) in picks.iter_mut().filter(|k| k.report == rid).zip(made.iter()) {
            k.job = job.clone();
            p.used.push((k.source.clone(), k.start, k.end));
        }
        ids.extend(made);
    }
    Ok(ids)
}

/// Three preview Shorts from the best viable moments, and the five-Short pilot queue (fewer when fewer are viable).
pub fn drafts(p: &mut Project, s: &Settings, engine: &dyn Engine, log: &dyn Fn(&str)) -> Result<()> {
    if p.status != "draft" {
        bail!("this conversion is {}: drafts are made before it is applied", p.status);
    }
    if p.direction.is_none() {
        bail!("pick a direction first");
    }
    if !p.sources.iter().any(|x| x.cleared) {
        bail!("no cleared sources yet: add your own recordings, official exports or an authorized creator's files");
    }
    let errs = analyze_new(p, s, engine, usize::MAX, log);
    if p.reports.is_empty() && !errs.is_empty() {
        bail!("{}", errs.join("; "));
    }
    p.notes = errs;
    let mut plan: Vec<Pick> = viable(p).into_iter().filter(|k| p.pilot_plan.iter().all(|x| x.job.is_empty() || x.source != k.source || !(k.start < x.end && x.start < k.end))).collect();
    let kept: Vec<Pick> = p.pilot_plan.iter().filter(|k| !k.job.is_empty()).cloned().collect();
    plan.truncate(PILOT.saturating_sub(kept.len()));
    let mut plan = [kept, plan].concat();
    if plan.is_empty() {
        p.pilot_plan.clear();
        p.notes.push(format!("No viable clips: nothing scored {} or more without a review flag. Add more cleared footage; filler is never made.", p.fit_threshold));
        return Ok(());
    }
    let mut todo: Vec<Pick> = plan.iter().take(PREVIEWS).filter(|k| k.job.is_empty()).cloned().collect();
    if !todo.is_empty() {
        make_picks(p, s, engine, &mut todo, log)?;
    }
    for k in plan.iter_mut() {
        if let Some(m) = todo.iter().find(|m| m.report == k.report && m.index == k.index) {
            k.job = m.job.clone();
        }
    }
    p.previews = plan.iter().take(PREVIEWS).filter(|k| !k.job.is_empty()).map(|k| k.job.clone()).collect();
    if plan.len() < PILOT {
        p.notes.push(format!("Only {} viable moment(s): the pilot queue is shorter rather than padded with filler", plan.len()));
    }
    p.pilot_plan = plan;
    Ok(())
}

/// The conversion is applied: from now on it is no longer a draft. The approved channel must be this one.
pub fn apply(p: &mut Project, confirm_id: &str) -> Result<()> {
    confirm(&p.channel_id, confirm_id)?;
    if p.status != "draft" {
        bail!("this conversion is already {}", p.status);
    }
    if p.direction.is_none() || p.pilot_plan.is_empty() {
        bail!("nothing to apply yet: pick a direction and make the drafts first");
    }
    (p.status, p.applied_at) = ("applied".into(), now());
    Ok(())
}

/// A draft is dropped: nothing of it was applied, and nothing more is done for it.
pub fn cancel(p: &mut Project) -> Result<()> {
    if p.status == "applied" {
        bail!("already applied: switch it to Manual or turn Fully automatic off instead");
    }
    (p.status, p.mode, p.scheduled) = ("canceled".into(), String::new(), false);
    Ok(())
}

/// Makes the rest of the approved pilot. Every Short waits for your approval before it is uploaded.
pub fn pilot_start(p: &mut Project, s: &Settings, engine: &dyn Engine, confirm_id: &str, log: &dyn Fn(&str)) -> Result<Vec<String>> {
    confirm(&p.channel_id, confirm_id)?;
    if p.status != "applied" {
        bail!("apply the conversion first");
    }
    let mut todo: Vec<Pick> = p.pilot_plan.iter().filter(|k| k.job.is_empty()).cloned().collect();
    if !todo.is_empty() {
        make_picks(p, s, engine, &mut todo, log)?;
    }
    for k in p.pilot_plan.iter_mut() {
        if let Some(m) = todo.iter().find(|m| m.report == k.report && m.index == k.index) {
            k.job = m.job.clone();
        }
    }
    p.pilot = p.pilot_plan.iter().filter(|k| !k.job.is_empty()).map(|k| k.job.clone()).collect();
    p.pilot_started = now();
    Ok(p.pilot.clone())
}

/// Fully automatic, Manual or off; and scheduled publishing. Both are opt-ins after the pilot has started.
pub fn set_mode(p: &mut Project, mode: &str, scheduled: bool, confirm_id: &str) -> Result<()> {
    confirm(&p.channel_id, confirm_id)?;
    if !["auto", "manual", ""].contains(&mode) {
        bail!("unknown mode");
    }
    if p.status != "applied" || p.pilot_started == 0 {
        bail!("start the approved pilot first");
    }
    if (mode == "auto" || scheduled) && p.brand_failed() {
        bail!("the brand update reported a failure, so publishing and automation stay off. Check the review step");
    }
    (p.mode, p.scheduled) = (mode.into(), scheduled);
    Ok(())
}

/// Fully automatic turn for the project: new cleared sources, analysis, then the top moments above the fit threshold
/// (at most `need`; none when nothing qualifies). Returns the new job ids for the autopilot to make and schedule.
pub fn auto_turn(p: &mut Project, s: &Settings, engine: &dyn Engine, need: usize, log: &dyn Fn(&str), fresh: &dyn Fn(&[String]) -> Vec<String>, discover: &dyn Fn(&mut Project, &dyn Fn(&str))) -> Result<Vec<String>> {
    if !p.auto_on() || p.brand_failed() || need == 0 {
        return Ok(vec![]);
    }
    discover(p, log);
    for e in analyze_new(p, s, engine, 2, log) {
        log(&format!("  analysis skipped: {e}"));
    }
    let label = |k: &Pick| {
        let t = p.sources.iter().find(|x| x.path_or_url == k.source).map(|x| x.title.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| k.source.clone());
        format!("{t} {}:{:02}", (k.start / 60.0) as u64, (k.start % 60.0) as u64)
    };
    let all = viable(p);
    let labels: Vec<String> = all.iter().map(label).collect();
    let ok = fresh(&labels);
    let mut picks: Vec<Pick> = all.into_iter().filter(|k| ok.contains(&label(k))).take(need).collect();
    if picks.is_empty() {
        log(&format!("  nothing new scored {} or more: no filler made this turn", p.fit_threshold));
        return Ok(vec![]);
    }
    make_picks(p, s, engine, &mut picks, log)
}

/// New files in the watched folder become sources, with the rights chosen for that folder.
pub fn scan_watch(p: &mut Project) -> usize {
    let Some(w) = p.watch.clone() else { return 0 };
    let mut files: Vec<PathBuf> = std::fs::read_dir(&w.path).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|f| f.extension().and_then(|e| e.to_str()).is_some_and(|e| VIDEO_EXT.contains(&e.to_lowercase().as_str()))).collect();
    files.sort();
    let mut added = 0;
    for f in files {
        let path = f.to_string_lossy().to_string();
        if p.sources.iter().any(|s| s.path_or_url == path) {
            continue;
        }
        let title = f.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        let src = Source { kind: "file".into(), path_or_url: path, rights: w.rights.clone(), authorized_by: w.authorized_by.clone(), title, genre: w.genre.clone(), from: "watch".into(), ..Default::default() };
        if add_source(p, src).is_ok() {
            added += 1;
        }
    }
    added
}

/// Each pilot Short's place in the approval and upload queue.
pub fn pilot_state(job: &Value, blocked_until: u64, now: u64) -> Value {
    let (vid, pending) = (job["video_id"].as_str().unwrap_or(""), job["pending_upload"] == true);
    let at = youtube::parse_rfc3339(job["publish_at"].as_str().unwrap_or(""));
    let (state, detail) = if !vid.is_empty() && at.is_some_and(|t| t > now) {
        ("scheduled", format!("Goes live {}", job["publish_at"].as_str().unwrap_or("")))
    } else if !vid.is_empty() {
        ("live", format!("https://youtube.com/shorts/{vid}"))
    } else if pending {
        let resume = if blocked_until > now { format!("posts by itself after YouTube's cooldown ({} UTC)", youtube::to_rfc3339(blocked_until)) } else { "posts on the next queue turn".into() };
        ("cooldown", format!("Waiting in the upload queue: {resume}"))
    } else if job["status"] == "draft" {
        ("approve", "Waiting for your approval".into())
    } else if job["status"] == "failed" {
        ("failed", job["error"].as_str().unwrap_or("").to_string())
    } else {
        ("making", job["stage"].as_str().unwrap_or("").to_string())
    };
    json!({"id": job["id"], "title": job["title"], "state": state, "detail": detail})
}

// ---------- the app's side: commands and the autopilot hook ----------

fn root() -> PathBuf {
    settings::config_dir().clone()
}

/// The faceless project lives on the computer that runs this channel: a screen for a PC never keeps its own.
fn here() -> Result<()> {
    if remote::client_mode() {
        bail!("this computer is a screen for your PC: the faceless project lives on the PC");
    }
    Ok(())
}

fn linked(id: &str) -> Result<settings::ChannelEntry> {
    settings::channels().into_iter().find(|c| c.id == id).with_context(|| format!("channel {id} is not linked in this app"))
}

/// Asks YouTube, with this channel's own login, who it is: (title, handle). A different answer refuses everything.
fn verify(id: &str) -> Result<(String, String)> {
    let _pin = settings::pin_channel(id);
    if !youtube::is_connected() {
        bail!("this channel's YouTube login is missing: link it again in Settings");
    }
    let (yid, title, handle) = youtube::channel_identity(&Settings::load())?;
    if yid != id {
        bail!("this channel's login answers as another channel ({yid}): nothing was changed");
    }
    Ok((title, handle))
}

type Res<T> = std::result::Result<T, String>;
fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Res<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?.map_err(err)
}

/// The channel's other automations and its future uploads, shown apart so you choose what to pause or keep.
fn existing(id: &str) -> Value {
    let _pin = settings::pin_channel(id);
    let s = Settings::load();
    let faceless = load(&root(), id).is_some_and(|p| p.auto_on());
    let todo = crate::autopilot_todo();
    let formula = crate::formula::load().is_some_and(|f| f["use_for_auto"] == true);
    let n = crate::target(&s);
    let items = vec![
        json!({"key": "autopilot", "label": if faceless { "Autopilot (making faceless VOD Shorts)" } else { "Autopilot" }, "on": crate::pilot_on(&s),
            "detail": format!("{n} a day, making {}, posting {}{}", crate::making_hours(&s), crate::posting_hours(&s), if s.autopilot.enabled { "" } else { " · paused for every channel" })}),
        json!({"key": "todo", "label": "Autopilot ideas waiting to be made", "on": !todo.is_empty(), "detail": format!("{} idea(s); they are made before anything new", todo.len())}),
        json!({"key": "daily", "label": "Daily automation", "on": s.auto.enabled, "detail": format!("{} a day at {}", s.auto.per_day, s.auto.make_at)}),
        json!({"key": "story", "label": "Stories: auto make & publish", "on": s.story.enabled && s.story.autorun, "detail": ""}),
        json!({"key": "formula", "label": "Autopilot follows the winning formula", "on": formula, "detail": ""}),
        json!({"key": "auto_publish", "label": "Auto-publish", "on": s.auto_publish, "detail": "automations post by themselves; off: they wait in the Library"}),
    ];
    let t = now();
    let schedules: Vec<Value> = pipeline::list_jobs().into_iter().filter(|j| {
        j["pending_upload"] == true && j["video_id"].as_str().unwrap_or("").is_empty() || youtube::parse_rfc3339(j["publish_at"].as_str().unwrap_or("")).is_some_and(|x| x > t)
    }).map(|j| json!({"id": j["id"], "title": j["title"], "publishAt": j["publish_at"], "queued": j["pending_upload"]})).collect();
    json!({"automations": items, "schedules": schedules, "autopilotRunning": s.autopilot.enabled})
}

fn view(p: &Project) -> Value {
    let id = p.channel_id.clone();
    let mut v = serde_json::to_value(p).unwrap_or_default();
    v["reports"] = json!(p.reports.iter().map(|r| json!({"id": r.id, "source": r.source.path_or_url, "duration": r.duration, "candidates": r.candidates.len(), "notes": r.notes})).collect::<Vec<_>>());
    let _pin = settings::pin_channel(&id);
    let jobs = pipeline::list_jobs();
    let (bu, t) = (crate::blocked_until(), now());
    let state = |ids: &[String]| ids.iter().filter_map(|j| jobs.iter().find(|x| x["id"] == j.as_str())).map(|j| pilot_state(j, bu, t)).collect::<Vec<_>>();
    v["previewJobs"] = state(&p.previews).into();
    v["pilotJobs"] = state(&p.pilot).into();
    v["existing"] = existing(&id);
    v["linked"] = settings::channels().iter().any(|c| c.id == id).into();
    v
}

fn changed(app: &AppHandle, id: &str) {
    let _ = app.emit("faceless-changed", id);
}

/// Every linked channel, with its project's status (for resuming the wizard on the right channel).
#[tauri::command]
pub fn faceless_list() -> Vec<Value> {
    settings::channels().into_iter().map(|c| {
        let p = load(&root(), &c.id);
        json!({"id": c.id, "title": c.title, "status": p.as_ref().map(|p| p.status.clone()), "mode": p.as_ref().map(|p| p.mode.clone()), "updated": p.map(|p| p.updated)})
    }).collect()
}

#[tauri::command]
pub async fn faceless_get(channel_id: String) -> Res<Value> {
    blocking(move || {
        linked(&channel_id)?;
        Ok(load(&root(), &channel_id).map(|p| view(&p)).unwrap_or(json!({"channelId": channel_id, "status": null, "existing": existing(&channel_id)})))
    }).await
}

/// Starts the draft for a channel, after YouTube confirms the channel's login answers as that id.
#[tauri::command]
pub async fn faceless_start(app: AppHandle, channel_id: String) -> Res<Value> {
    blocking(move || {
        here()?;
        linked(&channel_id)?;
        let (title, handle) = verify(&channel_id)?;
        let p = start(&root(), &channel_id, &title, &handle, true)?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SourceIn {
    kind: String,
    path_or_url: String,
    rights: String,
    authorized_by: String,
    title: String,
    genre: String,
}

/// A YouTube video id in a link (watch, youtu.be, shorts, live).
fn video_id(url: &str) -> Option<String> {
    let u = url.trim();
    let id = if let Some(x) = u.split("v=").nth(1) { x } else { ["youtu.be/", "/shorts/", "/live/"].iter().find_map(|k| u.split(k).nth(1))? };
    let id: String = id.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    (id.len() == 11).then_some(id)
}

#[tauri::command]
pub async fn faceless_source_add(app: AppHandle, channel_id: String, source: SourceIn) -> Res<Value> {
    blocking(move || {
        here()?;
        linked(&channel_id)?;
        let mut src = Source { kind: source.kind, path_or_url: source.path_or_url.trim().into(), rights: source.rights, authorized_by: source.authorized_by.trim().into(),
            title: source.title.trim().into(), genre: source.genre.trim().into(), from: "you".into(), ..Default::default() };
        if src.kind == "file" {
            let f = Path::new(&src.path_or_url);
            if !f.is_file() {
                bail!("that file was not found");
            }
            if src.title.is_empty() {
                src.title = f.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
            }
            src.duration = crate::media::duration(f).unwrap_or(0.0);
        } else if let (Some(vid), true) = (video_id(&src.path_or_url), ["own", "ccby"].contains(&src.rights.as_str())) {
            // A link's rights are checked with YouTube, as this project's channel (1 quota unit).
            let _pin = settings::pin_channel(&channel_id);
            if youtube::is_connected() {
                let (owner, licence, secs, title) = youtube::video_rights(&Settings::load(), &vid)?;
                let mine = settings::channels().iter().any(|c| c.id == owner);
                src.verified = if src.rights == "own" { mine } else { licence == "creativeCommon" };
                src.duration = secs;
                if src.title.is_empty() {
                    src.title = title;
                }
            }
        }
        let (_, p) = update(&root(), &channel_id, |p| add_source(p, src))?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

#[tauri::command]
pub async fn faceless_source_remove(app: AppHandle, channel_id: String, source_id: String) -> Res<Value> {
    blocking(move || {
        here()?;
        let (_, p) = update(&root(), &channel_id, |p| {
            p.sources.retain(|s| s.id != source_id);
            Ok(())
        })?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

/// The folder whose new files become sources (with these rights) while Fully automatic runs. Empty path: none.
#[tauri::command]
pub async fn faceless_watch(app: AppHandle, channel_id: String, path: String, rights: String, authorized_by: String, genre: String) -> Res<Value> {
    blocking(move || {
        here()?;
        let (n, p) = update(&root(), &channel_id, |p| {
            if path.trim().is_empty() {
                p.watch = None;
                return Ok(0);
            }
            if !Path::new(path.trim()).is_dir() {
                bail!("that folder was not found");
            }
            if !["own", "authorized"].contains(&rights.as_str()) || rights == "authorized" && authorized_by.trim().chars().count() < 3 {
                bail!("choose the rights for files in this folder: your own, or authorized (with who and how)");
            }
            p.watch = Some(Watch { path: path.trim().into(), rights, authorized_by: authorized_by.trim().into(), genre: genre.trim().into() });
            Ok(scan_watch(p))
        })?;
        changed(&app, &channel_id);
        let mut v = view(&p);
        v["added"] = n.into();
        Ok(v)
    }).await
}

/// Small choices: own-streams channel, fit threshold, length, layout, direction, chosen brand concept.
#[tauri::command]
pub async fn faceless_set(app: AppHandle, channel_id: String, patch: Value) -> Res<Value> {
    blocking(move || {
        here()?;
        let (_, p) = update(&root(), &channel_id, |p| {
            if let Some(o) = patch["ownChannel"].as_str() {
                if !o.is_empty() {
                    linked(o)?;
                }
                p.own_channel = o.into();
            }
            if let Some(f) = patch["fitThreshold"].as_f64() {
                p.fit_threshold = f.clamp(40.0, 95.0);
            }
            if let Some(l) = patch["length"].as_str().filter(|l| ["15-30", "30-45", "45-60", "60-90"].contains(l)) {
                p.length = l.into();
            }
            if let Some(l) = patch["layout"].as_str().filter(|l| ["crop", "blur", "split"].contains(l)) {
                p.layout = l.into();
            }
            if patch["direction"].is_object() {
                if p.status != "draft" {
                    bail!("the direction is fixed once applied");
                }
                let d: Direction = serde_json::from_value(patch["direction"].clone())?;
                if d.genre.trim().is_empty() || d.format.trim().is_empty() {
                    bail!("a direction needs a genre and a format");
                }
                p.direction = Some(d);
            }
            if let Some(c) = patch["conceptId"].as_str() {
                p.concept_id = c.into();
            }
            Ok(())
        })?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

#[tauri::command]
pub async fn faceless_reference_add(app: AppHandle, channel_id: String, url: String, notes: String, media: String) -> Res<Value> {
    blocking(move || {
        here()?;
        if url.trim().is_empty() && media.trim().is_empty() {
            bail!("add a link or your own copy of the reference");
        }
        if !media.trim().is_empty() && !Path::new(media.trim()).is_file() {
            bail!("that media file was not found");
        }
        let (_, p) = update(&root(), &channel_id, |p| {
            let id = format!("r{}-{}", now(), p.references.len());
            p.references.push(style::Reference { id, url: url.trim().into(), notes: notes.trim().into(), media: media.trim().into(), status: "pending".into(), ..Default::default() });
            Ok(())
        })?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

#[tauri::command]
pub async fn faceless_reference_remove(app: AppHandle, channel_id: String, reference_id: String) -> Res<Value> {
    blocking(move || {
        here()?;
        let (_, p) = update(&root(), &channel_id, |p| {
            p.references.retain(|r| r.id != reference_id);
            Ok(())
        })?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

/// Reads each reference (YouTube metadata, your notes, ffmpeg on your own copy) and distills the style profile.
#[tauri::command]
pub async fn faceless_style(app: AppHandle, channel_id: String) -> Res<Value> {
    blocking(move || {
        here()?;
        let log = crate::logger(app.clone());
        let p = load(&root(), &channel_id).context("start the project first")?;
        let _pin = settings::pin_channel(&channel_id);
        let s = Settings::load();
        let mut refs = p.references.clone();
        for r in refs.iter_mut() {
            let media_ok = !r.media.is_empty() && match style::measure(Path::new(&r.media)) {
                Ok(m) => {
                    r.measured = m;
                    true
                }
                Err(e) => {
                    log(&format!("  reference media not measured: {e:#}"));
                    false
                }
            };
            let meta_ok = video_id(&r.url).filter(|_| youtube::is_connected()).and_then(|v| youtube::video_stats(&s, &[v]).ok()).and_then(|v| v.into_iter().next()).map(|m| r.meta = json!({"title": m["title"], "channel": m["channel"], "seconds": m["seconds"]})).is_some();
            let (st, why) = style::status(media_ok, meta_ok, &r.notes);
            (r.status, r.reason) = (st.into(), why);
        }
        let dir = p.direction.as_ref().map(|d| format!("{} + {}", d.genre, d.format)).unwrap_or_default();
        let writer = refs.iter().any(|r| r.status != "unavailable").then(|| crate::llm::generate_json(&s, "research", &style::prompt(&refs, &dir))).transpose().unwrap_or_else(|e| {
            log(&format!("  style not distilled by the writer: {e:#}"));
            None
        });
        let prof = style::profile(writer, &refs);
        let (_, p) = update(&root(), &channel_id, |p| {
            for r in &refs {
                if let Some(x) = p.references.iter_mut().find(|x| x.id == r.id) {
                    *x = r.clone();
                }
            }
            p.style = prof;
            Ok(())
        })?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

/// Public examples for a query, cached a day per channel: a search costs 100 of the 10,000 daily quota units.
fn public_examples(s: &Settings, id: &str, genre: &str, budget: &mut usize, log: &dyn Fn(&str)) -> Option<rank::Public> {
    let path = root().join("channels").join(id).join("faceless_cache.json");
    let mut cache: Value = std::fs::read_to_string(&path).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or(json!({}));
    let key = genre.to_lowercase();
    let hit = &cache[&key];
    let views: Vec<f64> = if hit["at"].as_u64().is_some_and(|t| now() < t + 86400) {
        hit["views"].as_array().into_iter().flatten().filter_map(|v| v.as_f64()).collect()
    } else {
        if *budget == 0 || youtube::quota_used() > 0.7 || !youtube::is_connected() {
            return None;
        }
        *budget -= 1;
        log(&format!("  public Shorts for “{genre}” (100 quota units, cached a day)…"));
        let (videos, _) = youtube::trending(s, genre).ok()?;
        let v: Vec<f64> = videos.iter().filter_map(|x| x["views"].as_f64()).collect();
        cache[&key] = json!({"at": now(), "views": v});
        let _ = settings::write_atomic(&path, &cache.to_string());
        v
    };
    Some(rank::Public { n: views.len(), median_views: rank::median_of(&views), window: "Shorts from the last 30 days".into() })
}

/// The channel's own Shorts: views per genre word (from the latest 50 uploads).
fn own_numbers(s: &Settings, genres: &[String]) -> (rank::Own, Vec<String>) {
    let mut missing = vec![];
    let Ok(a) = youtube::analytics(s) else {
        missing.push("channel analytics could not be read".into());
        return (rank::Own::default(), missing);
    };
    let shorts: Vec<&Value> = a["list"].as_array().into_iter().flatten().filter(|v| v["duration"].as_f64().is_some_and(|d| d > 0.0 && d <= 180.0)).collect();
    let dates: Vec<&str> = shorts.iter().filter_map(|v| v["published"].as_str().map(|d| &d[..d.len().min(10)])).collect();
    let window = match (dates.iter().min(), dates.iter().max()) {
        (Some(a), Some(b)) => format!("{a} to {b}"),
        _ => String::new(),
    };
    let views = |f: &dyn Fn(&Value) -> bool| shorts.iter().filter(|v| f(v)).filter_map(|v| v["views"].as_f64()).collect::<Vec<_>>();
    let by_genre = genres.iter().map(|g| {
        let gl = g.to_lowercase();
        let v = views(&|x: &Value| x["title"].as_str().unwrap_or("").to_lowercase().contains(&gl));
        (gl, v.len(), rank::median_of(&v))
    }).collect();
    if shorts.len() < 10 {
        missing.push(format!("only {} Shorts of your own to learn from", shorts.len()));
    }
    (rank::Own { ok: true, shorts: shorts.len(), window, median_views: rank::median_of(&views(&|_| true)), by_genre }, missing)
}

/// The genre/format scorecard: options from you (or the writer, from your sources and channel), gated on cleared
/// supply, scored from your own analytics first and at most 3 cached public searches.
#[tauri::command]
pub async fn faceless_rank(app: AppHandle, channel_id: String, options: Option<Vec<rank::OptionIn>>) -> Res<Value> {
    blocking(move || {
        here()?;
        let log = crate::logger(app.clone());
        let p = load(&root(), &channel_id).context("start the project first")?;
        let _pin = settings::pin_channel(&channel_id);
        let s = Settings::load();
        let mut opts: Vec<rank::OptionIn> = options.unwrap_or_default().into_iter().filter(|o| !o.genre.trim().is_empty() && !o.format.trim().is_empty()).collect();
        if opts.len() < 3 {
            log("Asking the writer for genre and format options…");
            let titles: Vec<String> = p.sources.iter().map(|x| format!("{} [{}; genre: {}]", x.title, if x.cleared { "cleared" } else { "identify only" }, x.genre)).collect();
            let prompt = format!("A YouTube channel ({}) is becoming a faceless gameplay Shorts channel that cuts the user's cleared VODs. Its source library: {}.\n\
Suggest 5 options. Keep the game/source genre and the Shorts format as separate labels (e.g. genre \"Minecraft\", format \"mechanic breakdown\").\n\
For each give commentary (0-100: room for original narration) and audienceGuess (0-100). Return JSON only: {{\"options\": [{{\"genre\": \"\", \"format\": \"\", \"notes\": \"\", \"commentary\": 0, \"audienceGuess\": 0}}]}}",
                p.channel_title, serde_json::to_string(&titles).unwrap_or_default());
            let v = crate::llm::generate_json(&s, "research", &prompt)?;
            opts.extend(serde_json::from_value::<Vec<rank::OptionIn>>(v["options"].clone()).unwrap_or_default());
        }
        opts.truncate(5);
        let genres: Vec<String> = opts.iter().map(|o| o.genre.trim().to_string()).collect();
        let (own, missing) = if youtube::is_connected() { own_numbers(&s, &genres) } else { (rank::Own::default(), vec!["not linked: no channel analytics".to_string()]) };
        let mut budget = 3;
        let public: std::collections::HashMap<String, rank::Public> = genres.iter().filter_map(|g| public_examples(&s, &channel_id, g, &mut budget, &log).map(|x| (g.to_lowercase(), x))).collect();
        let card = rank::scorecard(&opts, &own, &|g| public.get(g).cloned(), &|g| supply(&p, g), &missing);
        let (_, p) = update(&root(), &channel_id, |p| {
            p.scorecard = card;
            Ok(())
        })?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

/// Analyzes the cleared sources and makes the three preview Shorts; plans the five-Short pilot.
#[tauri::command]
pub async fn faceless_drafts(app: AppHandle, channel_id: String) -> Res<Value> {
    blocking(move || {
        here()?;
        linked(&channel_id)?;
        let _pin = settings::pin_channel(&channel_id);
        let _busy = crate::Busy::wait("Faceless drafts")?;
        let (s, log) = (Settings::load(), crate::logger(app.clone()));
        let mut p = load(&root(), &channel_id).context("start the project first")?;
        drafts(&mut p, &s, &vod_adapter::Vod, &log)?;
        let (_, p) = update(&root(), &channel_id, |x| {
            *x = p;
            Ok(())
        })?;
        let _ = app.emit("jobs-changed", ());
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

/// Agent C's brand step reported back (applied, partly applied or failed).
#[tauri::command]
pub async fn faceless_brand_report(app: AppHandle, channel_id: String, report: Value) -> Res<Value> {
    blocking(move || {
        here()?;
        if report["channelId"].as_str().is_some_and(|c| c != channel_id) {
            bail!("that brand report is for another channel");
        }
        let (_, p) = update(&root(), &channel_id, |p| {
            p.brand_report = report;
            if p.brand_failed() {
                (p.mode, p.scheduled) = (String::new(), false);
            }
            Ok(())
        })?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

#[tauri::command]
pub async fn faceless_apply(app: AppHandle, channel_id: String, confirm_channel_id: String) -> Res<Value> {
    blocking(move || {
        here()?;
        linked(&channel_id)?;
        confirm(&channel_id, &confirm_channel_id)?;
        verify(&channel_id)?;
        let (_, p) = update(&root(), &channel_id, |p| apply(p, &confirm_channel_id))?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

#[tauri::command]
pub async fn faceless_cancel(app: AppHandle, channel_id: String) -> Res<Value> {
    blocking(move || {
        here()?;
        let (_, p) = update(&root(), &channel_id, cancel)?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

#[tauri::command]
pub async fn faceless_pilot_start(app: AppHandle, channel_id: String, confirm_channel_id: String) -> Res<Value> {
    blocking(move || {
        here()?;
        linked(&channel_id)?;
        confirm(&channel_id, &confirm_channel_id)?;
        verify(&channel_id)?;
        let _pin = settings::pin_channel(&channel_id);
        let _busy = crate::Busy::wait("Faceless pilot")?;
        let (s, log) = (Settings::load(), crate::logger(app.clone()));
        let mut p = load(&root(), &channel_id).context("start the project first")?;
        pilot_start(&mut p, &s, &vod_adapter::Vod, &confirm_channel_id, &log)?;
        let (_, p) = update(&root(), &channel_id, |x| {
            *x = p;
            Ok(())
        })?;
        let _ = app.emit("jobs-changed", ());
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

/// Your approval for one pilot Short: it is uploaded (scheduled in the posting hours when scheduled publishing is on).
/// YouTube's daily limit queues it, and it posts by itself once the cooldown ends.
#[tauri::command]
pub async fn faceless_approve(app: AppHandle, channel_id: String, job_id: String) -> Res<Value> {
    blocking(move || {
        here()?;
        let p = load(&root(), &channel_id).context("start the project first")?;
        if !p.pilot.contains(&job_id) && !p.previews.contains(&job_id) {
            bail!("that Short is not part of this channel's pilot");
        }
        if pipeline::load_state(&job_id)?.channel_id != channel_id {
            bail!("that Short belongs to another channel: nothing was uploaded");
        }
        let _pin = settings::pin_channel(&channel_id);
        let _busy = crate::Busy::wait("Upload a pilot Short")?;
        let (s, log) = (Settings::load(), crate::logger(app.clone()));
        let at = p.scheduled.then(|| crate::next_release(&s));
        let privacy = if at.is_some() { "private" } else { "public" };
        crate::upload_one(&s, &crate::UploadItem { id: job_id.clone(), privacy: privacy.into(), publish_at: at }, &log)?;
        let _ = app.emit("jobs-changed", ());
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

/// Fully automatic (the autopilot runs this channel, making VOD Shorts), Manual, or off; plus scheduled publishing.
/// Turning automatic on switches the autopilot on for this channel only, with auto-publish; leaving it switches the
/// channel's autopilot off (an old autopilot is never turned back on by itself).
#[tauri::command]
pub async fn faceless_mode(app: AppHandle, channel_id: String, mode: String, scheduled: bool, confirm_channel_id: String) -> Res<Value> {
    blocking(move || {
        crate::not_automated_here()?;
        here()?;
        linked(&channel_id)?;
        let (was, p) = update(&root(), &channel_id, |p| {
            let was = p.mode.clone();
            set_mode(p, &mode, scheduled, &confirm_channel_id)?;
            Ok(was)
        })?;
        let _pin = settings::pin_channel(&channel_id);
        let mut s = Settings::load();
        if mode == "auto" {
            (s.pilot_on, s.auto_publish) = (Some(true), true);
            s.save()?;
        } else if was == "auto" {
            s.pilot_on = Some(false);
            s.save()?;
        }
        let _ = app.emit("autopilot-changed", ());
        changed(&app, &channel_id);
        let mut v = view(&p);
        if mode == "auto" && !s.autopilot.enabled {
            v["warning"] = "The autopilot is paused for every channel: this channel starts once you resume it on the Autopilot page".into();
        }
        Ok(v)
    }).await
}

/// Pauses one of the channel's other automations, only when you ask (nothing is paused or kept for you).
#[tauri::command]
pub async fn faceless_pause(app: AppHandle, channel_id: String, what: String) -> Res<Value> {
    blocking(move || {
        crate::not_automated_here()?;
        here()?;
        linked(&channel_id)?;
        let _pin = settings::pin_channel(&channel_id);
        let mut s = Settings::load();
        match what.as_str() {
            "autopilot" => s.pilot_on = Some(false),
            "daily" => s.auto.enabled = false,
            "story" => s.story.autorun = false,
            "formula" => crate::formula::set_auto(false)?,
            "todo" => {
                for id in crate::autopilot_todo() {
                    if let Ok(mut st) = pipeline::load_state(&id) {
                        if st.status == "draft" {
                            (st.by_hand, st.error) = (true, "Autopilot idea paused in Channel setup: post it by hand if you want it".into());
                            let _ = pipeline::save_state(&id, &st);
                        } else if st.status == "queued" {
                            (st.status, st.error) = ("failed".into(), "Autopilot idea paused in Channel setup".into());
                            let _ = pipeline::save_state(&id, &st);
                        }
                    }
                }
                let mut pl = auto::pilot();
                pl["todo"] = json!([]);
                auto::save_pilot(&pl);
            }
            _ => bail!("unknown automation"),
        }
        if what != "formula" && what != "todo" {
            s.save()?;
        }
        if what == "autopilot" {
            let _ = update(&root(), &channel_id, |p| {
                if p.mode == "auto" {
                    p.mode = "manual".into();
                }
                Ok(())
            });
        }
        let _ = app.emit("autopilot-changed", ());
        changed(&app, &channel_id);
        Ok(existing(&channel_id))
    }).await
}

/// First-7-day engaged views, retention and subscribers per 1,000 engaged views of the pilot vs the channel's earlier
/// Shorts. Keep, adjust or switch, with reasons; nothing is changed from it.
#[tauri::command]
pub async fn faceless_evaluate(app: AppHandle, channel_id: String) -> Res<Value> {
    blocking(move || {
        here()?;
        let p = load(&root(), &channel_id).context("start the project first")?;
        let _pin = settings::pin_channel(&channel_id);
        let s = Settings::load();
        if !youtube::is_connected() {
            bail!("this channel's YouTube login is missing");
        }
        let day = |t: u64| youtube::to_rfc3339(t)[..10].to_string();
        let week = |vid: &str, from: u64| -> Option<rank::Week> {
            if now() < from + 9 * 86400 {
                return None; // 7 days plus Analytics' 2-day lag
            }
            let r = youtube::video_metrics(&s, vid, &day(from), &day(from + 6 * 86400), "engagedViews,averageViewPercentage,subscribersGained").ok()?;
            Some(rank::Week { engaged: r["engagedViews"].as_f64()?, retention: r["averageViewPercentage"].as_f64().unwrap_or(0.0), subs: r["subscribersGained"].as_f64().unwrap_or(0.0) })
        };
        let pilot: Vec<rank::Week> = p.pilot.iter().filter_map(|j| pipeline::load_state(j).ok()).filter(|st| !st.video_id.is_empty())
            .filter_map(|st| week(&st.video_id, youtube::parse_rfc3339(&st.publish_at).unwrap_or(st.uploaded_at))).collect();
        let pilot_vids: Vec<String> = p.pilot.iter().filter_map(|j| pipeline::load_state(j).ok()).map(|st| st.video_id).collect();
        let baseline: Vec<rank::Week> = youtube::analytics(&s).ok().map(|a| a["list"].as_array().cloned().unwrap_or_default()).unwrap_or_default().iter()
            .filter(|v| v["duration"].as_f64().is_some_and(|d| d > 0.0 && d <= 180.0) && !pilot_vids.iter().any(|x| v["id"] == x.as_str()))
            .filter_map(|v| Some((v["id"].as_str()?.to_string(), youtube::parse_rfc3339(v["published"].as_str()?)?)))
            .filter(|(_, t)| *t < p.pilot_started).take(10).filter_map(|(id, t)| week(&id, t)).collect();
        let mut ev = rank::evaluate(&pilot, &baseline);
        ev["at"] = now().into();
        let (_, p) = update(&root(), &channel_id, |x| {
            x.evaluation = ev;
            Ok(())
        })?;
        changed(&app, &channel_id);
        Ok(view(&p))
    }).await
}

/// New sources for Fully automatic: the watched folder, new long uploads (streams) of your own linked channel, and a
/// daily CC BY search for the chosen genre (100 quota units, skipped when the quota is past half).
fn discover(p: &mut Project, log: &dyn Fn(&str)) {
    let n = scan_watch(p);
    if n > 0 {
        log(&format!("  {n} new file(s) in the watched folder"));
    }
    let t = now();
    if !p.own_channel.is_empty() && t > p.last_own + 6 * 3600 && settings::channels().iter().any(|c| c.id == p.own_channel) {
        p.last_own = t;
        let _pin = settings::pin_channel(&p.own_channel);
        let s = Settings::load();
        if youtube::is_connected() {
            let ids = youtube::recent_uploads(&s, &p.own_channel, 10).unwrap_or_default();
            for v in youtube::video_stats(&s, &ids).unwrap_or_default().into_iter().filter(|v| v["seconds"].as_f64().unwrap_or(0.0) >= 600.0) {
                let url = format!("https://www.youtube.com/watch?v={}", v["id"].as_str().unwrap_or(""));
                let src = Source { kind: "url".into(), path_or_url: url, rights: "own".into(), verified: true, title: v["title"].as_str().unwrap_or("").into(),
                    duration: v["seconds"].as_f64().unwrap_or(0.0), from: "own_channel".into(), ..Default::default() };
                let _ = add_source(p, src);
            }
        }
    }
    let genre = p.direction.as_ref().map(|d| d.genre.clone()).unwrap_or_default();
    if !genre.is_empty() && t > p.last_ccby + 86400 && youtube::quota_used() < 0.5 && youtube::is_connected() {
        p.last_ccby = t;
        let s = Settings::load();
        match youtube::search_cc(&s, &genre) {
            Ok(found) => {
                for v in found.into_iter().filter(|v| v["duration"].as_f64().unwrap_or(0.0) >= 600.0 && v["used_secs"].as_f64().unwrap_or(0.0) == 0.0).take(3) {
                    let src = Source { kind: "url".into(), path_or_url: v["url"].as_str().unwrap_or("").into(), rights: "ccby".into(), verified: v["license"] == "CC BY",
                        title: v["title"].as_str().unwrap_or("").into(), genre: genre.clone(), duration: v["duration"].as_f64().unwrap_or(0.0), from: "ccby_search".into(),
                        note: format!("CC BY: credit {}", v["channel"].as_str().unwrap_or("")), ..Default::default() };
                    let _ = add_source(p, src);
                }
            }
            Err(e) => log(&format!("  CC BY search skipped: {e:#}")),
        }
    }
}

/// This channel's faceless project is applied with Fully automatic on (the pinned channel when `id` is None).
pub fn auto_on(id: &str) -> bool {
    load(&root(), id).is_some_and(|p| p.auto_on())
}

/// The autopilot's turn for a Fully automatic channel (pinned by the autopilot): new job ids, or none (nothing good
/// enough is never padded with filler). The autopilot then makes, de-duplicates and schedules them as usual.
pub fn autopilot_turn(s: &Settings, need: usize, log: &dyn Fn(&str), fresh: &dyn Fn(&[String]) -> Vec<String>) -> Result<Vec<String>> {
    let id = settings::active_channel();
    let Some(mut p) = load(&root(), &id) else { return Ok(vec![]) };
    let ids = auto_turn(&mut p, s, &vod_adapter::Vod, need, log, fresh, &discover)?;
    update(&root(), &id, |x| {
        // Only what this turn learned: the project may have been changed from the wizard meanwhile.
        (x.sources, x.reports, x.used, x.last_own, x.last_ccby) = (p.sources, p.reports, p.used, p.last_own, p.last_ccby);
        Ok(())
    })?;
    Ok(ids)
}

#[cfg(test)]
mod tests;
