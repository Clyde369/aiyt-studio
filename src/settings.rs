use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

pub static CONFIG_DIR: OnceLock<PathBuf> = OnceLock::new();
pub static OUT_DIR: OnceLock<PathBuf> = OnceLock::new();

/// App settings, API keys and private tokens live here (per-user app data folder).
pub fn config_dir() -> &'static PathBuf {
    CONFIG_DIR.get().expect("config dir not initialised")
}

/// Every short gets its own folder in here (Videos\AIYT).
pub fn out_dir() -> &'static PathBuf {
    OUT_DIR.get().expect("output dir not initialised")
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    /// gemini | claude | codex | opencode | ollama
    pub writer: String,
    /// Optional model override for the writer (e.g. "sonnet", "gpt-5", "anthropic/claude-sonnet-4", "llama3.2:3b").
    pub writer_model: String,
    /// kokoro | piper | gemini | local. Per channel (with kokoro_voice and piper_voice); new channels: Kokoro Emma.
    pub voice: String,
    pub gemini_voice: String,
    /// Local Kokoro voice name, e.g. bf_emma (see tools::KOKORO_VOICES).
    pub kokoro_voice: String,
    /// Set once the channels that existed before voices became per channel were given their old voice (missing in
    /// older settings files, so that runs once; a new install has nothing to keep).
    #[serde(default)]
    pub voices_per_channel: bool,
    /// Where Kokoro runs: auto (GPU if an NVIDIA card is found, else CPU) | gpu (GPU only) | cpu.
    pub kokoro_device: String,
    /// Render videos on the NVIDIA GPU (NVENC): auto | off.
    pub gpu_encode: String,
    /// House style for every short: red hook banner on top + captions with an accent colour.
    pub style_hook: bool,
    pub style_hook_color: String,
    pub style_accent: String,
    /// Language for Whisper subtitles (auto-detect guessed wrong on music-heavy clips).
    pub caption_language: String,
    /// Caption and animation preset for clips from long videos: gaming | bold | clean (per channel; see clip_style).
    pub clip_style: String,
    /// A thin progress bar at the bottom of clips from long videos (per channel).
    pub clip_progress: bool,
    /// Percent of AI shorts that get a spoken subscribe call (+ animated button) at ~75%; the rest end on a comment question.
    pub cta_rate: u32,
    /// Let the app raise/lower `cta_rate` from your stats (retention and subscribers gained, CTA vs no CTA).
    pub cta_auto: bool,
    /// Piper voice name, e.g. en_US-lessac-medium (see tools::PIPER_VOICES).
    pub piper_voice: String,
    /// pexels | pixabay | ai | gradient
    pub visuals: String,
    pub seconds: u32,
    /// Optional folder of royalty-free music; a random track is mixed quietly under the voice.
    pub music_dir: String,
    pub gemini_key: String,
    pub pexels_key: String,
    pub pixabay_key: String,
    pub google_client_id: String,
    pub google_client_secret: String,
    pub gemini_text_model: String,
    pub gemini_tts_model: String,
    pub gemini_image_model: String,
    /// AI images (channel art, AI-visual shorts): flux (local, free) | gemini (paid key).
    pub image_model: String,
    pub ollama_host: String,
    /// All text (scripts, titles, research, replies) is written by a cloud AI you already have, never by a local model.
    pub cloud_text: bool,
    pub twitch_client_id: String,
    pub twitch_client_secret: String,
    /// Per-job AI choice: "script" | "research" | "clips" | "replies" -> writer + model. Missing = the default writer.
    pub task_models: std::collections::HashMap<String, TaskModel>,
    /// AI summary of the connected channel (niche, audience, style); added to every script prompt.
    pub channel_about: String,
    /// Short YouTube search query for this channel's niche (AI-derived once, editable).
    pub niche_query: String,
    pub auto: AutoPlan,
    /// YouTube channel id the app is working on (multi-channel); per-channel settings live in channels/<id>/profile.json.
    pub active_channel: String,
    /// Shorts revenue estimate: US$ earned per 1,000 views (YouTube Shorts RPM is usually about 0.03–0.10).
    pub rpm: f64,
    /// Post the AI engagement comment on every short once it is public.
    pub auto_comment: bool,
    /// Kokoro speaking pace: 1 = normal, above 1 = slower (stories set it per voice).
    pub kokoro_pace: f64,
    /// Story channel settings (animated story series instead of fact shorts).
    pub story: StoryPrefs,
    /// This channel's automations (Daily automation, Auto make & publish) post by themselves. Off: they make the shorts
    /// and leave them in the Library for you to approve.
    pub auto_publish: bool,
    /// Full autopilot for every channel (global, not per channel).
    pub autopilot: Autopilot,
    /// This channel's autopilot shorts a day (None = the autopilot's default, 0 = this channel is left out).
    pub pilot_per_day: Option<u32>,
    /// This channel's own making and posting hours ("" = the autopilot's).
    pub pilot_hours: String,
    pub pilot_post_hours: String,
    /// The autopilot works on this channel (None = not chosen yet: off, unless it ran every channel before).
    pub pilot_on: Option<bool>,
    /// This Mac makes the short itself because its PC is off: Mac-friendly engines only. Never saved.
    #[serde(skip)]
    pub mac_fallback: bool,
    /// This is a Mac running by itself (not a screen): Mac-friendly pictures, writer and subtitles. Never saved.
    #[serde(skip)]
    pub mac_local: bool,
}

