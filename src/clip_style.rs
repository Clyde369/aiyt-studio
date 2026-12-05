//! The look and sound of clips cut from long videos: word-by-word captions (the spoken word lit up), emphasis on key
//! words, narration captions in their own style, an animated hook, a punch-in at the payoff, a progress bar and an end
//! card; narration paced, placed in the quiet gaps of the source speech, ducked under smoothly and the mix brought to
//! Shorts loudness. Everything is plain ffmpeg + libass, so it renders the same with VideoToolbox (Mac) and NVENC (PC).

use crate::llm::{command, run, run_full};
use crate::media::{ass_color, clean, ts};
use anyhow::Result;
use serde_json::Value;
use std::fs;
use std::path::Path;

const W: f64 = 1080.0;
const H: f64 = 1920.0;
/// Platform UI over a 1080x1920 short (the widest of YouTube Shorts, TikTok and Reels), in px. The hook and captions
/// stay out of all three: the status bar and top tabs, the right rail (like / comment / share) and the bottom bar
/// (title, handle, sound). The review page draws the same zones over its preview (`safe_zones`).
pub const SAFE_TOP: f64 = 200.0;
pub const SAFE_BOTTOM: f64 = 420.0;
pub const SAFE_RIGHT: f64 = 140.0;
/// Caption text stays inside this width, centred, so its right edge is clear of the right rail.
const SAFE_W: f64 = W - 2.0 * SAFE_RIGHT;
/// The hook banner's box reaches this far beyond its text (its BorderStyle 3 outline).
const HOOK_PAD: f64 = 20.0;
/// The hook's top edge: its box starts at the safe top.
const HOOK_Y: f64 = SAFE_TOP + HOOK_PAD;
const HOOK_SIZE: f64 = 70.0;

/// The zones for the review page's overlay (px of the 1080x1920 short).
pub fn safe_zones() -> Value {
    serde_json::json!({"w": W, "h": H, "top": SAFE_TOP, "bottom": SAFE_BOTTOM, "right": SAFE_RIGHT})
}
/// Final loudness of a clip (YouTube plays Shorts at about -14 LUFS).
pub const TARGET_LUFS: f64 = -14.0;

/// One word and when it is said (seconds of the clip).
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub t0: f64,
    pub t1: f64,
    pub text: String,
}

fn word(t0: f64, t1: f64, text: &str) -> Word {
    Word { t0, t1, text: text.to_string() }
}

// ---------- presets ----------

pub const PRESETS: [&str; 3] = ["gaming", "bold", "clean"];

/// A named caption and animation look. Colours are "#RRGGBB"; the active word uses the channel's accent colour.
#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub name: &'static str,
    pub font: &'static str,
    pub size: u32,
    pub upper: bool,
    pub line_words: usize,
    pub lines: usize,
    pub outline: u32,
    pub shadow: u32,
    /// Key words (numbers, names, hype words) when they are not the active word; "" = no emphasis colour.
    pub emphasis: &'static str,
    /// Narration (the channel's own voice) text colour, and whether it is set in italics.
    pub narr: &'static str,
    pub narr_italic: bool,
    /// The active word's scale (%) as it lights up; it settles halfway back to 100.
    pub pop: u32,
    /// The hook banner shrinks to the top and stays (else it fades out after ~3 s).
    pub hook_keep: bool,
    /// A soft white flash on the payoff punch-in.
    pub flash: bool,
    /// Punch-in zoom at the payoff (1 = none).
    pub zoom: f64,
}

/// The preset for a name ("Gaming", "bold", …); anything else is Gaming, the VOD clip default.
pub fn preset(name: &str) -> Preset {
    match name.trim().to_lowercase().as_str() {
        "clean" => Preset { name: "clean", font: "Arial", size: 76, upper: false, line_words: 3, lines: 2, outline: 5, shadow: 2, emphasis: "", narr: "#CDEBFF", narr_italic: true, pop: 108, hook_keep: false, flash: false, zoom: 1.05 },
        "bold" => Preset { name: "bold", font: "Arial Black", size: 104, upper: true, line_words: 3, lines: 1, outline: 9, shadow: 0, emphasis: "#FF5470", narr: "#9BE7FF", narr_italic: true, pop: 118, hook_keep: true, flash: false, zoom: 1.08 },
        _ => Preset { name: "gaming", font: "Arial Black", size: 88, upper: true, line_words: 3, lines: 2, outline: 7, shadow: 4, emphasis: "#4DFF88", narr: "#9BE7FF", narr_italic: true, pop: 116, hook_keep: true, flash: true, zoom: 1.08 },
    }
}

/// A style name as saved: one of PRESETS, else "" (the channel's default).
pub fn preset_name(raw: &str) -> &'static str {
    let r = raw.trim().to_lowercase();
    PRESETS.into_iter().find(|p| *p == r).unwrap_or("")
}

/// Rough width of `text` in pixels at `size` in the preset's font (good enough to keep lines inside the safe width).
fn text_px(p: &Preset, text: &str, size: f64) -> f64 {
    let em = match (p.font == "Arial Black", p.upper) {
        (true, true) => 0.74,
        (true, false) => 0.64,
        (false, true) => 0.66,
        (false, false) => 0.55,
    };
    text.chars().map(|c| if c == ' ' { 0.32 } else if "IJl1!.,'i:;".contains(c) { 0.42 } else if "MW".contains(c) { 1.1 } else { 1.0 }).sum::<f64>() * em * size
}

fn shown(p: &Preset, w: &str) -> String {
    let w = clean(w).replace('\n', " ");
    if p.upper { w.to_uppercase() } else { w }
}

// ---------- words ----------

/// Word-level subtitle pieces (one word each, from Whisper's max-length-1 output) -> speech words: sound cues such as
/// "[Music]" or "*sad music*" (which arrive split over several pieces) and empty pieces are dropped.
pub fn speech_words(pieces: &[(f64, f64, String)]) -> Vec<Word> {
    let mut out = vec![];
    let mut close: Option<char> = None;
    for (a, b, t) in pieces {
        let t = t.trim();
        if t.is_empty() || t.starts_with('♪') {
            continue;
        }
        if let Some(c) = close {
            if t.ends_with(c) {
                close = None;
            }
            continue;
        }
        let open = match t.chars().next() {
            Some('[') => Some(']'),
            Some('(') => Some(')'),
            Some('*') => Some('*'),
            _ => None,
        };
        if let Some(c) = open {
            if !(t.len() > 1 && t.ends_with(c)) {
                close = Some(c);
            }
            continue;
        }
        let t = t.trim_start_matches(['-', '–']).trim();
        if !t.is_empty() && b > a {
            out.push(word(*a, *b, t));
        }
    }
    out
}

/// Subtitle segments without word timing -> words spread over each segment by length (the fallback when Whisper could
/// not time single words).
pub fn split_words(segs: &[(f64, f64, String)]) -> Vec<Word> {
    let mut out = vec![];
    for (a, b, text) in segs.iter().filter(|s| !crate::tools::is_cue(&s.2)) {
        out.extend(spread(&strip_censor(text), *a, *b));
    }
    out
}

