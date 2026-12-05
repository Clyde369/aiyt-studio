//! The editorial half of the VOD clipper: the whole VOD's transcript (Whisper in overlapping chunks), candidate moments
//! nominated by chat, sound, words, pictures and your markers (merged where they overlap), then per moment the story
//! beats (setup, reveal, reaction), the source in/out on complete lines, the first shot (never a menu, a teaser never
//! showing the punchline) and the editorial score: hook 0-30, clarity 0-25, payoff 0-30, readability 0-15. Everything
//! here is deterministic and local: no AI decides a rank.

use crate::vod::Hud;
use crate::vod_chat::{Marker, Series};
use crate::vod_signals as sig;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A clip aims for this many seconds; longer only when the story needs it (up to LONG).
pub const AIM: (f64, f64) = (20.0, 40.0);
pub const LONG: f64 = 60.0;
/// A transcript line Whisper was less sure of than this is flagged (never rewritten).
pub const LOW_CONF: f64 = 0.5;
/// Seconds between the frames looked at around a moment.
pub const STEP: f64 = 2.0;
/// At most this many picks are offered.
pub const PICKS: usize = 10;

// ---------- the transcript ----------

/// One transcript line, in seconds of the source. `conf`: Whisper's mean token probability (None: captions, or a
/// Whisper that gives none). `low`: flagged for review.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Line {
    pub t0: f64,
    pub t1: f64,
    pub text: String,
    pub conf: Option<f64>,
    pub low: bool,
}

impl Line {
    pub fn new(t0: f64, t1: f64, text: &str, conf: Option<f64>) -> Line {
        Line { t0, t1, text: text.trim().to_string(), conf, low: conf.is_some_and(|c| c < LOW_CONF) }
    }
}

/// Whisper's pieces of a long VOD: CHUNK seconds each, overlapping by OVERLAP.
pub const CHUNK: f64 = 600.0;
pub const OVERLAP: f64 = 15.0;

/// The chunks [a, b] Whisper hears, covering [0, total].
pub fn chunks(total: f64) -> Vec<(f64, f64)> {
    let mut out = vec![];
    let mut a = 0.0;
    while a < total {
        let b = (a + CHUNK).min(total);
        out.push((a, b));
        if b >= total {
            break;
        }
        a = b - OVERLAP;
    }
    out
}

/// whisper-cli's full JSON (-oj -ojf) for audio that starts at `offset` seconds of the source -> lines at source
/// times, each with the mean probability of its text tokens.
pub fn parse_whisper(v: &Value, offset: f64) -> Vec<Line> {
    v["transcription"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let text = s["text"].as_str()?.trim();
            let (a, b) = (s["offsets"]["from"].as_f64()?, s["offsets"]["to"].as_f64()?);
            if text.is_empty() || b < a {
                return None;
            }
            let toks: Vec<&Value> = s["tokens"].as_array().into_iter().flatten().filter(|t| !t["text"].as_str().unwrap_or("").starts_with("[_")).collect();
            let ps: Vec<f64> = toks.iter().filter_map(|t| t["p"].as_f64()).collect();
            let conf = (!ps.is_empty()).then(|| (ps.iter().sum::<f64>() / ps.len() as f64 * 1000.0).round() / 1000.0);
            // Across silence a segment runs on to the next one: its words' own times are tighter (a little air kept).
            let first = toks.first().and_then(|t| t["offsets"]["from"].as_f64()).filter(|x| *x >= a && *x <= b).map(|x| (x - 200.0).max(a)).unwrap_or(a);
            let last = toks.last().and_then(|t| t["offsets"]["to"].as_f64()).filter(|x| *x > first && *x <= b).map(|x| (x + 300.0).min(b)).unwrap_or(b);
            Some(Line::new(offset + first / 1000.0, offset + last / 1000.0, text, conf))
        })
        .collect()
}

/// Overlapping chunks (a, b, lines) -> one transcript: where two chunks overlap, each keeps the lines that start on its
/// side of the overlap's middle, so nothing is heard twice or lost.
pub fn merge_chunks(parts: &[(f64, f64, Vec<Line>)]) -> Vec<Line> {
    let mut out: Vec<Line> = vec![];
    for (k, (a, b, lines)) in parts.iter().enumerate() {
        let lo = if k == 0 { f64::MIN } else { (a + parts[k - 1].1) / 2.0 };
        let hi = parts.get(k + 1).map(|n| (n.0 + b) / 2.0).unwrap_or(f64::MAX);
        out.extend(lines.iter().filter(|l| l.t0 >= lo && l.t0 < hi).cloned());
    }
    out.sort_by(|x, y| x.t0.total_cmp(&y.t0));
    out
}

/// Whisper stretches a line over the silence after it (its token times are spread over the stretch too). A line
/// slower than a plausible pace (words / 2.2 + 1.5 s) ends at the last second its sound is still near the line's
/// loudest (within 12 dB, `rms` per second of the source in dB), or at that pace when the sound can't tell.
pub fn tighten(lines: &mut [Line], rms: &[f64]) {
    for k in 0..lines.len() {
        let l = &lines[k];
        let words = l.text.split_whitespace().count().max(1) as f64;
        let pace = words / 2.2 + 1.5;
        if l.t1 - l.t0 <= pace {
            continue;
        }
        // Whole seconds inside the line only: the next line's first second is the next voice.
        let (a, b) = (l.t0.max(0.0) as usize, ((l.t1 - 0.5).max(0.0) as usize).min(rms.len()));
        let mut v: Vec<f64> = rms.get(a..b).map(|x| x.to_vec()).unwrap_or_default();
        v.sort_by(|x, y| x.total_cmp(y));
        let (floor, top) = (v.get(v.len() / 4).copied().unwrap_or(-90.0), v.last().copied().unwrap_or(-90.0));
        // The voice: well above the background of this stretch (half way up from it) and near the loudest.
        let gate = (top - 12.0).max(floor + (top - floor) / 2.0);
        let last = (top - floor >= 6.0).then(|| (a..b).rev().find(|i| rms[*i] >= gate).map(|i| i as f64 + 1.0)).flatten();
        let end = last.filter(|e| *e > l.t0 + 0.5).unwrap_or(l.t0 + pace).min(l.t1).max(l.t0 + words / 4.0);
        lines[k].t1 = (end * 100.0).round() / 100.0;
    }
}

fn padded(text: &str) -> String {
    let t: String = text.to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == '\'' { c } else { ' ' }).collect();
    format!(" {} ", t.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// A laugh, scream or cheer the transcript marks ("(laughs)", "[Laughter]", "(screams)").
pub fn sound_cue(text: &str) -> bool {
    let t = text.to_lowercase();
    sig::reaction(text) || ["(laugh", "[laugh", "(scream", "[scream", "(cheer", "[cheer", "(gasp", "(yell", "(shout"].iter().any(|w| t.contains(w))
}

/// Words that react to something: "no way", "oh my god", "what", a shouted line, laughter.
pub fn reacts(text: &str) -> f64 {
    let p = padded(text);
    const WORDS: [&str; 20] = ["no way", "oh my god", "oh my gosh", "what the", "are you kidding", "let's go", "lets go", "holy", "insane", "what just happened", "did you see that", "oh no", "nooo", "i can't believe", "bro", "dude", "what happened", "are you serious", "you're joking", "wow"];
    let mut r: f64 = if sound_cue(text) { 1.0 } else { 0.0 };
    if WORDS.iter().any(|w| p.contains(&format!(" {w} "))) {
        r = r.max(0.8);
    }
    if text.contains('!') {
        r = r.max(0.6);
    }
    let shouted = text.split_whitespace().filter(|w| w.chars().filter(|c| c.is_alphabetic()).count() >= 3 && !w.chars().any(|c| c.is_lowercase())).count();
    if shouted >= 2 {
        r = r.max(0.7);
    }
    r
}

/// Words that reveal something quietly: "turns out", "it was you", "the answer is", "so it's a…".
pub fn reveals(text: &str) -> bool {
    let p = padded(text);
    const WORDS: [&str; 16] = ["turns out", "it was you", "it was him", "it was her", "the answer is", "plot twist", "that's why", "the truth is", "i knew it", "so it's", "so it was", "it's a trap", "the secret", "look who", "guess who", "you're the"];
    WORDS.iter().any(|w| p.contains(&format!(" {w} ")))
}

/// Words that set something up: "wait", "watch this", "on three", "here we go", or a question.
pub fn sets_up(text: &str) -> bool {
    let p = padded(text);
    const WORDS: [&str; 14] = ["wait", "watch this", "watch", "hold on", "look at this", "check this out", "here we go", "on three", "you ready", "are you ready", "trust me", "i bet", "let me try", "what's that"];
    WORDS.iter().any(|w| p.contains(&format!(" {w} "))) || sig::question(text)
}

fn spoken(l: &Line) -> bool {
    !crate::tools::is_cue(&l.text) && l.text.split_whitespace().count() >= 1
}

fn content_words(text: &str) -> Vec<String> {
    const SKIP: [&str; 14] = ["that", "this", "with", "what", "your", "have", "just", "like", "it's", "there", "they", "were", "been", "from"];
    padded(text).split_whitespace().filter(|w| w.chars().count() >= 4 && !SKIP.contains(w)).map(String::from).collect()
}

// ---------- nominating moments ----------

/// One reason to look at a second of the VOD. kind: "chat" | "audio" | "transcript" | "visual" | "marker" | "crowd".
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Nom {
    pub t: f64,
    pub kind: String,
    pub strength: f64,
    pub why: String,
}

/// The strongest local peaks of a per-second signal: at least `min`, `gap` seconds apart, at most `k`.
pub fn peaks(v: &[f64], min: f64, gap: f64, k: usize) -> Vec<(usize, f64)> {
    let mut idx: Vec<usize> = (0..v.len()).filter(|i| v[*i] >= min).collect();
    // Equal peaks: the one with more going on around it (±5 s) first, never simply the earliest (a long VOD's second
    // half would never be looked at).
    let near = |i: usize| v[i.saturating_sub(5)..(i + 6).min(v.len())].iter().sum::<f64>();
    idx.sort_by(|a, b| v[*b].total_cmp(&v[*a]).then(near(*b).total_cmp(&near(*a))).then(a.cmp(b)));
    let mut out: Vec<(usize, f64)> = vec![];
    for i in idx {
        if out.len() >= k {
            break;
        }
        if out.iter().all(|(j, _)| (*j as f64 - i as f64).abs() >= gap) {
            out.push((i, v[i]));
        }
    }
    out
}

/// What nominates moments, per second of the VOD (each 0-1, empty when that signal is missing).
#[derive(Default)]
pub struct Signals<'a> {
    pub audio: &'a [f64],
    pub chat: &'a [f64],
    pub words: &'a [f64],
    pub visual: &'a [f64],
    pub crowd: &'a [f64],
    pub markers: &'a [Marker],
}

/// The words per second (0-1): reactions, quiet reveals, setups answered, laughter. Loudness plays no part, so a quiet
/// line can nominate a moment by itself.
pub fn word_signal(lines: &[Line], secs: usize) -> Vec<f64> {
    let mut out = vec![0.0f64; secs];
    for (k, l) in lines.iter().enumerate() {
        let mut v = reacts(&l.text) * 0.8;
        if reveals(&l.text) {
            v = v.max(0.9);
        }
        // A question or setup answered by a reaction within 8 s.
        if sets_up(&l.text) && lines[k + 1..].iter().take_while(|n| n.t0 <= l.t1 + 8.0).any(|n| reacts(&n.text) >= 0.6 || reveals(&n.text)) {
            v = v.max(0.7);
        }
        // A burst of reacting lines ("Get the water! Get the water!", "NO NO NO!") is a moment by itself.
        if reacts(&l.text) >= 0.6 && lines[k..].iter().take_while(|n| n.t0 <= l.t0 + 6.0).filter(|n| reacts(&n.text) >= 0.6).count() >= 3 {
            v = v.max(0.85);
        }
        if v > 0.0 {
            let i = (l.t0.max(0.0) as usize).min(secs.saturating_sub(1));
            if i < secs {
                out[i] = out[i].max(v);
            }
        }
    }
    out
}