/// Full autopilot: every channel keeps a day's worth of shorts (`per_day`) waiting to go live, posted between
/// `post_hours`; new ones are only made inside the making `hours` ("02:00-07:00, 20:00-00:00"; a range ending at or
/// before its start runs past midnight). Outside the making hours the app stays light.
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Autopilot {
    pub enabled: bool,
    pub per_day: u32,
    pub hours: String,
    pub post_hours: String,
    /// Minutes UTC is ahead of local time (JavaScript getTimezoneOffset()); South Africa until the app sets it.
    pub tz_offset_min: i64,
}

impl Default for Autopilot {
    fn default() -> Self {
        Self { enabled: false, per_day: 10, hours: "02:00-07:00, 20:00-00:00".into(), post_hours: "07:00-22:00".into(), tz_offset_min: -120 }
    }
}

/// A story channel makes animated story series: "fast" = drawn with code (seconds per picture), "slow" = AI pictures.
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct StoryPrefs {
    /// This channel makes stories (Autopilot and ⚡ Make 3 then make the next story parts).
    pub enabled: bool,
    /// pixel (8-bit pixel art) | fast (drawn with code) | slow (AI pictures)
    pub style: String,
    /// Target length of one part.
    pub seconds: u32,
    /// Slow style pictures: local (SDXL on this PC, free) | gemini (paid key).
    pub images: String,
    /// Kokoro voice of the narrator.
    pub narrator_voice: String,
    /// Parts in a new series (the last one resolves the story).
    pub parts: u32,
    /// Auto make & publish: keep making the next part and publishing it until YouTube's daily upload limit, then
    /// carry on once the limit resets (runs while the app is open, for every channel that has it on).
    pub autorun: bool,
}