/// Text without the censor marks of auto-captions ("[ __ ]", "[\h__\h]", and "[h__h]" once the backslashes are gone):
/// they would show as junk on screen. Spaces are tidied after.
pub fn strip_censor(t: &str) -> String {
    let mut out = String::new();
    let mut rest = t;
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let token = tail.find(']').filter(|j| *j <= 16).map(|j| &tail[1..j]).filter(|inner| {
            let core = inner.replace("\\h", "").replace(['\u{a0}', ' '], "");
            let core = core.strip_prefix('h').and_then(|c| c.strip_suffix('h')).filter(|c| c.starts_with('_')).unwrap_or(&core);
            !core.is_empty() && core.chars().all(|c| c == '_')
        });
        match token {
            Some(inner) => rest = &tail[inner.len() + 2..],
            None => {
                out.push('[');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Words of `text` spread over `t0`-`t1` by their length, with a little extra room after a comma or full stop (the
/// pause a voice makes there).
fn spread(text: &str, t0: f64, t1: f64) -> Vec<Word> {
    let ws: Vec<&str> = text.split_whitespace().collect();
    let weight = |w: &str| w.chars().count() as f64 + 1.5 + if w.ends_with(['.', '!', '?']) { 4.0 } else if w.ends_with([',', ';', ':']) { 2.0 } else { 0.0 };
    let total: f64 = ws.iter().map(|w| weight(w)).sum::<f64>().max(1.0);
    let mut t = t0;
    ws.iter()
        .map(|w| {
            let share = (t1 - t0) * weight(w) / total;
            // The word itself is said in the first part of its share; the rest is the pause after it.
            let said = share * (w.chars().count() as f64 + 1.5) / weight(w);
            let x = word(t, t + said, w);
            t += share;
            x
        })
        .collect()
}

/// A narration line's words over the time its voice plays.
pub fn narration_words(text: &str, start: f64, len: f64) -> Vec<Word> {
    spread(text, start, start + len)
}

/// Words grouped back into subtitle segments (for cut.srt, read by other steps): a new one after a sentence, a pause or
/// ~3 s.
pub fn segments(words: &[Word]) -> Vec<(f64, f64, String)> {
    let mut out: Vec<(f64, f64, String)> = vec![];
    for w in words {
        match out.last_mut() {
            Some(l) if w.t0 - l.1 < 0.6 && w.t1 - l.0 < 3.5 && !l.2.ends_with(['.', '!', '?']) => {
                l.1 = w.t1;
                l.2 = format!("{} {}", l.2, w.text);
            }
            _ => out.push((w.t0, w.t1, w.text.clone())),
        }
    }
    out
}

pub fn to_srt(segs: &[(f64, f64, String)]) -> String {
    let t = |x: f64| {
        let ms = (x.max(0.0) * 1000.0).round() as u64;
        format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    };
    segs.iter().enumerate().map(|(i, (a, b, x))| format!("{}\n{} --> {}\n{}\n\n", i + 1, t(*a), t(*b), x)).collect()
}

const HYPE: [&str; 34] = [
    "insane", "crazy", "wow", "clutch", "huge", "massive", "never", "best", "worst", "impossible", "perfect", "finally", "legendary", "epic",
    "unbelievable", "dead", "killed", "boom", "win", "won", "victory", "defeat", "lost", "headshot", "every", "only", "first", "last", "secret",
    "biggest", "fastest", "exposed", "crime", "why",
];

const COMMON: [&str; 44] = [
    "we", "you", "it", "the", "this", "that", "they", "he", "she", "what", "so", "and", "but", "oh", "okay", "ok", "yeah", "let", "go", "get",
    "there", "here", "now", "well", "no", "yes", "my", "our", "your", "a", "an", "is", "are", "was", "do", "don't", "come", "look", "wait",
    "just", "if", "then", "when", "how",
];

/// Worth the second colour: a number, a name (capitalised, not at the start of a sentence), a word shouted in capitals,
/// or a hype word.
pub fn emphasis(w: &str, sentence_start: bool) -> bool {
    let core: String = w.chars().filter(|c| c.is_alphanumeric() || *c == '\'').collect();
    if core.is_empty() {
        return false;
    }
    if core.chars().any(|c| c.is_ascii_digit()) {
        return true;
    }
    let letters: Vec<char> = core.chars().filter(|c| c.is_alphabetic()).collect();
    let caps = letters.iter().filter(|c| c.is_uppercase()).count();
    if letters.len() >= 3 && caps == letters.len() {
        return true;
    }
    let lower = core.to_lowercase();
    if HYPE.contains(&lower.as_str()) {
        return true;
    }
    let first_cap = letters.first().is_some_and(|c| c.is_uppercase());
    // Whisper capitalises the start of each piece it hears, so common words that open a phrase are not names.
    let common = lower == "i" || lower.starts_with("i'") || COMMON.contains(&lower.trim_end_matches("'s"));
    !sentence_start && first_cap && !common && letters.len() >= 2 && letters[1..].iter().any(|c| c.is_lowercase())
}

// ---------- captions ----------

/// Caption chunks: each a list of lines, each a list of word indices. A chunk is at most `lines` lines of up to
/// `line_words` words that fit the safe width; it ends after a sentence or at a pause in speech.
pub fn chunks(words: &[Word], p: &Preset) -> Vec<Vec<Vec<usize>>> {
    let mut out: Vec<Vec<Vec<usize>>> = vec![];
    let mut cur: Vec<Vec<usize>> = vec![];
    let line_text = |l: &[usize], extra: Option<usize>| l.iter().chain(extra.iter()).map(|i| shown(p, &words[*i].text)).collect::<Vec<_>>().join(" ");
    for i in 0..words.len() {
        let pause = i > 0 && words[i].t0 - words[i - 1].t1 > 0.5;
        let after_stop = i > 0 && words[i - 1].text.ends_with(['.', '!', '?']);
        if (pause || after_stop) && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        let fits = cur.last().is_some_and(|l: &Vec<usize>| l.len() < p.line_words && text_px(p, &line_text(l, Some(i)), p.size as f64) <= SAFE_W);
        if fits {
            cur.last_mut().unwrap().push(i);
        } else {
            if cur.len() >= p.lines {
                out.push(std::mem::take(&mut cur));
            }
            cur.push(vec![i]);
        }
        // A comma ends the line (the next words start a new one).
        if words[i].text.ends_with([',', ';', ':']) && cur.len() < p.lines && cur.last().is_some_and(|l| l.len() >= 2) {
            cur.push(vec![]);
        }
        if cur.last().is_some_and(|l| l.is_empty()) && i + 1 == words.len() {
            cur.pop();
        }
    }
    cur.retain(|l| !l.is_empty());
    if !cur.is_empty() {
        out.push(cur);
    }
    for c in out.iter_mut() {
        c.retain(|l| !l.is_empty());
    }
    out
}

/// Everything the caption file needs besides the words.
#[derive(Clone, Debug)]
pub struct Look {
    pub preset: Preset,
    /// ASS colours (&H00BBGGRR): the active word, and the hook / end-card box.
    pub accent: String,
    pub banner: String,
    /// "" = no hook banner.
    pub hook: String,
    /// Captions this many pixels above the bottom (kept clear of on-screen game text).
    pub margin_v: u32,
    pub dur: f64,
    /// The payoff (clip seconds): a flash with the punch-in, if the preset has one.
    pub payoff: Option<f64>,
    /// End-card line for the last 1.5 s ("" = no end card).
    pub cta: String,
    pub progress: bool,
    /// Captions never reach above this line (px from the top; 0 = no limit): set when they sit under the picture.
    pub top_min: f64,
}

impl Look {
    pub fn new(s: &crate::settings::Settings, style: &str, hook: &str, margin_v: u32, dur: f64) -> Look {
        Look {
            preset: preset(style),
            accent: ass_color(&s.style_accent, "&H0000D4FF"),
            banner: ass_color(&s.style_hook_color, "&H00552DFF"),
            hook: if s.style_hook { strip_censor(hook) } else { String::new() },
            margin_v,
            dur,
            payoff: None,
            cta: String::new(),
            progress: true,
            top_min: 0.0,
        }
    }

    /// Captions that sit under the picture (the full-frame layout with game text at its bottom) start below the picture's
    /// lower edge (`pic_bottom`, px), and use one line per chunk when two would not fit above YouTube's bottom overlay.
    pub fn below_picture(&mut self, pic_bottom: f64) {
        self.top_min = pic_bottom + 14.0;
        let room = H - 400.0 - self.top_min;
        if room < 2.0 * line_h(&self.preset) {
            self.preset.lines = 1;
        }
    }
}

fn line_h(p: &Preset) -> f64 {
    p.size as f64 * 1.15
}

/// The karaoke events for one run of words (speech or one narration line): every word gets its own event showing its
/// whole chunk with that word lit up (accent colour, a small scale pop); key words carry the emphasis colour.
#[allow(dead_code)] // the plain form (no stops), for callers that draw one run
pub fn word_events(words: &[Word], look: &Look, narration: bool) -> Vec<String> {
    word_events_until(words, look, narration, &[])
}

/// `word_events`, where each chunk also ends by the first of `stops` after it starts (the other run's captions start
/// there: speech and narration are never drawn on top of each other).
pub fn word_events_until(words: &[Word], look: &Look, narration: bool, stops: &[f64]) -> Vec<String> {
    let p = &look.preset;
    let style = if narration { "Narr" } else { "Default" };
    let base = ass_color(if narration { p.narr } else { "#FFFFFF" }, "&H00FFFFFF");
    let emph = (!p.emphasis.is_empty()).then(|| ass_color(p.emphasis, "&H0088FF4D"));
    let settle = 100 + (p.pop.saturating_sub(100)) / 2;
    let groups = chunks(words, p);
    let mut events = vec![];
    for (ci, lines) in groups.iter().enumerate() {
        let order: Vec<usize> = lines.iter().flatten().copied().collect();
        let (first, last) = (order[0], *order.last().unwrap());
        let next_start = groups.get(ci + 1).map(|g| words[g[0][0]].t0);
        // Held a moment after the last word, never into the next chunk, never past the clip.
        let mut end = (words[last].t1 + 0.35).max(words[last].t0 + 0.25);
        if let Some(n) = next_start {
            end = if n - end < 0.3 { n } else { end.min(n) };
        }
        if let Some(stop) = stops.iter().copied().filter(|t| *t > words[first].t0 + 0.01).reduce(f64::min) {
            end = end.min(stop);
        }
        let end = end.min(look.dur);
        // A line too wide for the safe area (one long word) is set smaller.
        let widest = lines.iter().map(|l| text_px(p, &l.iter().map(|i| shown(p, &words[*i].text)).collect::<Vec<_>>().join(" "), p.size as f64)).fold(0.0, f64::max);
        let fs = if widest > SAFE_W { format!(r"\fs{}", (p.size as f64 * SAFE_W / widest).floor()) } else { String::new() };
        // Bottom-anchored; a chunk that would reach above `top_min` is lowered so it starts under that line.
        // Never into the platform's bottom bar.
        let y = (H - look.margin_v as f64).max(look.top_min + lines.len() as f64 * line_h(p)).min(H - SAFE_BOTTOM).round() as u32;
        for (k, &a) in order.iter().enumerate() {
            let t0 = if k == 0 { words[first].t0 } else { words[a].t0 };
            let t1 = order.get(k + 1).map_or(end, |n| words[*n].t0).min(end);
            if t1 - t0 < 0.01 || t0 >= look.dur {
                continue;
            }
            let text = lines
                .iter()
                .map(|l| {
                    l.iter()
                        .map(|&i| {
                            let sentence_start = i == 0 || words[i - 1].text.ends_with(['.', '!', '?']) || words[i].t0 - words[i - 1].t1 > 0.5;
                            let w = shown(p, &words[i].text);
                            if i == a {
                                format!(r"{{\1c{}&\fscx{pop}\fscy{pop}\t(0,140,\fscx{settle}\fscy{settle})}}{w}{{\1c{base}&\fscx100\fscy100}}", look.accent, pop = p.pop)
                            } else if emph.is_some() && emphasis(&words[i].text, sentence_start) {
                                format!(r"{{\1c{}&}}{w}{{\1c{base}&}}", emph.as_ref().unwrap())
                            } else {
                                w
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect::<Vec<_>>()
                .join(r"\N");
            // The chunk slides up into place as it appears; later words keep it still.
            let place = if k == 0 { format!(r"\move(540,{},540,{y},0,110)\fad(80,0)", y + 18) } else { format!(r"\pos(540,{y})") };
            events.push(format!("Dialogue: 1,{},{},{style},,0,0,0,,{{\\an2{place}{fs}}}{text}", ts(t0), ts(t1)));
        }
    }
    events
}

/// The hook banner: slides and grows in (~250 ms), then either shrinks to the top and stays, or fades out after ~3 s.
pub fn hook_events(look: &Look) -> Vec<String> {
    if look.hook.is_empty() {
        return vec![];
    }
    let hp = Preset { font: "Arial Black", upper: true, ..look.preset.clone() };
    let text = wrap(&shown(&hp, &look.hook), 16);
    // Inside the safe width, box included: a long line is set smaller. Its top stays at the safe top (it only shrinks).
    let widest = text.split(r"\N").map(|l| text_px(&hp, l, HOOK_SIZE)).fold(0.0, f64::max);
    let room = SAFE_W - 2.0 * HOOK_PAD;
    let fs = if widest > room { format!(r"\fs{}", (HOOK_SIZE * room / widest).floor()) } else { String::new() };
    let (y, from) = (HOOK_Y, HOOK_Y + 60.0);
    let hold = 3.0_f64.min(look.dur);
    let mut ev = vec![format!(r"Dialogue: 5,{},{},Hook,,0,0,0,,{{\an8\move(540,{from},540,{y},0,260){fs}\fscx70\fscy70\t(0,260,0.6,\fscx100\fscy100)\fad(140,0)}}{text}", ts(0.0), ts(hold))];
    if look.dur > hold + 0.2 {
        if look.preset.hook_keep {
            ev.push(format!(r"Dialogue: 5,{},{},Hook,,0,0,0,,{{\an8\pos(540,{y}){fs}\t(0,320,0.7,\fscx62\fscy62)}}{text}", ts(hold), ts(look.dur)));
        } else {
            ev.push(format!(r"Dialogue: 5,{},{},Hook,,0,0,0,,{{\an8\pos(540,{y}){fs}\fad(0,400)}}{text}", ts(hold), ts((hold + 0.4).min(look.dur))));
        }
    }
    ev
}

/// Lines of at most `max` characters, balanced (no word left alone on the last line when it can be helped).
fn wrap(h: &str, max: usize) -> String {
    let greedy = |max: usize| {
        let mut lines: Vec<String> = vec![String::new()];
        for w in h.split_whitespace() {
            let last = lines.last_mut().unwrap();
            if !last.is_empty() && last.chars().count() + w.chars().count() + 1 > max {
                lines.push(w.to_string());
            } else {
                if !last.is_empty() {
                    last.push(' ');
                }
                last.push_str(w);
            }
        }
        lines
    };
    let lines = greedy(max);
    let n = lines.len();
    let total = h.split_whitespace().collect::<Vec<_>>().join(" ").chars().count();
    let longest = h.split_whitespace().map(|w| w.chars().count()).max().unwrap_or(0);
    // The narrowest width that still needs no more lines.
    let best = (longest.max(total.div_ceil(n.max(1)))..=max).map(greedy).find(|l| l.len() <= n).unwrap_or(lines);
    best.join(r"\N")
}

fn rect(w: f64, h: f64) -> String {
    format!("m 0 0 l {w:.0} 0 l {w:.0} {h:.0} l 0 {h:.0}")
}

/// Progress bar, payoff flash and end card.
pub fn extra_events(look: &Look) -> Vec<String> {
    let mut ev = vec![];
    let d = look.dur;
    if look.progress && d > 1.0 {
        let bar = rect(W, 8.0);
        ev.push(format!(r"Dialogue: 6,{},{},Bar,,0,0,0,,{{\an7\pos(0,{})\p1\1c&HFFFFFF&\1a&HC8&}}{bar}", ts(0.0), ts(d), H - 8.0));
        ev.push(format!(r"Dialogue: 7,{},{},Bar,,0,0,0,,{{\an7\pos(0,{})\p1\1c{}&\fscx0\t(0,{},\fscx100)}}{bar}", ts(0.0), ts(d), H - 8.0, look.accent, (d * 1000.0).round()));
    }
    if let (Some(t), true) = (look.payoff, look.preset.flash) {
        ev.push(format!(r"Dialogue: 8,{},{},Bar,,0,0,0,,{{\an7\pos(0,0)\p1\1c&HFFFFFF&\1a&H80&\fad(0,220)}}{}", ts(t), ts((t + 0.25).min(d)), rect(W, H)));
    }
    let cta = look.cta.trim();
    if !cta.is_empty() && d > 4.0 {
        let a = d - 1.5;
        ev.push(format!(r"Dialogue: 8,{},{},Bar,,0,0,0,,{{\an7\pos(0,0)\p1\1c&H000000&\1a&HFF&\t(0,220,\1a&H78&)}}{}", ts(a), ts(d), rect(W, H)));
        let text = wrap(&clean(cta).to_uppercase(), 18);
        ev.push(format!(r"Dialogue: 9,{},{},Cta,,0,0,0,,{{\an5\pos(540,900)\3c{}&\fscx40\fscy40\t(0,180,\fscx108\fscy108)\t(180,300,\fscx100\fscy100)}}{text}", ts(a), ts(d), look.banner));
    }
    ev
}

/// The whole caption file: speech words (except where narration speaks), each narration line in its own style, the hook,
/// progress bar, flash and end card.
pub fn clip_ass(look: &Look, speech: &[Word], narration: &[Vec<Word>]) -> String {
    let p = &look.preset;
    let spans: Vec<(f64, f64)> = narration.iter().filter_map(|l| Some((l.first()?.t0, l.last()?.t1))).collect();
    let heard: Vec<Word> = speech.iter().filter(|w| w.t0 < look.dur && !spans.iter().any(|(a, b)| w.t0 < b + 0.1 && *a - 0.1 < w.t1)).cloned().collect();
    // Each run's captions end where the other run's next caption starts (a speech chunk is held 0.35 s after its last
    // word, which could otherwise run into a narration line, and the other way round).
    let narr_starts: Vec<f64> = spans.iter().map(|s| s.0).collect();
    let mut events = word_events_until(&heard, look, false, &narr_starts);
    for (k, l) in narration.iter().enumerate() {
        let others: Vec<f64> = heard.iter().map(|w| w.t0).chain(narr_starts.iter().enumerate().filter(|(j, _)| *j != k).map(|(_, t)| *t)).collect();
        events.extend(word_events_until(l, look, true, &others));
    }
    events.extend(hook_events(look));
    events.extend(extra_events(look));
    let black = "&H00000000";
    let shadow = "&H8C000000";
    let ital = if p.narr_italic { -1 } else { 0 };
    let styles = [
        format!("Style: Default,{},{},&H00FFFFFF,&H000000FF,{black},{shadow},-1,0,0,0,100,100,0,0,1,{},{},2,60,60,{},1", p.font, p.size, p.outline, p.shadow, look.margin_v),
        format!("Style: Narr,{},{},{},&H000000FF,{black},{shadow},-1,{ital},0,0,100,100,0,0,1,{},{},2,60,60,{},1", p.font, p.size * 9 / 10, ass_color(p.narr, "&H00FFFFFF"), p.outline, p.shadow, look.margin_v),
        format!("Style: Hook,Arial Black,{HOOK_SIZE},&H00FFFFFF,&H000000FF,{},&H00000000,-1,0,0,0,100,100,0,0,3,20,0,8,80,80,210,1", look.banner),
        "Style: Cta,Arial Black,76,&H00FFFFFF,&H000000FF,&H000000FF,&H00000000,-1,0,0,0,100,100,1,0,3,24,0,5,0,0,0,1".to_string(),
        "Style: Bar,Arial,10,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,7,0,0,0,1".to_string(),
    ];
    format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: {W}\nPlayResY: {H}\nWrapStyle: 2\nScaledBorderAndShadow: yes\n\n\
         [V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n{}\n\n\
         [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n{}\n",
        styles.join("\n"),
        events.join("\n")
    )
}

// ---------- listening ----------

/// Whisper with one word per piece (ffmpeg's whisper filter, else whisper-cli) -> `out_srt` in `dir`; returns the
/// speech words. The language setting is kept.
pub fn hear_words(dir: &Path, input: &str, out_srt: &str, lang: &str) -> Result<Vec<Word>> {
    let model = crate::settings::out_dir().join(".aiyt-tools").join("ggml-base.bin");
    if !model.exists() {
        anyhow::bail!("the Whisper model is not downloaded yet");
    }
    let lang: String = lang.chars().filter(|c| c.is_ascii_alphabetic()).take(8).collect();
    let lang = if lang.is_empty() { "auto".to_string() } else { lang };
    let filter = format!("whisper=model=../.aiyt-tools/ggml-base.bin:language={lang}:queue=3:destination={out_srt}:format=srt:max_len=1");
    let via_filter = crate::media::ffmpeg(dir, &["-i", input, "-vn", "-af", &filter, "-f", "null", "-"]);
    if via_filter.is_err() || !dir.join(out_srt).exists() {
        let exe = ["whisper-cli", "whisper-cpp"].into_iter().find(|b| crate::on_path(b)).ok_or_else(|| anyhow::anyhow!("no Whisper for word timing"))?;
        let wav = "words_in.wav";
        crate::media::ffmpeg(dir, &["-i", input, "-vn", "-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le", wav])?;
        let base = out_srt.strip_suffix(".srt").unwrap_or(out_srt);
        let m = model.to_string_lossy().to_string();
        let r = run(command(exe).current_dir(dir).args(["-m", &m, "-l", &lang, "-f", wav, "-osrt", "-of", base, "-np", "-ml", "1", "-sow"]), "Whisper");
        let _ = fs::remove_file(dir.join(wav));
        r?;
    }
    Ok(speech_words(&crate::tools::parse_srt(&fs::read_to_string(dir.join(out_srt)).unwrap_or_default())))
}

/// Loudness of `input`'s sound every 100 ms (dBFS, -90 for silence).
pub fn energy(dir: &Path, input: &str) -> Vec<f64> {
    let out = run(command("ffmpeg").current_dir(dir).args(["-v", "error", "-i", input, "-vn", "-ac", "1", "-ar", "8000", "-f", "s16le", "-"]), "ffmpeg");
    out.map(|b| pcm_energy(&b, 8000)).unwrap_or_default()
}

/// 16-bit little-endian mono PCM -> RMS level (dBFS) per 100 ms.
pub fn pcm_energy(bytes: &[u8], rate: usize) -> Vec<f64> {
    let step = (rate / 10).max(1);
    let samples: Vec<f64> = bytes.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f64 / 32768.0).collect();
    samples
        .chunks(step)
        .map(|c| {
            let rms = (c.iter().map(|x| x * x).sum::<f64>() / c.len() as f64).sqrt();
            if rms > 0.0 { (20.0 * rms.log10()).max(-90.0) } else { -90.0 }
        })
        .collect()
}

fn percentile(v: &[f64], q: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    s[((s.len() - 1) as f64 * q).round() as usize]
}

/// The payoff moment (clip seconds): the script's `payoff` (source seconds, from the HUD) if it lies inside the clip,
/// else the loudest moment of the clip's second half when it clearly stands out (a peak 9 dB over the clip's median).
pub fn payoff(script: &Value, start: f64, dur: f64, energy: &[f64]) -> Option<f64> {
    if let Some(p) = script["payoff"].as_f64() {
        let rel = p - start;
        return (rel >= 1.0 && rel <= dur - 1.0).then_some(rel);
    }
    let from = ((dur * 0.4) * 10.0) as usize;
    let to = (((dur - 1.5) * 10.0) as usize).min(energy.len());
    if to <= from + 3 {
        return None;
    }
    // Smoothed over 300 ms so a single click does not count.
    let smooth: Vec<(usize, f64)> = (from..to).map(|i| (i, energy[i.saturating_sub(1)..(i + 2).min(energy.len())].iter().sum::<f64>() / 3.0)).collect();
    let (i, peak) = smooth.iter().copied().max_by(|a, b| a.1.total_cmp(&b.1))?;
    (peak - percentile(energy, 0.5) >= 9.0).then_some(i as f64 / 10.0)
}

// ---------- narration ----------

/// Where each narration line starts (clip seconds). `wants`: (wanted start, length) in time order. Each line may move up
/// to ±1.5 s to the spot that talks over the least in-game speech, then the quietest source sound, then the smallest
/// shift; lines never overlap each other and stay inside the clip.
pub fn place_lines(wants: &[(f64, f64)], speech: &[Word], energy: &[f64], dur: f64) -> Vec<f64> {
    let (lo, hi) = (percentile(energy, 0.1), percentile(energy, 0.95));
    let loud = |t: f64| {
        let i = (t * 10.0) as usize;
        energy.get(i).map_or(0.0, |e| ((e - lo) / (hi - lo).max(1.0)).clamp(0.0, 1.0))
    };
    let mut out: Vec<f64> = vec![];
    let mut busy_until = f64::MIN;
    for &(want, len) in wants {
        let latest = (dur - len - 0.5).max(0.0);
        let mut best: Option<(f64, f64)> = None;
        for k in -30..=30 {
            let t = want + k as f64 * 0.05;
            if t < 0.0 || t > latest || t < busy_until + 0.25 {
                continue;
            }
            let talk: f64 = speech.iter().map(|w| ((t + len + 0.15).min(w.t1) - (t - 0.15).max(w.t0)).max(0.0)).sum();
            let n = (len * 10.0).ceil().max(1.0) as usize;
            let noise = (0..n).map(|j| loud(t + j as f64 * 0.1)).sum::<f64>() / n as f64;
            let cost = talk * 4.0 + noise + (t - want).abs() * 0.15;
            if best.is_none_or(|b| cost < b.1 - 1e-9) {
                best = Some((t, cost));
            }
        }
        // No spot inside the clip after the previous line: placed as late as allowed (the caller then drops a line
        // that does not fit before the end). Never clamp with min > max, which panics.
        let t = best.map_or(want.min(latest).max(busy_until + 0.25).max(0.0), |b| b.0);
        busy_until = t + len;
        out.push(t);
    }
    out
}

/// atempo for a narration line of `words` words lasting `secs`: commentary that drags (under 2.6 words a second) is
/// sped up towards 2.9, a rushed line (over 3.6) slowed towards 3.3; never more than 15 % / 8 %.
pub fn fit_tempo(words: usize, secs: f64) -> f64 {
    if words < 3 || secs <= 0.0 {
        return 1.0;
    }
    let wps = words as f64 / secs;
    if wps < 2.6 {
        (2.9 / wps).min(1.15)
    } else if wps > 3.6 {
        (3.3 / wps).max(0.92)
    } else {
        1.0
    }
}

/// The Kokoro pace for clip commentary: the channel's own pace if set, else a touch quicker than story narration.
pub fn kokoro_pace(channel_pace: f64) -> f64 {
    if channel_pace > 0.0 && (channel_pace - 1.0).abs() > 1e-6 { channel_pace } else { 0.95 }
}

/// The audio graph for the clip's sound: input 0 = the clip (`game` = it has sound), inputs 1..n = the narration lines
/// starting at `starts`. Each line is brought to -16 LUFS; the game sound is brought near -20 LUFS by `game_gain` dB
/// and dips smoothly under the narration (sidechaincompress: 30 ms attack, 450 ms release) instead of a hard step.
/// Output: [a].
pub fn duck_filter(starts: &[f64], game: bool, game_gain: f64) -> String {
    let st = "aresample=48000,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo";
    let g = if game { format!("[0:a]{st},volume={game_gain:.2}dB[g]") } else { format!("anullsrc=r=48000:cl=stereo[g]") };
    if starts.is_empty() {
        return format!("{g};[g]anull[a]");
    }
    let mut f = g;
    for (k, a) in starts.iter().enumerate() {
        f += &format!(";[{}:a]loudnorm=I=-16:TP=-2:LRA=7,{st},adelay={}:all=1[n{k}]", k + 1, (a * 1000.0).round() as u64);
    }
    let lines: String = (0..starts.len()).map(|k| format!("[n{k}]")).collect();
    let nar = if starts.len() == 1 { format!(";{lines}apad[nar]") } else { format!(";{lines}amix=inputs={}:duration=longest:normalize=0,apad[nar]", starts.len()) };
    f += &nar;
    f += ";[nar]asplit=2[sc][nv];[g][sc]sidechaincompress=threshold=0.012:ratio=9:attack=30:release=450:knee=3:makeup=1[d];[d][nv]amix=inputs=2:duration=first:normalize=0[a]";
    f
}

/// Measured loudness from ffmpeg's loudnorm `print_format=json` output: (input_i, input_tp, input_lra, input_thresh,
/// target_offset).
pub fn parse_loudnorm(stderr: &str) -> Option<[f64; 5]> {
    let a = stderr.rfind('{')?;
    let b = stderr[a..].find('}')? + a + 1;
    let v: Value = serde_json::from_str(&stderr[a..b]).ok()?;
    let f = |k: &str| v[k].as_str().and_then(|x| x.trim().parse::<f64>().ok()).filter(|x| x.is_finite());
    Some([f("input_i")?, f("input_tp")?, f("input_lra")?, f("input_thresh")?, f("target_offset")?])
}

/// The loudness a loudnorm pass made (`output_i` of its JSON report).
pub fn output_lufs(stderr: &str) -> Option<f64> {
    let a = stderr.rfind('{')?;
    let b = stderr[a..].find('}')? + a + 1;
    let v: Value = serde_json::from_str(&stderr[a..b]).ok()?;
    v["output_i"].as_str()?.trim().parse::<f64>().ok().filter(|x| x.is_finite())
}

/// Measures `file`'s loudness (any ffmpeg input, with an optional audio filter in front).
pub fn measure(dir: &Path, file: &str, pre: &str) -> Option<[f64; 5]> {
    let af = format!("{pre}{}loudnorm=I={TARGET_LUFS}:TP=-1.5:LRA=11:print_format=json", if pre.is_empty() { "" } else { "," });
    let (_, err) = run_full(command("ffmpeg").current_dir(dir).args(["-hide_banner", "-nostats", "-i", file, "-vn", "-af", &af, "-f", "null", "-"]), "ffmpeg").ok()?;
    parse_loudnorm(&String::from_utf8_lossy(&err))
}

/// The second, exact loudnorm pass to TARGET_LUFS from a measurement (linear: the mix keeps its dynamics).
pub fn loudnorm_exact(m: &[f64; 5]) -> String {
    format!(
        "loudnorm=I={TARGET_LUFS}:TP=-1.5:LRA=11:measured_I={:.2}:measured_TP={:.2}:measured_LRA={:.2}:measured_thresh={:.2}:offset={:.2}:linear=true",
        m[0], m[1], m[2], m[3], m[4]
    )
}

// ---------- the picture ----------

/// The punch-in at `at` (clip seconds) as a filter from `input` (a label like "[fr]") to [z]: ~1.9 s where the picture eases in to `zoom` and back
/// out. Only those frames go through the zoom (upscaled first so the slow zoom does not wobble), the rest pass untouched.
pub fn punch_in(input: &str, at: f64, zoom: f64, dur: f64) -> Option<String> {
    if zoom <= 1.0 || at < 0.5 || at > dur - 1.0 {
        return None;
    }
    let a = (at - 0.15).max(0.0);
    let b = (a + 1.9).min(dur);
    let len = b - a;
    let ease = |x: String| format!("({x})*({x})*(3-2*({x}))");
    let up = ease("clip((it-0.1)/0.28,0,1)".into());
    let down = ease(format!("clip((it-{:.2})/0.35,0,1)", len - 0.4));
    let z = format!("1+{:.3}*{up}*(1-{down})", zoom - 1.0);
    Some(format!(
        "{input}split[zp][zq];[zq]trim=start={a:.3}:end={b:.3},setpts=PTS-STARTPTS,scale={}:{},zoompan=z='{z}':d=1:s={}x{}:fps=30:x='iw/2-iw/zoom/2':y='ih/2-ih/zoom/2',setpts=PTS+{a:.3}/TB[zz];[zp][zz]overlay=eof_action=pass:enable='between(t,{a:.3},{b:.3})'[z]",
        W * 2.0, H * 2.0, W, H
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ws(list: &[(f64, f64, &str)]) -> Vec<Word> {
        list.iter().map(|(a, b, t)| word(*a, *b, t)).collect()
    }

    fn look(style: &str) -> Look {
        Look::new(&crate::settings::Settings::default(), style, "", 420, 20.0)
    }

    fn dialogues(ass: &str) -> Vec<&str> {
        ass.lines().filter(|l| l.starts_with("Dialogue:")).collect()
    }

    #[test]
    fn hook_lines_are_balanced() {
        assert_eq!(wrap("THE EDIT THAT GAVE IT AWAY", 22), r"THE EDIT THAT\NGAVE IT AWAY");
        assert_eq!(wrap("WAS THAT REALLY A WIN?", 22), "WAS THAT REALLY A WIN?");
        assert_eq!(wrap("SUPERCALIFRAGILISTICEXPIALIDOCIOUS WIN", 22), r"SUPERCALIFRAGILISTICEXPIALIDOCIOUS\NWIN");
    }

    #[test]
    fn presets_parse_and_default_to_gaming() {
        assert_eq!(preset("Clean").name, "clean");
        assert_eq!(preset(" BOLD ").name, "bold");
        assert_eq!(preset("").name, "gaming");
        assert_eq!(preset("neon").name, "gaming");
        assert_eq!((preset_name("Gaming"), preset_name("clean"), preset_name("nope"), preset_name("")), ("gaming", "clean", "", ""));
        for p in PRESETS.map(preset) {
            assert!(p.lines <= 2 && (2..=3).contains(&p.line_words) && p.zoom >= 1.0 && p.zoom <= 1.1 && p.pop > 100, "{p:?}");
        }
        assert!(preset("clean").emphasis.is_empty() && !preset("clean").upper && !preset("clean").hook_keep);
        let s: crate::settings::Settings = serde_json::from_value(json!({})).unwrap();
        assert_eq!((s.clip_style.as_str(), s.clip_progress), ("gaming", true));
    }

    #[test]
    fn whisper_word_pieces_become_speech_words() {
        let p = |a: f64, t: &str| (a, a + 0.3, t.to_string());
        let pieces = vec![p(0.0, "[MUSIC]"), p(1.0, " Get"), p(1.3, "them"), p(1.6, "*sad"), p(1.9, "music*"), p(2.2, "off"), p(2.5, "- Move"), p(2.8, "[Music"), p(3.1, "playing]"), p(3.4, "out!"), p(3.7, "  "), p(4.0, "♪")];
        let w = speech_words(&pieces);
        assert_eq!(w.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(), ["Get", "them", "off", "Move", "out!"]);
        assert_eq!((w[0].t0, w[0].t1), (1.0, 1.3));
        // Segments without word timing: spread by length, in order, inside the segment, cues skipped.
        let s = split_words(&[(10.0, 12.0, "Go ahead, Hudson!".into()), (12.0, 13.0, "[applause]".into())]);
        assert_eq!(s.len(), 3);
        assert!(s[0].t0 == 10.0 && s.windows(2).all(|x| x[0].t1 <= x[1].t0 + 1e-9) && s[2].t1 <= 12.0 + 1e-9, "{s:?}");
        let segs = segments(&ws(&[(0.0, 0.3, "Here"), (0.3, 0.6, "we"), (0.6, 0.9, "go!"), (1.0, 1.3, "Next"), (3.0, 3.3, "later")]));
        assert_eq!(segs.iter().map(|x| x.2.as_str()).collect::<Vec<_>>(), ["Here we go!", "Next", "later"]);
        assert!(to_srt(&segs).starts_with("1\n00:00:00,000 --> 00:00:00,900\nHere we go!\n\n2\n"));
    }

    #[test]
    fn key_words_are_emphasised() {
        for (w, start, yes) in [("360", false, true), ("$1,250", false, true), ("Hudson!", false, true), ("Hudson", true, false), ("I'm", false, false), ("I", false, false), ("insane", true, true), ("CLUTCH", true, true), ("the", false, false), ("OK", false, false), ("Victory.", true, true), ("We", false, false), ("There's", false, false), ("Elton", false, true)] {
            assert_eq!(emphasis(w, start), yes, "{w}");
        }
    }

    #[test]
    fn captions_break_into_short_lines_of_two_or_three_words() {
        let p = preset("gaming");
        let w = ws(&[(0.0, 0.2, "There's"), (0.2, 0.4, "a"), (0.4, 0.6, "difference"), (0.6, 0.8, "between"), (0.8, 1.0, "winning"), (1.0, 1.2, "a"), (1.2, 1.4, "fight."), (1.4, 1.6, "Move"), (2.6, 2.8, "out!")]);
        let c = chunks(&w, &p);
        // A sentence ends a chunk; a pause (1 s before "out!") too; no line over 3 words or 2 lines.
        assert!(c.iter().all(|ch| ch.len() <= 2 && ch.iter().all(|l| !l.is_empty() && l.len() <= 3)), "{c:?}");
        assert!(c.iter().any(|ch| ch.iter().flatten().last() == Some(&6)), "{c:?}");
        assert_eq!(c[c.len() - 2], vec![vec![7]]);
        assert_eq!(c.last().unwrap(), &vec![vec![8]]);
        assert_eq!(c.iter().flatten().flatten().copied().collect::<Vec<_>>(), (0..9).collect::<Vec<_>>());
        for ch in &c {
            for l in ch {
                let t = l.iter().map(|i| shown(&p, &w[*i].text)).collect::<Vec<_>>().join(" ");
                assert!(l.len() == 1 || text_px(&p, &t, p.size as f64) <= SAFE_W, "{t}");
            }
        }
        // Bold: one line per chunk.
        assert!(chunks(&w, &preset("bold")).iter().all(|ch| ch.len() == 1));
    }

    #[test]
    fn each_word_lights_up_in_turn() {
        let l = look("gaming");
        let w = ws(&[(1.0, 1.4, "Go"), (1.5, 1.9, "ahead,"), (2.0, 2.6, "Hudson!")]);
        let ev = word_events(&w, &l, false);
        assert_eq!(ev.len(), 3, "{ev:#?}");
        // Back to back: each event runs to the next word's start; the last holds a moment after the word.
        assert!(ev[0].starts_with("Dialogue: 1,0:00:01.00,0:00:01.50,Default,"), "{}", ev[0]);
        assert!(ev[1].starts_with("Dialogue: 1,0:00:01.50,0:00:02.00,"), "{}", ev[1]);
        assert!(ev[2].starts_with("Dialogue: 1,0:00:02.00,0:00:02.95,"), "{}", ev[2]);
        // The active word: accent colour + a scale pop that settles; the others plain or emphasised.
        let accent = format!(r"{{\1c{}&\fscx116\fscy116\t(0,140,\fscx108\fscy108)}}GO{{\1c&H00FFFFFF&\fscx100\fscy100}}", l.accent);
        assert!(ev[0].contains(&accent), "{}", ev[0]);
        assert!(ev[0].contains(r"{\1c&H0088FF4D&}HUDSON!{\1c&H00FFFFFF&}"), "{}", ev[0]); // a name: emphasis colour
        assert!(ev[2].contains(&format!(r"{{\1c{}&\fscx116", l.accent)) && ev[2].ends_with(r"HUDSON!{\1c&H00FFFFFF&\fscx100\fscy100}"), "{}", ev[2]);
        // Slides in once, then holds still at the HUD-safe height (1920 - 420).
        assert!(ev[0].contains(r"\an2\move(540,1518,540,1500,0,110)\fad(80,0)") && ev[1].contains(r"\an2\pos(540,1500)"), "{ev:#?}");
        // "ahead," ends a line: two lines.
        assert!(ev[0].contains(r"AHEAD,\N"), "{}", ev[0]);
        // Clean: sentence case, no emphasis colour.
        let c = word_events(&w, &look("clean"), false);
        assert!(c[0].contains("}Go{") && c[0].contains(r"\NHudson!") && !c[0].contains("88FF4D"), "{}", c[0]);
    }

    #[test]
    fn narration_has_its_own_style_and_speech_under_it_is_not_captioned() {
        let mut l = look("gaming");
        l.hook = "Was that really a win?".into();
        let speech = ws(&[(0.5, 0.9, "before"), (2.2, 2.6, "overlaps"), (6.0, 6.4, "after")]);
        let nar = narration_words("Watch the left lane.", 2.0, 2.0);
        assert_eq!(nar.len(), 4);
        assert!(nar[0].t0 == 2.0 && nar[3].t1 <= 4.0 + 1e-9);
        let ass = clip_ass(&l, &speech, &[nar]);
        let d = dialogues(&ass);
        assert!(d.iter().any(|x| x.contains(",Narr,") && x.contains("WATCH")), "{ass}");
        assert!(ass.contains("BEFORE") && ass.contains("AFTER") && !ass.contains("OVERLAPS"), "{ass}");
        assert!(ass.contains("Style: Narr,Arial Black,79,&H00FFE79B,") && ass.contains(",-1,-1,0,0,100,100"), "{ass}"); // italic, its own colour
        assert!(ass.contains(",2,60,60,420,1") && ass.contains("WrapStyle: 2"), "{ass}");
        // Hook: animates in, then shrinks to the top and stays (Gaming) or fades out (Clean).
        let hook: Vec<&&str> = d.iter().filter(|x| x.contains(",Hook,")).collect();
        assert_eq!(hook.len(), 2);
        assert!(hook[0].starts_with("Dialogue: 5,0:00:00.00,0:00:03.00,Hook") && hook[0].contains(r"\move(540,280,540,220,0,260)\fscx70\fscy70\t(0,260,0.6,\fscx100\fscy100)"), "{}", hook[0]);
        assert!(hook[0].ends_with(r"WAS THAT\NREALLY A WIN?") && !hook[0].split(r"\fs").any(|x| x.starts_with(|c: char| c.is_ascii_digit())), "{}", hook[0]); // wrapped to fit the safe width
        assert!(hook[1].contains(",0:00:20.00,Hook") && hook[1].contains(r"\fscx62"), "{}", hook[1]);
        let mut c = look("clean");
        c.hook = "Hi there".into();
        let fade = hook_events(&c);
        assert!(fade[1].contains(r"\fad(0,400)") && fade[1].contains(",0:00:03.40,"), "{fade:?}");
        assert!(hook_events(&look("gaming")).is_empty());
    }

    #[test]
    fn progress_bar_flash_and_end_card() {
        let mut l = look("gaming");
        assert_eq!(extra_events(&l).len(), 2); // the bar's track and the bar
        assert!(extra_events(&l)[1].contains(r"\fscx0\t(0,20000,\fscx100)}m 0 0 l 1080 0 l 1080 8 l 0 8"), "{:?}", extra_events(&l));
        l.progress = false;
        assert!(extra_events(&l).is_empty());
        l.payoff = Some(12.0);
        l.cta = "Follow for part 2".into();
        let ev = extra_events(&l);
        assert!(ev[0].starts_with("Dialogue: 8,0:00:12.00,0:00:12.25,") && ev[0].contains(r"\fad(0,220)"), "{ev:?}");
        assert!(ev[1].starts_with("Dialogue: 8,0:00:18.50,0:00:20.00,") && ev[2].starts_with("Dialogue: 9,0:00:18.50,0:00:20.00,Cta") && ev[2].ends_with("FOLLOW FOR PART 2"), "{ev:?}");
        l.preset = preset("clean"); // no flash in Clean
        assert_eq!(extra_events(&l).len(), 2);
        l.cta = " ".into();
        assert!(extra_events(&l).is_empty());
    }

    #[test]
    fn narration_goes_into_the_quiet_gaps() {
        // Speech 2-4 s and 6-9 s; a 1.5 s line wanted at 3.0 fits the 4-6 s gap (shifted +1.2 s).
        let speech = ws(&[(2.0, 4.0, "talking"), (6.0, 9.0, "more")]);
        let quiet = vec![-40.0; 200];
        let at = place_lines(&[(3.0, 1.5)], &speech, &quiet, 20.0);
        assert!((at[0] - 4.2).abs() < 0.11, "{at:?}");
        // Never more than 1.5 s away, even if it must talk over something.
        let busy = ws(&[(0.0, 20.0, "nonstop")]);
        let at = place_lines(&[(10.0, 2.0)], &busy, &quiet, 20.0);
        assert!((at[0] - 10.0).abs() <= 1.5 + 1e-9, "{at:?}");
        // With no speech, the quieter sound wins: loud 5-7 s, quiet after.
        let mut e = vec![-40.0; 200];
        e.iter_mut().take(70).skip(50).for_each(|x| *x = -8.0);
        let at = place_lines(&[(5.5, 1.0)], &[], &e, 20.0);
        assert!(at[0] + 1.0 <= 5.1 || at[0] >= 6.9, "{at:?}"); // before or after the loud part, not in it
        // Lines never overlap each other and stay inside the clip.
        let at = place_lines(&[(1.0, 3.0), (2.0, 2.0), (19.5, 2.0)], &[], &quiet, 20.0);
        assert!(at[1] >= at[0] + 3.0 + 0.25 - 1e-9 && at[2] + 2.0 <= 20.0 - 0.2 + 1e-9, "{at:?}");
    }

    #[test]
    fn narration_pace_and_loudness() {
        assert_eq!(fit_tempo(10, 3.5), 1.0); // 2.9 words/s: natural
        assert!((fit_tempo(10, 5.0) - 1.15).abs() < 1e-9); // 2 words/s drags: sped up, at most 15 %
        assert!((fit_tempo(10, 4.0) - 1.16).abs() < 0.02 || fit_tempo(10, 4.0) == 1.15);
        assert!((fit_tempo(15, 3.5) - 0.92).abs() < 1e-9); // rushed: slowed, at most 8 %
        assert_eq!(fit_tempo(2, 3.0), 1.0);
        assert_eq!((kokoro_pace(1.0), kokoro_pace(0.0), kokoro_pace(1.2)), (0.95, 0.95, 1.2));
        let err = "[Parsed_loudnorm_0 @ 0x1]\n{\n\t\"input_i\" : \"-23.41\",\n\t\"input_tp\" : \"-4.02\",\n\t\"input_lra\" : \"7.10\",\n\t\"input_thresh\" : \"-33.70\",\n\t\"output_i\" : \"-14.1\",\n\t\"target_offset\" : \"0.12\"\n}\n";
        let m = parse_loudnorm(err).unwrap();
        assert_eq!(m, [-23.41, -4.02, 7.10, -33.70, 0.12]);
        assert!(loudnorm_exact(&m).contains("I=-14:TP=-1.5:LRA=11:measured_I=-23.41:measured_TP=-4.02:measured_LRA=7.10:measured_thresh=-33.70:offset=0.12:linear=true"));
        assert!(parse_loudnorm("{\"input_i\" : \"-inf\"}").is_none() && parse_loudnorm("nothing").is_none());
        assert_eq!(output_lufs(err), Some(-14.1));
    }

    #[test]
    fn ducking_is_a_smooth_sidechain_not_a_volume_step() {
        let f = duck_filter(&[0.0, 10.5], true, 3.0);
        assert!(f.starts_with("[0:a]aresample=48000,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume=3.00dB[g]"), "{f}");
        assert!(f.contains("[1:a]loudnorm=I=-16:TP=-2:LRA=7,") && f.contains("adelay=0:all=1[n0]") && f.contains("[2:a]loudnorm") && f.contains("adelay=10500:all=1[n1]"), "{f}");
        assert!(f.contains("[n0][n1]amix=inputs=2:duration=longest:normalize=0,apad[nar];[nar]asplit=2[sc][nv]"), "{f}");
        assert!(f.contains("[g][sc]sidechaincompress=threshold=0.012:ratio=9:attack=30:release=450:knee=3:makeup=1[d]"), "{f}");
        assert!(f.ends_with("[d][nv]amix=inputs=2:duration=first:normalize=0[a]") && !f.contains("volume='if("), "{f}");
        assert!(duck_filter(&[2.0], true, 0.0).contains("[n0]apad[nar]"));
        assert!(duck_filter(&[2.0], false, 0.0).starts_with("anullsrc=r=48000:cl=stereo[g]"));
        assert!(duck_filter(&[], true, -2.0).ends_with("volume=-2.00dB[g];[g]anull[a]"));
    }

    #[test]
    fn the_payoff_punch_in() {
        let e: Vec<f64> = (0..300).map(|i| if (220..224).contains(&i) { -6.0 } else { -30.0 }).collect();
        assert_eq!(payoff(&json!({"payoff": 1111.0}), 1082.0, 38.0, &e), Some(29.0)); // HUD time from the script
        assert_eq!(payoff(&json!({"payoff": 1500.0}), 1082.0, 38.0, &e), None); // outside the clip: none
        let p = payoff(&json!({}), 0.0, 30.0, &e).unwrap(); // else a loudness peak that stands out
        assert!((22.0..22.4).contains(&p), "{p}");
        assert_eq!(payoff(&json!({}), 0.0, 30.0, &[-30.0; 300]), None); // flat: skipped
        let z = punch_in("[fr]", 20.0, 1.08, 38.0).unwrap();
        assert!(z.starts_with("[fr]split[zp][zq];[zq]trim=start=19.850:end=21.750,setpts=PTS-STARTPTS,scale=2160:3840,zoompan=z='1+0.080*"), "{z}");
        assert!(z.contains(":d=1:s=1080x1920:fps=30:") && z.ends_with("overlay=eof_action=pass:enable='between(t,19.850,21.750)'[z]"), "{z}");
        assert!(punch_in("[fr]", 20.0, 1.0, 38.0).is_none() && punch_in("[fr]", 37.5, 1.08, 38.0).is_none());
        assert_eq!(pcm_energy(&[0, 0, 0, 0], 20), vec![-90.0]);
        let full: Vec<u8> = (0..20).flat_map(|_| i16::MAX.to_le_bytes()).collect();
        assert!(pcm_energy(&full, 100)[0] > -0.1);
    }
}

#[cfg(test)]
#[test]
fn captions_under_the_picture_stay_under_it() {
    let w: Vec<Word> = ["Go", "ahead,", "Hudson!", "Move", "out", "now"].iter().enumerate().map(|(i, t)| word(i as f64 * 0.3, i as f64 * 0.3 + 0.25, t)).collect();
    // 16:9 picture (bottom at 1264): two lines fit between it and the bottom overlay; the block sits at 1500.
    let mut l = Look::new(&crate::settings::Settings::default(), "gaming", "", 420, 10.0);
    l.below_picture(1264.0);
    assert_eq!(l.preset.lines, 2);
    assert!(word_events(&w, &l, false).iter().all(|e| e.contains("540,1500")), "{:?}", word_events(&w, &l, false));
    // 4:3 picture (bottom at 1365): one line per chunk, still at 1500 and never above the picture's edge.
    let mut l = Look::new(&crate::settings::Settings::default(), "gaming", "", 420, 10.0);
    l.below_picture(1365.0);
    assert_eq!(l.preset.lines, 1);
    let ev = word_events(&w, &l, false);
    assert!(ev.iter().all(|e| e.contains("540,1500") && !e.contains(r"\N")), "{ev:?}");
    // A very low limit lowers the chunk below it, but never into the platform's bottom bar.
    l.top_min = 1450.0;
    assert!(word_events(&w, &l, false)[0].contains("540,1500"), "{:?}", word_events(&w, &l, false));
}

/// The hook and captions stay out of the platform UI: below the top status/tabs, left of the right rail, above the
/// bottom bar, whatever the preset, margin or text.
#[cfg(test)]
#[test]
fn hook_and_captions_stay_out_of_platform_ui() {
    assert_eq!(SAFE_W, 800.0);
    assert!(540.0 + SAFE_W / 2.0 <= W - SAFE_RIGHT, "centred captions end left of the rail");
    let words: Vec<Word> = "Supercalifragilisticexpialidocious absolutely WONDERFUL moment right there".split(' ').enumerate().map(|(i, t)| word(i as f64 * 0.4, i as f64 * 0.4 + 0.3, t)).collect();
    let num = |e: &str, key: &str| -> Vec<f64> {
        let a = e.find(key).unwrap() + key.len();
        e[a..e[a..].find(')').unwrap() + a].split(',').map(|x| x.parse().unwrap()).collect()
    };
    for style in PRESETS {
        for margin in [420, 560, 760, 960] {
            let mut l = Look::new(&crate::settings::Settings::default(), style, "", margin, 10.0);
            l.hook = "This is a very long hook that keeps going and going on".into();
            let ev = word_events(&words, &l, false);
            for e in &ev {
                // Bottom-anchored (\an2) at y: the text's foot never reaches the bottom bar; its top stays under the top zone.
                let y = if e.contains(r"\pos(") { num(e, r"\pos(")[1] } else { num(e, r"\move(")[3] };
                assert!(y <= H - SAFE_BOTTOM, "{style} {margin}: {e}");
                assert!(y - l.preset.lines as f64 * line_h(&l.preset) >= SAFE_TOP, "{style} {margin}: {e}");
                // Each line fits the safe width at the size it is drawn (\fs when a lone word is too wide).
                let size = e.split(r"\fs").skip(1).find(|x| x.starts_with(|c: char| c.is_ascii_digit())).map(|x| x.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<f64>().unwrap()).unwrap_or(l.preset.size as f64);
                let (mut text, mut depth) = (String::new(), 0);
                for ch in e.splitn(10, ',').nth(9).unwrap().chars() {
                    match ch {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        c if depth == 0 => text.push(c),
                        _ => {}
                    }
                }
                for line in text.split(r"\N") {
                    assert!(text_px(&l.preset, line, size) <= SAFE_W + 0.5, "{style}: {line} at {size}");
                }
            }
            for c in chunks(&words, &l.preset) {
                for line in c {
                    let t = line.iter().map(|i| shown(&l.preset, &words[*i].text)).collect::<Vec<_>>().join(" ");
                    let px = text_px(&l.preset, &t, l.preset.size as f64);
                    // A lone long word is drawn smaller (\fs) so that it fits too.
                    assert!(line.len() == 1 || px <= SAFE_W, "{style}: {t}");
                }
            }
            let hook = hook_events(&l);
            assert!(!hook.is_empty());
            for h in &hook {
                let y = if h.contains(r"\move(") { num(h, r"\move(")[3] } else { num(h, r"\pos(")[1] };
                assert!(y - HOOK_PAD >= SAFE_TOP, "the hook's box starts below the top zone: {h}");
                if h.contains(r"\move(") {
                    assert!(num(h, r"\move(")[1] - HOOK_PAD >= SAFE_TOP, "it slides in from inside the safe area: {h}");
                }
                let fs = h.split(r"\fs").skip(1).find(|x| x.starts_with(|c: char| c.is_ascii_digit())).map(|x| x.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<f64>().unwrap()).unwrap_or(HOOK_SIZE);
                let text = h.rsplit('}').next().unwrap();
                let hp = Preset { font: "Arial Black", upper: true, ..l.preset.clone() };
                let widest = text.split(r"\N").map(|t| text_px(&hp, t, fs)).fold(0.0, f64::max);
                assert!(widest + 2.0 * HOOK_PAD <= SAFE_W + 0.5, "the hook box fits the safe width: {widest} {h}");
            }
        }
    }
}

#[cfg(test)]
#[test]
fn two_late_lines_never_crash_the_placement() {
    let at = place_lines(&[(31.0, 3.8), (31.2, 3.8)], &[], &[], 36.0);
    assert_eq!(at.len(), 2);
    assert!(at[0] + 3.8 <= 36.0 - 0.5 + 1e-9, "{at:?}");
    assert!(at[1] >= at[0] + 3.8, "{at:?}"); // after the first; too late to fit, so the caller drops it
}

/// B13: auto-caption censor marks never reach the screen (captions or hook).
#[cfg(test)]
#[test]
fn censor_marks_are_stripped() {
    assert_eq!(strip_censor(r"Holy [\h__\h] bro"), "Holy bro");
    assert_eq!(strip_censor("Holy [__] bro"), "Holy bro");
    assert_eq!(strip_censor("what the [ __ ] was that"), "what the was that");
    assert_eq!(strip_censor("Holy [h__h] bro"), "Holy bro");
    assert_eq!(strip_censor("[__]"), "");
    assert_eq!(strip_censor("keep [Music] and [a_b] and [h] and [ ]"), "keep [Music] and [a_b] and [h] and [ ]");
    assert_eq!(strip_censor("open [ bracket"), "open [ bracket");
    let w = split_words(&[(0.0, 2.0, r"Holy [\h__\h] bro".into())]);
    assert_eq!(w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Holy", "bro"]);
    let mut s = crate::settings::Settings::default();
    s.style_hook = true;
    let l = Look::new(&s, "gaming", r"Holy [\h__\h] bro", 420, 10.0);
    assert_eq!(l.hook, "Holy bro");
    assert!(!clip_ass(&l, &w, &[]).contains("__"));
}

/// B7: a speech chunk is held after its last word, but never into a narration line (and narration never into speech).
#[cfg(test)]
#[test]
fn speech_and_narration_captions_never_overlap() {
    let l = Look::new(&crate::settings::Settings::default(), "gaming", "", 420, 30.0);
    // Speech ends 0.2 s before narration starts (the regression's rank 5 at 11.50 s); more speech 0.15 s after it ends.
    let speech: Vec<Word> = [(10.6, 11.0, "watch"), (11.0, 11.3, "this"), (14.15, 14.5, "after")].iter().map(|(a, b, t)| word(*a, *b, t)).collect();
    let nar = narration_words("He planned this all along", 11.5, 2.5);
    let ass = clip_ass(&l, &speech, &[nar]);
    let spans: Vec<(f64, f64, bool)> = ass
        .lines()
        .filter(|x| x.starts_with("Dialogue: 1,"))
        .map(|x| {
            let f: Vec<&str> = x.splitn(5, ',').collect();
            let t = |s: &str| {
                let p: Vec<f64> = s.split(':').map(|v| v.parse().unwrap()).collect();
                p[0] * 3600.0 + p[1] * 60.0 + p[2]
            };
            (t(f[1]), t(f[2]), f[3] == "Narr")
        })
        .collect();
    assert!(spans.iter().any(|s| s.2) && spans.iter().any(|s| !s.2), "{ass}");
    for a in spans.iter().filter(|s| !s.2) {
        for b in spans.iter().filter(|s| s.2) {
            assert!(a.1 <= b.0 + 1e-6 || b.1 <= a.0 + 1e-6, "speech {a:?} overlaps narration {b:?}");
        }
    }
}

/// B7: speech and narration captions never show at the same time (the regression's rank 5 at 11.50-11.67 s and rank 1
/// at 18.05-18.29 s / 23.45-23.67 s had both on screen).
#[cfg(test)]
#[test]
fn speech_and_narration_captions_never_overlap_regression_ranks() {
    let look = Look::new(&crate::settings::Settings::default(), "gaming", "", 420, 30.0);
    // Speech right up to the narration, and starting right after it.
    let speech = split_words(&[(9.0, 11.4, "you could parry in this game".into()), (11.5, 12.0, "yes".into()), (14.2, 16.0, "oh my god bro".into()), (16.6, 18.0, "keep going".into())]);
    let narr = vec![narration_words("He wants accountability", 11.67, 2.4)];
    let ass = clip_ass(&look, &speech, &narr);
    let t = |x: &str| -> f64 {
        let p: Vec<f64> = x.split(':').map(|v| v.parse().unwrap()).collect();
        p[0] * 3600.0 + p[1] * 60.0 + p[2]
    };
    let spans = |style: &str| -> Vec<(f64, f64)> { ass.lines().filter(|l| l.starts_with("Dialogue:") && l.split(',').nth(3) == Some(style)).map(|l| { let f: Vec<&str> = l.split(',').collect(); (t(f[1]), t(f[2])) }).collect() };
    let (sp, nr) = (spans("Default"), spans("Narr"));
    assert!(!sp.is_empty() && !nr.is_empty());
    for a in &sp {
        for b in &nr {
            assert!(a.1 <= b.0 + 1e-6 || b.1 <= a.0 + 1e-6, "speech {a:?} overlaps narration {b:?}");
        }
    }
}