/// Scene changes -> visual change per second (0-1): a new shot after a still stretch counts most (a reveal), a burst of
/// cuts counts some.
pub fn visual_signal(scenes: &[f64], secs: usize) -> Vec<f64> {
    let mut out = vec![0.0f64; secs];
    for (k, t) in scenes.iter().enumerate() {
        let i = *t as usize;
        if i >= secs {
            continue;
        }
        let still = k == 0 || t - scenes[k - 1] >= 12.0;
        let burst = scenes.iter().filter(|x| (*x - t).abs() <= 3.0).count();
        out[i] = out[i].max(if still { 0.8 } else if burst >= 3 { 0.6 } else { 0.3 });
    }
    out
}

/// Every nomination: each signal's strongest peaks (a long VOD gets more), and every marker.
pub fn nominate(s: &Signals, total: f64) -> Vec<Nom> {
    let k = (8.0 + total / 120.0).min(100.0) as usize;
    let mut out = vec![];
    let mut add = |v: &[f64], kind: &str, min: f64, why: &dyn Fn(f64) -> String| {
        for (i, x) in peaks(v, min, 30.0, k) {
            out.push(Nom { t: i as f64, kind: kind.into(), strength: x.min(1.0), why: why(x) });
        }
    };
    add(s.audio, "audio", 0.5, &|_| "the sound jumps above its usual level".into());
    add(s.chat, "chat", 0.5, &|_| "chat spikes above its usual rate".into());
    add(s.words, "transcript", 0.5, &|_| "the words react or reveal".into());
    add(s.visual, "visual", 0.6, &|_| "the picture changes".into());
    add(s.crowd, "crowd", 0.5, &|_| "viewers point here".into());
    for m in s.markers.iter().filter(|m| m.t >= 0.0 && m.t <= total) {
        out.push(Nom { t: m.t, kind: "marker".into(), strength: 1.0, why: if m.label.is_empty() { "your marker".into() } else { format!("your marker \"{}\"", m.label) } });
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out
}

/// A shortlisted stretch of the VOD and what nominated it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Cluster {
    pub from: f64,
    pub to: f64,
    pub peak: f64,
    pub score: f64,
    pub noms: Vec<Nom>,
}

impl Cluster {
    pub fn kinds(&self) -> Vec<String> {
        let mut k: Vec<String> = vec![];
        for n in &self.noms {
            if !k.contains(&n.kind) {
                k.push(n.kind.clone());
            }
        }
        k
    }
}

/// Nominations within 20 s of each other are one moment; moments whose stretches overlap merge. Each stretch keeps
/// 25 s before its first nomination (room for the setup) and 25 s after its last (a reaction that goes on), at most
/// 110 s.
pub fn merge(noms: &[Nom], total: f64) -> Vec<Cluster> {
    let mut groups: Vec<Vec<Nom>> = vec![];
    for n in noms {
        match groups.last_mut() {
            Some(g) if n.t - g.last().map(|x| x.t).unwrap_or(f64::MIN) <= 20.0 && n.t - g[0].t <= 60.0 => g.push(n.clone()),
            _ => groups.push(vec![n.clone()]),
        }
    }
    let mut out: Vec<Cluster> = vec![];
    for g in groups {
        let (first, last) = (g[0].t, g.last().map(|x| x.t).unwrap_or(g[0].t));
        let from = (first - 25.0).max(0.0);
        let to = (last + 25.0).min(total).max(from + 1.0).min(from + 110.0);
        let c = Cluster { from, to, peak: 0.0, score: 0.0, noms: g };
        match out.last_mut() {
            Some(p) if c.from < p.to && c.to - p.from <= 120.0 => {
                p.to = p.to.max(c.to);
                p.noms.extend(c.noms);
            }
            _ => out.push(c),
        }
    }
    for c in &mut out {
        let kinds = c.kinds();
        // Corroboration counts: each kind's strongest nomination, plus a little for every extra one.
        c.score = kinds.iter().map(|k| c.noms.iter().filter(|n| &n.kind == k).map(|n| n.strength).fold(0.0, f64::max)).sum::<f64>() + 0.05 * c.noms.len() as f64;
        c.peak = c.noms.iter().max_by(|a, b| a.strength.total_cmp(&b.strength)).map(|n| n.t).unwrap_or(c.from);
    }
    out
}

/// Chat only adds: a chat nomination inside a moment already found corroborates it (the moment's stretch does not
/// move), and chat nominations elsewhere become up to `extra` moments of their own. Moments found without chat are
/// never shifted or dropped by it.
pub fn add_chat(mut base: Vec<Cluster>, chat: &[Nom], total: f64, extra: usize) -> Vec<Cluster> {
    let mut rest = vec![];
    for n in chat {
        match base.iter_mut().find(|c| n.t >= c.from && n.t <= c.to) {
            Some(c) => c.noms.push(n.clone()),
            None => rest.push(n.clone()),
        }
    }
    // Their stretches may touch a moment already found; that one stays as it is (a repeat is caught later).
    let mut own: Vec<Cluster> = merge(&rest, total);
    own.sort_by(|a, b| b.score.total_cmp(&a.score));
    own.truncate(extra);
    base.extend(own);
    base.sort_by(|a, b| a.from.total_cmp(&b.from));
    base
}

/// The `n` moments looked at closely: the best by score, but the strongest few of every kind are kept (a quiet line
/// or a still shot changing is never crowded out by loud ones), and every marker. Returned in time order.
pub fn shortlist(clusters: &[Cluster], n: usize) -> Vec<Cluster> {
    let mut keep: Vec<usize> = vec![];
    for (i, c) in clusters.iter().enumerate() {
        if c.noms.iter().any(|x| x.kind == "marker") {
            keep.push(i);
        }
    }
    for kind in ["transcript", "visual", "chat", "audio", "crowd"] {
        let mut of: Vec<usize> = (0..clusters.len()).filter(|i| clusters[*i].noms.iter().any(|x| x.kind == kind)).collect();
        of.sort_by(|a, b| {
            let s = |i: usize| clusters[i].noms.iter().filter(|x| x.kind == kind).map(|x| x.strength).fold(0.0, f64::max);
            s(*b).total_cmp(&s(*a))
        });
        keep.extend(of.into_iter().filter(|i| !keep.contains(i)).take(4).collect::<Vec<_>>());
    }
    let mut rest: Vec<usize> = (0..clusters.len()).filter(|i| !keep.contains(i)).collect();
    rest.sort_by(|a, b| clusters[*b].score.total_cmp(&clusters[*a].score));
    keep.truncate(n);
    let room = n.saturating_sub(keep.len());
    keep.extend(rest.into_iter().take(room));
    keep.sort_by(|a, b| clusters[*a].from.total_cmp(&clusters[*b].from));
    keep.into_iter().map(|i| clusters[i].clone()).collect()
}

// ---------- one moment, looked at closely ----------

/// One frame around a moment: how much it changed from the frame before (feature print distance), a menu/phone/pause
/// screen, the faces outside the facecam, and the facecam's face being there.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Frame {
    pub t: f64,
    pub change: Option<f64>,
    pub menu: bool,
    pub faces: usize,
    pub cam: bool,
}

/// The sound of one second: loudness against its local level (0-4), laughter-like (0-1), quiet-then-burst (0-1).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Aud {
    pub spike: f64,
    pub laugh: f64,
    pub burst: f64,
}

impl Aud {
    /// How much this second sounds like a reaction (0-1).
    pub fn react(&self) -> f64 {
        ((self.spike - 1.0) / 2.0).clamp(0.0, 1.0).max(self.laugh).max(self.burst)
    }
}

/// Everything the editorial look needs for one shortlisted stretch (saved, so a new chat offset re-scores without
/// looking again).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Moment {
    pub from: f64,
    pub to: f64,
    pub peak: f64,
    pub lines: Vec<Line>,
    /// Per second from `from`.
    pub audio: Vec<Aud>,
    pub frames: Vec<Frame>,
    pub hud: Vec<Hud>,
    pub scenes: Vec<f64>,
    /// Where text sits on screen (0-1 boxes).
    pub boxes: Vec<[f64; 4]>,
    pub ocr_conf: Option<f64>,
    pub noms: Vec<Nom>,
    pub markers: Vec<Marker>,
    /// The crowd's say (YouTube's Most replayed, comments), 0-1, and how it was put.
    pub crowd: f64,
    pub crowd_why: Vec<String>,
}

/// What the whole VOD had: chat (with its offset), the facecam, and which signals exist at all.
#[derive(Default)]
pub struct Ctx<'a> {
    pub chat: Option<&'a Series>,
    pub facecam: Option<[f64; 4]>,
    pub transcript: bool,
    pub vision: bool,
    pub audio: bool,
}

/// The VOD-wide context saved with an analysis, so a pick can be re-scored later (a new range, a new chat offset).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct SavedCtx {
    pub chat: Option<Series>,
    pub facecam: Option<[f64; 4]>,
    pub transcript: bool,
    pub vision: bool,
    pub audio: bool,
}

impl SavedCtx {
    pub fn ctx(&self) -> Ctx<'_> {
        Ctx { chat: self.chat.as_ref(), facecam: self.facecam, transcript: self.transcript, vision: self.vision, audio: self.audio }
    }
}

/// The story beats, in seconds of the source.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Beats {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reveal: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reaction: Option<f64>,
}

/// The short's opening: `at` (source seconds) for `len` seconds. kind: "action" (it opens in order, on the action at
/// the in point) | "teaser" (a glimpse from later, then the story from the in point) | "reaction" (the reaction first).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct FirstShot {
    pub at: f64,
    pub len: f64,
    pub kind: String,
    pub reason: String,
}

/// The editorial score (not a prediction of views).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Score {
    pub hook: u8,
    pub clarity: u8,
    pub payoff: u8,
    pub readability: u8,
    pub total: u8,
}

/// Chat around a pick (with the offset already applied).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatSig {
    pub present: bool,
    pub count10s: usize,
    pub baseline: f64,
    pub unique_chatters: Option<usize>,
    pub offset_used: f64,
    pub note: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioSig {
    pub present: bool,
    pub at: f64,
    /// Loudness against the stream's local level (0-4).
    pub spike: f64,
    pub laugh: f64,
    pub burst: f64,
    pub note: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct VisualSig {
    pub present: bool,
    /// The largest picture change around the reveal (feature print distance).
    pub change: f64,
    pub hud: Vec<String>,
    pub menu: bool,
    pub facecam: bool,
    pub note: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct TranscriptSig {
    pub present: bool,
    pub lines: usize,
    pub conf: Option<f64>,
    pub low_lines: usize,
    pub cues: Vec<String>,
    pub note: String,
}

/// Each signal on its own; None when that signal is missing for this VOD.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct PickSignals {
    pub chat: Option<ChatSig>,
    pub audio: Option<AudioSig>,
    pub visual: Option<VisualSig>,
    pub transcript: Option<TranscriptSig>,
}

/// The editorial look at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edit {
    pub source_in: f64,
    pub source_out: f64,
    pub beats: Beats,
    /// The punchline line (the reveal said aloud), if there is one.
    pub punch: Option<(f64, f64)>,
    pub first: FirstShot,
    pub score: Score,
    pub signals: PickSignals,
    pub missing: Vec<String>,
    pub confidence: String,
    pub reasons: Vec<String>,
    pub evidence: Vec<String>,
    pub flags: Vec<String>,
    pub lines: Vec<Line>,
    pub layouts: Vec<String>,
    pub layout: String,
    pub spots: Vec<f64>,
}