impl Default for StoryPrefs {
    fn default() -> Self {
        Self { enabled: false, style: "pixel".into(), seconds: 45, images: "local".into(), narrator_voice: "bm_george".into(), parts: 10, autorun: false }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            writer: "gemini".into(),
            writer_model: String::new(),
            voice: "kokoro".into(),
            gemini_voice: "Puck".into(),
            kokoro_voice: "bf_emma".into(),
            voices_per_channel: true,
            kokoro_device: "auto".into(),
            gpu_encode: "auto".into(),
            style_hook: true,
            style_hook_color: "#FF2D55".into(),
            style_accent: "#FFD400".into(),
            caption_language: "en".into(),
            clip_style: "gaming".into(),
            clip_progress: true,
            cta_rate: 33,
            cta_auto: true,
            auto_publish: true,
            piper_voice: "en_US-lessac-medium".into(),
            visuals: "pexels".into(),
            seconds: 40,
            music_dir: String::new(),
            gemini_key: String::new(),
            pexels_key: String::new(),
            pixabay_key: String::new(),
            google_client_id: String::new(),
            google_client_secret: String::new(),
            gemini_text_model: "gemini-flash-latest".into(),
            gemini_tts_model: "gemini-3.8-flash-tts".into(),
            gemini_image_model: "gemini-3.1-flash-image".into(),
            image_model: "flux".into(),
            ollama_host: "http://localhost:11434".into(),
            cloud_text: true,
            twitch_client_id: String::new(),
            twitch_client_secret: String::new(),
            task_models: Default::default(),
            channel_about: String::new(),
            niche_query: String::new(),
            auto: AutoPlan::default(),
            active_channel: String::new(),
            rpm: 0.05,
            auto_comment: true,
            kokoro_pace: 1.0,
            story: StoryPrefs::default(),
            autopilot: Autopilot::default(),
            pilot_per_day: None,
            pilot_hours: String::new(),
            pilot_post_hours: String::new(),
            pilot_on: None,
            mac_fallback: false,
            mac_local: false,
        }
    }
}

/// Write via temp file + rename so a crash mid-save never leaves a half-written file (and lost keys). Each write has its
/// own temp file, so two writes of the same file at once never mix their halves.
pub fn write_atomic(path: &std::path::Path, data: &str) -> Result<()> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let tmp = path.with_extension(format!("{}.{n}.tmp", std::process::id()));
    fs::write(&tmp, data)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// Settings that belong to one YouTube channel (each channel keeps its own; switching swaps them).
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct ChannelProfile {
    pub channel_about: String,
    pub niche_query: String,
    pub auto: AutoPlan,
    pub style_hook: bool,
    pub style_hook_color: String,
    pub style_accent: String,
    pub clip_style: String,
    pub clip_progress: bool,
    pub cta_rate: u32,
    pub cta_auto: bool,
    pub story: StoryPrefs,
    pub auto_publish: bool,
    /// This channel's narration voice (a channel without one gets Kokoro Emma).
    pub voice: String,
    pub kokoro_voice: String,
    pub piper_voice: String,
    pub pilot_per_day: Option<u32>,
    pub pilot_hours: String,
    pub pilot_post_hours: String,
    pub pilot_on: Option<bool>,
}

impl Default for ChannelProfile {
    fn default() -> Self {
        Self::from(&Settings::default())
    }
}

impl From<&Settings> for ChannelProfile {
    fn from(s: &Settings) -> Self {
        Self {
            channel_about: s.channel_about.clone(), niche_query: s.niche_query.clone(), auto: s.auto.clone(), style_hook: s.style_hook,
            style_hook_color: s.style_hook_color.clone(), style_accent: s.style_accent.clone(), cta_rate: s.cta_rate, cta_auto: s.cta_auto,
            clip_style: s.clip_style.clone(), clip_progress: s.clip_progress,
            story: s.story.clone(),
            auto_publish: s.auto_publish,
            voice: s.voice.clone(), kokoro_voice: s.kokoro_voice.clone(), piper_voice: s.piper_voice.clone(),
            pilot_per_day: s.pilot_per_day,
            pilot_hours: s.pilot_hours.clone(),
            pilot_post_hours: s.pilot_post_hours.clone(),
            pilot_on: s.pilot_on,
        }
    }
}

/// The channel the app is working on (its id), cached for `channel_dir()`.
static ACTIVE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

thread_local! {
    /// A job pinned to the channel it was started for: everything it does (settings, login, files, uploads) stays on
    /// that channel even if the app is switched to another channel while it runs or waits in the queue.
    static PINNED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// The channel this code is working for: the job's pinned channel, else the one picked in the app.
pub fn active_channel() -> String {
    PINNED.with(|p| p.borrow().clone()).unwrap_or_else(|| ACTIVE.lock().unwrap().clone())
}

/// The channel picked in the app (the UI's channel), ignoring any job pin.
pub fn selected_channel() -> String {
    ACTIVE.lock().unwrap().clone()
}

/// Pins this thread to `id` until the guard is dropped (restoring the previous pin).
pub fn pin_channel(id: &str) -> PinGuard {
    let prev = PINNED.with(|p| p.replace(Some(id.to_string())));
    PinGuard(prev)
}

pub struct PinGuard(Option<String>);
impl Drop for PinGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        PINNED.with(|p| *p.borrow_mut() = prev);
    }
}