fn hms(t: f64) -> String {
    crate::vod::hms(t)
}

fn quote(text: &str, n: usize) -> String {
    let w: Vec<&str> = text.split_whitespace().collect();
    let s = w.iter().take(n).copied().collect::<Vec<_>>().join(" ");
    if w.len() > n { format!("{s}…") } else { s }
}

fn lands(kind: &str) -> bool {
    matches!(kind, "success" | "fail" | "kill")
}

impl Moment {
    fn aud(&self, t: f64) -> Aud {
        let i = (t - self.from).floor();
        if i < 0.0 {
            return Aud::default();
        }
        self.audio.get(i as usize).copied().unwrap_or_default()
    }

    /// The strongest reaction sound in [a, b]: (time, value).
    fn loudest(&self, a: f64, b: f64) -> (f64, f64) {
        let mut best = (a, 0.0);
        let mut t = a.floor();
        while t <= b {
            let r = self.aud(t).react();
            if r > best.1 {
                best = (t, r);
            }
            t += 1.0;
        }
        best
    }

    /// Menu, phone or pause screens: the stretches [a, b] they fill (half a frame step either side of each seen).
    fn menus(&self) -> Vec<(f64, f64)> {
        let mut out: Vec<(f64, f64)> = vec![];
        let ts = self.frames.iter().filter(|f| f.menu).map(|f| f.t).chain(self.hud.iter().filter(|h| h.kind == "menu").map(|h| h.t));
        let mut ts: Vec<f64> = ts.collect();
        ts.sort_by(|a, b| a.total_cmp(b));
        for t in ts {
            let (a, b) = (t - STEP / 2.0, t + STEP / 2.0);
            match out.last_mut() {
                Some(p) if a <= p.1 + 0.01 => p.1 = p.1.max(b),
                _ => out.push((a, b)),
            }
        }
        // Where a shot change was measured between the last menu frame and the next frame, the menu ends there
        // (and starts at one measured before its first frame).
        for (a, b) in out.iter_mut() {
            let (first, last) = (*a + STEP / 2.0, *b - STEP / 2.0);
            if let Some(c) = self.scenes.iter().copied().filter(|c| *c > last && *c <= last + STEP).reduce(f64::min) {
                *b = c;
            }
            if let Some(c) = self.scenes.iter().copied().filter(|c| *c < first && *c >= first - STEP).reduce(f64::max) {
                *a = c;
            }
        }
        out
    }

    fn frame_at(&self, t: f64) -> Option<&Frame> {
        self.frames.iter().filter(|f| f.t >= t - 0.01).min_by(|a, b| a.t.total_cmp(&b.t)).filter(|f| f.t - t <= STEP + 0.01)
    }
}

fn in_menu(menus: &[(f64, f64)], t: f64) -> bool {
    menus.iter().any(|(a, b)| t >= *a - 0.01 && t < *b - 0.01)
}

/// Line starts that begin a sentence (after punctuation or a pause of 0.6 s or more) and line ends that end one.
fn edges(lines: &[Line]) -> (Vec<f64>, Vec<f64>) {
    let segs: Vec<(f64, f64, String)> = lines.iter().map(|l| (l.t0, l.t1, l.text.clone())).collect();
    sig::sentence_edges(&segs)
}

/// Is `t` inside a spoken line (more than 0.25 s from both its edges)?
fn cuts_line(lines: &[Line], t: f64) -> bool {
    lines.iter().filter(|l| spoken(l)).any(|l| l.t0 < t - 0.25 && l.t1 > t + 0.25)
}

/// The reaction strength at second `t`: the sound, a reacting line starting there, a HUD result. Chat plays no part:
/// it only corroborates (adds to the score), it never moves a beat or the cut.
fn reaction_at(m: &Moment, _ctx: &Ctx, t: f64) -> f64 {
    let a = m.aud(t).react();
    let said = m.lines.iter().filter(|l| l.t0 >= t - 0.5 && l.t0 < t + 1.0).map(|l| reacts(&l.text)).fold(0.0, f64::max);
    let hud = if m.hud.iter().any(|h| lands(&h.kind) && (h.t - t).abs() <= 1.0) { 0.6 } else { 0.0 };
    (0.6 * a + 0.45 * said + hud).min(1.0)
}

/// The strongest reaction in [a, b]: (time, strength).
fn best_reaction(m: &Moment, ctx: &Ctx, a: f64, b: f64) -> Option<(f64, f64)> {
    let mut best: Option<(f64, f64)> = None;
    let mut t = a.max(m.from).floor();
    while t <= b.min(m.to) {
        let r = reaction_at(m, ctx, t);
        if r >= 0.3 && best.is_none_or(|x| r > x.1 + 0.02) {
            best = Some((t, r));
        }
        t += 1.0;
    }
    best
}

/// A reveal: when, how strong (0-1), the line that says it (if said), and how it was found.
#[derive(Clone, Debug)]
struct Reveal {
    t: f64,
    strength: f64,
    line: Option<usize>,
    how: String,
}

/// Every reveal candidate: HUD results, lines followed by a reaction or saying a reveal, a new shot after a still one.
fn reveals_in(m: &Moment, ctx: &Ctx) -> Vec<Reveal> {
    let mut out = vec![];
    for h in m.hud.iter().filter(|h| lands(&h.kind)) {
        out.push(Reveal { t: h.t, strength: 1.0, line: None, how: format!("\"{}\" on screen", h.text) });
    }
    for (k, l) in m.lines.iter().enumerate() {
        if !spoken(l) || l.text.split_whitespace().count() < 2 || reacts(&l.text) >= 0.8 {
            continue;
        }
        let after = best_reaction(m, ctx, l.t1 - 0.5, l.t1 + 4.0).map(|x| x.1).unwrap_or(0.0);
        let quiet = if reveals(&l.text) { 0.75 } else { 0.0 };
        let s = (0.45 + 0.55 * after).max(quiet) * if after < 0.3 && quiet == 0.0 { 0.0 } else { 1.0 };
        if s > 0.0 {
            out.push(Reveal { t: l.t0, strength: s.min(1.0), line: Some(k), how: format!("\"{}\"", quote(&l.text, 10)) });
        }
    }
    for w in m.frames.windows(3) {
        let (a, b, c) = (w[0].change.unwrap_or(1.0), w[1].change.unwrap_or(1.0), w[2].change.unwrap_or(0.0));
        if c >= 0.55 && a < 0.4 && b < 0.4 && !w[2].menu {
            out.push(Reveal { t: w[2].t - STEP / 2.0, strength: 0.5, line: None, how: "a new shot after a still one".into() });
        }
    }
    out
}

/// The editorial look at one moment: beats, in/out, first shot, score, signals, confidence and reasons.
pub fn edit(m: &Moment, ctx: &Ctx) -> Edit {
    edit_at(m, ctx, None)
}

/// The same look for a range you set yourself (`range` = in/out, source seconds): scored afresh, with a warning when
/// it cuts off the setup or leaves the payoff out.
pub fn edit_at(m: &Moment, ctx: &Ctx, range: Option<(f64, f64)>) -> Edit {
    let menus = m.menus();
    let mut e = Edit { layouts: vec!["gameplay".into()], layout: "gameplay".into(), ..Default::default() };

    // ----- beats -----
    let found = reveals_in(m, ctx);
    let pick = found
        .iter()
        .map(|r| {
            let end = r.line.map(|k| m.lines[k].t1).unwrap_or(r.t);
            let react = best_reaction(m, ctx, end - 0.5, end + 6.0);
            (r, react, r.strength + 0.6 * react.map(|x| x.1).unwrap_or(0.0))
        })
        .filter(|(r, _, _)| !in_menu(&menus, r.t) && r.t >= m.from + 3.0)
        // What nominated the moment is what it is about: a reveal near a nomination counts more.
        .map(|(r, react, sc)| (r, react, sc + if m.noms.iter().any(|n| (n.t - r.t).abs() <= 10.0) { 0.4 } else { 0.0 }))
        .max_by(|a, b| a.2.total_cmp(&b.2).then(a.0.t.total_cmp(&b.0.t)));
    let (reveal, reaction) = match pick {
        Some((r, react, _)) => (Some(r.clone()), react),
        None => {
            // No reveal found: the strongest reaction, and the line that ends just before it.
            let react = best_reaction(m, ctx, m.from, m.to);
            let r = react.and_then(|(t, _)| {
                m.lines.iter().enumerate().filter(|(_, l)| spoken(l) && l.t1 <= t + 0.5 && l.t1 >= t - 4.0 && reacts(&l.text) < 0.8).last().map(|(k, l)| Reveal { t: l.t0, strength: 0.4, line: Some(k), how: format!("\"{}\"", quote(&l.text, 10)) })
            });
            (r, react)
        }
    };
    let punch_line = reveal.as_ref().and_then(|r| r.line).map(|k| &m.lines[k]);
    e.punch = punch_line.map(|l| (l.t0, l.t1));
    let reveal_t = reveal.as_ref().map(|r| r.t);
    let reveal_end = punch_line.map(|l| l.t1).or(reveal_t);
    e.beats.reveal = reveal_t;
    e.beats.reaction = reaction.map(|x| x.0);
    let anchor = reveal_t.or(reaction.map(|x| x.0)).unwrap_or(m.peak.clamp(m.from, m.to));

    // ----- in point: the setup, on a whole line, never on a menu -----
    let (starts, ends) = edges(&m.lines);
    let ok_start = |t: f64| t >= m.from - 0.01 && !in_menu(&menus, t) && !cuts_line(&m.lines, t);
    let after_menu = |t: f64| menus.iter().filter(|(a, b)| t >= *a - 0.01 && t < *b).map(|x| x.1).fold(t, f64::max);
    // A line whose first word or so falls in a menu's last 0.6 s opens where the menu ends (the picture leads).
    let open_at = |t: f64| -> Option<f64> {
        if ok_start(t) {
            return Some(t);
        }
        let past = after_menu(t);
        (in_menu(&menus, t) && past - t <= 0.6).then_some(past)
    };
    let setup_cue = m.lines.iter().filter(|l| spoken(l) && l.t0 >= anchor - 25.0 && l.t0 <= anchor - 3.0 && sets_up(&l.text)).filter_map(|l| open_at(l.t0)).reduce(f64::min);
    // The thread of speech leading into the reveal: back through lines with pauses under 2.5 s, up to 25 s.
    let thread = {
        let before: Vec<&Line> = m.lines.iter().filter(|l| spoken(l) && l.t0 < anchor && l.t0 >= anchor - 25.0).collect();
        let mut t = None;
        for l in before.iter().rev() {
            match t {
                None => t = Some(l.t0),
                Some(x) if x - l.t1 <= 2.5 => t = Some(l.t0),
                _ => break,
            }
        }
        t
    };
    let scene_setup = m.scenes.iter().copied().filter(|s| *s >= anchor - 20.0 && *s <= anchor - 5.0 && ok_start(*s)).reduce(f64::min);
    let mut setup = setup_cue.or(thread.filter(|t| anchor - t >= 3.0)).or(scene_setup);
    // A setup line on a menu screen: it opens where the menu ends when it began just before that (its first word or
    // so is said over the menu's last moment), else the first sentence start after the menu.
    if let Some(s) = setup {
        if in_menu(&menus, s) {
            let past = after_menu(s);
            setup = starts.iter().copied().filter(|t| *t >= s && *t <= anchor - 2.0).filter_map(open_at).filter(|t| *t >= past - 0.01).reduce(f64::min).or_else(|| (past < anchor - 3.0).then_some(past));
        }
    }
    e.beats.setup = setup;
    let mut sin = setup.unwrap_or_else(|| {
        let t = after_menu((anchor - 12.0).max(m.from));
        starts.iter().copied().filter(|s| *s >= t && *s <= anchor && ok_start(*s)).reduce(f64::min).unwrap_or(t)
    });

    // ----- out point: after the reaction, on a whole line -----
    let mut sout = match (reaction, reveal_end) {
        (Some((rt, _)), _) => {
            // The reacting lines that follow on (gaps under 1.5 s, within 6 s), then a short breath.
            let mut end = rt + 2.0;
            for l in m.lines.iter().filter(|l| spoken(l) && l.t0 >= rt - 1.0 && l.t0 <= rt + 6.0) {
                if l.t0 <= end + 1.5 {
                    end = end.max(l.t1);
                }
            }
            end + 0.5
        }
        (None, Some(t)) => t + 2.5,
        (None, None) => anchor + 3.0,
    }
    .min(m.to);
    if let Some(l) = m.lines.iter().find(|l| spoken(l) && l.t0 < sout - 0.25 && l.t1 > sout + 0.25) {
        sout = if l.t1 - sout <= 6.0 && l.t1 <= m.to { l.t1 + 0.2 } else { l.t0 - 0.1 };
    }
    if in_menu(&menus, sout) {
        sout = menus.iter().find(|(a, b)| sout >= *a && sout < *b).map(|x| x.0).unwrap_or(sout);
    }
    // A reaction still going on (loud, or more reacting lines right after) carries the end on, up to 12 s.
    let base_out = sout;
    while sout - base_out < 12.0 && sout < m.to - 0.5 && sout - sin < LONG - 1.0 && !in_menu(&menus, sout + 1.0) {
        if let Some(l) = m.lines.iter().find(|l| spoken(l) && l.t0 >= sout - 0.3 && l.t0 <= sout + 1.0 && reacts(&l.text) >= 0.6) {
            sout = (l.t1 + 0.2).min(m.to);
        } else if m.aud(sout).react() >= 0.4 || m.aud(sout + 1.0).react() >= 0.4 {
            sout = (sout + 1.0).min(m.to);
            if let Some(l) = m.lines.iter().find(|l| spoken(l) && l.t0 < sout - 0.25 && l.t1 > sout + 0.25) {
                sout = (l.t1 + 0.2).min(m.to);
            }
        } else {
            break;
        }
    }

    // ----- never a menu inside the clip: the in point moves past one before the story, the out point stops before one
    // after it -----
    let starts_ok: Vec<f64> = starts.iter().copied().filter(|t| ok_start(*t)).collect();
    let clear = |sin: &mut f64, sout: &mut f64| {
        for (a, b) in menus.iter().copied() {
            if a < *sout - 0.05 && b > *sin + 0.05 {
                if b <= anchor + 0.5 {
                    *sin = starts_ok.iter().copied().filter(|t| *t >= b - 0.01 && *t < *sout).reduce(f64::min).unwrap_or(b);
                } else {
                    *sout = ends.iter().copied().filter(|t| *t <= a + 0.01 && *t > *sin).reduce(f64::max).map(|t| t + 0.2).unwrap_or(a).min(a);
                }
            }
        }
    };
    clear(&mut sin, &mut sout);

    // ----- length: aim for 20-40 s; longer only when the story needs it -----
    while sout - sin < AIM.0 {
        // Earlier whole sentences first (more setup), then later ones (more reaction).
        let earlier = starts_ok.iter().copied().filter(|t| *t < sin - 0.05 && sout - t <= AIM.1 && !menus.iter().any(|(a, b)| *a < sin && *b > *t)).reduce(f64::max);
        if let Some(t) = earlier {
            sin = t;
            continue;
        }
        let later = ends.iter().copied().filter(|t| *t > sout + 0.05 && *t <= m.to && t - sin <= AIM.1 && !menus.iter().any(|(a, b)| *a < *t && *b > sout)).reduce(f64::min);
        match later {
            Some(t) => sout = t + 0.2,
            None => break,
        }
    }
    if sout - sin > AIM.1 {
        let latest = anchor - 4.0;
        if let Some(t) = starts_ok.iter().copied().filter(|t| *t > sin && *t <= latest && sout - t >= AIM.0).find(|t| sout - t <= AIM.1) {
            sin = t;
        }
    }
    if sout - sin > LONG {
        sin = starts_ok.iter().copied().filter(|t| sout - t <= LONG && *t <= anchor).reduce(f64::min).unwrap_or(sout - LONG);
    }
    // The story earns its length: the punchline line (and the reaction to it) stay in, up to 60 s.
    let need = punch_line.map(|l| l.t1).or(reveal_t).map(|t| t.max(reaction.map(|x| x.0 + 0.5).unwrap_or(t)));
    if let Some(ne) = need {
        if sout < ne + 0.2 && ne + 0.2 <= m.to {
            sout = ne + 0.2;
            if let Some(l) = m.lines.iter().find(|l| spoken(l) && l.t0 < sout - 0.25 && l.t1 > sout + 0.25 && l.t1 <= m.to) {
                sout = l.t1 + 0.2;
            }
        }
        if sout - sin > LONG {
            if let Some(t) = starts_ok.iter().copied().filter(|t| sout - t <= LONG && *t <= reveal_t.unwrap_or(anchor) - 1.0).reduce(f64::min) {
                sin = t;
            }
        }
    }
    clear(&mut sin, &mut sout);
    if let Some((a, b)) = range {
        (sin, sout) = (a, b.max(a + 1.0));
    }
    let len = sout - sin;
    if len > AIM.1 + 0.5 {
        e.flags.push(format!("{len:.0} s: longer than 40 s because the setup and payoff need it"));
    } else if len < AIM.0 - 0.5 {
        e.flags.push(format!("{len:.0} s: shorter than 20 s, there is no more story around it"));
    }
    let r1 = |v: f64| (v * 10.0).round() / 10.0;
    (e.source_in, e.source_out) = (r1(sin), r1(sout));
    if e.source_out <= e.source_in {
        e.source_out = e.source_in + 1.0;
    }
    let (sin, sout) = (e.source_in, e.source_out);
    e.lines = m.lines.iter().filter(|l| l.t1 > sin && l.t0 < sout).cloned().collect();
    // Only what is inside the clip counts from here on: a payoff outside it is no payoff of this clip (and no reason).
    let had_reveal = reveal.as_ref().map(|r| (r.t, r.how.clone()));
    let reveal = reveal.filter(|r| r.t >= sin - 0.3 && r.line.map(|k| m.lines[k].t1).unwrap_or(r.t) <= sout + 0.3);
    let reaction = reaction.filter(|(t, _)| *t >= sin - 0.3 && *t <= sout);
    let setup = setup.filter(|t| *t >= sin - 0.6 && *t < sout);
    let setup_cue = setup_cue.filter(|t| *t >= sin - 0.6 && *t < sout);
    let punch_line = reveal.as_ref().and_then(|r| r.line).map(|k| &m.lines[k]);
    let reveal_t = reveal.as_ref().map(|r| r.t);
    let reveal_end = punch_line.map(|l| l.t1).or(reveal_t);
    e.beats = Beats { setup, reveal: reveal_t, reaction: reaction.map(|x| x.0) };
    let lost_payoff = match (&had_reveal, &reveal) {
        (Some((t, how)), None) => {
            e.flags.push(format!("the payoff at {} ({}) is outside the clip", hms(*t), quote(how, 8)));
            true
        }
        _ => false,
    };
    if range.is_some() {
        if let Some(s) = e.beats.setup.or(setup_cue).or(m.lines.iter().find(|l| spoken(l) && sets_up(&l.text) && l.t0 < sin - 0.6 && l.t0 >= sin - 20.0).map(|l| l.t0)) {
            if s < sin - 0.6 {
                e.flags.push(format!("the setup at {} is cut off", hms(s)));
            }
        }
    }

    // ----- the first shot -----
    let action_at = |t: f64| -> (bool, String) {
        let f = m.frame_at(t);
        let changed = f.and_then(|f| f.change).is_some_and(|c| c >= 0.35) || m.scenes.iter().any(|s| (s - t).abs() <= 1.0);
        let moving = m.frames.iter().filter(|f| f.t >= t && f.t <= t + 4.0).filter_map(|f| f.change).any(|c| c >= 0.3);
        let loud = (0..3).any(|k| m.aud(t + k as f64).spike >= 1.0);
        let words = |a: &str| format!("{a} at {}", hms(t));
        match (changed, moving, loud) {
            (true, _, _) => (true, words("a new shot")),
            (_, true, _) => (true, words("movement")),
            (_, _, true) => (true, words("the sound picking up")),
            _ => (false, words("a still picture")),
        }
    };
    let speech_opens = m.lines.iter().any(|l| spoken(l) && l.t0 >= sin - 0.6 && l.t0 <= sin + 2.0);
    let menu_open = m.frame_at(sin).is_some_and(|f| f.menu) || in_menu(&menus, sin + 0.5);
    let (action, what) = action_at(sin);
    let hook_of = |action: bool, speech: bool, menu: bool, loud: bool| -> f64 {
        if menu {
            return 3.0;
        }
        let pic = if !ctx.vision { 6.0 } else if action { 12.0 } else { 3.0 };
        pic + if speech { 9.0 } else { 0.0 } + if loud { 4.0 } else { 0.0 } + 5.0
    };
    let loud_open = (0..2).any(|k| m.aud(sin + k as f64).react() >= 0.4);
    let mut hook = hook_of(action, speech_opens, menu_open, loud_open);
    let skipped_menu = menus.iter().any(|(a, b)| *b <= sin + 0.05 && *b >= sin - 12.0 && *a < sin);
    e.first = FirstShot {
        at: sin,
        len: 2.0f64.min(sout - sin),
        kind: "action".into(),
        reason: format!("Opens in order on {what}{}", if skipped_menu { ", after the menu screen before it" } else { "" }),
    };
    // A truthful teaser: a few seconds from later in the clip that never show or say the punchline.
    let spoils = |a: f64, b: f64| -> bool {
        let words = punch_line.map(|l| content_words(&l.text)).unwrap_or_default();
        let overlaps = e.punch.is_some_and(|(p0, p1)| a < p1 + 0.2 && b > p0 - 0.2);
        let repeats = m.lines.iter().filter(|l| l.t1 > a && l.t0 < b).any(|l| content_words(&l.text).iter().any(|w| words.contains(w)));
        let shows = m.hud.iter().any(|h| lands(&h.kind) && h.t >= a - 1.0 && h.t <= b + 1.0);
        overlaps || repeats || shows
    };
    if hook < 18.0 {
        let mut options: Vec<(f64, String, f64)> = vec![];
        if let Some((rt, rs)) = reaction {
            options.push((rt, "reaction".into(), rs));
        }
        if let Some(f) = m.frames.iter().filter(|f| f.t > reveal_end.unwrap_or(sin) + 0.5 && f.t < sout - 2.0 && !f.menu).max_by(|a, b| a.change.unwrap_or(0.0).total_cmp(&b.change.unwrap_or(0.0))) {
            options.push((f.t, "teaser".into(), f.change.unwrap_or(0.0)));
        }
        for (at, kind, strength) in options {
            let (a, b) = (at.max(sin), (at.max(sin) + 2.0).min(sout));
            if b - a < 1.0 || spoils(a, b) || in_menu(&menus, a) || in_menu(&menus, b - 0.1) || cuts_line(&m.lines, a) && kind == "teaser" {
                continue;
            }
            let t_hook = 4.0 + 12.0 * strength.min(1.0) + if m.aud(a).react() >= 0.4 { 4.0 } else { 0.0 } + 5.0;
            if t_hook >= hook + 6.0 {
                hook = t_hook;
                e.first = FirstShot {
                    at: r1(a),
                    len: r1(b - a),
                    kind: kind.clone(),
                    reason: format!("Opens on the {} at {} (it does not give away the punchline), then the story from {}", if kind == "reaction" { "reaction" } else { "action" }, hms(a), hms(sin)),
                };
                break;
            }
        }
    }

    // ----- signals, each on its own -----
    let mut chips: Vec<String> = vec![];
    let mut chip = |s: &str| {
        if !chips.iter().any(|x| x == s) {
            chips.push(s.into());
        }
    };
    let window = (reveal_t.unwrap_or(sin) - 2.0, sout + 2.0);
    let chat_sig = ctx.chat.map(|c| {
        let best = c.best_in(window.0.max(sin - 2.0), window.1);
        let (count, base, uniq, lift) = best.map(|(_, b)| (b.count, b.baseline, b.unique, b.lift)).unwrap_or((0, 0.0, None, 0.0));
        let present = lift >= 2.0;
        let note = match (present, best) {
            (true, Some((t, _))) => format!(
                "{count} messages{} in the 10 s from {} against a usual {base:.0} (chat moved back {:.0} s)",
                uniq.map(|u| format!(" from {u} people")).unwrap_or_default(),
                hms(t),
                c.offset
            ),
            _ => format!("no chat spike here (chat moved back {:.0} s)", c.offset),
        };
        ChatSig { present, count10s: count, baseline: base, unique_chatters: uniq, offset_used: c.offset, note }
    });
    let chat_lift = chat_sig.as_ref().filter(|c| c.present).map(|c| ((c.count10s as f64 - c.baseline) / (c.baseline + 2.0).sqrt() / 4.0).min(1.0)).unwrap_or(0.0);
    if chat_lift > 0.0 {
        chip("chat spike");
    }
    let (at, react_snd) = m.loudest(reaction.map(|x| x.0 - 2.0).unwrap_or(sin), reaction.map(|x| x.0 + 3.0).unwrap_or(sout));
    let audio_sig = ctx.audio.then(|| {
        let a = m.aud(at);
        let note = if react_snd >= 0.4 {
            format!("{} at {}", if a.laugh >= 0.5 { "laughter-like sound" } else if a.burst >= 0.5 { "quiet, then a burst" } else { "the sound jumps" }, hms(at))
        } else {
            "no big sound: a quiet moment".into()
        };
        AudioSig { present: react_snd >= 0.4, at, spike: (a.spike * 10.0).round() / 10.0, laugh: (a.laugh * 100.0).round() / 100.0, burst: (a.burst * 100.0).round() / 100.0, note }
    });
    if react_snd >= 0.4 {
        chip("strong reaction");
    }
    let change = m.frames.iter().filter(|f| f.t >= reveal_t.unwrap_or(sin) - 2.0 && f.t <= reveal_t.unwrap_or(sin) + 4.0).filter_map(|f| f.change).fold(0.0, f64::max);
    let hud_in: Vec<&Hud> = m.hud.iter().filter(|h| h.kind != "menu" && h.t >= sin - 0.5 && h.t <= sout).collect();
    let menu_in = m.frames.iter().any(|f| f.menu && f.t > sin + 0.5 && f.t < sout - 0.5);
    let visual_sig = (ctx.vision || !m.frames.is_empty() || !m.scenes.is_empty()).then(|| VisualSig {
        present: change >= 0.5 || hud_in.iter().any(|h| lands(&h.kind)),
        change: (change * 100.0).round() / 100.0,
        hud: hud_in.iter().map(|h| format!("\"{}\" at {}", h.text, hms(h.t))).collect(),
        menu: menu_in,
        facecam: ctx.facecam.is_some(),
        note: match (hud_in.iter().rev().find(|h| lands(&h.kind)), change >= 0.5) {
            (Some(h), _) => format!("\"{}\" on screen at {}", h.text, hms(h.t)),
            (None, true) => "the picture changes at the reveal".into(),
            _ => "no big change on screen".into(),
        },
    });
    if !hud_in.is_empty() {
        chip("HUD confirmed");
    }
    let confs: Vec<f64> = e.lines.iter().filter_map(|l| l.conf).collect();
    let mean_conf = (!confs.is_empty()).then(|| confs.iter().sum::<f64>() / confs.len() as f64);
    let cues: Vec<String> = e.lines.iter().filter(|l| reacts(&l.text) >= 0.6 || reveals(&l.text) || sets_up(&l.text)).map(|l| format!("\"{}\" at {}", quote(&l.text, 8), hms(l.t0))).take(4).collect();
    let words_n: usize = e.lines.iter().filter(|l| spoken(l)).map(|l| l.text.split_whitespace().count()).sum();
    let transcript_sig = ctx.transcript.then(|| TranscriptSig {
        present: words_n > 0,
        lines: e.lines.len(),
        conf: mean_conf.map(|c| (c * 100.0).round() / 100.0),
        low_lines: e.lines.iter().filter(|l| l.low).count(),
        note: if words_n == 0 { "nothing said here".into() } else if cues.is_empty() { format!("{words_n} words, no reaction or reveal words") } else { format!("{words_n} words") },
        cues: cues.clone(),
    });

    // ----- the score -----
    let complete_in = !cuts_line(&m.lines, sin) || m.lines.iter().any(|l| spoken(l) && l.t0 < sin && sin - l.t0 <= 0.6);
    let complete_out = !cuts_line(&m.lines, sout);
    let tconf = match (ctx.transcript, mean_conf) {
        (false, _) => 2.0,
        (true, None) if words_n > 0 => 4.0,
        (true, None) => 2.0,
        (true, Some(c)) if c >= 0.7 => 5.0,
        (true, Some(c)) if c >= LOW_CONF => 3.0,
        _ => 1.0,
    };
    let dur = (sout - sin).max(1.0);
    let cuts = m.scenes.iter().filter(|t| **t >= sin && **t <= sout).count() as f64 / dur * 10.0;
    // A setup counts fully when it is said ("watch this", a question) or when the talk runs into a spoken reveal; a
    // stretch of unrelated talk before a cut is only a little context.
    let setup_pts = match (setup_cue, setup) {
        (Some(_), _) => 7.0,
        (None, Some(s)) if anchor - s >= 4.0 && punch_line.is_some() => 5.0,
        (None, Some(_)) => 2.0,
        _ => 0.0,
    };
    let clarity: f64 = setup_pts
        + if complete_in { 3.0 } else { 0.0 }
        + if complete_out { 3.0 } else { 0.0 }
        + tconf
        + if reveal.is_some() { 4.0 } else { 0.0 }
        + if cuts <= 1.5 { 3.0 } else if cuts <= 3.0 { 1.5 } else { 0.0 };
    let rev_s = reveal.as_ref().map(|r| r.strength).unwrap_or(0.0);
    let react_s = reaction.map(|x| x.1).unwrap_or(0.0);
    let ends_after = reaction.is_some_and(|(t, _)| sout >= t + 0.5 && sout <= t + 9.0) || (reaction.is_none() && reveal_end.is_some_and(|t| sout >= t + 1.0));
    // The picture corroborates the payoff: a game result on screen in the clip ("You Died!", "MISSION PASSED"), else a
    // big picture change at the reveal.
    let shown = if hud_in.iter().any(|h| lands(&h.kind)) { 6.0 } else if change >= 0.5 && reveal.is_some() { 2.0 } else { 0.0 };
    let mut payoff = 10.0 * rev_s + 12.0 * react_s + 5.0 * chat_lift + shown + if ends_after { 3.0 } else { 0.0 };
    // Loud is explained by words that react or reveal, the screen, chat or the crowd; unrelated chatter does not count.
    let explained = punch_line.is_some() || !cues.is_empty() || !hud_in.is_empty() || chat_lift > 0.0 || m.crowd >= 0.5;
    let unexplained = !explained && react_snd >= 0.4;
    if unexplained {
        payoff *= 0.5;
        e.flags.push("loud without context".into());
    }
    payoff += 5.0 * m.crowd;
    let caption_band = |b: &[f64; 4]| b[1] + b[3] > 0.72 && b[1] < 0.9 && b[0] < 0.7 && b[0] + b[2] > 0.3;
    let readability: f64 = (if m.boxes.iter().any(caption_band) { 2.0 } else { 5.0 })
        + match m.ocr_conf {
            Some(c) if c >= 0.6 => 3.0,
            Some(_) => 1.5,
            None => 2.0,
        }
        + if ctx.facecam.is_some() { 3.0 } else { 2.0 }
        + if cuts <= 1.5 { 4.0 } else if cuts <= 3.0 { 2.0 } else { 0.0 };
    if cuts > 3.0 {
        e.flags.push("fast cuts".into());
    }
    let mut score = Score {
        hook: hook.round().clamp(0.0, 30.0) as u8,
        clarity: clarity.round().clamp(0.0, 25.0) as u8,
        payoff: payoff.round().clamp(0.0, 30.0) as u8,
        readability: readability.round().clamp(0.0, 15.0) as u8,
        total: 0,
    };
    if menu_in {
        e.flags.push("menu screen in the clip".into());
        score.hook = score.hook.min(10);
    }
    score.total = score.hook + score.clarity + score.payoff + score.readability;
    // A clip whose payoff does not fit is not offered (fewer clips rather than one that stops before the point).
    if lost_payoff && range.is_none() {
        below_bar(&mut score);
    }
    // Shouting nothing explains is not offered as filler (no words, screen, chat or crowd say what happened).
    if unexplained {
        below_bar(&mut score);
    }
    e.score = score;

    // ----- layouts -----
    if let Some(b) = ctx.facecam {
        e.layouts.push("facecam".into());
        // Split-screen only when the reaction adds something: a reaction heard or seen on the facecam.
        let cam_seen = m.frames.iter().filter(|f| f.t >= sin && f.t <= sout).filter(|f| f.cam).count();
        if react_s >= 0.5 && cam_seen > 0 {
            e.layout = "facecam".into();
        }
        let _ = b;
    }

    // ----- what corroborates it, what is missing, how sure -----
    let mut kinds = 0;
    if chat_lift > 0.0 {
        kinds += 1;
    }
    if react_snd >= 0.4 {
        kinds += 1;
    }
    if words_n > 0 && (punch_line.is_some() || setup_cue.is_some() || !cues.is_empty()) {
        kinds += 1;
    }
    if visual_sig.as_ref().is_some_and(|v| v.present) {
        kinds += 1;
    }
    if m.crowd >= 0.5 {
        kinds += 1;
    }
    let beats_all = setup.is_some() && reveal.is_some() && reaction.is_some();
    e.confidence = if kinds >= 3 && beats_all && score.total >= 65 {
        "high"
    } else if kinds >= 2 && score.total >= 50 || kinds >= 1 && beats_all && score.total >= 60 {
        "medium"
    } else {
        "low"
    }
    .into();
    if chat_sig.is_none() {
        e.missing.push("chat".into());
    }
    if !ctx.transcript {
        e.missing.push("transcript".into());
    }
    if !ctx.audio {
        e.missing.push("audio".into());
    }
    if !ctx.vision {
        e.missing.push("visual".into());
    }
    if ctx.facecam.is_none() {
        e.missing.push("facecam".into());
    }
    e.signals = PickSignals { chat: chat_sig, audio: audio_sig, visual: visual_sig, transcript: transcript_sig };

    // ----- in plain words -----
    if let Some(s) = setup {
        let l = m.lines.iter().find(|l| spoken(l) && l.t0 <= s + 0.05 && l.t0 >= s - 0.6);
        e.reasons.push(match l {
            Some(l) => format!("Setup at {}: \"{}\"", hms(s), quote(&l.text, 10)),
            None => format!("Setup at {}: a new shot", hms(s)),
        });
    }
    if let Some(r) = &reveal {
        e.reasons.push(format!("Reveal at {}: {}", hms(r.t), r.how));
    }
    if let Some((t, _)) = reaction {
        let said = m.lines.iter().filter(|l| l.t0 >= t - 1.0 && l.t0 <= t + 3.0 && reacts(&l.text) >= 0.6).map(|l| format!("\"{}\"", quote(&l.text, 8))).next();
        let heard = audio_sig_note(m, t);
        e.reasons.push(format!("Reaction at {}: {}", hms(t), [said, heard].into_iter().flatten().collect::<Vec<_>>().join(", ")));
    }
    if let Some(c) = e.signals.chat.as_ref().filter(|c| c.present) {
        e.reasons.push(format!("Chat: {}", c.note));
    }
    e.reasons.extend(m.crowd_why.iter().cloned());
    for mk in m.markers.iter().filter(|x| x.t >= sin - 5.0 && x.t <= sout + 5.0) {
        e.reasons.push(format!("Your marker at {}{}", hms(mk.t), if mk.label.is_empty() { String::new() } else { format!(": {}", mk.label) }));
    }
    e.reasons.push(e.first.reason.clone());
    if e.lines.iter().any(|l| l.low) {
        e.flags.push(format!("{} transcript line(s) Whisper was unsure of: check them", e.lines.iter().filter(|l| l.low).count()));
    }
    if score.hook >= 20 {
        chip("clear hook");
    }
    if score.payoff >= 18 {
        chip("payoff");
    }
    if setup.is_some() && reveal.is_some() {
        chip("setup → payoff");
    }
    if ctx.facecam.is_some() {
        chip("facecam");
    }
    if !m.markers.is_empty() {
        chip("your marker");
    }
    e.evidence = chips;
    // Narration spots: pauses of 2 s or more in the speech (only used when you ask the writer for narration).
    let mut t = sin;
    let mut spoken_spans: Vec<(f64, f64)> = e.lines.iter().filter(|l| spoken(l)).map(|l| (l.t0.max(sin), l.t1.min(sout))).collect();
    spoken_spans.push((sout, sout));
    for (a, b) in spoken_spans {
        if a - t >= 2.0 && e.spots.len() < 3 {
            e.spots.push(r1(t + 0.3));
        }
        t = t.max(b);
    }
    e
}