/// Per-channel state (login, stats, picks, automation…). Falls back to the shared folder before any channel exists.
pub fn channel_dir() -> PathBuf {
    let a = active_channel();
    if a.is_empty() { config_dir().clone() } else { config_dir().join("channels").join(a) }
}

impl Settings {
    pub fn load() -> Self {
        let mut s: Settings = fs::read_to_string(config_dir().join("settings.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        s.mac_fallback = crate::remote::fallback();
        s.mac_local = standalone_mac(cfg!(target_os = "macos"), crate::remote::client_mode());
        *ACTIVE.lock().unwrap() = s.active_channel.clone();
        // A pinned job reads its own channel's profile, not the one picked in the app.
        s.active_channel = active_channel();
        if !s.active_channel.is_empty() {
            // A channel with no profile yet starts clean (it must not inherit another channel's niche or plan).
            let p: ChannelProfile = fs::read_to_string(channel_dir().join("profile.json")).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_default();
            s.apply_profile(p);
        }
        s
    }

    pub fn save(&self) -> Result<()> {
        // settings.json keeps the channel picked in the app (a pinned job must never switch the app to its channel).
        let mut base = self.clone();
        base.active_channel = selected_channel();
        if base.active_channel.is_empty() {
            base.active_channel = self.active_channel.clone();
        }
        write_atomic(&config_dir().join("settings.json"), &serde_json::to_string_pretty(&base)?)?;
        if !self.active_channel.is_empty() && self.active_channel == active_channel() {
            write_atomic(&channel_dir().join("profile.json"), &serde_json::to_string_pretty(&ChannelProfile::from(self))?)?;
        }
        Ok(())
    }

    fn apply_profile(&mut self, p: ChannelProfile) {
        (self.channel_about, self.niche_query, self.auto) = (p.channel_about, p.niche_query, p.auto);
        (self.style_hook, self.style_hook_color, self.style_accent) = (p.style_hook, p.style_hook_color, p.style_accent);
        (self.cta_rate, self.cta_auto) = (p.cta_rate, p.cta_auto);
        (self.clip_style, self.clip_progress) = (p.clip_style, p.clip_progress);
        self.story = p.story;
        self.auto_publish = p.auto_publish;
        (self.voice, self.kokoro_voice, self.piper_voice) = (p.voice, p.kokoro_voice, p.piper_voice);
        self.pilot_per_day = p.pilot_per_day;
        (self.pilot_hours, self.pilot_post_hours, self.pilot_on) = (p.pilot_hours, p.pilot_post_hours, p.pilot_on);
    }
}

/// Linked YouTube channels (channels.json).
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct ChannelEntry {
    pub id: String,
    pub title: String,
    pub thumb: String,
}

pub fn channels() -> Vec<ChannelEntry> {
    fs::read_to_string(config_dir().join("channels.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save_channels(c: &[ChannelEntry]) -> Result<()> {
    write_atomic(&config_dir().join("channels.json"), &serde_json::to_string_pretty(c)?)
}

/// Read, change and write channels.json as one step, so two edits at once (a sync and a channel being linked) never
/// drop each other's change. `f` returns whether it changed anything; only then is the file written (atomically).
pub fn edit_channels(f: impl FnOnce(&mut Vec<ChannelEntry>) -> bool) -> Result<bool> {
    static EDIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = EDIT.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = channels();
    if !f(&mut list) {
        return Ok(false);
    }
    save_channels(&list)?;
    Ok(true)
}

/// Make `id` the active channel: settings.json points at it and its profile is loaded from now on.
pub fn set_active_channel(id: &str) -> Result<()> {
    let mut base: Settings = fs::read_to_string(config_dir().join("settings.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    base.active_channel = id.to_string();
    write_atomic(&config_dir().join("settings.json"), &serde_json::to_string_pretty(&base)?)?;
    *ACTIVE.lock().unwrap() = id.to_string();
    fs::create_dir_all(channel_dir())?;
    Ok(())
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct TaskModel {
    /// Empty = use the default writer.
    pub writer: String,
    pub model: String,
}

impl Settings {
    /// (writer, model) for a job type, falling back to the default writer and model.
    pub fn pick(&self, task: &str) -> (String, String) {
        let chosen = match self.task_models.get(task) {
            Some(t) if !t.writer.is_empty() => (t.writer.clone(), t.model.trim().to_string()),
            _ => (self.writer.clone(), self.writer_model.trim().to_string()),
        };
        if chosen.0 != "ollama" || !self.cloud_text {
            return chosen;
        }
        let main = (self.writer.clone(), self.writer_model.trim().to_string());
        self.cloud(main, &crate::on_path).unwrap_or(chosen)
    }

    /// The cloud AI used instead of a local one: your main AI when it is one, else the first you have (subscriptions, then
    /// the Gemini key). None = there is none on this computer, so the local one stays.
    fn cloud(&self, main: (String, String), has: &dyn Fn(&str) -> bool) -> Option<(String, String)> {
        if main.0 != "ollama" && !main.0.is_empty() {
            return Some(main);
        }
        let first = ["codex", "claude"].into_iter().find(|t| has(t)).or((!self.gemini_key.trim().is_empty()).then_some("gemini")).or(has("opencode").then_some("opencode"))?;
        Some((first.into(), String::new()))
    }

    /// Engines that are quick on a Mac, for a short it makes while the PC is off (in memory only, never saved): text by the
    /// writer picked for the Mac (llm::generate), Kokoro (the channel's own Kokoro voice, else the one suggested for it), Whisper-timed subtitles, and stock
    /// video or ChatGPT pictures instead of FLUX. `tip` is voice::tip for the channel; `chatgpt` = the Codex app is here.
    pub fn mac_friendly(&mut self, tip: &serde_json::Value, chatgpt: bool) {
        self.mac_fallback = true;
        self.cloud_text = true;
        self.gpu_encode = "auto".into(); // Apple's VideoToolbox encoder
        if self.voice != "kokoro" {
            self.voice = "kokoro".into();
            if let Some(v) = tip["voice"].as_str().filter(|_| tip["engine"] == "kokoro") {
                self.kokoro_voice = v.into();
            }
        }
        if self.visuals == "ai" && chatgpt {
            self.image_model = "chatgpt".into();
        } else if self.visuals == "ai" {
            let stock = if !self.pexels_key.trim().is_empty() { "pexels" } else if !self.pixabay_key.trim().is_empty() { "pixabay" } else { "gradient" };
            self.visuals = stock.into();
        }
    }

    /// Mac-friendly engines apply: on a screen whose PC is off, or on a Mac running by itself.
    pub fn mac_engines(&self) -> bool {
        self.mac_fallback || self.mac_local
    }

    /// A Mac running by itself, for one short (in memory only, never saved): its own voice engine stays (Kokoro and
    /// Piper are quick on a Mac), but never FLUX: ChatGPT pictures when the Codex app is here (`chatgpt`), else stock video
    /// by the key there is, else gradients. Gemini and ChatGPT pictures stay as they are.
    pub fn mac_standalone(&mut self, chatgpt: bool) {
        self.mac_local = true;
        if self.visuals == "ai" && !matches!(self.image_model.as_str(), "gemini" | "chatgpt") {
            if chatgpt {
                self.image_model = "chatgpt".into();
            } else {
                self.visuals = if !self.pexels_key.trim().is_empty() { "pexels" } else if !self.pixabay_key.trim().is_empty() { "pixabay" } else { "gradient" }.into();
            }
        }
    }

    /// Story pictures by ChatGPT instead of SDXL: always on a screen whose PC is off, and on a Mac by itself unless the
    /// story uses Gemini pictures.
    pub fn story_chatgpt(&self) -> bool {
        self.mac_fallback || (self.mac_local && self.story.images != "gemini")
    }

    /// Every writer some job type currently uses.
    pub fn tasks_in_use(&self) -> Vec<String> {
        ["script", "research", "clips", "replies"].iter().map(|t| self.pick(t).0).collect()
    }
}

/// Daily automation: every day for `days` days, make `per_day` shorts at `make_at` and publish them at `times`.
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct AutoPlan {
    pub enabled: bool,
    pub per_day: u32,
    pub days: u32,
    /// First day, as a local calendar day number (days since 1970-01-01).
    pub start_day: i64,
    /// Local "HH:MM" publish times, one per short.
    pub times: Vec<String>,
    /// Local "HH:MM" to start making the day's shorts.
    pub make_at: String,
    /// Minutes UTC is ahead of local time (JavaScript getTimezoneOffset()).
    pub tz_offset_min: i64,
}

impl Default for AutoPlan {
    fn default() -> Self {
        Self { enabled: false, per_day: 3, days: 7, start_day: 0, times: vec!["12:00".into(), "16:00".into(), "19:00".into()], make_at: "08:00".into(), tz_offset_min: 0 }
    }
}

#[cfg(test)]
#[test]
fn text_is_written_in_the_cloud() {
    let mut s = Settings { writer: "ollama".into(), writer_model: "llama3".into(), ..Default::default() };
    let main = || ("ollama".to_string(), "llama3".to_string());
    assert_eq!(s.cloud(main(), &|t| t == "claude"), Some(("claude".into(), "".into()))); // never the local model's name
    assert_eq!(s.cloud(main(), &|_| true).unwrap().0, "codex");
    assert_eq!(s.cloud(main(), &|_| false), None);
    s.gemini_key = "k".into();
    assert_eq!(s.cloud(main(), &|_| false).unwrap().0, "gemini");
    // One job on a local model: your main AI does it.
    s.writer = "claude".into();
    s.writer_model = "opus".into();
    s.task_models.insert("replies".into(), TaskModel { writer: "ollama".into(), model: "x".into() });
    assert_eq!((s.pick("replies"), s.pick("script")), (("claude".into(), "opus".into()), ("claude".into(), "opus".into())));
    s.cloud_text = false;
    assert_eq!(s.pick("replies").0, "ollama");
}

/// A Mac that is not a screen for a PC runs by itself with Mac-friendly engines; a PC (or a screen) never does.
pub fn standalone_mac(macos: bool, screen: bool) -> bool {
    macos && !screen
}

/// FLUX and SDXL (local picture models) are too slow on a Mac: their setup buttons say so there.
pub fn heavy_pictures_refused(macos: bool) -> Option<&'static str> {
    macos.then_some("too slow on a Mac: uses ChatGPT pictures or stock instead")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_channels_get_kokoro_emma_and_saved_voices_stay() {
        // A channel with no voice saved (new, or no profile yet) narrates with Kokoro Emma.
        let p: ChannelProfile = serde_json::from_str(r#"{"niche_query": "scams"}"#).unwrap();
        assert_eq!((p.voice.as_str(), p.kokoro_voice.as_str()), ("kokoro", "bf_emma"));
        // A channel's saved voice wins over the default, and is applied when the channel loads.
        let p: ChannelProfile = serde_json::from_str(r#"{"voice": "piper", "kokoro_voice": "af_heart", "piper_voice": "en_US-amy-medium"}"#).unwrap();
        let mut s = Settings::default();
        s.apply_profile(p);
        assert_eq!((s.voice.as_str(), s.kokoro_voice.as_str(), s.piper_voice.as_str()), ("piper", "af_heart", "en_US-amy-medium"));
        // Settings from before per-channel voices still need their one-time move; a new install does not.
        let old: Settings = serde_json::from_str(r#"{"voice": "piper"}"#).unwrap();
        assert!(!old.voices_per_channel && Settings::default().voices_per_channel);
    }

    #[test]
    fn a_mac_by_itself_never_uses_flux_and_a_pc_is_unchanged() {
        assert!(standalone_mac(true, false));
        assert!(!standalone_mac(true, true), "a screen: its PC decides (or the fallback policy)");
        assert!(!standalone_mac(false, false) && !standalone_mac(false, true), "Windows/PC: unchanged");
        assert!(heavy_pictures_refused(true).is_some_and(|w| w.starts_with("too slow on a Mac")) && heavy_pictures_refused(false).is_none());
        let flux = || Settings { visuals: "ai".into(), image_model: "flux".into(), voice: "piper".into(), piper_voice: "en_US-ryan".into(), ..Default::default() };
        let mut s = flux();
        s.mac_standalone(true);
        assert_eq!((s.visuals.as_str(), s.image_model.as_str(), s.voice.as_str()), ("ai", "chatgpt", "piper"), "ChatGPT pictures; the channel's own voice stays");
        let mut s = Settings { pixabay_key: "k".into(), image_model: "sdxl".into(), ..flux() };
        s.mac_standalone(false);
        assert_eq!(s.visuals, "pixabay", "no Codex app: stock by the key there is");
        let mut s = flux();
        s.mac_standalone(false);
        assert_eq!(s.visuals, "gradient");
        let mut s = Settings { image_model: "gemini".into(), ..flux() };
        s.mac_standalone(true);
        assert_eq!(s.image_model, "gemini", "Gemini pictures are fine anywhere");
        let mut st = flux();
        st.story.images = "sdxl".into();
        assert!(!st.story_chatgpt(), "a PC keeps SDXL");
        st.mac_local = true;
        assert!(st.story_chatgpt());
        st.story.images = "gemini".into();
        assert!(!st.story_chatgpt());
        // A PC's settings are never touched (the policy is applied only where mac_local is set), and nothing is saved.
        let pc = flux();
        assert!(!pc.mac_engines() && pc.image_model == "flux");
        assert!(!serde_json::to_string(&s).unwrap().contains("mac_local"));
    }

    #[test]
    fn a_mac_short_uses_quick_engines_and_saves_none() {
        let tip = serde_json::json!({"engine": "kokoro", "voice": "bm_daniel"});
        let mut s = Settings { writer: "ollama".into(), cloud_text: false, voice: "piper".into(), visuals: "ai".into(), image_model: "flux".into(), ..Default::default() };
        s.mac_friendly(&tip, true);
        assert!(s.mac_fallback && s.cloud_text);
        assert_eq!((s.voice.as_str(), s.kokoro_voice.as_str(), s.visuals.as_str(), s.image_model.as_str()), ("kokoro", "bm_daniel", "ai", "chatgpt"));
        // A channel already on Kokoro keeps its own voice (the PC makes it with that one too).
        let mut s = Settings { voice: "kokoro".into(), kokoro_voice: "af_heart".into(), visuals: "ai".into(), pexels_key: "k".into(), ..Default::default() };
        s.mac_friendly(&tip, false);
        assert_eq!((s.kokoro_voice.as_str(), s.visuals.as_str()), ("af_heart", "pexels"));
        let mut s = Settings { visuals: "ai".into(), ..Default::default() };
        s.mac_friendly(&serde_json::Value::Null, false);
        assert_eq!((s.visuals.as_str(), s.kokoro_voice.as_str()), ("gradient", "bf_emma"));
        // The marker is never written to settings.json.
        assert!(!serde_json::to_string(&s).unwrap().contains("mac_fallback"));
    }

    #[test]
    fn pins_nest_and_restore() {
        *ACTIVE.lock().unwrap() = "picked".into();
        assert_eq!(active_channel(), "picked");
        {
            let _a = pin_channel("job-a");
            assert_eq!(active_channel(), "job-a");
            assert_eq!(selected_channel(), "picked");
            {
                let _b = pin_channel("job-b");
                assert_eq!(active_channel(), "job-b");
            }
            assert_eq!(active_channel(), "job-a");
            // Another thread is not pinned by this one.
            assert_eq!(std::thread::spawn(active_channel).join().unwrap(), "picked");
        }
        assert_eq!(active_channel(), "picked");
    }
}