/// Takes points off (payoff first, then hook, clarity, readability) until the total is under the bar to be offered.
fn below_bar(s: &mut Score) {
    let bar = crate::vod::VIABLE - 1;
    let mut over = (s.hook + s.clarity + s.payoff + s.readability).saturating_sub(bar);
    for part in [&mut s.payoff, &mut s.hook, &mut s.clarity, &mut s.readability] {
        let take = over.min(*part);
        *part -= take;
        over -= take;
    }
    s.total = s.hook + s.clarity + s.payoff + s.readability;
}

fn audio_sig_note(m: &Moment, t: f64) -> Option<String> {
    let (at, r) = m.loudest(t - 1.0, t + 2.0);
    (r >= 0.4).then(|| {
        let a = m.aud(at);
        if a.laugh >= 0.5 { "laughter-like sound".to_string() } else if a.burst >= 0.5 { "quiet, then a burst".to_string() } else { "the sound jumps".to_string() }
    })
}

/// A teaser [a, a+len] shows the punchline when it overlaps the punchline line (with 0.2 s to spare).
pub fn teaser_spoils(first: &FirstShot, punch: Option<(f64, f64)>) -> bool {
    first.kind != "action" && punch.is_some_and(|(p0, p1)| first.at < p1 + 0.2 && first.at + first.len > p0 - 0.2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vod_chat::{self, Msg};

    fn l(t0: f64, t1: f64, text: &str) -> Line {
        Line::new(t0, t1, text, Some(0.85))
    }

    fn quiet(n: usize) -> Vec<Aud> {
        vec![Aud { spike: 0.2, laugh: 0.0, burst: 0.0 }; n]
    }

    fn frames(from: f64, to: f64, change: impl Fn(f64) -> f64, menu: impl Fn(f64) -> bool) -> Vec<Frame> {
        let mut out = vec![];
        let mut t = from + 1.0;
        while t < to {
            out.push(Frame { t, change: Some(change(t)), menu: menu(t), faces: 0, cam: true });
            t += STEP;
        }
        out
    }

    /// The tanning-bed clip as a moment: a phone menu for the first 5 s, the push on three, the "deep tan" line and the
    /// shouted reaction, then more talk.
    fn tanning() -> Moment {
        let lines = vec![
            l(0.0, 1.9, "Wow, this is heavy. What's that?"),
            l(2.0, 3.0, "Of course!"),
            l(3.0, 5.0, "This guy's on straight drugs!"),
            l(6.0, 8.0, "We'll push together on three, okay?"),
            l(8.0, 9.0, "Okay."),
            l(9.0, 11.0, "One, two, three!"),
            l(12.0, 14.0, "I thought I was toast."),
            l(14.0, 15.0, "Roll it toast."),
            l(15.0, 17.1, "Go complain. Do what you need to do."),
            l(18.0, 20.9, "Look at me! Look at the-"),
            l(21.0, 23.7, "So it's a deep tan."),
            l(24.0, 26.8, "Deep! I was nearly fried!"),
            l(27.0, 29.0, "What happened? What happened?"),
            l(30.0, 32.6, "Why'd you roast me like a turkey is what happened?"),
            l(33.0, 35.4, "Oh, you're powerful. (laughing)"),
        ];
        let mut audio = quiet(37);
        audio[10] = Aud { spike: 2.0, laugh: 0.3, burst: 0.0 };
        for s in 24..27 {
            audio[s] = Aud { spike: 3.2, laugh: 0.4, burst: 0.6 };
        }
        audio[34] = Aud { spike: 1.5, laugh: 0.7, burst: 0.0 };
        let change = |t: f64| if t < 6.0 { 0.2 } else if (6.0..8.0).contains(&t) { 0.8 } else { 0.4 };
        Moment { from: 0.0, to: 37.0, peak: 25.0, lines, audio, frames: frames(0.0, 37.0, change, |t| t < 5.5), scenes: vec![5.6, 11.5, 20.0, 29.0], ocr_conf: Some(0.8), ..Default::default() }
    }

    fn ctx<'a>() -> Ctx<'a> {
        Ctx { chat: None, facecam: Some([0.08, 0.77, 0.26, 0.23]), transcript: true, vision: true, audio: true }
    }

    #[test]
    fn the_tanning_bed_opens_on_the_bed_and_keeps_the_deep_tan_line() {
        let e = edit(&tanning(), &ctx());
        assert!(e.first.at >= 5.5, "opens on the phone menu: {e:#?}");
        assert!(e.source_in >= 5.5 && e.source_in <= 6.05, "{e:#?}");
        assert!(e.source_in <= 21.0 && e.source_out >= 23.7, "the deep tan line must be whole: {e:#?}");
        assert_eq!(e.beats.reveal, Some(21.0), "{e:#?}");
        assert_eq!(e.beats.reaction, Some(24.0));
        assert!(e.beats.setup.is_some_and(|s| s < 21.0));
        assert!(e.source_out - e.source_in >= AIM.0 - 0.5 && e.source_out - e.source_in <= AIM.1 + 0.5, "{e:#?}");
        assert!(!teaser_spoils(&e.first, e.punch));
        assert!(e.reasons.iter().any(|r| r.contains("deep tan")));
        assert!(e.first.reason.contains("after the menu screen"), "{}", e.first.reason);
    }

    #[test]
    fn a_setup_line_just_before_a_menu_never_pulls_the_menu_in() {
        // The live run's case: "What's that on my phone?" starts a second before the phone menu (60-66 s).
        let mut m = tanning();
        m.lines.insert(0, l(-1.0, -0.5, "earlier talk"));
        m.lines[1] = l(-0.5, 1.9, "What's that? Watch this.");
        let e = edit(&m, &ctx());
        assert!(e.source_in >= 5.5, "{e:#?}");
        assert!(!e.flags.iter().any(|f| f.contains("menu")), "{:?}", e.flags);
    }

    #[test]
    fn score_parts_stay_in_bounds() {
        let mut m = tanning();
        for a in &mut m.audio {
            *a = Aud { spike: 4.0, laugh: 1.0, burst: 1.0 };
        }
        m.hud = vec![Hud { t: 22.0, kind: "success".into(), text: "MISSION PASSED".into() }];
        m.crowd = 1.0;
        let mut msgs: Vec<Msg> = (0..300).map(|k| Msg { t: k as f64 * 0.1, user: format!("u{k}"), text: "LUL".into(), paid: true }).collect();
        msgs.extend((0..600).map(|k| Msg { t: 100.0 + k as f64, user: "x".into(), text: "hi".into(), paid: false }));
        let series = vod_chat::series(&msgs, 0.0, 700.0);
        for c in [Ctx { chat: Some(&series), ..ctx() }, Ctx::default()] {
            for mm in [m.clone(), Moment::default(), Moment { to: 5.0, ..Default::default() }] {
                let s = edit(&mm, &c).score;
                assert!(s.hook <= 30 && s.clarity <= 25 && s.payoff <= 30 && s.readability <= 15, "{s:?}");
                assert_eq!(s.total, s.hook + s.clarity + s.payoff + s.readability);
                assert!(s.total <= 100);
            }
        }
    }

    #[test]
    fn a_teaser_never_holds_the_punchline() {
        // A still, talky opening: a teaser from later may open it, but never the punchline line or a line repeating it.
        let mut m = tanning();
        m.frames.iter_mut().for_each(|f| {
            f.menu = false;
            f.change = Some(0.1);
        });
        m.scenes.clear();
        m.audio = quiet(37);
        m.audio[34] = Aud { spike: 3.5, laugh: 0.9, burst: 0.5 };
        m.lines[11] = l(24.0, 26.8, "Deep! I was nearly fried!");
        let e = edit(&m, &Ctx { facecam: None, ..ctx() });
        if e.first.kind != "action" {
            let (a, b) = (e.first.at, e.first.at + e.first.len);
            assert!(!(a < 23.9 && b > 20.8), "teaser shows the punchline: {:?}", e.first);
            assert!(!(a < 26.8 && b > 24.0), "teaser repeats it (\"Deep!\"): {:?}", e.first);
        }
        assert!(!teaser_spoils(&e.first, e.punch));
        let bad = FirstShot { at: 21.5, len: 2.0, kind: "teaser".into(), reason: String::new() };
        assert!(teaser_spoils(&bad, Some((21.0, 23.7))));
        assert!(!teaser_spoils(&FirstShot { at: 21.5, kind: "action".into(), ..bad.clone() }, Some((21.0, 23.7))));
        assert!(!teaser_spoils(&FirstShot { at: 30.0, ..bad }, Some((21.0, 23.7))));
    }

    #[test]
    fn in_and_out_fall_on_complete_lines() {
        let e = edit(&tanning(), &ctx());
        for t in [e.source_in, e.source_out] {
            assert!(!cuts_line(&tanning().lines, t), "{t} cuts a line: {e:#?}");
        }
        // A long talky stretch: the cut still starts on a sentence and ends after the reacting lines, 20-40 s.
        let lines: Vec<Line> = (0..30).map(|k| l(k as f64 * 3.0, k as f64 * 3.0 + 2.6, if k == 20 { "So it turns out it was you." } else if k == 21 { "No way! You're joking!" } else { "and then we kept walking along the road." })).collect();
        let mut audio = quiet(95);
        audio[63] = Aud { spike: 3.0, laugh: 0.5, burst: 0.4 };
        let m = Moment { from: 0.0, to: 95.0, peak: 63.0, lines: lines.clone(), audio, ..Default::default() };
        let e = edit(&m, &Ctx { transcript: true, audio: true, ..Default::default() });
        assert!(!cuts_line(&lines, e.source_in) && !cuts_line(&lines, e.source_out), "{e:#?}");
        assert!(e.source_in <= 60.0 && e.source_out >= 65.6 && e.source_out - e.source_in <= AIM.1 + 0.5, "{e:#?}");
    }

    #[test]
    fn whisper_chunks_overlap_and_merge_without_repeats() {
        assert_eq!(chunks(1500.0), vec![(0.0, 600.0), (585.0, 1185.0), (1170.0, 1500.0)]);
        assert_eq!(chunks(100.0), vec![(0.0, 100.0)]);
        let a = vec![l(580.0, 588.0, "first chunk line"), l(590.0, 596.0, "heard twice")];
        let b = vec![l(590.1, 596.0, "heard twice"), l(597.0, 599.0, "second chunk line")];
        let merged = merge_chunks(&[(0.0, 600.0, a), (585.0, 1185.0, b)]);
        assert_eq!(merged.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(), vec!["first chunk line", "heard twice", "second chunk line"]);
        let v: Value = serde_json::json!({"transcription": [
            {"offsets": {"from": 1000, "to": 2500}, "text": " So it's a deep tan.", "tokens": [{"text": "[_BEG_]", "p": 0.1}, {"text": " So", "p": 0.9}, {"text": " deep", "p": 0.7}]},
            {"offsets": {"from": 4000, "to": 30000}, "text": " Stretched over the silence.", "tokens": [{"text": " Stretched", "p": 0.9, "offsets": {"from": 9000, "to": 9400}}, {"text": " silence.", "p": 0.9, "offsets": {"from": 10200, "to": 11000}}]},
            {"offsets": {"from": 3000, "to": 3500}, "text": " mumble", "tokens": [{"text": " mum", "p": 0.2}, {"text": "ble", "p": 0.3}]}
        ]});
        let lines = parse_whisper(&v, 600.0);
        assert_eq!(lines[0], Line { t0: 601.0, t1: 602.5, text: "So it's a deep tan.".into(), conf: Some(0.8), low: false });
        assert_eq!((lines[1].t0, lines[1].t1), (608.8, 611.3)); // the words' own times, not the stretched segment
        assert!(lines[2].low && lines[2].conf == Some(0.25));
    }

    #[test]
    fn lines_stretched_over_silence_end_where_the_voice_does() {
        // "No way, no way, that was insane." heard from 85 s, stretched by Whisper to 110 s; the voice stops at 88 s.
        let mut rms = vec![-45.0; 120];
        for x in rms.iter_mut().take(88).skip(85) {
            *x = -12.0;
        }
        rms[110] = -12.0; // the next line's voice
        let mut lines = vec![l(81.0, 85.0, "It actually worked, it landed."), l(85.0, 110.0, "No way, no way, that was insane."), l(110.0, 117.0, "Back on the road again for a while.")];
        tighten(&mut lines, &rms);
        // A 5-word line over 4 s with no voice to go by ends at a normal pace; a line keeps at least words / 4 s.
        assert_eq!((lines[0].t1, lines[1].t1, lines[2].t1), (84.77, 88.0, 112.0));
        // No sound to go by: a normal pace.
        let mut silent = vec![l(0.0, 30.0, "four words said here")];
        tighten(&mut silent, &[]);
        assert_eq!(silent[0].t1, ((4.0 / 2.2 + 1.5) * 100.0f64).round() / 100.0);
    }

    #[test]
    fn equal_peaks_are_not_taken_earliest_first_and_bursts_count() {
        let mut v = vec![0.0; 3600];
        v[100] = 0.6;
        v[3000] = 0.6;
        v[3003] = 0.6;
        v[2998] = 0.5;
        assert_eq!(peaks(&v, 0.5, 30.0, 1), vec![(3000, 0.6)]);
        let panic = vec![l(10.0, 11.0, "Get the water!"), l(11.0, 12.0, "Get the water!"), l(12.0, 13.0, "Oh no!"), l(40.0, 41.0, "Nice!")];
        let w = word_signal(&panic, 60);
        assert!(w[10] >= 0.85 && w[40] < 0.5, "{} {}", w[10], w[40]);
    }

    #[test]
    fn overlapping_nominations_merge_into_one_moment() {
        let noms = vec![
            Nom { t: 100.0, kind: "audio".into(), strength: 0.9, ..Default::default() },
            Nom { t: 108.0, kind: "chat".into(), strength: 0.8, ..Default::default() },
            Nom { t: 120.0, kind: "transcript".into(), strength: 0.7, ..Default::default() },
            Nom { t: 400.0, kind: "visual".into(), strength: 0.7, ..Default::default() },
            Nom { t: 430.0, kind: "audio".into(), strength: 0.6, ..Default::default() },
        ];
        let c = merge(&noms, 3600.0);
        assert_eq!(c.len(), 2, "{c:#?}");
        assert_eq!((c[0].from, c[0].to), (75.0, 145.0));
        assert_eq!(c[0].kinds(), vec!["audio", "chat", "transcript"]);
        assert!(c[0].score > c[1].score);
        // 400 and 430 are 30 s apart (two groups) but their stretches overlap: one moment.
        assert_eq!((c[1].from, c[1].to), (375.0, 455.0));
        // Peaks keep their distance and order by strength.
        assert_eq!(peaks(&[0.0, 0.9, 0.8, 0.0, 0.0, 0.7], 0.5, 2.0, 5), vec![(1, 0.9), (5, 0.7)]);
    }

    #[test]
    fn quiet_kinds_survive_the_shortlist() {
        let mut clusters: Vec<Cluster> = (0..30).map(|k| Cluster { from: k as f64 * 200.0, to: k as f64 * 200.0 + 60.0, score: 3.0, noms: vec![Nom { kind: "audio".into(), strength: 1.0, ..Default::default() }, Nom { kind: "chat".into(), strength: 1.0, ..Default::default() }], ..Default::default() }).collect();
        clusters.push(Cluster { from: 9000.0, to: 9060.0, score: 0.6, noms: vec![Nom { kind: "transcript".into(), strength: 0.6, ..Default::default() }], ..Default::default() });
        clusters.push(Cluster { from: 9500.0, to: 9560.0, score: 1.0, noms: vec![Nom { kind: "marker".into(), strength: 1.0, ..Default::default() }], ..Default::default() });
        let s = shortlist(&clusters, 10);
        assert_eq!(s.len(), 10);
        assert!(s.iter().any(|c| c.from == 9000.0) && s.iter().any(|c| c.from == 9500.0));
        assert!(s.windows(2).all(|w| w[0].from <= w[1].from));
    }

    // ---------- scenarios: a synthetic 10-minute VOD through nominate -> merge -> shortlist -> edit ----------

    struct Vod {
        total: f64,
        audio: Vec<Aud>,
        lines: Vec<Line>,
        hud: Vec<Hud>,
        scenes: Vec<f64>,
    }

    /// M1 at 100 s: "watch this", "it actually worked", a loud "no way!". M2 at 300 s: a talky reveal with a small
    /// reaction (chat carries it). 450 s: nothing happens (where the alert spam lands). M4 at 520 s: a quiet payoff, a
    /// dialogue reveal and MISSION PASSED on screen, barely any sound. Loud filler without words at 200 and 380 s.
    fn vod() -> Vod {
        let total = 600.0;
        let mut audio = quiet(600);
        let mut lines = vec![];
        for k in 0..60 {
            let t = k as f64 * 10.0 + 3.0;
            if !(85.0..115.0).contains(&t) && !(285.0..315.0).contains(&t) && !(500.0..535.0).contains(&t) {
                lines.push(l(t, t + 2.5, "and we keep going down this road for a while."));
            }
        }
        lines.extend([
            l(88.0, 90.5, "Okay, watch this jump."),
            l(91.0, 94.0, "I am going to clear the whole gap."),
            l(97.0, 100.0, "It actually worked, it landed."),
            l(101.0, 103.0, "No way! No way!"),
            l(104.0, 106.0, "That was insane."),
            l(290.0, 293.0, "Why is the vault empty?"),
            l(294.0, 297.0, "Somebody got here first."),
            l(298.0, 301.0, "So that's the secret, it was the guard."),
            l(302.0, 304.0, "Oh my god."),
            l(305.0, 308.0, "He played us the whole time."),
            l(508.0, 511.0, "Wait, who left the door open?"),
            l(513.0, 516.0, "Somebody was in here before us."),
            l(519.0, 523.0, "Turns out it was you all along."),
            l(525.0, 528.0, "I had a feeling about that."),
            l(530.0, 533.0, "Okay, let's go home."),
        ]);
        lines.sort_by(|a, b| a.t0.total_cmp(&b.t0));
        for t in 101..105 {
            audio[t] = Aud { spike: 3.5, laugh: 0.6, burst: 0.7 };
        }
        audio[302] = Aud { spike: 1.6, laugh: 0.2, burst: 0.0 };
        for t in [200usize, 201, 202, 380, 381, 382] {
            audio[t] = Aud { spike: 4.0, laugh: 0.1, burst: 0.8 };
        }
        let hud = vec![Hud { t: 524.0, kind: "success".into(), text: "MISSION PASSED".into() }];
        Vod { total, audio, lines, hud, scenes: vec![95.0, 199.0, 379.0, 517.0] }
    }

    fn background_chat(total: f64) -> Vec<Msg> {
        (0..(total as usize / 4)).map(|k| Msg { t: k as f64 * 4.0 + 1.0, user: format!("bg{}", k % 9), text: "chatting along".into(), paid: false }).collect()
    }

    fn crowd(at: f64, n: usize, text: &str) -> Vec<Msg> {
        (0..n).map(|k| Msg { t: at + k as f64 * 0.2, user: format!("v{k}"), text: text.into(), paid: false }).collect()
    }

    /// The alert spam of a sub train: a bot announcing subs, gifted subs, and !gamble commands, all at 450 s.
    fn sub_train(at: f64) -> Vec<Msg> {
        let mut v = vec![];
        for k in 0..40 {
            let t = at + k as f64 * 0.2;
            v.push(Msg { t, user: "StreamElements".into(), text: format!("viewer{k} just subscribed with Prime!"), paid: false });
            v.push(Msg { t, user: format!("g{k}"), text: format!("g{k} gifted a Tier 1 sub to viewer{k}!"), paid: false });
            v.push(Msg { t, user: format!("c{k}"), text: "!gamble all".into(), paid: false });
        }
        v
    }

    /// The pipeline as analyze runs it: (edit, nominated by) per shortlisted moment, best editorial score first.
    fn run(v: &Vod, chat: Option<&Series>) -> Vec<(Edit, Vec<String>, f64)> {
        let secs = v.total as usize;
        let audio_ps: Vec<f64> = v.audio.iter().map(|a| a.react()).collect();
        let chat_ps: Vec<f64> = chat.map(|c| c.per_second(secs).into_iter().map(|x| (x / 4.0).min(1.0)).collect()).unwrap_or_default();
        let words = word_signal(&v.lines, secs);
        let visual = visual_signal(&v.scenes, secs);
        let noms = nominate(&Signals { audio: &audio_ps, chat: &[], words: &words, visual: &visual, crowd: &[], markers: &[] }, v.total);
        let chat_noms = nominate(&Signals { chat: &chat_ps, ..Default::default() }, v.total);
        let short = add_chat(shortlist(&merge(&noms, v.total), 40), &chat_noms, v.total, 8);
        let ctx = Ctx { chat, facecam: None, transcript: true, vision: true, audio: true };
        let mut out: Vec<(Edit, Vec<String>, f64)> = short
            .iter()
            .map(|c| {
                let m = Moment {
                    from: c.from,
                    to: c.to,
                    peak: c.peak,
                    lines: v.lines.iter().filter(|x| x.t1 > c.from && x.t0 < c.to).cloned().collect(),
                    audio: v.audio[c.from as usize..(c.to as usize).min(secs)].to_vec(),
                    frames: frames(c.from, c.to, |t| if v.scenes.iter().any(|s| (s - t).abs() < 1.5) { 0.7 } else { 0.3 }, |_| false),
                    hud: v.hud.iter().filter(|h| h.t >= c.from && h.t <= c.to).cloned().collect(),
                    scenes: v.scenes.iter().copied().filter(|t| *t >= c.from && *t <= c.to).collect(),
                    ocr_conf: Some(0.8),
                    noms: c.noms.clone(),
                    ..Default::default()
                };
                (edit(&m, &ctx), c.kinds(), c.from)
            })
            .collect();
        out.sort_by(|a, b| b.0.score.total.cmp(&a.0.score.total));
        out
    }

    fn rank_of(picks: &[(Edit, Vec<String>, f64)], t: f64) -> Option<usize> {
        picks.iter().position(|p| p.0.source_in <= t && p.0.source_out >= t)
    }

    fn viable(picks: &[(Edit, Vec<String>, f64)]) -> Vec<&(Edit, Vec<String>, f64)> {
        picks.iter().filter(|p| p.0.score.total >= crate::vod::VIABLE).take(PICKS).collect()
    }

    #[test]
    fn scenario_a_without_chat_still_finds_the_moments() {
        let picks = run(&vod(), None);
        let top = viable(&picks);
        assert!(rank_of(&picks, 101.0).is_some_and(|r| r < 3), "{:#?}", picks.iter().map(|p| (p.0.source_in, p.0.score.total)).collect::<Vec<_>>());
        assert!(top.iter().all(|p| p.0.signals.chat.is_none() && p.0.missing.contains(&"chat".to_string())));
        assert!(top.len() <= PICKS && !top.is_empty());
    }

    #[test]
    fn scenario_b_with_chat_shows_chat_on_its_own() {
        let mut msgs = background_chat(600.0);
        msgs.extend(crowd(108.0, 30, "LUL LUL")); // 6 s after "No way!"
        let s = vod_chat::series(&vod_chat::clean(&msgs).0, 6.0, 600.0);
        let picks = run(&vod(), Some(&s));
        let m1 = &picks[rank_of(&picks, 101.0).unwrap()].0;
        let chat = m1.signals.chat.as_ref().unwrap();
        assert!(chat.present && chat.unique_chatters.unwrap() >= 25 && chat.offset_used == 6.0, "{chat:?}");
        assert!(m1.evidence.contains(&"chat spike".to_string()) && m1.reasons.iter().any(|r| r.starts_with("Chat:")));
        assert!(m1.signals.audio.as_ref().is_some_and(|a| a.present) && m1.signals.transcript.as_ref().is_some_and(|t| t.present));
        assert_eq!(m1.confidence, "high", "{m1:#?}");
        let without = run(&vod(), None);
        assert!(m1.score.total > without[rank_of(&without, 101.0).unwrap()].0.score.total);
    }

    #[test]
    fn scenario_c_a_delayed_chat_spike_is_recovered_by_the_offset() {
        // Chat reacts 12 s late to both moments.
        let mut msgs = background_chat(600.0);
        msgs.extend(crowd(102.0 + 12.0, 30, "OMEGALUL"));
        msgs.extend(crowd(302.0 + 12.0, 30, "NO WAY"));
        let kept = vod_chat::clean(&msgs).0;
        let late = vod_chat::series(&kept, 0.0, 600.0);
        let fixed = vod_chat::series(&kept, 12.0, 600.0);
        let m2 = |picks: &[(Edit, Vec<String>, f64)]| picks[rank_of(picks, 300.0).unwrap()].0.clone();
        let (a, b) = (m2(&run(&vod(), Some(&late))), m2(&run(&vod(), Some(&fixed))));
        assert!(!a.signals.chat.as_ref().unwrap().present, "{:?}", a.signals.chat);
        assert!(b.signals.chat.as_ref().unwrap().present, "{:?}", b.signals.chat);
        assert!(b.score.total > a.score.total, "{} {}", a.score.total, b.score.total);
        // The offset is found from the sound: reactions at 101-104 s and 302 s, chat 12 s after each.
        let react: Vec<f64> = vod().audio.iter().map(|x| x.react()).collect();
        let est = vod_chat::estimate_offset(&kept, &react).unwrap();
        assert!((10.0..=14.0).contains(&est), "{est}");
    }

    #[test]
    fn scenario_d_a_sub_train_never_becomes_a_top_pick() {
        let mut msgs = background_chat(600.0);
        msgs.extend(sub_train(450.0));
        msgs.sort_by(|a, b| a.t.total_cmp(&b.t));
        // Uncleaned, the alerts are the biggest chat spike of the stream.
        let raw = vod_chat::series(&msgs, 0.0, 600.0);
        assert!(raw.bins[45].lift > 4.0);
        let picks = run(&vod(), Some(&vod_chat::series(&vod_chat::clean(&msgs).0, 6.0, 600.0)));
        let top: Vec<f64> = viable(&picks).iter().take(5).map(|p| p.0.source_in).collect();
        assert!(!viable(&picks).iter().take(5).any(|p| p.0.source_in <= 452.0 && p.0.source_out >= 450.0), "{top:?}");
        assert!(picks.iter().all(|p| !(p.0.source_in <= 452.0 && p.0.source_out >= 450.0) || p.0.signals.chat.as_ref().is_none_or(|c| !c.present)));
    }

    #[test]
    fn scenario_e_a_quiet_payoff_ranks_in_the_top_picks() {
        let picks = run(&vod(), None);
        for p in picks.iter().take(8) {
            eprintln!("{:>6.1}-{:>6.1} total {:>3} (hook {} clarity {} payoff {} read {}) {:?} {}", p.0.source_in, p.0.source_out, p.0.score.total, p.0.score.hook, p.0.score.clarity, p.0.score.payoff, p.0.score.readability, p.1, p.0.flags.join("; "));
        }
        let r = rank_of(&picks, 521.0).expect("the quiet reveal must be shortlisted");
        assert!(r < 3, "{:#?}", picks.iter().map(|p| (p.0.source_in, p.0.source_out, p.0.score.total, p.1.clone())).collect::<Vec<_>>());
        let q = &picks[r].0;
        assert!(q.score.total >= crate::vod::VIABLE && q.signals.audio.as_ref().is_some_and(|a| !a.present), "{q:#?}");
        assert!(q.source_in <= 519.0 && q.source_out >= 524.0, "keeps the reveal and the HUD: {q:#?}");
        // Loud filler without words ranks below it, or is not offered at all.
        for t in [201.0, 381.0] {
            if let Some(f) = rank_of(&picks, t) {
                assert!(f > r && picks[f].0.score.total < crate::vod::VIABLE && picks[f].0.flags.contains(&"loud without context".to_string()), "{:#?}", picks[f].0);
            }
        }
    }

    #[test]
    fn b11_chat_only_adds_and_never_moves_a_moment() {
        let mut msgs = background_chat(600.0);
        msgs.extend(crowd(108.0, 30, "LUL"));
        msgs.extend(crowd(240.0, 30, "KEKW")); // a chat-only moment where nothing else happens
        let s = vod_chat::series(&vod_chat::clean(&msgs).0, 6.0, 600.0);
        let (with, without) = (run(&vod(), Some(&s)), run(&vod(), None));
        for w in &without {
            let c = with.iter().find(|x| x.2 == w.2).expect("a moment found without chat is still there with it");
            assert_eq!((c.0.source_in, c.0.source_out, &c.0.beats), (w.0.source_in, w.0.source_out, &w.0.beats));
            assert!(c.0.score.total >= w.0.score.total, "{} < {}", c.0.score.total, w.0.score.total);
        }
        assert!(with.iter().any(|x| x.1 == vec!["chat".to_string()]), "chat added a moment of its own");
        // add_chat itself: a chat nomination inside a moment never moves it.
        let base = vec![Cluster { from: 75.0, to: 145.0, ..Default::default() }];
        let out = add_chat(base.clone(), &[Nom { t: 140.0, kind: "chat".into(), strength: 1.0, ..Default::default() }, Nom { t: 400.0, kind: "chat".into(), strength: 0.9, ..Default::default() }], 600.0, 8);
        assert_eq!((out[0].from, out[0].to, out[0].noms.len()), (75.0, 145.0, 1));
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn b3_the_punchline_stays_in_or_the_pick_is_dropped() {
        // A long setup: the punchline ends 46 s after the setup line (the old 45 s cap cut it off).
        let mut lines: Vec<Line> = (0..14).map(|k| l(2.0 + k as f64 * 3.0, 4.6 + k as f64 * 3.0, "and we kept walking along the beach for ages.")).collect();
        lines[0] = l(2.0, 4.6, "Okay, watch this, I have to change first.");
        lines.push(l(45.0, 48.0, "Turns out I'm in my underwear now."));
        lines.push(l(48.5, 50.5, "No way! No way!"));
        let mut audio = quiet(70);
        audio[49] = Aud { spike: 3.5, laugh: 0.7, burst: 0.5 };
        let m = Moment { from: 0.0, to: 70.0, peak: 49.0, lines: lines.clone(), audio: audio.clone(), noms: vec![Nom { t: 49.0, kind: "audio".into(), strength: 1.0, ..Default::default() }], ..Default::default() };
        let e = edit(&m, &Ctx { transcript: true, audio: true, ..Default::default() });
        assert!(e.source_in <= 45.0 && e.source_out >= 48.0 && e.source_out - e.source_in <= LONG, "{e:#?}");
        assert!(e.reasons.iter().any(|r| r.contains("underwear")));
        // The punchline runs past what was looked at: no payoff in the clip, so no pick, and no reason claims one.
        let cut = Moment { to: 47.0, lines: lines.iter().filter(|x| x.t0 < 47.0).cloned().collect(), audio: audio[..47].to_vec(), ..m.clone() };
        let e = edit(&cut, &Ctx { transcript: true, audio: true, ..Default::default() });
        assert!(e.score.total < crate::vod::VIABLE, "{e:#?}");
        assert!(e.reasons.iter().all(|r| !r.contains("underwear")), "{:?}", e.reasons);
        assert!(e.flags.iter().any(|f| f.contains("outside the clip")), "{:?}", e.flags);
    }

    #[test]
    fn b10_an_ongoing_reaction_carries_the_end_on() {
        let mut lines = vec![l(2.0, 4.0, "Wait, what is that thing?"), l(6.0, 9.0, "It's coming right for us."), l(10.0, 12.0, "WAIT, WAIT!"), l(12.5, 14.5, "NO NO NO!"), l(15.0, 17.0, "GET AWAY FROM ME!"), l(17.5, 19.5, "OH MY GOD!"), l(20.0, 22.0, "I'm gonna die!")];
        lines.push(l(26.0, 29.0, "okay that was a lot."));
        let mut audio = quiet(40);
        for t in 10..23 {
            audio[t] = Aud { spike: 3.0, laugh: 0.3, burst: 0.4 };
        }
        let m = Moment { from: 0.0, to: 40.0, peak: 10.0, lines, audio, ..Default::default() };
        let e = edit(&m, &Ctx { transcript: true, audio: true, ..Default::default() });
        assert!(e.source_out >= 22.0, "stops in the middle of the panic: {e:#?}");
    }

    #[test]
    fn b14_a_range_you_set_is_scored_afresh() {
        let m = tanning();
        let auto = edit(&m, &ctx());
        let mine = edit_at(&m, &ctx(), Some((12.0, 30.0)));
        assert_eq!((mine.source_in, mine.source_out), (12.0, 30.0));
        assert!(mine.flags.iter().any(|f| f.contains("setup at") && f.contains("cut off")), "{:?}", mine.flags);
        assert!(mine.score.clarity < auto.score.clarity);
        let no_payoff = edit_at(&m, &ctx(), Some((6.0, 18.0)));
        assert!(no_payoff.flags.iter().any(|f| f.contains("outside the clip")) && no_payoff.reasons.iter().all(|r| !r.contains("deep tan")));
        assert!(no_payoff.score.payoff < auto.score.payoff);
    }
}
