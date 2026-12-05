#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod active;
mod brand_convert;
mod clip_style;
mod auto;
mod brain;
mod director;
mod factory;
mod faceless;
mod flow;
mod formula;
mod growth;
mod ledger;
mod llm;
mod media;
mod mission;
mod news;
mod pipeline;
mod remote;
mod settings;
mod stock;
mod story;
mod tools;
mod trends;
mod twitch;
mod usage;
mod vod;
mod vod_queue;
mod vod_signals;
mod vod_drafts;
mod vod_chat;
mod vod_editorial;
mod vod_vision;
mod voice;
mod watch;
mod youtube;

use serde::Deserialize;
use serde_json::{json, Value};
use settings::{out_dir, Settings};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Emitter, Manager};

type Res<T> = Result<T, String>;

/// Run blocking work (HTTP, ffmpeg, CLIs) off the UI thread.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> Res<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?.map_err(|e| format!("{e:#}"))
}

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

/// True while a heavy task (making or uploading shorts) runs.
static BUSY: AtomicBool = AtomicBool::new(false);

/// One heavy task waiting for, or having, its turn.
#[derive(Clone, serde::Serialize)]
struct Ticket {
    id: u64,
    label: String,
    channel: String,
    channel_title: String,
    queued_at: u64,
    started_at: u64,
}
/// Heavy tasks run one at a time, in the order they were asked for, whatever channel each is for. Every task is
/// pinned to the channel that was picked when it was asked for, so switching channels never moves a task.
static QUEUE: std::sync::Mutex<std::collections::VecDeque<Ticket>> = std::sync::Mutex::new(std::collections::VecDeque::new());
static TURN: std::sync::Condvar = std::sync::Condvar::new();
static TICKETS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// Tickets the user took out of the queue before their turn.
static DROPPED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
static APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();

fn emit_queue() {
    if let Some(app) = APP.get() {
        let _ = app.emit("queue-state", QUEUE.lock().unwrap().iter().cloned().collect::<Vec<_>>());
    }
}

struct Busy {
    id: u64,
    _pin: settings::PinGuard,
}
impl Busy {
    /// Joins the queue for the channel this code works for (the app's channel, unless already pinned) and waits for
    /// its turn. The thread stays pinned to that channel until the task ends.
    fn wait(label: &str) -> anyhow::Result<Busy> {
        not_a_screen()?;
        let channel = settings::active_channel();
        let pin = settings::pin_channel(&channel);
        let channel_title = settings::channels().into_iter().find(|c| c.id == channel).map(|c| c.title).unwrap_or_default();
        let id = TICKETS.fetch_add(1, Ordering::SeqCst);
        let mut q = QUEUE.lock().unwrap();
        q.push_back(Ticket { id, label: label.to_string(), channel, channel_title, queued_at: youtube::now_secs(), started_at: 0 });
        drop(q);
        emit_queue();
        let mut q = QUEUE.lock().unwrap();
        loop {
            if DROPPED.lock().unwrap().contains(&id) {
                q.retain(|t| t.id != id);
                drop(q);
                emit_queue();
                anyhow::bail!("removed from the queue");
            }
            if q.front().is_some_and(|t| t.id == id) {
                break;
            }
            q = TURN.wait_timeout(q, std::time::Duration::from_millis(500)).unwrap().0;
        }
        if let Some(t) = q.front_mut() {
            t.started_at = youtube::now_secs();
        }
        drop(q);
        BUSY.store(true, Ordering::SeqCst);
        llm::CANCEL.store(false, Ordering::SeqCst); // a new task starts un-cancelled
        emit_queue();
        Ok(Busy { id, _pin: pin })
    }
}
impl Drop for Busy {
    fn drop(&mut self) {
        QUEUE.lock().unwrap().retain(|t| t.id != self.id);
        BUSY.store(false, Ordering::SeqCst);
        TURN.notify_all();
        emit_queue();
    }
}

/// The heavy-task queue (running first), for the queue window.
#[tauri::command]
fn queue_state() -> Vec<Ticket> {
    QUEUE.lock().unwrap().iter().cloned().collect()
}

/// Takes a waiting task out of the queue (the running one is stopped with Cancel instead).
#[tauri::command]
fn queue_remove(id: u64) {
    DROPPED.lock().unwrap().push(id);
    TURN.notify_all();
}

/// Long AI commands that are not queue tasks still start un-cancelled.
fn fresh() {
    // Never un-cancel a short-making job that the user is cancelling right now.
    if !BUSY.load(Ordering::SeqCst) {
        llm::CANCEL.store(false, Ordering::SeqCst);
    }
}

/// Road to monetization: Partner Program progress and growth rates.
#[tauri::command]
async fn monetization() -> Res<Value> {
    fresh();
    blocking(|| youtube::monetization(&Settings::load())).await
}

/// Sidebar numbers, refreshed every minute while the app is on screen (2 quota units).
#[tauri::command]
async fn live_stats() -> Res<Value> {
    blocking(|| youtube::live_stats(&Settings::load())).await
}

/// Cancel button: stops the running task right away (kills ffmpeg, yt-dlp or the AI app mid-step).
#[tauri::command]
fn cancel_task() {
    llm::CANCEL.store(true, Ordering::SeqCst);
}

fn logger(app: AppHandle) -> impl Fn(&str) {
    move |m: &str| {
        let _ = app.emit("log", m.to_string());
    }
}

fn on_path(bin: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|d| ["", ".exe", ".cmd"].iter().any(|ext| d.join(format!("{bin}{ext}")).is_file()))
}

#[tauri::command]
fn get_settings() -> Settings {
    Settings::load()
}

#[tauri::command]
fn save_settings(settings: Settings) -> Res<()> {
    // Story settings are saved by the Stories page (and turned off by Cancel), auto-publish by its own switch; a stale
    // copy here must not undo them.
    let saved = Settings::load();
    let mut v = serde_json::to_value(&settings).map_err(|e| e.to_string())?;
    remote::keep_masked(&mut v, &serde_json::to_value(&saved).map_err(|e| e.to_string())?);
    let mut settings: Settings = serde_json::from_value(v).map_err(|e| e.to_string())?;
    settings.story = saved.story;
    settings.auto_publish = saved.auto_publish;
    settings.autopilot = saved.autopilot; // its own card saves it (and each channel's shorts a day)
    (settings.pilot_per_day, settings.pilot_on) = (saved.pilot_per_day, saved.pilot_on);
    (settings.pilot_hours, settings.pilot_post_hours) = (saved.pilot_hours, saved.pilot_post_hours);
    settings.save().map_err(err)
}

#[tauri::command]
fn app_info() -> Value {
    json!({
        "out_dir": out_dir(),
        "connected": youtube::is_connected(),
        "busy": BUSY.load(Ordering::SeqCst),
        "os": std::env::consts::OS,
        "host": std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default(),
        "arch": std::env::consts::ARCH,
        "tools": {
            "ffmpeg": on_path("ffmpeg"), "claude": on_path("claude"), "codex": on_path("codex"),
            "opencode": on_path("opencode"), "ollama": on_path("ollama"),
            "whisper": on_path("whisper-cli") || on_path("whisper-cpp")
        }
    })
}

#[tauri::command]
fn open_link(url: String) -> Res<()> {
    if !url.starts_with("https://") {
        return Err("only https links can be opened".into());
    }
    youtube::open_url(&url);
    Ok(())
}

#[tauri::command]
async fn yt_channel() -> Res<String> {
    blocking(|| Ok(youtube::channel(&Settings::load())?.1)).await
}

#[tauri::command]
async fn yt_connect() -> Res<String> {
    blocking(|| youtube::connect(&Settings::load())).await
}

#[tauri::command]
/// Unlink the active channel (its shorts stay on disk) and switch to another linked channel, if any.
fn yt_disconnect() -> Res<()> {
    let active = settings::active_channel();
    youtube::disconnect().map_err(err)?;
    settings::edit_channels(|list| {
        list.retain(|c| c.id != active);
        true
    })
    .map_err(err)?;
    settings::set_active_channel(settings::channels().first().map(|c| c.id.as_str()).unwrap_or("")).map_err(err)
}

#[tauri::command]
fn list_channels() -> Value {
    json!({"channels": settings::channels(), "active": settings::active_channel()})
}

/// Names and pictures of the linked channels as YouTube has them now (one call, 1 quota unit), so a channel renamed
/// on YouTube is shown by its new name. The screens call it at start, with the channel row's refresh and on Check
/// logins. Answers like list_channels, plus whether anything changed.
#[tauri::command]
async fn sync_channels() -> Res<Value> {
    blocking(|| {
        let changed = youtube::sync_channels()?;
        Ok(json!({"changed": changed, "channels": settings::channels(), "active": settings::active_channel()}))
    })
    .await
}

/// Work on another linked channel: its login, profile, shorts, stats and automation take over.
#[tauri::command]
fn switch_channel(app: AppHandle, id: String) -> Res<()> {
    if !settings::channels().iter().any(|c| c.id == id) {
        return Err("that channel is not linked".into());
    }
    settings::set_active_channel(&id).map_err(err)?;
    let _ = app.emit("channel-changed", ());
    Ok(())
}

#[tauri::command]
async fn suggest_niches() -> Res<Value> {
    fresh();
    blocking(|| pipeline::suggest_niches(&Settings::load(), false)).await
}

fn research_with_data(s: &Settings, niche: &str, count: usize, log: &dyn Fn(&str)) -> anyhow::Result<Value> {
    let (videos, tags) = if youtube::is_connected() {
        log("Pulling this month's top Shorts for the niche…");
        youtube::trending(s, niche).unwrap_or_else(|e| {
            log(&format!("  live data unavailable: {e:#}"));
            (vec![], vec![])
        })
    } else {
        log("YouTube not connected: researching without live data");
        (vec![], vec![])
    };
    log("AI is analysing the niche…");
    pipeline::research(s, niche, count, &videos, &tags)
}

#[tauri::command]
async fn research(app: AppHandle, niche: String, count: usize) -> Res<Value> {
    fresh();
    blocking(move || research_with_data(&Settings::load(), &niche, count.clamp(1, 30), &logger(app))).await
}

#[tauri::command]
async fn generate(app: AppHandle, topics: Vec<String>, tags: Vec<String>) -> Res<Vec<String>> {
    blocking(move || {
        let _busy = Busy::wait(&format!("Make {} short(s)", topics.len()))?;
        let (s, log) = (Settings::load(), logger(app.clone()));
        // Made on a screen while the PC is off: the PC's formula for this channel (kept here while connected).
        let recipe = if s.mac_fallback { formula::recipe() } else { None };
        // Queue everything first so the Library shows the whole batch, then work through it.
        let ids = fresh_topics(&topics, &log).iter().map(|t| match &recipe {
            Some((brief, secs)) => pipeline::create_job_with(t, &tags, brief, *secs),
            None => pipeline::create_job(t, &tags),
        }).collect::<anyhow::Result<Vec<_>>>()?;
        let _ = app.emit("jobs-changed", ());
        run_queue(&app, &s, "script", &ids, &log, |_, _| Ok(()));
        Ok(ids)
    })
    .await
}

// ---------- Google Flow shorts ----------

/// Script and Flow prompts for this channel. An empty topic: the AI picks one that fits the channel.
#[tauri::command]
async fn flow_plan(app: AppHandle, topic: String, clips: u32, model: String) -> Res<String> {
    fresh();
    let channel = settings::active_channel();
    blocking(move || {
        not_a_screen()?;
        let _pin = settings::pin_channel(&channel); // stays on this channel if you switch while it writes
        let (s, log) = (Settings::load(), logger(app.clone()));
        let per_clip = factory::estimate(&model, 1, youtube::now_secs())?;
        let mut topic = topic.trim().chars().take(300).collect::<String>();
        if topic.is_empty() {
            log("Flow: picking an idea for this channel…");
            let (title, description) = if youtube::is_connected() { youtube::channel_profile(&s)? } else { (String::new(), s.channel_about.clone()) };
            let recent = youtube::my_titles(&s).unwrap_or_default();
            let v = pipeline::channel_ideas(&s, &title, &description, &recent, 5)?;
            let ideas: Vec<String> = v["ideas"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
            topic = fresh_topics(&ideas, &log).into_iter().next().ok_or_else(|| anyhow::anyhow!("no new idea found: type a topic"))?;
        } else if fresh_topics(std::slice::from_ref(&topic), &log).is_empty() {
            anyhow::bail!("that topic is already on this channel");
        }
        let id = flow::plan(&s, &topic, clips, &formula::channel_text(), &log)?;
        flow::set_cost(&id, &model, per_clip)?;
        let _ = app.emit("jobs-changed", ());
        Ok(id)
    })
    .await
}

#[tauri::command]
async fn flow_list() -> Res<Vec<Value>> {
    let channel = settings::active_channel();
    blocking(move || {
        let _pin = settings::pin_channel(&channel);
        Ok(flow::list())
    })
    .await
}

#[tauri::command]
async fn flow_chunk(id: String, n: usize, offset: u64, data: String, last: bool, auto: Option<bool>) -> Res<u64> {
    blocking(move || flow::chunk(&id, n, offset, &data, last, auto.unwrap_or(false))).await
}

/// Models, credits and the clips already used, for the Video Factory page.
#[tauri::command]
async fn factory_status(tz_offset_min: i64) -> Res<Value> {
    blocking(move || {
        let now = youtube::now_secs();
        Ok(json!({"models": factory::models(now), "credits": factory::credits(now, tz_offset_min.clamp(-840, 840))?, "known": factory::known(), "waiting": flow::waiting()}))
    })
    .await
}

#[tauri::command]
fn factory_limits(daily: u64, monthly: u64, batch: u64) -> Res<()> {
    factory::set_limits(daily, monthly, batch).map_err(err)
}

/// The balance you read in Flow yourself.
#[tauri::command]
fn factory_balance(credits: u64) -> Res<()> {
    factory::set_verified(credits, youtube::now_secs()).map_err(err)
}

/// You approve the credits of one planned short.
#[tauri::command]
async fn flow_approve(app: AppHandle, id: String, tz_offset_min: i64) -> Res<()> {
    blocking(move || {
        flow::approve(&id, tz_offset_min.clamp(-840, 840))?;
        let _ = app.emit("jobs-changed", ());
        Ok(())
    })
    .await
}

/// New videos in this computer's Downloads folder, and their contents (never relayed: each screen looks at its own).
#[tauri::command]
async fn downloads_scan(since: u64) -> Res<Vec<Value>> {
    blocking(move || factory::scan(since, youtube::now_secs())).await
}

#[tauri::command]
async fn downloads_read(name: String, offset: u64) -> Res<String> {
    blocking(move || factory::read(&name, offset)).await
}

/// A short from your own finished videos (with or without subtitles); its videos follow with flow_chunk.
#[tauri::command]
async fn flow_add(app: AppHandle, name: String, clips: usize, burn: bool, about: String, own: Value) -> Res<String> {
    let channel = settings::active_channel();
    blocking(move || {
        let _pin = settings::pin_channel(&channel);
        let id = flow::add(&name, clips, burn, &about, &own)?;
        let _ = app.emit("jobs-changed", ());
        Ok(id)
    })
    .await
}

/// The clips are in: make the short and, if wanted, schedule it at its channel's next release time.
#[tauri::command]
async fn flow_make(app: AppHandle, id: String, clips: usize, sound: String, post: bool) -> Res<()> {
    blocking(move || {
        posted_by_hand(post)?;
        let _pin = settings::pin_channel(&pipeline::load_state(&id)?.channel_id);
        let _busy = Busy::wait("Make a Flow short")?;
        anyhow::ensure!(pipeline::load_state(&id).is_ok(), "this short was deleted");
        flow::ready(&id, clips, &sound)?;
        let (s, log) = (Settings::load(), logger(app.clone()));
        let r = pipeline::build_job(&s, &id, &log);
        let _ = app.emit("jobs-changed", ());
        r?;
        factory::release(&id, youtube::now_secs())?; // the clips it did not need
        if !post {
            return Ok(());
        }
        let script: Value = serde_json::from_str(&std::fs::read_to_string(pipeline::job_dir(&id)?.join("script.json"))?)?;
        if news::held(&script) || !flow::heard_ok(&id) {
            log("⏳ Not scheduled: a check failed or it scored too low (see the notes on it). Watch it in the Library, then post it there");
            return Ok(());
        }
        let r = upload_one(&s, &UploadItem { id: id.clone(), privacy: "private".into(), publish_at: Some(next_release(&s)) }, &log);
        let _ = app.emit("jobs-changed", ());
        r
    })
    .await
}

/// Whether YouTube no longer has this job's video. Asked as the channel it was uploaded to.
fn removed_on_youtube(job: &str) -> bool {
    let Ok(st) = pipeline::load_state(job) else { return false };
    if st.removed {
        return true;
    }
    if st.video_id.is_empty() || st.channel_id.is_empty() {
        return false;
    }
    let _pin = settings::pin_channel(&st.channel_id);
    youtube::is_connected() && youtube::gone(&Settings::load(), &st.video_id)
}

/// The title of the same content if it is still on YouTube (from another job). A video you removed there is forgotten.
fn live_conflict(id: &str, keys: &[(String, f64, f64)], log: &dyn Fn(&str)) -> Option<String> {
    loop {
        let (job, title) = ledger::published_conflict(id, keys)?;
        if !removed_on_youtube(&job) || ledger::forget(&job).is_err() {
            return Some(title);
        }
        if let Ok(mut st) = pipeline::load_state(&job) {
            st.removed = true;
            let _ = pipeline::save_state(&job, &st);
        }
        log(&format!("  “{title}” was removed on YouTube, so it may go up again"));
    }
}

/// A short whose video you removed on YouTube goes back to the Library as a draft with its title, description and tags
/// (written now if it had none), ready to be uploaded again.
#[tauri::command]
async fn reupload(app: AppHandle, id: String) -> Res<()> {
    fresh();
    blocking(move || {
        let st = pipeline::load_state(&id)?;
        anyhow::ensure!(!st.video_id.is_empty(), "this short is not on YouTube yet: upload it from the Library");
        anyhow::ensure!(pipeline::job_dir(&id)?.join("short.mp4").exists(), "its video file is no longer on this computer: add the video again");
        anyhow::ensure!(removed_on_youtube(&id), "YouTube still has this video. Delete it in YouTube Studio first, wait a minute and press this again");
        ledger::forget(&id)?;
        let mut st = pipeline::load_state(&id)?;
        (st.video_id, st.comment_id, st.publish_at, st.privacy, st.error) = Default::default();
        (st.removed, st.pending_upload, st.status) = (false, false, "draft".into());
        pipeline::save_state(&id, &st)?;
        let _ = app.emit("jobs-changed", ());
        let script: Value = serde_json::from_str(&std::fs::read_to_string(pipeline::job_dir(&id)?.join("script.json"))?)?;
        if script["tags"].as_array().is_none_or(|t| t.is_empty()) {
            let _pin = settings::pin_channel(&st.channel_id);
            let log = logger(app.clone());
            log("Writing its titles, description and tags…");
            if let Err(e) = flow::repackage(&Settings::load(), &id, "", true) {
                log(&format!("  not written: {e:#}. Open it in the Library to write them"));
            }
            let _ = app.emit("jobs-changed", ());
        }
        Ok(())
    })
    .await
}

/// Titles, description and tags for a short that is not on YouTube, from what is said and seen in it and your note.
#[tauri::command]
async fn write_package(app: AppHandle, id: String, about: String) -> Res<()> {
    fresh();
    blocking(move || {
        let st = pipeline::load_state(&id)?;
        anyhow::ensure!(st.video_id.is_empty() && st.status == "draft", "only a finished short that is not on YouTube can be changed");
        anyhow::ensure!(active::state(&id).is_none(), "this short is being uploaded: stop it first");
        let _pin = settings::pin_channel(&st.channel_id);
        flow::repackage(&Settings::load(), &id, &about, false)?;
        let _ = app.emit("jobs-changed", ());
        Ok(())
    })
    .await
}

/// Drops empty topics, repeats within the batch, and topics already published on the channel.
fn fresh_topics(topics: &[String], log: &dyn Fn(&str)) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    topics
        .iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty() && seen.insert(ledger::topic_key(t)))
        .filter(|t| match live_conflict("", &[(ledger::topic_key(t), 0.0, 0.0)], log) {
            Some(_) => {
                log(&format!("  skipped “{t}”: already published"));
                false
            }
            None => true,
        })
        .collect()
}

/// Voices became per channel (new channels start on Kokoro Emma). Once, on the first start after that: every
/// channel that already existed keeps the voice it was using, and so does every short not voiced yet.
fn keep_old_voices() {
    let path = settings::config_dir().join("settings.json");
    let Some(mut base) = std::fs::read_to_string(&path).ok().and_then(|x| serde_json::from_str::<Settings>(&x).ok()) else {
        return; // a new install has nothing to keep
    };
    if base.voices_per_channel {
        return;
    }
    let old = (base.voice.clone(), base.kokoro_voice.clone(), base.piper_voice.clone());
    for c in settings::channels() {
        let file = settings::config_dir().join("channels").join(&c.id).join("profile.json");
        let mut p: Value = std::fs::read_to_string(&file).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_else(|| json!({}));
        if p["voice"].as_str().unwrap_or("").is_empty() {
            (p["voice"], p["kokoro_voice"], p["piper_voice"]) = (json!(old.0), json!(old.1), json!(old.2));
            let _ = settings::write_atomic(&file, &p.to_string());
        }
    }
    for j in pipeline::list_jobs_all() {
        let id = j["id"].as_str().unwrap_or("");
        let voiced = pipeline::job_dir(id).is_ok_and(|d| d.join("voice.wav").exists());
        if let Some(mut st) = pipeline::load_state(id).ok().filter(|st| st.voice.is_empty() && st.video_id.is_empty() && !voiced) {
            (st.voice, st.kokoro_voice, st.piper_voice) = old.clone();
            let _ = pipeline::save_state(id, &st);
        }
    }
    base.voices_per_channel = true;
    let _ = settings::write_atomic(&path, &serde_json::to_string_pretty(&base).unwrap_or_default());
}

/// Makes a short sample with the current voice settings so you can hear it before generating.
#[tauri::command]
async fn preview_voice(app: AppHandle, voice: Option<String>, text: Option<String>, id: Option<String>) -> Res<String> {
    fresh();
    blocking(move || {
        let mut s = Settings::load();
        if let Some(v) = voice.filter(|v| !v.is_empty()) {
            s.voice = v; // preview a specific engine from Settings
        }
        match (s.voice.as_str(), id.filter(|i| !i.is_empty())) {
            ("kokoro", Some(i)) if tools::KOKORO_VOICES.contains(&i.as_str()) => s.kokoro_voice = i,
            ("piper", Some(i)) if tools::PIPER_VOICES.contains(&i.as_str()) => s.piper_voice = i,
            _ => {}
        }
        let log = logger(app);
        if s.voice == "kokoro" {
            tools::kokoro_model(&log)?; // pressing ▶ is how the Kokoro voices get set up (one download)
        }
        let dir = out_dir().join("_preview");
        std::fs::create_dir_all(&dir)?;
        let _ = std::fs::remove_file(dir.join("voice.wav"));
        let text = text.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "This is how your shorts will sound. Stick around, because the ending is the best part!".into());
        std::fs::write(dir.join("narration.txt"), text.chars().take(500).collect::<String>())?;
        media::voice(&s, &dir, &log)?;
        Ok(dir.join("voice.wav").to_string_lossy().to_string())
    })
    .await
}

#[tauri::command]
fn kokoro_voices() -> Vec<&'static str> {
    tools::KOKORO_VOICES.to_vec()
}

/// Every channel's voice and the voice suggested for it. Channels without the AI's pick yet get one asked for, once,
/// in the background ("voice-tips" when it is there).
#[tauri::command]
async fn voice_overview(app: AppHandle) -> Res<Vec<Value>> {
    blocking(move || {
        let (mut out, mut missing) = (vec![], vec![]);
        each_channel(|c| {
            let s = Settings::load();
            let (engine, id) = voice::current(&s);
            out.push(json!({"id": c.id, "title": c.title, "engine": engine, "voice": id, "story": s.story.enabled, "narrator": s.story.narrator_voice,
                "selected": c.id == settings::selected_channel(), "tip": voice::tip(&c.title)}));
            if !voice::has_ai_tip() && !c.id.is_empty() {
                missing.push((c.id.clone(), c.title.clone()));
            }
        });
        static ASKING: AtomicBool = AtomicBool::new(false);
        if !missing.is_empty() && !remote::client_mode() && !ASKING.swap(true, Ordering::SeqCst) {
            std::thread::spawn(move || {
                for (id, title) in missing {
                    let _pin = settings::pin_channel(&id);
                    if let Err(e) = voice::ask(&Settings::load(), &title) {
                        logger(app.clone())(&format!("  voice suggestion for {title} not made: {e:#}"));
                    }
                }
                ASKING.store(false, Ordering::SeqCst);
                let _ = app.emit("voice-tips", ());
            });
        }
        Ok(out)
    })
    .await
}

/// Asks the AI again which voice fits this channel.
#[tauri::command]
async fn voice_suggest(id: String) -> Res<Value> {
    fresh();
    blocking(move || {
        not_a_screen()?;
        let title = settings::channels().into_iter().find(|c| c.id == id).map(|c| c.title).ok_or_else(|| anyhow::anyhow!("unknown channel"))?;
        let _pin = settings::pin_channel(&id);
        voice::ask(&Settings::load(), &title)
    })
    .await
}

/// This channel speaks with this voice from now on, wherever its shorts are made.
#[tauri::command]
async fn voice_apply(app: AppHandle, id: String, engine: String, voice: String) -> Res<()> {
    blocking(move || {
        anyhow::ensure!(settings::channels().iter().any(|c| c.id == id), "unknown channel");
        let _pin = settings::pin_channel(&id);
        voice::apply(&engine, &voice)?;
        let _ = app.emit("voice-tips", ());
        Ok(())
    })
    .await
}

#[tauri::command]
fn piper_voices() -> Vec<&'static str> {
    tools::PIPER_VOICES.to_vec()
}

/// GPU status for Settings: NVIDIA card present? NVIDIA runtime files present?
#[tauri::command]
fn gpu_status() -> Value {
    json!({"nvidia": on_path("nvidia-smi"), "cuda": tools::cuda_runtime().is_some(), "name": gpu_name()})
}

/// The graphics card's name, asked once.
fn gpu_name() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        if !on_path("nvidia-smi") {
            return String::new();
        }
        llm::command("nvidia-smi").args(["--query-gpu=name", "--format=csv,noheader"]).output().ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).lines().next().unwrap_or("").trim().to_string()).unwrap_or_default()
    })
    .clone()
}

/// Where the work runs, for the badge: looked up from this computer, never relayed.
#[tauri::command]
async fn remote_probe(host: String, token: String) -> Res<Value> {
    blocking(move || remote::probe(&host, &token)).await
}

/// Saves one of the PC's files (a video, the channel art) on this computer. Never relayed.
#[tauri::command]
async fn remote_download(host: String, token: String, path: String, name: String) -> Res<String> {
    blocking(move || remote::download(&host, &token, &path, &name)).await
}

/// Ollama on the PC, for Settings: its models and which are loaded on the GPU. Never relayed.
#[tauri::command]
async fn remote_models(host: String) -> Res<Value> {
    blocking(move || remote::pc_models(&host)).await
}

/// A screen for the PC never does the work itself, even if its screen lost track of the PC; only while its window
/// found the PC off does it make shorts by hand.
fn not_a_screen() -> anyhow::Result<()> {
    if remote::client_mode() && !remote::fallback() {
        anyhow::bail!("this computer is a screen for your PC: the PC does this work. Connect to the PC, or Disconnect in Settings to work here");
    }
    Ok(())
}

/// The PC is the only automator: a screen never runs or changes the autopilot, its daily learning or the scheduled
/// automations (two automators would post twice), even while it makes shorts by hand because the PC is off.
fn not_automated_here() -> anyhow::Result<()> {
    if remote::client_mode() {
        anyhow::bail!("Automation runs on the PC. It's off right now; try again when it's back.");
    }
    Ok(())
}

/// A screen posts what it makes by hand, from its Library: a make that would post by itself (asked here, or by a phone
/// through this screen) is refused. Only the PC posts on its own.
fn posted_by_hand(posts_itself: bool) -> anyhow::Result<()> {
    if let Some(why) = auto_post_refused(posts_itself, remote::client_mode()) {
        anyhow::bail!(why);
    }
    Ok(())
}

fn auto_post_refused(posts_itself: bool, screen: bool) -> Option<&'static str> {
    (posts_itself && screen).then_some("On this Mac, shorts are posted by hand: turn off posting it automatically, make it, then post it from the Library.")
}

#[cfg(test)]
#[test]
fn a_screen_never_posts_by_itself() {
    assert!(auto_post_refused(true, true).is_some_and(|w| w.contains("by hand")));
    assert_eq!((auto_post_refused(false, true), auto_post_refused(true, false), auto_post_refused(false, false)), (None, None, None));
}

/// The window found the PC off (or back): shorts are made on this computer by hand until it is back. Never relayed.
#[tauri::command]
fn remote_fallback(on: bool, host: Option<String>, state: Option<String>) -> Res<bool> {
    if on && !remote::client_mode() {
        return Err("only a screen for a PC falls back to making shorts itself".into());
    }
    remote::set_fallback(on, host.as_deref(), state.as_deref().unwrap_or(""));
    Ok(remote::fallback())
}

/// The PC this screen is signed in to and sees answering (empty token: not now), so a phone signed in here can see the
/// PC's pictures and videos. Kept in memory only. Never relayed.
#[tauri::command]
fn remote_pc_session(host: String, token: String) {
    remote::set_pc_session(&host, if remote::client_mode() { &token } else { "" });
}

/// This Mac's own queued uploads (every channel) and how long until each can go up, for its window while the Library
/// shows the PC's shorts. Local files only. Never relayed.
#[tauri::command]
async fn remote_upload_queue() -> Res<Vec<Value>> {
    blocking(|| {
        let now = youtube::now_secs();
        let quota = if quota_out() { youtube::quota_resets(now) } else { 0 };
        let mut out = vec![];
        each_channel(|c| {
            let left = blocked_until().max(quota).saturating_sub(now);
            for j in pending_uploads() {
                out.push(json!({"id": j["id"], "title": j["title"], "channel": c.title, "left": left, "autopilot": j["auto_post"] == true}));
            }
        });
        Ok(out)
    })
    .await
}

/// What a Mac running by itself makes with ("" on a PC or a screen), for its badge. Never relayed.
#[tauri::command]
async fn engines_here() -> Res<String> {
    blocking(|| Ok(pipeline::engines_here())).await
}

/// Who writes on this screen while the PC is off (Settings; kept on this computer only). Never relayed.
#[tauri::command]
fn remote_writer(writer: Option<String>) -> Res<String> {
    if let Some(w) = writer {
        remote::set_mac_writer(&w).map_err(err)?;
    }
    Ok(remote::mac_writer())
}

/// A live event the PC sent this screen, passed on to the phones signed in here. Never relayed.
#[tauri::command]
fn remote_forward(event: String, payload: Value) {
    remote::forward(&event, payload);
}

/// Keeps the PC's formula and lessons for one channel on this screen, for shorts it makes while the PC is off. Never relayed.
#[tauri::command]
async fn remote_keep_formula(id: String, formula: Value, brain: Value, plan: Option<Value>) -> Res<Value> {
    blocking(move || {
        anyhow::ensure!(remote::client_mode(), "only a screen keeps a copy of the PC's formula");
        anyhow::ensure!(settings::channels().iter().any(|c| c.id == id), "that channel is not linked on this computer");
        let _pin = settings::pin_channel(&id);
        let plan = match plan {
            Some(p) => auto::keep_pc_plan(&p)?,
            None => false,
        };
        Ok(json!({"formula": formula::keep_copy(&formula)?, "lessons": brain::keep_lessons(&brain)?, "plan": plan}))
    })
    .await
}

/// Downloads NVIDIA's CUDA 12 + cuDNN 9 runtime (~2.6 GB) and the GPU voice engine, so local voices use the GPU.
#[tauri::command]
async fn setup_gpu_voice(app: AppHandle) -> Res<()> {
    blocking(move || {
        // Runs alongside everything else (it is just a download); only one GPU setup at a time.
        static SETUP: AtomicBool = AtomicBool::new(false);
        if SETUP.swap(true, Ordering::SeqCst) {
            anyhow::bail!("the GPU pack is already downloading");
        }
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                SETUP.store(false, Ordering::SeqCst);
            }
        }
        let _done = Done;
        let log = logger(app);
        if !on_path("nvidia-smi") {
            anyhow::bail!("no NVIDIA GPU driver found on this computer");
        }
        tools::tts_engine(&log, true)?;
        tools::setup_cuda(&log)
    })
    .await
}

/// Automations only post by themselves when the channel's auto-publish is on, pre-flight found no blocker and the script
/// scored enough;
/// otherwise the short waits in the Library for the user.
fn may_publish(s: &Settings, id: &str, log: &dyn Fn(&str)) -> bool {
    if !s.auto_publish {
        log("⏳ Made and waiting for your approval in the Library (this channel's auto-publish is off)");
        return false;
    }
    let script: Value = pipeline::job_dir(id).ok().and_then(|d| std::fs::read_to_string(d.join("script.json")).ok()).and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_default();
    if director::has_blocker(&script) {
        log("⏳ Not posted: pre-flight found a blocker. Check the short in the Library");
        return false;
    }
    if news::held(&script) {
        log(&format!("⏳ Not posted: it scored {} of 100 and {} is the minimum. It waits for your approval in the Library", script["quality"]["total"], director::MIN_QUALITY));
        return false;
    }
    true
}

/// Up to `n` new shorts for the pinned (non-story) channel, best first: its winning formula, today's Growth Director
/// picks (competitors' breakouts; at most `director_limit`), follow-ups to its own shorts that are blowing up, then
/// what is trending in general, in its niche and on YouTube's most-popular chart. Returns the new job ids.
fn find_shorts(s: &Settings, n: usize, director_limit: u64, with_formula: bool, log: &dyn Fn(&str)) -> anyhow::Result<Vec<String>> {
    // 0) The channel chose to follow its winning formula: its suggestions go first, made exactly that way.
    let planned = if with_formula { fresh_topics(&formula::auto_topics(n), log) } else { vec![] };
    let mut ids = if planned.is_empty() { vec![] } else { formula::queue(s, &planned, log)? };
    // 0b) Today's Growth Director picks: complete, pre-checked packages.
    for idx in director::auto_picks(s, ((n - ids.len().min(n)) as u64).min(director_limit)) {
        match director::claim_package(s, &idx) {
            Ok(id) => ids.push(id),
            Err(e) => log(&format!("  Director pick skipped: {e:#}")),
        }
    }
    let n = n - ids.len().min(n);
    // 1) A short of yours is blowing up: its follow-up goes first.
    let smart: Vec<Value> = growth::picks().into_iter().filter(|p| growth::claim(p["video_id"].as_str().unwrap_or("")).unwrap_or(false)).take(n).collect();
    let mut topics: Vec<String> = smart.iter().filter_map(|p| p["topic"].as_str().map(String::from)).collect();
    // 2) Fill the rest from what is trending in general and in your niche.
    if n > 0 && topics.len() < n {
        let google = trends::google_trends("US").unwrap_or_default();
        let chart = youtube::trending_chart(s, "US", "").unwrap_or_default();
        let mut s2 = s.clone();
        let niche = trends::niche_query(&mut s2).and_then(|q| youtube::trending(&s2, &q).map(|(v, _)| v)).unwrap_or_default();
        // A failed trend search must not lose the shorts already set up above.
        match trends::opportunities(s, &google, &chart, &niche) {
            Ok(picks) => topics.extend(picks["picks"].as_array().into_iter().flatten().filter_map(|p| p["topic"].as_str().map(String::from))),
            Err(e) if ids.is_empty() && topics.is_empty() => return Err(e),
            Err(e) => log(&format!("  trend ideas skipped: {e:#}")),
        }
    }
    let topics: Vec<String> = fresh_topics(&topics, log).into_iter().take(n).collect();
    let formula_of = |t: &str| smart.iter().find(|p| p["formula"].is_object() && p["topic"].as_str().is_some_and(|x| x.trim() == t));
    ids.extend(topics.iter().map(|t| match formula_of(t) {
        Some(p) => pipeline::create_job_with(t, &[], &formula::brief(p), formula::length(p)),
        None => pipeline::create_job(t, &[]),
    }).collect::<anyhow::Result<Vec<_>>>()?);
    Ok(ids)
}

/// About once a day, look at which stories are popular again (in the niche last researched) so new series follow them.
fn refresh_story_research(s: &Settings, log: &dyn Fn(&str)) {
    let last = story::last_research();
    if last.as_ref().and_then(|r| r["at"].as_u64()).is_none_or(|at| youtube::now_secs() > at + 86400) {
        let niche = last.as_ref().and_then(|r| r["niche"].as_str()).unwrap_or("").to_string();
        if let Err(e) = story::research(s, &niche, log) {
            log(&format!("  popular stories check skipped: {e:#}"));
        }
    }
}

// ---------- full autopilot (every channel) ----------

/// Furthest ahead the autopilot looks: a short you scheduled weeks out neither fills its buffer nor pushes it back.
const AHEAD: u64 = 3 * 86400;

/// The pinned channel's shorts waiting to go live in the next few days: scheduled, held back for YouTube's limits,
/// or made by the autopilot and not on YouTube yet.
fn autopilot_waiting(jobs: &[Value], todo: &[String]) -> usize {
    let now = youtube::now_secs();
    jobs.iter()
        .filter(|j| {
            j["pending_upload"] == true
                || youtube::parse_rfc3339(j["publish_at"].as_str().unwrap_or("")).is_some_and(|t| t > now && t <= now + AHEAD)
                || j["status"] == "draft" && todo.iter().any(|t| j["id"] == t.as_str())
        })
        .count()
}

fn autopilot_todo() -> Vec<String> {
    let mut todo: Vec<String> = serde_json::from_value(auto::pilot()["todo"].clone()).unwrap_or_default();
    todo.retain(|id| pipeline::load_state(id).is_ok_and(|j| j.video_id.is_empty() && !j.pending_upload));
    todo
}

/// Each channel's uploads as YouTube last had them, kept 10 minutes for routine planning (a make decision and the check
/// right before an upload read it fresh).
static SCHEDULE: std::sync::Mutex<Option<std::collections::HashMap<String, (u64, youtube::Schedule)>>> = std::sync::Mutex::new(None);
/// How far back the channel's uploads are read: same-topic shorts are looked for this far.
const HISTORY: u64 = 14 * 86400;

/// The pinned channel's uploads and scheduled shorts as YouTube has them, whatever computer posted them, read at most
/// every 10 minutes. None: not linked, or YouTube could not be read.
fn channel_schedule(s: &Settings) -> Option<youtube::Schedule> {
    if !youtube::is_connected() {
        return None;
    }
    let (ch, now) = (settings::active_channel(), youtube::now_secs());
    let cached = SCHEDULE.lock().unwrap().as_ref().and_then(|m| m.get(&ch).filter(|(at, _)| now < at + 600).map(|(_, v)| v.clone()));
    if cached.is_some() {
        return cached;
    }
    let v = youtube::schedule(s, now.saturating_sub(HISTORY)).ok()?;
    SCHEDULE.lock().unwrap().get_or_insert_with(Default::default).insert(ch, (now, v.clone()));
    Some(v)
}

/// The pinned channel's list is out of date (after an upload, or before a decision that needs it fresh).
fn forget_schedule() {
    if let Some(m) = SCHEDULE.lock().unwrap().as_mut() {
        m.remove(&settings::active_channel());
    }
}

/// Shorts waiting to go live on the pinned channel in the next few days, counted from YouTube itself so the PC and its
/// screen share one count, plus this computer's made-but-not-posted ones. YouTube unreadable, or only part of the
/// channel read: None, and the autopilot makes nothing new that turn (on the PC too).
fn shared_waiting(s: &Settings, jobs: &[Value], todo: &[String]) -> Option<usize> {
    let unposted = jobs.iter().filter(|j| j["video_id"].as_str().unwrap_or("").is_empty() && (j["pending_upload"] == true || j["status"] == "draft" && todo.iter().any(|t| j["id"] == t.as_str()))).count();
    waiting_from(channel_schedule(s).as_ref(), unposted, youtube::now_secs())
}

fn waiting_from(youtube: Option<&youtube::Schedule>, unposted: usize, now: u64) -> Option<usize> {
    youtube.filter(|y| y.complete).map(|y| on_youtube_waiting(&y.items, now) + unposted)
}

fn on_youtube_waiting(items: &[(u64, String)], now: u64) -> usize {
    items.iter().filter(|(t, _)| *t > now && *t <= now + AHEAD).count()
}

/// Words that say what a title is about (common words dropped, simple plurals folded).
fn title_words(t: &str) -> std::collections::HashSet<String> {
    const COMMON: &[&str] = &["the", "and", "for", "with", "you", "your", "this", "that", "why", "how", "what", "are", "was", "from", "into", "about", "its", "has",
        "have", "will", "can", "our", "out", "they", "them", "just", "ever", "most", "more", "when", "who", "does", "did", "not", "all", "one", "were", "shorts"];
    t.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() >= 3 && !COMMON.contains(w))
        .map(|w| if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") { w[..w.len() - 1].to_string() } else { w.to_string() }).collect()
}

/// Two titles about the same thing: nearly all the words of the shorter one are in the other.
fn similar_title(a: &str, b: &str) -> bool {
    let (x, y) = (title_words(a), title_words(b));
    let small = x.len().min(y.len());
    let common = x.intersection(&y).count();
    small > 0 && common >= small.min(2) && common * 5 >= small * 4
}

/// A video live in the last 14 days or scheduled on the pinned channel (posted by any computer) about the same thing.
fn on_channel_lately(s: &Settings, topic: &str) -> Option<String> {
    same_topic(&channel_schedule(s)?.items, topic, youtube::now_secs())
}

fn same_topic(items: &[(u64, String)], topic: &str, now: u64) -> Option<String> {
    items.iter().filter(|(t, _)| *t >= now.saturating_sub(HISTORY)).find(|(_, title)| similar_title(topic, title)).map(|(_, title)| title.clone())
}

/// How many of the channel's recent uploads on YouTube this computer did not make (`mine`: its shorts' video ids).
fn made_elsewhere(youtube_ids: &[String], mine: &std::collections::HashSet<String>) -> usize {
    youtube_ids.iter().filter(|v| !v.is_empty() && !mine.contains(*v)).count()
}

/// The next posting time after the latest one (`times`: everything scheduled or live, from YouTube and this computer)
/// in the next few days: `target` a day, spread over the posting hours.
fn release_time(times: impl Iterator<Item = u64>, now: u64, target: u32, tz_offset_min: i64, post_hours: &str) -> u64 {
    let last = times.filter(|t| *t <= now + AHEAD).max();
    auto::next_post(target, last.unwrap_or(0).max(now + 1800), tz_offset_min, post_hours)
}

/// What the autopilot does with a made short, by what YouTube has on the channel right now (read fresh).
#[derive(Debug, PartialEq)]
enum Verdict {
    Post,
    /// Not now: tried again next turn.
    Wait(String),
    /// Never by itself: it stays in the Library for you to post by hand, with this note.
    Keep(String),
}

/// `topic` and `title` (the short's own title, "" if none): either one close to a recent title on the channel counts as
/// the same thing (two computers can title one topic differently).
fn upload_verdict(youtube: Option<&youtube::Schedule>, target: u32, topic: &str, title: &str, story_part: bool, now: u64) -> Verdict {
    let Some(y) = youtube.filter(|y| y.complete) else {
        return Verdict::Wait("can't read all of this channel's uploads from YouTube right now; it tries again next turn".into());
    };
    let waiting = on_youtube_waiting(&y.items, now);
    if waiting >= target as usize {
        let why = format!("{waiting} shorts are already waiting to go live on the channel (posted from the other computer meanwhile)");
        // A story part is never skipped: it waits for its slot.
        return if story_part { Verdict::Wait(why) } else { Verdict::Keep(format!("Not posted: {why}. Post it by hand if you still want it")) };
    }
    match same_topic(&y.items, topic, now).or_else(|| (!title.trim().is_empty()).then(|| same_topic(&y.items, title, now)).flatten()).filter(|_| !story_part) {
        Some(t) => Verdict::Keep(format!("Not posted: “{t}” went on the channel meanwhile (live or scheduled in the last 14 days). Post it by hand if you still want it")),
        None => Verdict::Post,
    }
}

/// Automated work may go ahead here: always on the PC; on a screen only while it may automate (its PC seen down
/// behind a working relay), in the same PC-off stretch the short belongs to, and seen down again right now.
fn mac_may_post(screen: bool, automating: bool, same_stretch: bool, pc_down: impl FnOnce() -> bool) -> bool {
    !screen || (automating && same_stretch && pc_down())
}

/// `stretch`: the PC-off stretch the work belongs to ("" = none, never the current one).
fn automation_may_run(stretch: &str) -> bool {
    mac_may_post(remote::client_mode(), remote::may_automate(), !stretch.is_empty() && remote::stretch() == stretch, remote::pc_seen_down)
}

#[cfg(test)]
#[test]
fn one_count_from_youtube_and_no_guessing_on_a_mac() {
    let now = 1_800_000_000;
    let items = vec![(now - 3600, "live an hour ago".to_string()), (now + 3600, "the Mac's, later today".into()), (now + 86400, "the PC's, tomorrow".into()), (now + 30 * 86400, "weeks out".into())];
    let yt = youtube::Schedule { items: items.clone(), complete: true, ..Default::default() };
    // YouTube's own list counts whatever computer posted it, plus this computer's made-but-not-posted shorts.
    assert_eq!(waiting_from(Some(&yt), 1, now), Some(3));
    assert_eq!(waiting_from(Some(&yt), 0, now), Some(2));
    // YouTube unreadable, or only part of the channel read: nothing to count by, on the PC and the Mac alike.
    assert_eq!(waiting_from(None, 0, now), None);
    assert_eq!(waiting_from(Some(&youtube::Schedule { items, complete: false, ..Default::default() }), 0, now), None);
}

/// Two computers automating one channel on their own (a standalone PC and a standalone Mac with the same logins), same
/// shorts a day and hours, talking only through YouTube. Each decides to make by a fresh read of the channel, skips
/// topics already there, takes minutes to make, and reads it fresh again right before posting, at the next free slot.
/// Both work from the same idea list in the same order (the worst case). Returns what went up and how many were kept
/// back for a manual post.
#[cfg(test)]
fn two_automators(days: u64, target: u32) -> (Vec<(u64, String)>, usize) {
    let (tz, hours) = (0, "07:00-22:00");
    let start = 1_800_000_000 / 86400 * 86400; // a local midnight
    let ideas = ["Why cats purr", "How bees dance to talk", "The octopus has three hearts", "Mantis shrimp punch faster than bullets",
        "The deepest trench in the ocean", "Why the sky turns red at sunset", "How whales sing across oceans", "Why flamingos stand on one leg",
        "The loudest animal on Earth", "How ants farm fungus", "Why owls turn their heads", "The tardigrade survives space", "How bats see with sound",
        "Why zebras have stripes", "The fastest bird in a dive", "How chameleons change colour", "Why cats always land on their feet",
        "How glaciers carve valleys", "The tallest waterfall on Earth", "Why volcanoes erupt"];
    struct Computer { making: Option<(String, u64)>, next: usize, minutes: u64 }
    let mut pcs = [Computer { making: None, next: 0, minutes: 6 }, Computer { making: None, next: 0, minutes: 9 }];
    let (mut youtube, mut kept): (Vec<(u64, String)>, usize) = (vec![], 0);
    let read = |yt: &Vec<(u64, String)>| youtube::Schedule { items: yt.clone(), complete: true, ..Default::default() };
    for minute in 0..days * 1440 {
        let now = start + minute * 60;
        for k in if minute % 2 == 0 { [0, 1] } else { [1, 0] } {
            let pc = &mut pcs[k];
            if let Some((topic, ready)) = pc.making.clone() {
                if now < ready {
                    continue;
                }
                let fresh = read(&youtube);
                match upload_verdict(Some(&fresh), target, &topic, &topic, false, now) {
                    Verdict::Post => {
                        let at = release_time(fresh.items.iter().map(|(t, _)| *t), now, target, tz, hours);
                        youtube.push((at, topic));
                    }
                    Verdict::Keep(_) => kept += 1,
                    Verdict::Wait(_) => continue,
                }
                pc.making = None;
                continue;
            }
            let fresh = read(&youtube);
            if waiting_from(Some(&fresh), 0, now).is_none_or(|w| w >= target as usize) {
                continue;
            }
            while pc.next < ideas.len() && same_topic(&fresh.items, ideas[pc.next], now).is_some() {
                pc.next += 1;
            }
            if let Some(t) = ideas.get(pc.next) {
                pc.making = Some((t.to_string(), now + pc.minutes * 60));
                pc.next += 1;
            }
        }
    }
    (youtube, kept)
}

#[cfg(test)]
#[test]
fn two_automators_on_one_channel_keep_to_the_target_and_never_repeat_a_topic() {
    let (target, days) = (3, 4);
    let (youtube, kept) = two_automators(days, target);
    let per_day = |yt: &[(u64, String)]| {
        let mut m = std::collections::BTreeMap::new();
        for (t, _) in yt {
            *m.entry(t / 86400).or_insert(0u32) += 1;
        }
        m
    };
    let days_seen = per_day(&youtube);
    assert!(days_seen.values().all(|n| *n <= target), "never more than {target} a day: {days_seen:?}");
    assert!(days_seen.values().filter(|n| **n == target).count() >= 3, "and it keeps the channel full: {days_seen:?}");
    for (i, a) in youtube.iter().enumerate() {
        for b in &youtube[i + 1..] {
            assert!(!similar_title(&a.1, &b.1), "the same topic twice: “{}” and “{}”", a.1, b.1);
        }
    }
    assert!(kept > 0, "the slower computer made shorts the other had already filled or posted: kept for a manual post");
    // The documented race: both computers read in the same seconds, then both post, before either sees the other's.
    // Only then can the same topic (or one slot too many) go up twice: the window is the seconds between the fresh read
    // and the upload.
    let now = 1_800_000_000;
    let (a_read, b_read) = (youtube::Schedule { complete: true, ..Default::default() }, youtube::Schedule { complete: true, ..Default::default() });
    let both = [&a_read, &b_read].map(|r| upload_verdict(Some(r), target, "Why cats purr", "", false, now));
    assert_eq!(both, [Verdict::Post, Verdict::Post], "inside the window neither can see the other");
    let after = youtube::Schedule { items: vec![(now + 3600, "Why Cats Purr".into())], complete: true, ..Default::default() };
    assert!(matches!(upload_verdict(Some(&after), target, "Why cats purr", "", false, now + 5), Verdict::Keep(_)), "seconds later, it can");
}

#[cfg(test)]
#[test]
fn uploads_this_computer_did_not_make_are_counted() {
    let mine: std::collections::HashSet<String> = ["v1".to_string(), "v2".to_string()].into();
    let ids = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(made_elsewhere(&ids(&["v1", "v2"]), &mine), 0, "all made here: no note");
    assert_eq!(made_elsewhere(&ids(&["v1", "v9", "v8", ""]), &mine), 2, "two from another computer (or YouTube Studio)");
    assert_eq!(made_elsewhere(&[], &mine), 0);
}

#[cfg(test)]
#[test]
fn right_before_an_upload_youtube_decides() {
    let now = 1_800_000_000;
    let yt = |items: Vec<(u64, &str)>| youtube::Schedule { items: items.into_iter().map(|(t, x)| (t, x.to_string())).collect(), complete: true, ..Default::default() };
    let one = yt(vec![(now + 3600, "Why cats purr")]);
    assert_eq!(upload_verdict(Some(&one), 2, "How octopuses see colour", "", false, now), Verdict::Post);
    // The other computer filled the slots meanwhile: kept for you, never posted by itself (a story part waits).
    let full = yt(vec![(now + 3600, "a"), (now + 7200, "b")]);
    assert!(matches!(upload_verdict(Some(&full), 2, "How octopuses see colour", "", false, now), Verdict::Keep(n) if n.starts_with("Not posted: 2 shorts")));
    assert!(matches!(upload_verdict(Some(&full), 2, "Part 3", "", true, now), Verdict::Wait(_)));
    // The same topic went up meanwhile (a story part's title repeats its series, so it is not compared).
    assert!(matches!(upload_verdict(Some(&one), 2, "why do cats purr", "", false, now), Verdict::Keep(n) if n.contains("“Why cats purr” went on the channel")));
    assert_eq!(upload_verdict(Some(&one), 2, "why do cats purr", "", true, now), Verdict::Post);
    // Can't read it all: nothing goes up this turn.
    assert!(matches!(upload_verdict(None, 2, "x", "", false, now), Verdict::Wait(_)));
    assert!(matches!(upload_verdict(Some(&youtube::Schedule { items: vec![], complete: false, ..Default::default() }), 2, "x", "", false, now), Verdict::Wait(_)));
    // Older than 14 days does not block a topic.
    assert_eq!(upload_verdict(Some(&yt(vec![(now - 15 * 86400, "Why cats purr")])), 2, "why do cats purr", "", false, now), Verdict::Post);
}

#[cfg(test)]
#[test]
fn the_same_topic_is_not_made_twice() {
    assert!(similar_title("Why octopuses have three hearts", "Octopuses Have 3 Hearts?! #shorts"));
    assert!(similar_title("the deepest trench in the ocean", "Deepest Trench In The Ocean"));
    assert!(similar_title("Volcanoes", "Volcanoes erupting in Iceland"));
    assert!(!similar_title("Mariana Trench", "Mariana Islands history"));
    assert!(!similar_title("Why cats purr", "Why dogs bark at night"));
    assert!(!similar_title("", "Anything at all"), "nothing to compare");
}

#[cfg(test)]
#[test]
fn a_mac_posts_only_while_the_pc_is_off() {
    assert!(mac_may_post(false, false, false, || panic!("the PC never asks itself")));
    assert!(mac_may_post(true, true, true, || true), "PC seen down: the Mac's own autopilot posts");
    assert!(!mac_may_post(true, true, true, || false), "the PC answered again (or the relay is gone): handed off, not posted");
    assert!(!mac_may_post(true, true, false, || true), "made in another stretch, or before a restart: not posted");
    assert!(!mac_may_post(true, false, true, || true), "relay unreachable: manual makes only, no automation");
}

const HANDED_OFF: &str = "Made while the PC was off: post it by hand";

/// The PC is back (or this screen's PC-off stretch ended): what the screen's autopilot made and did not post stays in
/// its Library for you, and is never posted by it later. Ideas it had not made yet are dropped from its list.
fn hand_off(app: &AppHandle, ids: &[String]) {
    let mut made = 0;
    for id in ids {
        let Ok(mut st) = pipeline::load_state(id) else { continue };
        if !st.video_id.is_empty() {
            continue;
        }
        if st.status == "draft" {
            (st.error, st.by_hand) = (HANDED_OFF.into(), true);
            made += 1;
        } else if st.status == "queued" {
            (st.status, st.error) = ("failed".into(), "Not made: the PC came back and plans this channel again".into());
        }
        let _ = pipeline::save_state(id, &st);
    }
    let mut p = auto::pilot();
    let todo: Vec<String> = autopilot_todo().into_iter().filter(|t| !ids.contains(t)).collect();
    p["todo"] = json!(todo);
    auto::save_pilot(&p);
    if made > 0 {
        logger(app.clone())(&format!("⏳ {made} short(s) made on this Mac while the PC was off are not posted: {HANDED_OFF}"));
        notify_by_hand(app, made);
    }
}

/// A made short the autopilot will not post after all: it stays in the Library with `note`, for you to post by hand.
fn keep_by_hand(app: &AppHandle, id: &str, note: &str) {
    if let Ok(mut st) = pipeline::load_state(id) {
        (st.error, st.by_hand) = (note.into(), true);
        let _ = pipeline::save_state(id, &st);
    }
    logger(app.clone())(&format!("⏳ {note}"));
    notify_by_hand(app, 1);
}

fn notify_by_hand(app: &AppHandle, made: usize) {
    let (title, place) = if remote::client_mode() { ("Made while the PC was off", "this Mac's Library") } else { ("Not posted by the autopilot", "the Library") };
    let _ = show_notification(&app.config().identifier, title, &format!("{made} short(s) wait in {place}. Post them by hand."));
    let _ = app.emit("jobs-changed", ());
}

/// The autopilot's settings for the pinned channel. On a screen they are the PC's, as last copied (never its own,
/// possibly stale ones): no copy, or a story channel, means it is not automated there.
fn pilot_settings() -> Settings {
    let mut s = Settings::load();
    if remote::client_mode() {
        let plan = auto::pc_plan();
        s.pilot_on = Some(plan.as_ref().is_some_and(|p| p["on"] == true && p["story"] == false));
        if let Some(p) = plan {
            s.pilot_per_day = p["target"].as_u64().map(|n| n as u32);
            s.pilot_hours = p["making_hours"].as_str().unwrap_or("").into();
            s.pilot_post_hours = p["posting_hours"].as_str().unwrap_or("").into();
            (s.autopilot.enabled, s.auto_publish, s.story.enabled) = (p["running"] == true, p["auto_publish"] == true, p["story"] == true);
            s.autopilot.tz_offset_min = p["tz_offset_min"].as_i64().unwrap_or(s.autopilot.tz_offset_min);
        }
    }
    s
}

fn quota_out() -> bool {
    youtube::quota()["exhausted"] == true
}

/// The pinned channel's autopilot shorts a day: its own number, else the autopilot's.
fn target(s: &Settings) -> u32 {
    s.pilot_per_day.unwrap_or(s.autopilot.per_day)
}

/// The autopilot works on the pinned channel: you turned it on for it (and not to 0 a day).
fn pilot_on(s: &Settings) -> bool {
    s.pilot_on == Some(true) && target(s) > 0
}

/// Before channels could be chosen one by one, the autopilot ran every channel: if it was on and no channel has been
/// chosen yet, every channel it ran stays on, once. Otherwise channels are off until you turn them on.
fn choose_channels_once() {
    let ap = Settings::load().autopilot;
    let mut unset = true;
    each_channel(|_| unset &= Settings::load().pilot_on.is_none());
    if !(ap.enabled && unset) {
        return;
    }
    each_channel(|_| {
        let mut s = Settings::load();
        s.pilot_on = Some(target(&s) > 0);
        let _ = s.save();
    });
}

/// The pinned channel's making and posting hours: its own, else the autopilot's.
fn making_hours(s: &Settings) -> String {
    if s.pilot_hours.trim().is_empty() { s.autopilot.hours.clone() } else { s.pilot_hours.clone() }
}
fn posting_hours(s: &Settings) -> String {
    if s.pilot_post_hours.trim().is_empty() { s.autopilot.post_hours.clone() } else { s.pilot_post_hours.clone() }
}

/// The pinned channel's next release time: the first posting time after its latest one in the next few days.
fn next_release(s: &Settings) -> String {
    let now = youtube::now_secs();
    // What YouTube has scheduled counts too, whichever computer posted it, so the PC and its screen never double a slot.
    let theirs: Vec<u64> = channel_schedule(s).map(|y| y.items.into_iter().map(|(t, _)| t).collect()).unwrap_or_default();
    let mine: Vec<u64> = pipeline::list_jobs().iter().flat_map(|j| [j["publish_at"].as_str(), j["pending_at"].as_str()]).flatten().filter_map(youtube::parse_rfc3339).collect();
    youtube::to_rfc3339(release_time(mine.into_iter().chain(theirs), now, target(s), s.autopilot.tz_offset_min, &posting_hours(s)))
}

/// Why the autopilot is not making a short for the pinned channel right now (None = it can).
fn autopilot_hold(s: &Settings, jobs: &[Value], todo: &[String]) -> Option<String> {
    let ap = &s.autopilot;
    let (day, minute) = auto::local_now(ap.tz_offset_min);
    Some(if !pilot_on(s) && remote::client_mode() {
        "not automated on the PC (or its plan is not copied to this Mac yet)".into()
    } else if let Some(why) = remote::automation_waits().filter(|_| remote::client_mode()) {
        why.into()
    } else if !pilot_on(s) {
        "not automated: turn it on in Autopilot".into()
    } else if !ap.enabled {
        "paused for every channel".into()
    } else if !youtube::is_connected() {
        "not linked: connect it in Settings".into()
    } else if !s.auto_publish {
        "this channel's auto-publish is off".into()
    } else if quota_out() {
        "YouTube's daily API quota is used up (resets 10:00 South Africa time)".into()
    } else if youtube::now_secs() < blocked_until() {
        format!("YouTube's daily upload limit for this channel; resumes {} UTC", youtube::to_rfc3339(blocked_until()))
    } else if auto::pilot()["paused_day"].as_i64() == Some(day) {
        "paused until tomorrow after 3 failures today (see the log)".into()
    } else if !auto::in_hours(&making_hours(s), minute) {
        format!("waiting for its making hours ({})", making_hours(s))
    } else {
        match shared_waiting(s, jobs, todo) {
            None => "can't read all of this channel's uploads from YouTube, so it makes nothing new this turn; it tries again next turn".into(),
            Some(waiting) if waiting >= target(s) as usize => format!("{waiting} shorts waiting to go live: a day's worth"),
            Some(_) => return None,
        }
    })
}

fn autopilot_held(s: &Settings) -> bool {
    autopilot_hold(s, &pipeline::list_jobs(), &autopilot_todo()).is_some()
}

/// One autopilot turn for the pinned channel: make one short (finding a day's worth of ideas when it has none
/// waiting) and schedule it at the channel's next posting time. Story channels make their next part; the autopilot
/// first decides whether to continue a story that is catching on or start a new one.
fn autopilot_turn(app: &AppHandle, title: &str) -> anyhow::Result<()> {
    let stretch = remote::stretch();
    if autopilot_held(&pilot_settings()) || !automation_may_run(&stretch) {
        return Ok(());
    }
    let Ok(_busy) = Busy::wait("Autopilot") else { return Ok(()) };
    let s = pilot_settings();
    if autopilot_held(&s) {
        return Ok(()); // the wait can be long: the hours may have ended or the switch gone off
    }
    let log = logger(app.clone());
    upload_pending(&s, &log);
    let mut todo = autopilot_todo();
    // A story part not on YouTube yet goes first (a part is never skipped); then the oldest unfinished short.
    let next = if s.story.enabled { story_unpublished() } else { None }.or_else(|| todo.first().cloned());
    let id = match next {
        Some(id) => id,
        None => {
            let need = (target(&s) as usize).saturating_sub(shared_waiting(&s, &pipeline::list_jobs(), &todo).unwrap_or(usize::MAX)).max(1);
            let ids = if s.story.enabled {
                log(&format!("⚙ Autopilot · {title}: writing the next story part…"));
                refresh_story_research(&s, &log);
                story::steer(&log);
                story::next_parts(&s, 1, &log)?
            } else if remote::client_mode() && auto::pc_plan().is_some_and(|p| p["faceless"] == true) {
                return Ok(()); // a faceless VOD channel's sources are on the PC
            } else if faceless::auto_on(&settings::active_channel()) {
                log(&format!("⚙ Autopilot · {title}: finding up to {need} faceless VOD Shorts…"));
                let fresh = |t: &[String]| fresh_topics(t, &log).into_iter().filter(|x| on_channel_lately(&s, x).is_none()).collect::<Vec<_>>();
                let ids = faceless::autopilot_turn(&s, need, &log, &fresh)?;
                if ids.is_empty() {
                    return Ok(()); // nothing above the fit threshold: no filler
                }
                ids
            } else {
                log(&format!("⚙ Autopilot · {title}: planning {need} shorts…"));
                // Topics already on the channel lately (from any computer) are left out.
                let fresh = |t: &[String]| fresh_topics(t, &log).into_iter().filter(|x| on_channel_lately(&s, x).is_none()).collect::<Vec<_>>();
                brain::ideas(need, &log, &fresh, &|n| find_shorts(&s, n, director::MAX_PER_DAY, false, &log))?
            };
            let _ = app.emit("jobs-changed", ());
            todo.extend(ids.iter().cloned());
            let mut st = auto::pilot();
            st["todo"] = json!(todo); // saved before anything can fail, so no new short is ever lost
            auto::save_pilot(&st);
            ids.into_iter().next().ok_or_else(|| anyhow::anyhow!("no new ideas found"))?
        }
    };
    // Planning can take a while: the hours, limits and switch are checked again before anything is made.
    if autopilot_held(&pilot_settings()) {
        return Ok(());
    }
    if !todo.contains(&id) {
        todo.push(id.clone());
        let mut st = auto::pilot();
        st["todo"] = json!(todo);
        auto::save_pilot(&st);
    }
    let topic = pipeline::load_state(&id).map(|j| j.topic).unwrap_or_default();
    let story_part = story_part(&id).is_some();
    let ready = pipeline::load_state(&id).is_ok_and(|j| j.status == "draft");
    if !ready {
        // About to make one: what YouTube has on the channel now (read fresh, once), so the other computer's latest count.
        forget_schedule();
        if autopilot_held(&s) {
            return Ok(());
        }
    }
    if !ready && !story_part {
        // The same topic went up lately (from this computer or the other one): not made twice.
        if let Some(t) = on_channel_lately(&s, &topic) {
            if let Ok(mut st) = pipeline::load_state(&id) {
                (st.status, st.error) = ("failed".into(), format!("Skipped: “{t}” is already on the channel (live or scheduled in the last 14 days)"));
                let _ = pipeline::save_state(&id, &st);
            }
            let mut p = auto::pilot();
            p["todo"] = json!(autopilot_todo().into_iter().filter(|x| x != &id).collect::<Vec<_>>());
            auto::save_pilot(&p);
            log(&format!("  Autopilot · {title}: skipped “{topic}”: “{t}” is already on the channel"));
            let _ = app.emit("jobs-changed", ());
            return Ok(());
        }
    }
    // A screen makes nothing once its PC answers again (asked of the PC right now).
    if !ready && !automation_may_run(&stretch) {
        return Ok(());
    }
    if !ready && remote::client_mode() {
        if let Ok(mut st) = pipeline::load_state(&id) {
            (st.mac_auto, st.mac_stretch) = (true, stretch.clone());
            let _ = pipeline::save_state(&id, &st);
        }
    }
    // The PC-off stretch the short was made in (a screen posts only its own stretch's; "" on the PC, where it is unused).
    let made_in = pipeline::load_state(&id).map(|j| j.mac_stretch).unwrap_or_default();
    let made = ready || run_queue(app, &s, "script", std::slice::from_ref(&id), &log, |_, _| Ok(())) == 1;
    // Ok(true) = done with this short, Ok(false) = keep it for a later turn without counting a failure.
    let result: anyhow::Result<bool> = if llm::cancelled() {
        Ok(false)
    } else if !made {
        Err(anyhow::anyhow!("“{topic}” could not be made"))
    } else if !may_publish(&s, &id, &log) {
        // A held-back short stays in the Library for you; a held-back story part stops its series until you look.
        if story_part { Err(anyhow::anyhow!("story part “{topic}” is held back: check it in the Library")) } else { Ok(true) }
    } else {
        // Right before posting, YouTube decides (read fresh): the other computer may have filled the slot or posted the
        // same topic meanwhile. Then a screen asks the PC once more.
        forget_schedule();
        match upload_verdict(channel_schedule(&s).as_ref(), target(&s), &topic, &short_title(&id), story_part, youtube::now_secs()) {
            Verdict::Wait(why) => {
                log(&format!("⏳ Autopilot · {title}: “{topic}” is made and not posted yet: {why}"));
                Ok(false)
            }
            Verdict::Keep(note) => {
                keep_by_hand(app, &id, &note);
                Ok(true)
            }
            // The PC came back while this screen made it, or it was made in another stretch: the screen never posts it.
            Verdict::Post if !automation_may_run(&made_in) => {
                hand_off(app, std::slice::from_ref(&id));
                Ok(true)
            }
            Verdict::Post => post_now(&s, &id, &topic, title, &log),
        }
    };
    // Done, or failed twice (it stays in the Library; story parts are retried, never skipped).
    let mut st = auto::pilot();
    let tries = st["tries"][&id].as_u64().unwrap_or(0) + result.is_err() as u64;
    let mut todo = autopilot_todo();
    if matches!(result, Ok(true)) || tries >= 2 && !story_part {
        todo.retain(|x| x != &id);
    }
    let mut kept = json!({});
    for t in &todo {
        kept[t] = if *t == id { tries.into() } else { st["tries"][t].clone() };
    }
    (st["todo"], st["tries"]) = (json!(todo), kept);
    auto::save_pilot(&st);
    let _ = app.emit("jobs-changed", ());
    let _ = app.emit("autopilot-changed", ());
    result.map(|_| ())
}

/// A short's own title (its script's), "" before it has one.
fn short_title(id: &str) -> String {
    let script: Value = pipeline::job_dir(id).ok().and_then(|d| std::fs::read_to_string(d.join("script.json")).ok()).and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_default();
    script["title"].as_str().unwrap_or("").to_string()
}

/// Schedules a made short at the channel's next posting time after its latest one in the next few days (by the fresh
/// read just made). Ok(false): YouTube's quota is out; it is kept and goes up after the reset.
fn post_now(s: &Settings, id: &str, topic: &str, title: &str, log: &dyn Fn(&str)) -> anyhow::Result<bool> {
    // Posted by the autopilot: if the daily limit queues it, YouTube decides again before the queue posts it.
    if let Ok(mut st) = pipeline::load_state(id) {
        st.auto_post = true;
        let _ = pipeline::save_state(id, &st);
    }
    let at = next_release(s);
    match upload_one(s, &UploadItem { id: id.to_string(), privacy: "private".into(), publish_at: Some(at.clone()) }, log) {
        Ok(()) => {
            let up = pipeline::load_state(id).map(|j| !j.video_id.is_empty()).unwrap_or(false);
            let mut st = auto::pilot();
            st["last"] = if up { format!("“{topic}” scheduled for {at}") } else { format!("“{topic}” queued for YouTube's upload limit") }.into();
            auto::save_pilot(&st);
            Ok(true)
        }
        Err(e) if quota_out() => {
            log(&format!("⏳ Autopilot · {title}: “{topic}” is made and waits for YouTube's quota reset ({e:#})"));
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Every minute: one autopilot turn per channel, in turn, so every channel keeps up and your own tasks get turns too.
/// On a screen it runs only while its PC is off, by the PC's copied plan, and never learns (the PC does).
fn autopilot_loop(app: AppHandle) {
    choose_channels_once();
    let mut was = remote::stretch();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
        let screen = remote::client_mode();
        let mac = screen && remote::fallback();
        if screen && remote::stretch() != was {
            // A screen posts only what it made in this same PC-off stretch: anything left from before is yours.
            was = remote::stretch();
            each_channel(|_| hand_off(&app, &autopilot_todo()));
        }
        if (screen && !mac) || (!screen && !Settings::load().autopilot.enabled) {
            continue; // each channel's own making hours and switch are checked in its turn
        }
        each_channel(|c| {
            // Once a day, inside its making hours: review what came back, whatever else it is doing (the PC only).
            let s = pilot_settings();
            if !screen && !s.story.enabled && pilot_on(&s) && youtube::is_connected() && auto::in_hours(&making_hours(&s), auto::local_now(s.autopilot.tz_offset_min).1) {
                if let Err(e) = brain::learn(&s, &c.title, false, &logger(app.clone())) {
                    logger(app.clone())(&format!("  {}: today's review not finished: {e:#}", c.title));
                }
            }
            if let Err(e) = autopilot_turn(&app, &c.title) {
                logger(app.clone())(&format!("✖ Autopilot · {}: {e:#}", c.title));
                auto::pilot_failed(pilot_settings().autopilot.tz_offset_min);
                let _ = app.emit("autopilot-changed", ());
            }
        });
    }
}

fn autopilot_report() -> Value {
    choose_channels_once();
    let mut ap = Settings::load().autopilot;
    let mut channels = vec![];
    let mut pc_running = false;
    each_channel(|c| {
        let s = pilot_settings();
        pc_running |= s.autopilot.enabled;
        let (jobs, todo) = (pipeline::list_jobs(), autopilot_todo());
        channels.push(json!({"id": c.id, "title": c.title, "story": s.story.enabled, "waiting": autopilot_waiting(&jobs, &todo),
            "making": todo.len(), "per_day": s.pilot_per_day, "target": target(&s), "on": pilot_on(&s), "hold": autopilot_hold(&s, &jobs, &todo), "last": auto::pilot()["last"]}));
    });
    if remote::client_mode() {
        ap.enabled = pc_running; // on a screen, the PC's switch as last copied
    }
    json!({"settings": ap, "open": auto::in_hours(&ap.hours, auto::local_now(ap.tz_offset_min).1), "channels": channels})
}

#[tauri::command]
async fn autopilot_status() -> Res<Value> {
    blocking(|| Ok(autopilot_report())).await
}

#[tauri::command]
async fn autopilot_set(enabled: bool, per_day: u32, hours: String, post_hours: Option<String>, tz_offset_min: i64) -> Res<Value> {
    not_automated_here().map_err(err)?;
    if auto::parse_hours(&hours).is_none_or(|r| r.is_empty()) {
        return Err("Making hours must look like 02:00-07:00, 20:00-00:00".into());
    }
    if post_hours.as_deref().is_some_and(|p| auto::post_window(p).is_none()) {
        return Err("Posting hours must be one range within the day, like 07:00-22:00".into());
    }
    blocking(move || {
        let mut s = Settings::load();
        let post_hours = post_hours.map(|p| p.trim().to_string()).unwrap_or(s.autopilot.post_hours.clone());
        s.autopilot = settings::Autopilot { enabled, per_day: per_day.clamp(1, 20), hours: hours.trim().into(), post_hours, tz_offset_min };
        s.save()?;
        Ok(autopilot_report())
    })
    .await
}

/// What the pinned channel can still make today and what stops it first.
fn capacity_now(s: &Settings) -> Value {
    let (jobs, todo) = (pipeline::list_jobs(), autopilot_todo());
    let left = (target(s) as u64).saturating_sub(autopilot_waiting(&jobs, &todo) as u64);
    let cap = cap_state()["cap"].as_u64().unwrap_or(10);
    let uploads_left = if youtube::now_secs() < blocked_until() { 0 } else { cap.saturating_sub(uploads_last_24h().len() as u64) };
    let quota = youtube::QUOTA_LIMIT.saturating_sub(youtube::quota()["units"].as_u64().unwrap_or(0)) / youtube::COST_UPLOAD;
    let writer = s.pick("script").0;
    let ai = usage::summary(s, false).as_array().into_iter().flatten().find(|p| p["id"] == writer.as_str()).and_then(|p| p["estimate"].as_u64());
    let minute = auto::local_now(s.autopilot.tz_offset_min).1;
    brain::capacity(left, uploads_left, quota, ai, brain::minutes_left(&making_hours(s), minute), brain::minutes_each())
}

/// Today's shorts for the pinned channel, in posting order: what is live or scheduled, what is being made, and the
/// slots still to fill with the kind each will be.
fn day_plan(s: &Settings) -> Vec<Value> {
    let tz = s.autopilot.tz_offset_min;
    let (day, _) = auto::local_now(tz);
    let local_day = |t: u64| (t as i64 - tz * 60).div_euclid(86400);
    let b = brain::load();
    let arm_of = |id: &str| b["experiments"].as_array().and_then(|a| a.iter().find(|e| e["job"] == id)).map(|e| e["arm"].clone()).unwrap_or(Value::Null);
    let todo = autopilot_todo();
    let mut out: Vec<(u64, Value)> = vec![];
    for j in pipeline::list_jobs() {
        let id = j["id"].as_str().unwrap_or("");
        let at = [j["publish_at"].as_str(), j["pending_at"].as_str()].into_iter().flatten().find_map(youtube::parse_rfc3339);
        let made_today = todo.iter().any(|t| t == id);
        if at.is_some_and(|t| local_day(t) == day) || made_today {
            let status = if j["status"] == "generating" { "making" } else if made_today && j["video_id"] == "" { "lined up" } else if j["status"] == "uploaded" { "live" } else if j["pending_upload"] == true { "waiting to upload" } else { "scheduled" };
            out.push((at.unwrap_or(u64::MAX), json!({"at": at, "title": j["title"], "arm": arm_of(id), "status": status, "id": id, "mac": j["mac_auto"]})));
        }
    }
    let left = (target(s) as usize).saturating_sub(out.len());
    let [h, v, t] = brain::allocate(left, &b["mix"]);
    let mut after = out.iter().filter(|o| o.0 != u64::MAX).map(|o| o.0).max().unwrap_or(0).max(youtube::now_secs() + 1800);
    for arm in std::iter::repeat_n("hit", h).chain(std::iter::repeat_n("variant", v)).chain(std::iter::repeat_n("test", t)) {
        let at = auto::next_post(target(s), after, tz, &posting_hours(s));
        if local_day(at) != day {
            break;
        }
        after = at;
        out.push((at, json!({"at": at, "title": null, "arm": arm, "status": "planned"})));
    }
    out.sort_by_key(|o| o.0);
    out.into_iter().map(|o| o.1).collect()
}

/// Everything the Autopilot page shows for one channel: its plan for today, what it can still do, its mix, what it learned
/// and what it is thinking.
#[tauri::command]
async fn brain_status(id: String) -> Res<Value> {
    blocking(move || {
        let title = settings::channels().into_iter().find(|c| c.id == id).map(|c| c.title).ok_or_else(|| anyhow::anyhow!("unknown channel"))?;
        let _pin = settings::pin_channel(&id);
        let s = pilot_settings();
        let mut b = brain::load();
        let titles: std::collections::HashMap<String, Value> = pipeline::list_jobs().into_iter().filter_map(|j| Some((j["id"].as_str()?.to_string(), j))).collect();
        let exps: Vec<Value> = b["experiments"].as_array().into_iter().flatten().rev().take(40).map(|e| {
            let j = e["job"].as_str().and_then(|k| titles.get(k));
            let mut e = e.clone();
            (e["title"], e["status"], e["video_id"]) = (j.map(|j| j["title"].clone()).unwrap_or_default(), j.map(|j| j["status"].clone()).unwrap_or(json!("deleted")), j.map(|j| j["video_id"].clone()).unwrap_or_default());
            e
        }).collect();
        let journal: Vec<Value> = b["journal"].as_array().into_iter().flatten().rev().take(60).cloned().collect();
        (b["experiments"], b["journal"]) = (json!(exps), json!(journal));
        let (jobs, todo) = (pipeline::list_jobs(), autopilot_todo());
        let mine: std::collections::HashSet<String> = jobs.iter().filter_map(|j| j["video_id"].as_str().map(String::from)).collect();
        let elsewhere = if pilot_on(&s) { channel_schedule(&s).map_or(0, |y| made_elsewhere(&y.ids, &mine)) } else { 0 };
        Ok(json!({"id": id, "title": title, "story": s.story.enabled, "elsewhere": elsewhere, "per_day": s.pilot_per_day, "target": target(&s), "default_per_day": s.autopilot.per_day,
            "hours": s.pilot_hours, "post_hours": s.pilot_post_hours, "default_hours": s.autopilot.hours, "default_post_hours": s.autopilot.post_hours,
            "making_hours": making_hours(&s), "posting_hours": posting_hours(&s), "on": pilot_on(&s), "running": s.autopilot.enabled, "auto_publish": s.auto_publish,
            "hold": autopilot_hold(&s, &jobs, &todo), "has_formula": formula::load().is_some(), "faceless": faceless::auto_on(&id), "brain": b, "capacity": capacity_now(&s), "plan": day_plan(&s)}))
    })
    .await
}

/// One channel's autopilot settings: shorts a day (None = the default, 0 = off), its own hours ("" = the autopilot's), and
/// the mix of proven shorts, variants and new ideas (`locked` = keep it; otherwise it learns).
#[tauri::command]
async fn brain_set(id: String, per_day: Option<u32>, hours: String, post_hours: String, mix: Option<Value>, locked: bool) -> Res<()> {
    if !hours.trim().is_empty() && auto::parse_hours(&hours).is_none_or(|r| r.is_empty()) {
        return Err("Making hours must look like 02:00-07:00, 20:00-00:00".into());
    }
    if !post_hours.trim().is_empty() && auto::post_window(&post_hours).is_none() {
        return Err("Posting hours must be one range within the day, like 07:00-22:00".into());
    }
    blocking(move || {
        not_automated_here()?;
        anyhow::ensure!(settings::channels().iter().any(|c| c.id == id), "unknown channel");
        let _pin = settings::pin_channel(&id);
        let mix = mix.map(|m| brain::ARMS.map(|a| m[a].as_f64().unwrap_or(-1.0)));
        anyhow::ensure!(mix.is_none_or(|m| m.iter().all(|x| (0.0..=100.0).contains(x)) && (m.iter().sum::<f64>() - 100.0).abs() < 0.5), "the mix must add up to 100%");
        let mut s = Settings::load();
        (s.pilot_per_day, s.pilot_hours, s.pilot_post_hours) = (per_day.map(|n| n.min(20)), hours.trim().into(), post_hours.trim().into());
        s.save()?;
        brain::set_mix(mix, locked)
    })
    .await
}

/// Automate this channel, or stop. Turning one on also un-pauses the autopilot (other channels stay as they are).
#[tauri::command]
async fn brain_on(app: AppHandle, id: String, on: bool, tz_offset_min: i64) -> Res<Value> {
    blocking(move || {
        not_automated_here()?;
        anyhow::ensure!(settings::channels().iter().any(|c| c.id == id), "unknown channel");
        choose_channels_once();
        {
            let _pin = settings::pin_channel(&id);
            let mut s = Settings::load();
            if on && !youtube::is_connected() {
                anyhow::bail!("link this channel to YouTube first (Settings)");
            }
            s.pilot_on = Some(on);
            if on && s.pilot_per_day == Some(0) {
                s.pilot_per_day = None; // 0 a day would keep it off
            }
            s.save()?;
            brain::note("you", if on { "You turned the autopilot on for this channel" } else { "You turned the autopilot off for this channel" });
        }
        if on {
            let mut s = Settings::load();
            if !s.autopilot.enabled {
                (s.autopilot.enabled, s.autopilot.tz_offset_min) = (true, tz_offset_min.clamp(-840, 840));
                s.save()?;
            }
        }
        let _ = app.emit("autopilot-changed", ());
        Ok(autopilot_report())
    })
    .await
}

/// Reviews the channel's results and asks the AI what to try next, now instead of tomorrow.
#[tauri::command]
async fn brain_think(app: AppHandle, id: String) -> Res<String> {
    fresh();
    blocking(move || {
        not_automated_here()?;
        let title = settings::channels().into_iter().find(|c| c.id == id).map(|c| c.title).ok_or_else(|| anyhow::anyhow!("unknown channel"))?;
        let _pin = settings::pin_channel(&id);
        brain::learn(&Settings::load(), &title, true, &logger(app))
    })
    .await
}

/// One channel's autopilot shorts a day (None = the autopilot's default, 0 = leave this channel out).
#[tauri::command]
async fn autopilot_channel(id: String, per_day: Option<u32>) -> Res<Value> {
    blocking(move || {
        not_automated_here()?;
        if !settings::channels().iter().any(|c| c.id == id) {
            anyhow::bail!("unknown channel");
        }
        let _pin = settings::pin_channel(&id);
        let mut s = Settings::load();
        s.pilot_per_day = per_day.map(|n| n.min(20));
        s.save()?;
        Ok(autopilot_report())
    })
    .await
}

/// One day of the daily automation: smart picks first, then AI trend picks (general + your niche + YouTube's
/// most popular), make them all, publish each at its time (right away if its time already passed).
fn run_auto_day(app: &AppHandle, day: i64) -> anyhow::Result<()> {
    let log = logger(app.clone());
    let Ok(_busy) = Busy::wait("Daily automation") else {
        // Taken out of the queue: skip today's batch (otherwise the loop would queue it again a minute later).
        auto::mark_started(day);
        auto::record(day, 0, 0, "skipped");
        log("Daily automation: today's batch skipped");
        let _ = app.emit("auto-changed", ());
        return Ok(());
    };
    // The wait can be long: check again that it is still wanted and not already done.
    if auto::started(day) {
        return Ok(());
    }
    let s = Settings::load();
    let plan = s.auto.clone();
    let n = plan.per_day.clamp(1, 20) as usize;
    auto::mark_started(day);
    if s.story.enabled && s.story.autorun {
        // Auto make & publish already posts this channel's parts in order; scheduled extras would go live out of order.
        auto::record(day, 0, 0, "auto make & publish is on");
        let _ = app.emit("auto-changed", ());
        return Ok(());
    }
    let _ = app.emit("auto-changed", ());
    log(&format!("⚙ Daily automation, day {} of {}: finding {n} shorts…", day - plan.start_day + 1, plan.days));
    let ids = if s.story.enabled {
        // Story channel: the next parts of the current series (a new series starts when one ends).
        story::next_parts(&s, n, &log)?
    } else {
        // Within the Director's own "makes by itself" setting.
        find_shorts(&s, n, director::load()["auto_make"].as_u64().unwrap_or(1), true, &log)?
    };
    let _ = app.emit("jobs-changed", ());
    let slots = auto::slot_minutes(&plan, ids.len());
    let mut uploaded = 0;
    let made = run_queue(app, &s, "script", &ids, &log, |i, id| {
        if !may_publish(&s, id, &log) {
            return Ok(());
        }
        let at = auto::slot_rfc3339(day, slots[i], plan.tz_offset_min);
        upload_one(&s, &UploadItem { id: id.into(), privacy: "private".into(), publish_at: Some(at) }, &log)?;
        uploaded += 1;
        Ok(())
    });
    auto::record(day, made, uploaded, if llm::cancelled() { "cancelled" } else { "" });
    log(&format!("⚙ Daily automation done: {made} made, {uploaded} scheduled or published"));
    let _ = app.emit("auto-changed", ());
    Ok(())
}

#[tauri::command]
fn auto_status() -> Value {
    let s = Settings::load();
    let mut v = auto::status(&s.auto);
    v["plan"] = serde_json::to_value(&s.auto).unwrap_or_default();
    v
}

/// "Run today's batch now", ignoring the start time (still only once per day).
#[tauri::command]
async fn auto_run_now(app: AppHandle) -> Res<()> {
    blocking(move || {
        not_automated_here()?;
        let plan = Settings::load().auto;
        let (day, _) = auto::local_now(plan.tz_offset_min);
        run_auto_day(&app, day)
    })
    .await
}

#[tauri::command]
fn smart_picks() -> Vec<Value> {
    growth::picks().into_iter().filter(|p| p["status"] == "new").collect()
}

#[tauri::command]
fn dismiss_pick(video_id: String) -> Res<()> {
    growth::set_status(&video_id, "dismissed").map_err(err)
}

/// Check your shorts for anything blowing up right now (also runs every 30 minutes on its own).
#[tauri::command]
async fn check_growth(app: AppHandle) -> Res<usize> {
    fresh();
    blocking(move || {
        let (news, made) = growth::check(&Settings::load(), false, &logger(app.clone()))?;
        if !news.is_empty() {
            let _ = app.emit("news", news);
        }
        Ok(made)
    })
    .await
}

// ---------- News (every channel) ----------

/// Events, what the app did lately, and each channel's last day. Local files only: no YouTube calls.
#[tauri::command]
async fn news_list() -> Res<Value> {
    blocking(|| {
        let mut channels = vec![];
        let mut plans = json!({});
        each_channel(|c| {
            let s = Settings::load();
            let mut v = growth::last_day();
            (v["id"], v["title"], v["story"], v["auto_publish"]) = (json!(c.id), json!(c.title), json!(s.story.enabled), json!(s.auto_publish));
            channels.push(v);
            for p in growth::picks().iter().filter(|p| p["status"] == "new" && p["formula"].is_object()) {
                plans[p["video_id"].as_str().unwrap_or("")] = json!({"topic": p["topic"], "why": p["why"], "formula": p["formula"]["name"]});
            }
        });
        let jobs = pipeline::list_jobs_all();
        Ok(json!({"events": news::list().into_iter().take(100).collect::<Vec<_>>(), "plans": plans, "channels": channels, "activity": news::activity(&jobs, youtube::now_secs())}))
    })
    .await
}

/// Looks at every channel's numbers now (also every 30 minutes on its own). No AI.
#[tauri::command]
async fn news_check(app: AppHandle) -> Res<usize> {
    blocking(move || {
        let (mut all, mut failed) = (vec![], None);
        each_channel(|_| {
            if youtube::is_connected() {
                match growth::check(&Settings::load(), true, &logger(app.clone())) {
                    Ok((news, _)) => all.extend(news),
                    Err(e) => failed = Some(e),
                }
            }
        });
        let n = all.len();
        if n > 0 {
            let _ = app.emit("news", all);
        } else if let Some(e) = failed {
            return Err(e);
        }
        Ok(n)
    })
    .await
}

#[tauri::command]
fn news_seen(until: u64) -> Res<()> {
    news::seen(until).map_err(err)
}

#[tauri::command]
fn news_dismiss(id: String) -> Res<bool> {
    news::set_status(&id, "new", "dismissed").map_err(err)
}

/// Makes a video on the formula of the one in this news item, on its own channel: in the app ("app": made and left in the
/// Library for you) or with Google Flow ("flow": script and prompts on the Flow page). Returns the short's id.
#[tauri::command]
async fn news_make(app: AppHandle, id: String, how: String, clips: u32) -> Res<String> {
    fresh();
    blocking(move || {
        let ev = news::get(&id)?;
        let channel = ev["channel"].as_str().unwrap_or("").to_string();
        anyhow::ensure!(ev["video"].is_object(), "there is no video in this news item");
        anyhow::ensure!(settings::channels().iter().any(|c| c.id == channel), "that channel is not in the app any more");
        anyhow::ensure!(["app", "flow"].contains(&how.as_str()), "unknown choice");
        let _pin = settings::pin_channel(&channel);
        anyhow::ensure!(how == "flow" || !Settings::load().story.enabled, "this is a story channel: use Google Flow, or its Stories page");
        anyhow::ensure!(news::set_status(&id, "new", "making")?, "a video is already being made from this");
        let r = make_from_news(&app, &ev, &how, clips);
        let _ = news::set_status(&id, "making", if r.is_ok() { "made" } else { "new" });
        let _ = app.emit("jobs-changed", ());
        r
    })
    .await
}

fn make_from_news(app: &AppHandle, ev: &Value, how: &str, clips: u32) -> anyhow::Result<String> {
    let (s, log) = (Settings::load(), logger(app.clone()));
    let video = ev["video"]["id"].as_str().unwrap_or("");
    let plan = match growth::picks().into_iter().find(|p| p["video_id"] == video && p["status"] == "new" && p["formula"].is_object()) {
        Some(p) => {
            // The autopilot must not make it as well.
            anyhow::ensure!(growth::claim(video)?, "the autopilot is already making this one");
            p
        }
        None => {
            log(&format!("Working out the formula of “{}”…", ev["video"]["title"].as_str().unwrap_or("")));
            let mut p = growth::follow_up(&s, &ev["video"], ev["text"].as_str().unwrap_or(""))?;
            (p["video_id"], p["video_title"], p["rate"], p["ratio"], p["comments"]) = (json!(video), ev["video"]["title"].clone(), ev["rate"].clone(), ev["ratio"].clone(), ev["video"]["comments"].clone());
            (p["created"], p["status"]) = (json!(youtube::now_secs()), json!("made"));
            growth::add_pick(p.clone())?;
            p
        }
    };
    let topic = plan["topic"].as_str().unwrap_or("").trim().chars().take(300).collect::<String>();
    if fresh_topics(std::slice::from_ref(&topic), &log).is_empty() {
        growth::set_status(video, "dismissed")?; // the next press plans another one
        anyhow::bail!("“{topic}” is already on this channel. Press again for another idea");
    }
    let brief = formula::brief(&plan);
    let done = if how == "flow" {
        flow::plan(&s, &topic, clips, &brief, &log).and_then(|job| {
            // The first model on offer; its credits wait for your approval.
            let m = factory::models(youtube::now_secs()).into_iter().next().ok_or_else(|| anyhow::anyhow!("no Flow model is known"))?;
            flow::set_cost(&job, m["id"].as_str().unwrap_or(""), m["per_clip_8s"].as_u64().unwrap_or(0))?;
            Ok(job)
        })
    } else {
        (|| {
            let _busy = Busy::wait("Make a video from the news")?;
            let job = pipeline::create_job_with(&topic, &[], &brief, formula::length(&plan))?;
            let _ = app.emit("jobs-changed", ());
            run_queue(app, &s, "script", std::slice::from_ref(&job), &log, |_, _| Ok(())); // a failed one stays in the Library with Retry
            Ok(job)
        })()
    };
    if done.is_err() {
        let _ = growth::set_status(video, "new");
    }
    done
}

#[tauri::command]
fn mission_get() -> Value {
    mission::get()
}

#[tauri::command]
fn mission_set(goal: String, channel: String) -> Res<()> {
    mission::set(&goal, &channel).map_err(err)
}

/// A notification from this computer's own screen (never relayed: each screen shows its own).
#[tauri::command]
async fn notify(app: AppHandle, title: String, body: String) -> Res<()> {
    let id = app.config().identifier.clone();
    blocking(move || show_notification(&id, &title, &body)).await
}

fn show_notification(app_id: &str, title: &str, body: &str) -> anyhow::Result<()> {
    let mut n = notify_rust::Notification::new();
    n.summary(title).body(body);
    #[cfg(windows)]
    n.app_id(app_id); // the installer registers it with the Start menu shortcut
    #[cfg(target_os = "macos")]
    let _ = notify_rust::set_application(app_id); // only the first call counts
    #[cfg(not(any(windows, target_os = "macos")))]
    n.appname(app_id);
    n.show()?;
    Ok(())
}

/// Shows one on this computer: `cargo test notify_live -- --ignored`.
#[cfg(test)]
#[test]
#[ignore]
fn notify_live() {
    show_notification("com.aiyt.studio", "AIYT Studio test", "News notifications work on this computer.").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
}

/// Trends page: today's rising Google searches + YouTube's trending chart.
#[tauri::command]
async fn trends_now(geo: String, category: String) -> Res<Value> {
    fresh();
    blocking(move || {
        let s = Settings::load();
        let google = trends::google_trends(&geo)?;
        let (youtube, note) = if youtube::is_connected() {
            match youtube::trending_chart(&s, &geo.to_uppercase(), &category) {
                Ok(v) => (v, String::new()),
                Err(e) => (vec![], format!("YouTube trending unavailable: {e:#}")),
            }
        } else {
            (vec![], "Connect YouTube in Settings to also see YouTube's trending chart".into())
        };
        // What is hot in this channel's own kind of content (top Shorts in the niche, last 30 days).
        let (niche, niche_videos) = if youtube::is_connected() {
            let mut s2 = s.clone();
            match trends::niche_query(&mut s2).and_then(|q| youtube::trending(&s2, &q).map(|(v, _)| (q, v))) {
                Ok(x) => x,
                Err(e) => (format!("({e:#})"), vec![]),
            }
        } else {
            (String::new(), vec![])
        };
        Ok(json!({"google": google, "youtube": youtube, "note": note, "niche": niche, "niche_videos": niche_videos}))
    })
    .await
}

#[tauri::command]
async fn trend_picks(app: AppHandle, google: Vec<Value>, youtube: Vec<Value>, niche: Vec<Value>) -> Res<Value> {
    fresh();
    blocking(move || {
        logger(app)("AI is matching today's trends to your channel…");
        trends::opportunities(&Settings::load(), &google, &youtube, &niche)
    })
    .await
}

/// "Why is this video engaging?" (local download + Whisper + cut detection, then your AI explains it).
#[tauri::command]
async fn watch_video(app: AppHandle, url: String) -> Res<Value> {
    fresh();
    blocking(move || watch::analyze(&Settings::load(), url.trim(), &logger(app))).await
}

/// YouTube Studio-style stats for your channel, optionally with AI advice on what performs.
#[tauri::command]
async fn studio_insights(app: AppHandle, days: u64, advise: bool) -> Res<Value> {
    fresh();
    blocking(move || {
        let s = Settings::load();
        let mut r = youtube::studio_report(&s, days.clamp(7, 365))?;
        if advise && r["videos"].as_array().is_some_and(|v| !v.is_empty()) {
            logger(app)("AI is reading your stats…");
            let advice = llm::generate_json(&s, "research", &format!(
                "You are a YouTube Shorts growth analyst. From these channel stats, explain what performs and what to do next. \
                 averageViewPercentage above 100 means people rewatch.\nStats: {}\n\
                 Return ONLY JSON: {{\"summary\": 2 sentences, \"working\": [3 things that work, citing videos/numbers], \
                 \"fix\": [3 things to fix], \"next\": [5 specific next shorts to make]}}",
                serde_json::to_string(&r)?.chars().take(12000).collect::<String>()
            ))?;
            r["advice"] = advice;
        }
        Ok(r)
    })
    .await
}

/// Builds queued jobs one at a time, reporting progress. `after` runs for each finished job (e.g. upload).
/// On Cancel, jobs that never started are marked so they can be retried or deleted.
fn run_queue(app: &AppHandle, s: &Settings, task: &str, ids: &[String], log: &dyn Fn(&str), mut after: impl FnMut(usize, &str) -> anyhow::Result<()>) -> usize {
    let provider = s.pick(task).0;
    let before = usage::used_pct(&provider, true);
    let mut done = 0;
    for (i, id) in ids.iter().enumerate() {
        if llm::cancelled() {
            break;
        }
        let _ = app.emit("queue", json!({"index": i, "total": ids.len(), "id": id}));
        let topic = pipeline::load_state(id).map(|st| st.topic).unwrap_or_default();
        log(&format!("▶ {}/{}: {topic}", i + 1, ids.len()));
        match pipeline::build_job(s, id, log).and_then(|_| after(i, id)) {
            Ok(()) => done += 1,
            Err(e) if !llm::cancelled() => log(&format!("✖ {e:#}")),
            Err(_) => {}
        }
        let _ = app.emit("jobs-changed", ());
    }
    for id in ids {
        if let Ok(mut st) = pipeline::load_state(id) {
            if st.status == "queued" {
                st.status = "failed".into();
                st.error = "Cancelled before it started. Press Retry to make it, or Delete.".into();
                let _ = pipeline::save_state(id, &st);
            }
        }
    }
    let _ = app.emit("queue", json!({"index": ids.len(), "total": ids.len()}));
    usage::learn(&provider, before, usage::used_pct(&provider, true), done);
    let _ = app.emit("jobs-changed", ());
    let _ = app.emit("usage-changed", ());
    done
}

/// Create page: read the signed-in channel and suggest the best shorts for it. Saves a channel profile for scripts.
#[tauri::command]
async fn channel_ideas(app: AppHandle, count: usize) -> Res<Value> {
    fresh();
    blocking(move || {
        let (mut s, log) = (Settings::load(), logger(app));
        if !youtube::is_connected() {
            anyhow::bail!("connect your YouTube channel in Settings first");
        }
        log("Reading your channel…");
        let (title, description) = youtube::channel_profile(&s)?;
        let recent = youtube::my_titles(&s).unwrap_or_default();
        log("AI is working out the best shorts for your channel…");
        let v = pipeline::channel_ideas(&s, &title, &description, &recent, count.clamp(1, 20))?;
        if let Some(about) = v["about"].as_str() {
            s.channel_about = about.to_string();
            s.save()?;
        }
        log("Ideas ready");
        Ok(v)
    })
    .await
}

#[tauri::command]
async fn usage_summary(fresh: bool) -> Res<Value> {
    blocking(move || Ok(usage::summary(&Settings::load(), fresh))).await
}

#[tauri::command]
async fn list_models(writer: String) -> Res<Vec<String>> {
    blocking(move || Ok(llm::list_models(&Settings::load(), &writer))).await
}

#[tauri::command]
async fn retry_job(app: AppHandle, id: String) -> Res<()> {
    blocking(move || {
        let _busy = Busy::wait(&"Retry a short".to_string())?;
        let r = pipeline::build_job(&Settings::load(), &id, &logger(app.clone()));
        let _ = app.emit("jobs-changed", ());
        r
    })
    .await
}

#[tauri::command]
fn list_jobs() -> Vec<Value> {
    pipeline::list_jobs()
}

#[tauri::command]
fn save_job_meta(id: String, title: String, description: String, tags: Vec<String>) -> Res<()> {
    pipeline::save_meta(&id, &title, &description, &tags).map_err(err)
}

#[tauri::command]
async fn delete_job(app: AppHandle, id: String) -> Res<()> {
    blocking(move || {
        anyhow::ensure!(pipeline::job_dir(&id)?.join("job.json").exists(), "not a job folder");
        // Held from here: no upload can start while it is being deleted.
        let _hold = match active::start(&id) {
            Ok(g) => g,
            // Being made or uploaded: that stops, then it is deleted (it leaves the lists at once).
            Err(_) if active::stop(&id, true) => {
                let _ = app.emit("jobs-changed", ());
                return Ok(());
            }
            Err(_) => active::start(&id)?, // ended just now
        };
        let st = pipeline::load_state(&id)?;
        if st.video_id.is_empty() && pipeline::job_dir(&id)?.join(youtube::UNFINISHED).exists() {
            let _pin = settings::pin_channel(&st.channel_id);
            if let Some(vid) = youtube::left_over(&Settings::load(), &pipeline::job_dir(&id)?)? {
                let mut st = st;
                (st.video_id, st.status, st.privacy, st.uploaded_at) = (vid.clone(), "uploaded".into(), "private".into(), youtube::now_secs());
                pipeline::save_state(&id, &st)?;
                let _ = std::fs::remove_file(pipeline::job_dir(&id)?.join(youtube::UNFINISHED));
                let _ = ledger::reserve(&ledger::topic_key(&st.topic), 0.0, 0.0, &id, &st.topic).and_then(|_| ledger::mark_published(&id, None));
                anyhow::bail!("not deleted: it had already reached YouTube (https://youtube.com/shorts/{vid}). It is on the Published page now");
            }
        }
        if pipeline::load_state(&id).is_ok_and(|st| !st.video_id.is_empty()) {
            anyhow::ensure!(removed_on_youtube(&id), "this short is on YouTube: delete it there first");
            ledger::forget(&id)?;
        }
        pipeline::erase(&id)
    })
    .await
}

/// Failed shorts and ones that never finished (no video made), for the Library's "Delete failed & unfinished": with
/// `delete` false only lists them. Never touches a short that reached YouTube or may have (an upload left unfinished),
/// one being made or uploaded right now, or, while a task runs, the ones still waiting in it.
#[tauri::command]
async fn delete_unfinished(app: AppHandle, delete: bool) -> Res<Value> {
    blocking(move || {
        let busy = BUSY.load(Ordering::SeqCst) || !QUEUE.lock().unwrap().is_empty();
        let (mut found, mut skipped, mut deleted) = (vec![], vec![], 0usize);
        for j in pipeline::list_jobs() {
            let id = j["id"].as_str().unwrap_or("").to_string();
            let status = j["status"].as_str().unwrap_or("");
            let Ok(dir) = pipeline::job_dir(&id) else { continue };
            let made = dir.join("short.mp4").exists();
            let kind = match status {
                "failed" => "failed",
                "queued" | "generating" | "planned" if !made => "unfinished",
                _ => continue,
            };
            let title = j["title"].as_str().or(j["topic"].as_str()).unwrap_or(&id).to_string();
            let why = if !j["video_id"].as_str().unwrap_or("").is_empty() {
                Some("it is on YouTube")
            } else if dir.join(youtube::UNFINISHED).exists() {
                Some("an upload was left unfinished: it may be on YouTube; delete it on its own to check")
            } else if active::state(&id).is_some() {
                Some("it is being made or uploaded right now")
            } else if kind == "unfinished" && busy {
                Some("a task is running and it may still be waiting in it; try again when the app is idle")
            } else {
                None
            };
            if let Some(why) = why {
                skipped.push(json!({"id": id, "title": title, "why": why}));
                continue;
            }
            found.push(json!({"id": id, "title": title, "kind": kind}));
            if delete {
                // Held while it goes, so nothing can start on it.
                let Ok(_hold) = active::start(&id) else {
                    skipped.push(json!({"id": id, "title": title, "why": "it started just now"}));
                    continue;
                };
                match pipeline::erase(&id) {
                    Ok(()) => deleted += 1,
                    Err(e) => skipped.push(json!({"id": id, "title": title, "why": format!("could not delete it: {e:#}")})),
                }
            }
        }
        if delete && deleted > 0 {
            let _ = app.emit("jobs-changed", ());
        }
        Ok(json!({"found": found, "skipped": skipped, "deleted": deleted}))
    })
    .await
}

/// Stops making or uploading one short; it stays in the Library and can be tried again.
#[tauri::command]
fn stop_job(app: AppHandle, id: String) -> bool {
    let was = active::stop(&id, false);
    let _ = app.emit("jobs-changed", ());
    was
}

#[tauri::command]
fn open_job_folder(id: String) -> Res<()> {
    // Empty id opens the output folder itself.
    let dir = if id.is_empty() { out_dir().clone() } else if id == "_brand" { brand_dir() } else { pipeline::job_dir(&id).map_err(err)? };
    llm::command("explorer").arg(dir).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// (series id, part number) when a short is a story part: parts always go up in order.
fn story_part(id: &str) -> Option<(String, u32)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(pipeline::job_dir(id).ok()?.join("script.json")).ok()?).ok()?;
    Some((v["story"]["series"].as_str()?.to_string(), v["story"]["part"].as_u64()? as u32))
}

/// Story parts in part order (other shorts keep their place); scheduled times are handed out again in that order, so
/// an earlier part is never set to go live after a later one.
fn in_story_order(mut items: Vec<UploadItem>) -> Vec<UploadItem> {
    let mut times: Vec<Option<String>> = items.iter().map(|i| i.publish_at.clone()).collect();
    let keys: Vec<Option<(String, u32)>> = items.iter().map(|i| story_part(&i.id)).collect();
    let order = story_order(&keys, &mut times);
    let mut taken: Vec<Option<UploadItem>> = items.drain(..).map(Some).collect();
    order.into_iter().map(|i| {
        let mut it = taken[i].take().unwrap();
        it.publish_at = times[i].clone();
        it
    }).collect()
}

/// The upload order for items with these story keys; `times` (publish times by item) are handed out again so each
/// series' parts get its earliest times in part order.
fn story_order(keys: &[Option<(String, u32)>], times: &mut [Option<String>]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..keys.len()).collect();
    // Only reorder within each series' own slots: a part takes the place of whichever part of its series came first.
    let mut slots: std::collections::HashMap<String, Vec<usize>> = std::collections::HashMap::new();
    for (i, k) in keys.iter().enumerate() {
        if let Some((series, _)) = k {
            slots.entry(series.clone()).or_default().push(i);
        }
    }
    for idx in slots.values() {
        let mut sorted = idx.clone();
        sorted.sort_by_key(|&i| keys[i].as_ref().map(|k| k.1));
        let mut when: Vec<Option<String>> = idx.iter().map(|&i| times[i].clone()).collect();
        when.sort_by_key(|t| t.as_deref().and_then(youtube::parse_rfc3339));
        for (k, &slot) in idx.iter().enumerate() {
            order[slot] = sorted[k];
            times[sorted[k]] = when[k].clone();
        }
    }
    order
}

#[cfg(test)]
#[test]
fn story_parts_upload_in_order() {
    let k = |s: &str, n: u32| Some((s.to_string(), n));
    let t = |h: u32| Some(format!("2026-12-01T{h:02}:00:00Z"));
    // Picked newest first: part 12, a normal short, part 11, part 10 (with times in the order they were picked).
    let keys = vec![k("a", 12), None, k("a", 11), k("a", 10)];
    let mut times = vec![t(9), t(10), t(11), t(12)];
    let order = story_order(&keys, &mut times);
    assert_eq!(order, vec![3, 1, 2, 0], "part 10 goes first, then 11, then 12; the normal short keeps its place");
    assert_eq!((times[3].clone(), times[2].clone(), times[0].clone()), (t(9), t(11), t(12)), "earliest times go to the earliest parts");
    assert_eq!(times[1], t(10));
    // Two series interleaved keep their own slots.
    let keys = vec![k("b", 2), k("a", 3), k("b", 1), k("a", 2)];
    let mut times = vec![None, None, None, None];
    assert_eq!(story_order(&keys, &mut times), vec![2, 3, 0, 1]);
}

#[derive(Deserialize)]
struct UploadItem {
    id: String,
    privacy: String,
    publish_at: Option<String>,
}

/// Posts each short's AI engagement comment once the short is publicly visible: right after a public upload,
/// or once a scheduled short's time has passed (checked every 10 minutes while the app is open).
fn post_due_comments(s: &Settings, log: &dyn Fn(&str)) {
    if !s.auto_comment || !youtube::is_connected() {
        return;
    }
    for job in pipeline::list_jobs() {
        let id = job["id"].as_str().unwrap_or_default();
        let Ok(mut st) = pipeline::load_state(id) else { continue };
        if st.video_id.is_empty() || !st.comment_id.is_empty() {
            continue;
        }
        let went_live = st.status == "scheduled" && youtube::parse_rfc3339(&st.publish_at).is_some_and(|t| t + 60 <= youtube::now_secs());
        if !(went_live || (st.status == "uploaded" && st.privacy != "private")) {
            continue;
        }
        let script: Value = pipeline::job_dir(id).ok().and_then(|d| std::fs::read_to_string(d.join("script.json")).ok()).and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_default();
        if script["director"].is_object() || script["director"] == true {
            continue; // Director shorts skip the automatic first comment
        }
        let text = script["comment"].as_str().filter(|c| !c.trim().is_empty()).unwrap_or("What did you think? Drop your answer below 👇").trim().to_string();
        match youtube::post_comment(s, &st.video_id, &text) {
            Ok(cid) => {
                st.comment_id = if cid.is_empty() { "posted".into() } else { cid };
                if went_live {
                    (st.status, st.privacy) = ("uploaded".into(), "public".into());
                }
                let _ = pipeline::save_state(id, &st);
                log(&format!("💬 Engagement comment posted on “{}”. Pin it from the Library.", script["title"].as_str().unwrap_or(&st.topic)));
            }
            Err(e) => {
                // Comments turned off (403) will never work; anything else is retried on the next pass.
                if e.to_string().contains("HTTP 403") {
                    st.comment_id = "unavailable".into();
                    let _ = pipeline::save_state(id, &st);
                }
                log(&format!("  engagement comment not posted yet: {e:#}"));
            }
        }
    }
}

#[tauri::command]
async fn analytics() -> Res<Value> {
    fresh();
    blocking(|| {
        let s = Settings::load();
        let mut v = youtube::analytics(&s)?;
        let mine: std::collections::HashSet<String> = pipeline::list_jobs().iter().filter_map(|j| j["video_id"].as_str().filter(|x| !x.is_empty()).map(String::from)).collect();
        for item in v["list"].as_array_mut().into_iter().flatten() {
            item["by_app"] = mine.contains(item["id"].as_str().unwrap_or("")).into();
        }
        v["rpm"] = s.rpm.into();
        Ok(v)
    })
    .await
}

/// YouTube's per-channel daily upload cap, as learned from this channel's own history:
/// {"cap": uploads allowed per rolling 24 h, "blocked_until": Unix seconds}. Lives in the channel's folder.
fn cap_state() -> Value {
    std::fs::read_to_string(settings::channel_dir().join("upload_cap.json")).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or(json!({}))
}

fn blocked_until() -> u64 {
    cap_state()["blocked_until"].as_u64().unwrap_or(0)
}

/// Upload times (Unix seconds) of this channel's shorts in the last 24 hours, oldest first.
fn uploads_last_24h() -> Vec<u64> {
    let since = youtube::now_secs().saturating_sub(86400);
    let mut t: Vec<u64> = pipeline::list_jobs().iter().filter_map(|j| j["uploaded_at"].as_u64()).filter(|t| *t >= since).collect();
    t.sort_unstable();
    t
}

/// For the Library: uploads today, the learned cap, and when uploads resume if paused.
#[tauri::command]
fn upload_status() -> Value {
    let c = cap_state();
    let queued = pipeline::list_jobs().iter().filter(|j| j["pending_upload"] == true && j["video_id"].as_str().unwrap_or("").is_empty()).count();
    json!({"today": uploads_last_24h().len(), "cap": c["cap"], "blocked_until": blocked_until(), "now": youtube::now_secs(), "queued": queued})
}

fn pending_uploads() -> Vec<Value> {
    let mut v: Vec<Value> = pipeline::list_jobs().into_iter().filter(|j| j["pending_upload"] == true && j["video_id"].as_str().unwrap_or("").is_empty()).collect();
    // Oldest first, and story parts in part order.
    v.sort_by_key(|j| (story_part(j["id"].as_str().unwrap_or("")).map_or(0, |k| k.1), j["created"].as_u64().unwrap_or(0)));
    v
}

/// Uploads the shorts the daily upload limit held back, oldest first, until the limit is hit again. Call with a queue turn.
/// On a Mac screen it drains its own queue too, also while connected to the PC: shorts you uploaded are this Mac's own
/// files (the PC has no copy), so they go up once the limit clears; the Mac autopilot's go only by its checks.
fn upload_pending(s: &Settings, log: &dyn Fn(&str)) {
    let screen = remote::client_mode();
    // The autopilot's plan for its own queued shorts: on a screen, the PC's copied one.
    let plan = if screen { pilot_settings() } else { s.clone() };
    for job in pending_uploads() {
        if youtube::now_secs() < blocked_until() || llm::cancelled() {
            break; // capped again
        }
        let id = job["id"].as_str().unwrap_or_default().to_string();
        // The Mac autopilot's: only while the PC is seen off, in the stretch it was made in. Otherwise yours to post.
        if !queued_here(screen, job["auto_post"] == true, || automation_may_run(job["mac_stretch"].as_str().unwrap_or(""))) {
            if let Ok(mut st) = pipeline::load_state(&id) {
                (st.pending_upload, st.error, st.by_hand) = (false, HANDED_OFF.into(), true);
                let _ = pipeline::save_state(&id, &st);
            }
            log(&format!("⏳ “{}” is not posted by this Mac's autopilot: {HANDED_OFF}", job["title"].as_str().unwrap_or("")));
            if let Some(app) = APP.get() {
                notify_by_hand(app, 1);
            }
            continue;
        }
        let mut at = job["pending_at"].as_str().filter(|a| !a.is_empty()).map(String::from);
        // The autopilot's own: what YouTube has now decides, as on its main path (a short you queued goes up as asked).
        let topic = pipeline::load_state(&id).map(|j| j.topic).unwrap_or_default();
        let read = || {
            forget_schedule();
            channel_schedule(s)
        };
        match queued_verdict(&job, read, target(&plan), &topic, job["title"].as_str().unwrap_or(""), story_part(&id).is_some(), youtube::now_secs()) {
            Verdict::Wait(why) => {
                log(&format!("  ⏳ queued upload “{topic}” waits: {why}"));
                continue;
            }
            Verdict::Keep(note) => {
                if let Ok(mut st) = pipeline::load_state(&id) {
                    (st.pending_upload, st.error, st.by_hand) = (false, note.clone(), true);
                    let _ = pipeline::save_state(&id, &st);
                }
                log(&format!("⏳ {note}"));
                continue;
            }
            Verdict::Post if job["auto_post"] == true => at = Some(next_release(&plan)),
            Verdict::Post => {}
        }
        let item = UploadItem { id: id.clone(), privacy: job["pending_privacy"].as_str().unwrap_or("public").to_string(), publish_at: at };
        if let Err(e) = upload_one(s, &item, log) {
            if youtube::quota()["exhausted"] == true {
                log(&format!("  ⏳ queued uploads wait for YouTube's quota reset ({e:#})"));
                break; // stays queued: it goes up after the reset
            }
            // Not the limit (that re-queues it): it would fail the same way every time, so stop retrying it.
            if let Ok(mut st) = pipeline::load_state(&id) {
                (st.pending_upload, st.error) = (false, format!("{e:#}"));
                let _ = pipeline::save_state(&id, &st);
            }
            log(&format!("✖ queued upload: {e:#}"));
        }
    }
}

/// A queued short may go up from here: always on the PC, and always yours; the Mac autopilot's only while it may
/// automate in the stretch the short was made in (`may_run`, which asks the PC).
fn queued_here(screen: bool, autopilot: bool, may_run: impl FnOnce() -> bool) -> bool {
    !screen || !autopilot || may_run()
}

#[cfg(test)]
#[test]
fn a_mac_drains_its_own_queue() {
    assert!(queued_here(false, true, || panic!("the PC never asks itself")));
    assert!(queued_here(true, false, || panic!("your own upload never waits on the PC")), "yours goes up even with the PC back");
    assert!(queued_here(true, true, || true), "the autopilot's, PC still off, same stretch");
    assert!(!queued_here(true, true, || false), "PC back, another stretch, or relay gone: handed off");
}

/// A queued upload: the autopilot's go by what YouTube has now (`read` fresh); yours are never held (and nothing is read).
fn queued_verdict(job: &Value, read: impl FnOnce() -> Option<youtube::Schedule>, target: u32, topic: &str, title: &str, story_part: bool, now: u64) -> Verdict {
    if job["auto_post"] != true {
        return Verdict::Post;
    }
    upload_verdict(read().as_ref(), target, topic, title, story_part, now)
}

#[cfg(test)]
#[test]
fn the_queue_checks_youtube_before_an_autopilot_upload() {
    let now = 1_800_000_000;
    let full = || Some(youtube::Schedule { items: vec![(now + 3600, "a".into()), (now + 7200, "b".into())], complete: true, ..Default::default() });
    assert_eq!(queued_verdict(&json!({"auto_post": false}), || panic!("a short you queued reads nothing"), 2, "x", "", false, now), Verdict::Post);
    assert!(matches!(queued_verdict(&json!({"auto_post": true}), full, 2, "x", "", false, now), Verdict::Keep(_)), "slots filled meanwhile: kept for you");
    assert!(matches!(queued_verdict(&json!({"auto_post": true}), || None, 2, "x", "", false, now), Verdict::Wait(_)), "YouTube unreadable: stays queued");
    let same = || Some(youtube::Schedule { items: vec![(now + 3600, "Why cats purr".into())], complete: true, ..Default::default() });
    assert!(matches!(queued_verdict(&json!({"auto_post": true}), same, 4, "why do cats purr", "", false, now), Verdict::Keep(_)));
}

/// Background loop: uploads held back by the daily limit, on their own thread so a long queue never holds up comments.
fn retry_pending_uploads(app: &AppHandle) {
    static RETRYING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let id = settings::active_channel();
    if !youtube::is_connected() || youtube::now_secs() < blocked_until() || youtube::quota()["exhausted"] == true || pending_uploads().is_empty() || RETRYING.lock().unwrap().contains(&id) {
        return;
    }
    RETRYING.lock().unwrap().push(id.clone());
    let app = app.clone();
    std::thread::spawn(move || {
        let _pin = settings::pin_channel(&id);
        if let Ok(_busy) = Busy::wait("Queued uploads") {
            upload_pending(&Settings::load(), &logger(app.clone()));
            let _ = app.emit("jobs-changed", ());
        }
        RETRYING.lock().unwrap().retain(|x| *x != id);
    });
}

/// Runs `f` for every linked channel (just the app's channel if none are linked), pinned to that channel.
fn each_channel(mut f: impl FnMut(&settings::ChannelEntry)) {
    let mut list = settings::channels();
    if list.is_empty() {
        list.push(settings::ChannelEntry { id: settings::selected_channel(), ..Default::default() });
    }
    for c in &list {
        let _pin = settings::pin_channel(&c.id);
        f(c);
    }
}

/// Channels whose Stories "Auto make & publish" is running now.
static AUTORUNNING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Stories "Auto make & publish" for the pinned channel: make the next part, publish it, repeat until YouTube's daily
/// upload limit. Each part takes its own queue turn, so other channels' tasks get their turns in between.
fn story_autorun(app: &AppHandle) {
    let log = logger(app.clone());
    let wanted = || {
        let s = Settings::load(); // the switch can be turned off at any time, even while waiting for a turn
        // With auto-publish off, one made part waits for your approval before the next is made.
        let waiting = !s.auto_publish && story_unpublished().is_some_and(|id| pipeline::load_state(&id).is_ok_and(|st| st.status == "draft"));
        s.story.enabled && s.story.autorun && !s.autopilot.enabled && youtube::is_connected() && youtube::now_secs() >= blocked_until() && !waiting
    };
    let turn_off = |why: &str| {
        let mut s = Settings::load();
        s.story.autorun = false;
        let _ = s.save();
        log(&format!("■ Stories auto make & publish is off for this channel: {why}. Turn it back on in Stories."));
        let _ = app.emit("story-changed", ());
    };
    let mut failed: Option<(String, u32)> = None;
    while wanted() {
        let Ok(_busy) = Busy::wait("Stories: auto make & publish") else {
            turn_off("taken out of the queue");
            break;
        };
        if !wanted() {
            break;
        }
        let s = Settings::load();
        // Parts held back by the daily limit go up first, so the story stays in order.
        upload_pending(&s, &log);
        if youtube::now_secs() < blocked_until() {
            break;
        }
        // A part that was written but never made it onto YouTube is finished first: never skip a part.
        let id = match story_unpublished() {
            Some(id) => id,
            None => {
                refresh_story_research(&s, &log);
                match story::next_parts(&s, 1, &log) {
                    Ok(ids) if !ids.is_empty() => ids[0].clone(),
                    Ok(_) => {
                        turn_off("there is nothing left to make (start a series or press Find popular stories)");
                        break;
                    }
                    Err(e) => {
                        turn_off(&format!("the next part could not be written ({e:#})"));
                        break;
                    }
                }
            }
        };
        let _ = app.emit("jobs-changed", ());
        let item = UploadItem { id: id.clone(), privacy: "public".into(), publish_at: None };
        let ready = pipeline::load_state(&id).is_ok_and(|st| st.status == "draft");
        if ready && !s.auto_publish {
            break; // made, waiting for your approval
        }
        let ok = if ready {
            upload_one(&s, &item, &log).map_err(|e| log(&format!("✖ {e:#}"))).is_ok()
        } else {
            run_queue(app, &s, "script", std::slice::from_ref(&id), &log, |_, _| if s.auto_publish { upload_one(&s, &item, &log) } else { Ok(()) }) == 1
        };
        if ok && !s.auto_publish {
            log("⏳ Story part made and waiting for your approval in the Library (this channel's auto-publish is off)");
        }
        let _ = app.emit("story-changed", ());
        if llm::cancelled() {
            turn_off("cancelled"); // so it does not start the next part straight away
            break;
        }
        if ok {
            failed = None;
        } else {
            let tries = failed.as_ref().filter(|f| f.0 == id).map_or(1, |f| f.1 + 1);
            if tries >= 2 {
                turn_off("a part failed twice; open it in the Library and press Retry");
                break;
            }
            failed = Some((id, tries));
        }
    }
    if youtube::now_secs() < blocked_until() {
        log(&format!("⏳ Stories auto: daily upload limit reached; it carries on from {} (UTC)", youtube::to_rfc3339(blocked_until())));
    }
}

/// The first story part (oldest first, in the two newest series) that was written but is not on YouTube or waiting
/// for the daily limit: Auto make & publish finishes it before writing anything new.
fn story_unpublished() -> Option<String> {
    let mut recent: Vec<story::Series> = story::list().into_iter().take(2).collect();
    recent.reverse();
    recent.into_iter().flat_map(|se| se.parts).map(|p| p.job_id).find(|id| pipeline::load_state(id).is_ok_and(|st| st.video_id.is_empty() && !st.pending_upload))
}

// ---------- remote control (another computer on the home network runs these screens) ----------

#[tauri::command]
fn remote_status() -> Value {
    remote::status()
}

#[tauri::command]
fn remote_enable(app: AppHandle, on: bool) -> Res<Value> {
    remote::enable(&app, on).map_err(err)
}

#[tauri::command]
fn remote_reply(id: u64, ok: bool, value: Value) {
    remote::reply(id, ok, value);
}

/// The screen signs in to the PC: proves the pairing code without sending it, gets a 12-hour session token.
#[tauri::command]
async fn remote_login(host: String, code: String) -> Res<String> {
    blocking(move || remote::login(&host, &code)).await
}

/// This computer becomes (or stops being) a remote screen; its own background automations follow.
#[tauri::command]
fn remote_client(on: bool) -> Res<()> {
    remote::set_client(on).map_err(err)
}

// ---------- Growth Director ----------

#[tauri::command]
fn director_status() -> Value {
    let s = Settings::load();
    let mut v = director::status(&s);
    (v["auto_publish"], v["connected"], v["story"], v["running"]) = (s.auto_publish.into(), youtube::is_connected().into(), s.story.enabled.into(),
        DIRECTING.lock().unwrap().contains(&settings::active_channel()).into());
    v
}

/// "Run now": a fresh brief revision (reuses the competitor scan when it is under 6 hours old).
#[tauri::command]
async fn director_brief(app: AppHandle) -> Res<Value> {
    fresh();
    // Pinned: switching channels while it runs must not write this brief into the other channel.
    let ch = settings::active_channel();
    blocking(move || {
        let _pin = settings::pin_channel(&ch);
        director::brief(&Settings::load(), &logger(app))
    })
    .await
}

#[tauri::command]
async fn director_discover(app: AppHandle) -> Res<usize> {
    fresh();
    let ch = settings::active_channel();
    blocking(move || {
        let _pin = settings::pin_channel(&ch);
        let (s, log) = (Settings::load(), logger(app));
        if youtube::quota_used() >= 0.8 {
            anyhow::bail!("today's YouTube quota is over 80% used: discovery waits until it resets (midnight Pacific)");
        }
        let n = director::discover(&s, &log)?;
        let _ = director::scan(&s, &log);
        Ok(n)
    })
    .await
}

#[tauri::command]
async fn director_add(input: String) -> Res<Value> {
    let ch = settings::active_channel();
    blocking(move || {
        let _pin = settings::pin_channel(&ch);
        director::add_competitor(&Settings::load(), &input)
    })
    .await
}

#[tauri::command]
fn director_competitor(id: String, action: String) -> Res<()> {
    director::competitor_action(&id, &action).map_err(err)
}

#[tauri::command]
async fn director_ask(question: String) -> Res<Value> {
    fresh();
    let ch = settings::active_channel();
    blocking(move || {
        let _pin = settings::pin_channel(&ch);
        director::ask(&Settings::load(), &question)
    })
    .await
}

#[tauri::command]
fn director_set(key: String, value: Value) -> Res<()> {
    director::set(&key, value).map_err(err)
}

#[tauri::command]
fn set_auto_publish(on: bool) -> Res<()> {
    not_automated_here().map_err(err)?;
    let mut s = Settings::load();
    s.auto_publish = on;
    s.save().map_err(err)
}

/// Makes one of today's packages (a story pick starts its series); posts it only if `publish` and nothing blocks it.
#[tauri::command]
async fn director_make(app: AppHandle, idea: String, publish: bool) -> Res<String> {
    blocking(move || {
        posted_by_hand(publish)?;
        let _busy = Busy::wait("Director pick")?;
        let (s, log) = (Settings::load(), logger(app.clone()));
        if s.story.enabled {
            let d = director::load();
            let p = d["brief"]["packages"].as_array().into_iter().flatten().find(|p| p["idea_id"] == idea.as_str()).cloned().unwrap_or_default();
            let premise = p["story"]["premise"].as_str().or(p["premise"].as_str()).unwrap_or("");
            let seed = format!("{}: {} First line: {}", p["title"].as_str().unwrap_or(""), premise, p["script"]["hook"].as_str().unwrap_or(""));
            let se = story::new_series(&s, &seed, &s.story.style)?;
            let _ = app.emit("story-changed", ());
            return Ok(format!("Series “{}” created: its parts are made on the Stories page (or by Auto make & publish), in order", se.title));
        }
        let id = director::claim_package(&s, &idea)?;
        let _ = app.emit("jobs-changed", ());
        let made = run_queue(&app, &s, "script", std::slice::from_ref(&id), &log, |_, id| {
            // An explicit "Make & post" click is the approval; only a pre-flight blocker stops it.
            let script: Value = pipeline::job_dir(id).ok().and_then(|d| std::fs::read_to_string(d.join("script.json")).ok()).and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_default();
            if publish && director::has_blocker(&script) {
                log("⏳ Not posted: pre-flight found a blocker. Check the short in the Library");
            } else if publish {
                upload_one(&s, &UploadItem { id: id.into(), privacy: "public".into(), publish_at: None }, &log)?;
            }
            Ok(())
        });
        if made == 0 {
            anyhow::bail!("the short could not be made; see the Library");
        }
        Ok(if publish { "Made, and posted unless something blocked it".into() } else { "Made: it is in the Library".into() })
    })
    .await
}

/// Channels whose Director is running its automatic pass now.
static DIRECTING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The automatic part, for the pinned channel: the timed daily steps, then today's eligible picks (made in the shared
/// queue; posted at the next slot if auto-publish is on and nothing blocks them, otherwise left for approval).
fn director_pass(app: &AppHandle) {
    let (s, log) = (Settings::load(), logger(app.clone()));
    if !youtube::is_connected() {
        return;
    }
    if director::tick(&s, &log) {
        let _ = app.emit("director-changed", ());
    }
    // Story channels make their parts through Auto make & publish (the brief feeds it new series).
    let d = director::load();
    if s.story.enabled || s.autopilot.enabled || d["daily"] == false || youtube::quota_used() >= 0.9 || youtube::now_secs() < blocked_until() {
        return;
    }
    let limit = d["auto_make"].as_u64().unwrap_or(1);
    for idea in director::auto_picks(&s, limit) {
        let Ok(_busy) = Busy::wait("Director: today's pick") else { return };
        // The wait can be long: re-check that this pick is still wanted (switch, brief revision, daily cap, quota).
        let s = Settings::load();
        if !director::auto_picks(&s, limit).contains(&idea) || youtube::quota_used() >= 0.9 {
            continue;
        }
        let id = match director::claim_package(&s, &idea) {
            Ok(id) => id,
            Err(e) => {
                log(&format!("  Director pick skipped: {e:#}"));
                continue;
            }
        };
        let _ = app.emit("jobs-changed", ());
        let made = run_queue(app, &s, "script", std::slice::from_ref(&id), &log, |_, id| {
            // Checked again right before sending: the switch, blockers and quota may have changed while it rendered.
            if may_publish(&Settings::load(), id, &log) && youtube::quota_used() < 0.9 {
                let at = director::next_slot(&s);
                let privacy = if at.is_some() { "private" } else { "public" };
                upload_one(&s, &UploadItem { id: id.into(), privacy: privacy.into(), publish_at: at }, &log)?;
            }
            Ok(())
        });
        if made == 0 {
            director::note_failure(&s);
        }
        if llm::cancelled() {
            return;
        }
    }
    let _ = app.emit("director-changed", ());
}
/// Seconds until each channel can upload again (0 = now) and why. Local files only: no YouTube calls.
#[tauri::command]
async fn upload_timers() -> Res<Vec<Value>> {
    blocking(|| {
        let now = youtube::now_secs();
        let quota = if quota_out() { youtube::quota_resets(now) } else { 0 };
        let mut out = vec![];
        each_channel(|c| {
            let limit = blocked_until();
            out.push(json!({"id": c.id, "left": limit.max(quota).saturating_sub(now), "quota": quota > limit}));
        });
        Ok(out)
    })
    .await
}

/// Every channel at a glance: live totals, the last 28 and 7 days, uploads today and what each is doing.
#[tauri::command]
async fn channels_overview(full: Option<bool>) -> Res<Vec<Value>> {
    let full = full.unwrap_or(true);
    blocking(move || {
        let mut out = vec![];
        each_channel(|c| {
            let s = Settings::load();
            let connected = youtube::is_connected();
            let mut v = json!({"id": c.id, "title": c.title, "thumb": c.thumb, "connected": connected, "story": s.story.enabled,
                "autorun": s.story.enabled && s.story.autorun, "today": uploads_last_24h().len(), "cap": cap_state()["cap"], "blocked_until": blocked_until(),
                "selected": c.id == settings::selected_channel()});
            if connected {
                match if full { youtube::overview(&s) } else { youtube::live_stats(&s) } {
                    Ok(o) => v["stats"] = o,
                    Err(e) => v["error"] = format!("{e:#}").into(),
                }
            }
            out.push(v);
        });
        Ok(out)
    })
    .await
}

/// YouTube's own view of each published short: processing, failed, rejected (and why), or live.
#[tauri::command]
async fn published_status() -> Res<Value> {
    fresh();
    blocking(|| {
        let ids: Vec<String> = pipeline::list_jobs().iter().filter_map(|j| j["video_id"].as_str().filter(|v| !v.is_empty()).map(String::from)).collect();
        youtube::processing_status(&Settings::load(), &ids)
    })
    .await
}

fn upload_one(s: &Settings, item: &UploadItem, log: &dyn Fn(&str)) -> anyhow::Result<()> {
    let _work = active::start(&item.id)?;
    active::note("Getting ready to upload…");
    let mut st = pipeline::load_state(&item.id)?;
    // A short only ever goes to the channel it was made for: its login, upload limit and history, whatever channel is
    // picked in the app or pinned by the task that uploads it.
    let _pin = (!st.channel_id.is_empty()).then(|| settings::pin_channel(&st.channel_id));
    if !st.channel_id.is_empty() && !youtube::is_connected() {
        anyhow::bail!("not uploaded: the channel this short was made for is not linked any more");
    }    if !st.video_id.is_empty() {
        anyhow::bail!("already on YouTube (https://youtube.com/shorts/{})", st.video_id);
    }
    // Never publish the same content twice: same topic/title, or the same moment of a source video.
    let mut script: Value = serde_json::from_str(&std::fs::read_to_string(pipeline::job_dir(&item.id)?.join("script.json"))?)?;
    // Your own video never goes up with its file name: its title, description and tags are written first.
    if flow::needs_package(&script) {
        active::note("Writing its title, description and tags…");
        log(&format!("  writing the title, description and tags of “{}” first…", st.topic));
        flow::repackage(s, &item.id, "", true).map_err(|e| e.context("not uploaded: its title and tags could not be written. Open it in the Library and write them, or say what is in it and press ✨"))?;
        script = serde_json::from_str(&std::fs::read_to_string(pipeline::job_dir(&item.id)?.join("script.json"))?)?;
        st = pipeline::load_state(&item.id)?;
    }
    let title = script["title"].as_str().unwrap_or(&st.topic).to_string();
    let mut keys = vec![(ledger::topic_key(&title), 0.0, 0.0)];
    if st.source_url.is_empty() {
        keys.push((ledger::topic_key(&st.topic), 0.0, 0.0));
    } else {
        keys.push((ledger::source_key(&st.source_url), script["start"].as_f64().unwrap_or(0.0), script["end"].as_f64().unwrap_or(0.0)));
    }
    if let Some(dupe) = live_conflict(&item.id, &keys, log) {
        anyhow::bail!("not uploaded: this is the same content as “{dupe}”, which is already on your channel");
    }
    let mut privacy = item.privacy.clone();
    let mut at = item.publish_at.clone().filter(|a| !a.is_empty());
    if let Some(a) = at.clone() {
        // Generation ran past the publish time: post it right away instead of scheduling it.
        let t = youtube::parse_rfc3339(&a).ok_or_else(|| anyhow::anyhow!("invalid schedule time {a}"))?;
        if t < youtube::now_secs() + 5 * 60 {
            log(&format!("  publish time {a} has passed; publishing now"));
            at = None;
            privacy = "public".into();
        }
    }
    // YouTube's daily per-channel upload cap: queue it instead of failing, and retry once the cap resets.
    let queue_it = |st: &mut pipeline::JobState, why: &str| -> anyhow::Result<()> {
        // A screen queues its own shorts as well and drains them itself (upload_pending): the PC has no copy of them.
        (st.pending_upload, st.pending_privacy, st.pending_at) = (true, item.privacy.clone(), item.publish_at.clone().unwrap_or_default());
        st.error = why.into();
        pipeline::save_state(&item.id, st)?;
        log(&format!("  ⏳ {why}"));
        Ok(())
    };
    // Story parts go up in order: an earlier part of the series must already be on YouTube, going live no later than
    // this one. If it is waiting for the daily limit, this one waits behind it.
    if let Some((series, n)) = story_part(&item.id) {
        let goes_live = at.as_deref().and_then(youtube::parse_rfc3339).unwrap_or(youtube::now_secs());
        for p in story::load(&series).map(|se| se.parts).unwrap_or_default().into_iter().filter(|p| p.n < n) {
            let Ok(prev) = pipeline::load_state(&p.job_id) else { continue }; // deleted: nothing to wait for
            if prev.video_id.is_empty() && prev.pending_upload {
                return queue_it(&mut st, &format!("Queued: Part {} of this story is waiting for the daily upload limit, so this part goes up right after it", p.n));
            }
            if prev.video_id.is_empty() {
                anyhow::bail!("not uploaded: Part {} of this story is not on YouTube yet. Upload it first so viewers see the story in order", p.n);
            }
            if youtube::parse_rfc3339(&prev.publish_at).is_some_and(|t| t > goes_live) {
                anyhow::bail!("not uploaded: Part {} is scheduled to go live after this part. Schedule this one later", p.n);
            }
        }
    }
    let blocked = blocked_until();
    if youtube::now_secs() < blocked {
        return queue_it(&mut st, &format!("Queued: this channel's daily upload limit is used up; uploads resume at {} (UTC)", youtube::to_rfc3339(blocked)));
    }
    log(&format!("Uploading “{}”{}…", st.topic, at.as_ref().map(|a| format!(" (scheduled {a})")).unwrap_or_default()));
    let shown = std::cell::Cell::new(u64::MAX);
    let progress = |pct: u64| {
        if shown.get() != pct / 5 {
            shown.set(pct / 5);
            active::note(&if pct >= 100 { "Uploading: YouTube is receiving it…".to_string() } else { format!("Uploading {pct}%") });
            if let Some(app) = APP.get() {
                let _ = app.emit("jobs-changed", ());
            }
        }
    };
    progress(0);
    let vid = match youtube::upload(s, &pipeline::job_dir(&item.id)?, &privacy, at.as_deref(), &progress) {
        Ok(v) => v,
        Err(e) if e.to_string().contains("uploadLimitExceeded") => {
            // The cap is a rolling 24 hours: it frees up 24 h after the oldest upload in the window. Learn the cap from
            // how many went through, and wait exactly that long (fallback 6 h when the history is unknown).
            let times = uploads_last_24h();
            let free_at = times.first().map(|t| t + 86400 + 600).unwrap_or(youtube::now_secs() + 6 * 3600);
            let cap = if times.is_empty() { cap_state()["cap"].clone() } else { json!(times.len()) };
            let _ = settings::write_atomic(&settings::channel_dir().join("upload_cap.json"), &json!({"cap": cap, "blocked_until": free_at}).to_string());
            return queue_it(&mut st, &format!("Queued: this channel hit YouTube's daily upload limit{}. It uploads automatically from {} (UTC); verifying the channel by phone raises the limit",
                cap.as_u64().map(|c| format!(" (~{c} per 24 hours)")).unwrap_or_default(), youtube::to_rfc3339(free_at)));
        }
        Err(e) => return Err(e),
    };
    (st.pending_upload, st.pending_privacy, st.pending_at) = (false, String::new(), String::new());
    st.error.clear();
    st.video_id = vid.clone();
    st.uploaded_at = youtube::now_secs();
    st.status = if at.is_some() { "scheduled".into() } else { "uploaded".into() };
    st.publish_at = at.unwrap_or_default();
    st.privacy = privacy.clone();
    // The video is live on YouTube now; if recording that fails, say which video it was so it is not uploaded twice.
    pipeline::save_state(&item.id, &st).map_err(|e| anyhow::anyhow!("uploaded as https://youtube.com/shorts/{vid} but could not record it: {e}"))?;
    let _ = std::fs::remove_file(pipeline::job_dir(&item.id)?.join(youtube::UNFINISHED));
    if st.source_url.is_empty() {
        ledger::reserve(&ledger::topic_key(&st.topic), 0.0, 0.0, &item.id, &title)?;
    }
    ledger::mark_published(&item.id, Some((&ledger::topic_key(&title), &title)))?;
    forget_schedule();
    log(&format!("✔ Uploaded: https://youtube.com/shorts/{vid}"));
    Ok(())
}

#[tauri::command]
async fn upload(app: AppHandle, items: Vec<UploadItem>) -> Res<usize> {
    blocking(move || {
        let _busy = Busy::wait(&format!("Upload {} short(s)", items.len()))?;
        let (s, log) = (Settings::load(), logger(app.clone()));
        let items = in_story_order(items);
        let mut ok = 0;
        for item in &items {
            if llm::cancelled() {
                break;
            }
            // Yours now, even one the autopilot made: if the daily limit queues it, it goes up as you asked.
            if let Some(mut st) = pipeline::load_state(&item.id).ok().filter(|st| st.auto_post) {
                st.auto_post = false;
                let _ = pipeline::save_state(&item.id, &st);
            }
            match upload_one(&s, item, &log) {
                Ok(()) => ok += 1,
                Err(e) => log(&format!("✖ {e:#}")),
            }
            let _ = app.emit("jobs-changed", ());
        }
        post_due_comments(&s, &log);
        Ok(ok)
    })
    .await
}

/// Niche -> research -> N shorts -> upload now or schedule one per slot.
#[tauri::command]
async fn autopilot(app: AppHandle, niche: String, count: usize, slots: Vec<String>, privacy: String) -> Res<usize> {
    blocking(move || {
        not_automated_here()?;
        let _busy = Busy::wait(&format!("Autopilot: {count} shorts"))?;
        let (s, log) = (Settings::load(), logger(app.clone()));
        let uploading = !slots.is_empty() || !privacy.is_empty();
        if uploading && !youtube::is_connected() {
            anyhow::bail!("connect your YouTube channel in Settings first");
        }
        let count = count.clamp(1, 30);
        let plan = research_with_data(&s, &niche, count, &log)?;
        let ideas: Vec<String> = plan["ideas"].as_array().into_iter().flatten().filter_map(|i| i.as_str().map(String::from)).take(count).collect();
        let tags: Vec<String> = plan["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(String::from)).collect();
        log(&format!("Plan: {} shorts. Angle: {}", ideas.len(), plan["angle"].as_str().unwrap_or("")));
        let ids = fresh_topics(&ideas, &log).iter().map(|idea| pipeline::create_job(idea, &tags)).collect::<anyhow::Result<Vec<_>>>()?;
        let _ = app.emit("jobs-changed", ());
        let done = run_queue(&app, &s, "script", &ids, &log, |i, id| {
            if !uploading {
                return Ok(());
            }
            let item = UploadItem { id: id.into(), privacy: if privacy.is_empty() { "private".into() } else { privacy.clone() }, publish_at: slots.get(i).cloned() };
            upload_one(&s, &item, &log)
        });
        post_due_comments(&s, &log);
        log(&format!("Autopilot finished: {done}/{} shorts done", ideas.len()));
        Ok(done)
    })
    .await
}

#[tauri::command]
async fn fetch_comments(app: AppHandle) -> Res<Vec<Value>> {
    fresh();
    blocking(move || {
        let (s, log) = (Settings::load(), logger(app));
        log("Fetching new comments…");
        let mut comments = youtube::unanswered_comments(&s)?;
        if !comments.is_empty() {
            log(&format!("Drafting {} replies…", comments.len()));
            match pipeline::draft_replies(&s, &comments) {
                Ok(drafts) => comments.iter_mut().zip(drafts).for_each(|(c, d)| c["draft"] = d.into()),
                Err(e) => log(&format!("✖ could not draft replies ({e:#}); showing comments without drafts")),
            }
        }
        Ok(comments)
    })
    .await
}

#[tauri::command]
async fn reply_comment(id: String, text: String) -> Res<()> {
    blocking(move || {
        if text.trim().is_empty() {
            anyhow::bail!("reply is empty");
        }
        youtube::reply(&Settings::load(), &id, text.trim())
    })
    .await
}

#[tauri::command]
fn skip_comment(id: String) -> Res<()> {
    youtube::mark_handled(&id).map_err(err)
}

#[tauri::command]
async fn find_clips(query: String, opts: youtube::ClipSearch) -> Res<Value> {
    fresh();
    blocking(move || {
        let (items, next) = youtube::search_cc_page(&Settings::load(), query.trim(), &opts)?;
        Ok(json!({"items": items, "next": next}))
    })
    .await
}

/// Creative Commons videos that fit what your channel already posts.
#[tauri::command]
async fn channel_clips(app: AppHandle) -> Res<Value> {
    fresh();
    blocking(move || {
        let (s, log) = (Settings::load(), logger(app));
        log("Reading your channel's latest uploads…");
        // A brand-new channel has no uploads yet: use its profile (niche + description) instead.
        let mut titles = youtube::my_titles(&s).unwrap_or_default();
        if titles.is_empty() {
            titles = [s.channel_about.clone(), s.niche_query.clone()].into_iter().filter(|t| !t.trim().is_empty()).collect();
        }
        if titles.is_empty() {
            anyhow::bail!("tell the app what this channel is about first (Channel setup, or Suggest for my channel on Create)");
        }
        let queries = pipeline::channel_queries(&s, &titles)?;
        let mut seen = std::collections::HashSet::new();
        let mut results = vec![];
        for q in &queries {
            log(&format!("Searching Creative Commons videos: {q}"));
            results.extend(youtube::search_cc(&s, q)?.into_iter().filter(|v| seen.insert(v["id"].to_string())));
        }
        Ok(json!({"queries": queries, "results": results}))
    })
    .await
}

#[tauri::command]
async fn twitch_clips(login: String, days: u64) -> Res<Vec<Value>> {
    fresh();
    blocking(move || twitch::top_clips(&Settings::load(), &login, days)).await
}

#[derive(Deserialize)]
struct ClipItem {
    url: String,
    title: String,
    channel: String,
}

#[tauri::command]
async fn make_clips(app: AppHandle, items: Vec<ClipItem>, tags: Vec<String>, per: u32) -> Res<usize> {
    blocking(move || {
        let _busy = Busy::wait(&format!("Make clips from {} video(s)", items.len()))?;
        let (s, log) = (Settings::load(), logger(app.clone()));
        let mut ids = vec![];
        for it in &items {
            let title = if it.title.trim().is_empty() { "Clip" } else { it.title.trim() };
            match pipeline::create_clip_jobs(it.url.trim(), title, it.channel.trim(), &tags, per) {
                Ok(group) => ids.extend(group),
                Err(e) => log(&format!("✖ {}: {e:#}", it.url)),
            }
        }
        let _ = app.emit("jobs-changed", ());
        Ok(run_queue(&app, &s, "clips", &ids, &log, |_, _| Ok(())))
    })
    .await
}

/// Long video / stream VOD, Find clips: rights first, then the best moments across the whole video, ranked by fit score
/// (no AI; never downloads a whole video). Runs for the source's channel.
#[tauri::command]
async fn vod_analyze(app: AppHandle, source: vod::VodSource, opts: vod::VodOpts) -> Res<vod::VodReport> {
    blocking(move || {
        let _pin = settings::pin_channel(&source.channel_id);
        let _busy = Busy::wait("Find clips in a long video")?;
        let (s, log) = (Settings::load(), logger(app));
        vod::analyze(&s, &source, &opts, &log)
    })
    .await
}

/// Make the picked moments of a report into shorts for the report's channel (its voice, formula and Library).
#[tauri::command]
async fn vod_make(app: AppHandle, report_id: String, picks: Vec<usize>, opts: vod::VodOpts) -> Res<usize> {
    blocking(move || {
        let report = vod::load_report(&report_id)?;
        let _pin = settings::pin_channel(&report.source.channel_id);
        let _busy = Busy::wait(&format!("Make {} clip(s) from a long video", picks.len()))?;
        let (s, log) = (Settings::load(), logger(app.clone()));
        let ids = vod::make(&s, &report, &picks, &opts, &log)?;
        let _ = app.emit("jobs-changed", ());
        Ok(run_queue(&app, &s, "clips", &ids, &log, |_, _| Ok(())))
    })
    .await
}

/// A saved Find clips report (the Clips page and Channel Setup reopen it).
#[tauri::command]
async fn vod_report(report_id: String) -> Res<vod::VodReport> {
    blocking(move || vod::load_report(&report_id)).await
}

/// Ten seconds of a moment's sound; returns the file to play.
#[tauri::command]
async fn vod_preview(report_id: String, at: f64) -> Res<String> {
    blocking(move || {
        not_a_screen()?;
        vod::preview(&report_id, at)
    })
    .await
}

/// You nudged a pick's start or end: saved in the report, clamped near its window.
#[tauri::command]
async fn vod_trim(report_id: String, index: usize, start: f64, end: f64) -> Res<vod::Candidate> {
    blocking(move || {
        not_a_screen()?;
        vod::trim(&report_id, index, start, end)
    })
    .await
}

/// Review before rendering: saved drafts, the platform safe zones for the preview, whether an AI writer can draft the
/// optional analysis, and the default export folder.
#[tauri::command]
async fn vod_drafts_get(report_id: String) -> Res<Value> {
    blocking(move || vod_drafts::state(&Settings::load(), &report_id)).await
}

/// Saves your edit of one pick (opening shot, in/out, layout, captions, analysis), checked here; returns it as saved.
#[tauri::command]
async fn vod_draft_set(report_id: String, index: usize, draft: vod_drafts::Draft) -> Res<vod_drafts::Draft> {
    blocking(move || {
        not_a_screen()?;
        vod_drafts::set(&report_id, index, &draft)
    })
    .await
}

/// Small frames of the video file around a pick's beats (ffmpeg, here), to choose the opening shot.
#[tauri::command]
async fn vod_draft_frames(report_id: String, index: usize) -> Res<Vec<Value>> {
    blocking(move || {
        not_a_screen()?;
        vod_drafts::frames(&report_id, index)
    })
    .await
}

/// You moved a pick's in/out or its opening shot: what the new range cuts (a beat, the punchline or a hook/payoff line)
/// and its score, re-scored by the engine when it can (else marked "not re-scored").
#[tauri::command]
async fn vod_rescore(report_id: String, index: usize, source_in: f64, source_out: f64) -> Res<Value> {
    blocking(move || vod_drafts::rescore(&report_id, index, source_in, source_out)).await
}

/// The optional original analysis, drafted by the AI writer (only when one is set up; otherwise you write it).
#[tauri::command]
async fn vod_draft_analysis(report_id: String, index: usize) -> Res<String> {
    blocking(move || vod_drafts::draft_analysis(&Settings::load(), &report_id, index)).await
}

/// Export selected drafts: renders only the ticked drafts to 1080x1920 MP4 + .srt in `folder` ("" = ~/Movies/AIYT
/// Drafts). Never uploads or publishes.
#[tauri::command]
async fn vod_drafts_export(app: AppHandle, report_id: String, picks: Vec<usize>, folder: String) -> Res<Value> {
    blocking(move || {
        let report = vod::load_report(&report_id)?;
        let _pin = settings::pin_channel(&report.source.channel_id);
        let _busy = Busy::wait(&format!("Export {} draft(s) from a long video", picks.len()))?;
        let (s, log) = (Settings::load(), logger(app));
        vod_drafts::export(&s, &report_id, &picks, &folder, &log)
    })
    .await
}

/// A new chat offset for a report: its moments are re-scored with chat moved back `offset` seconds (nothing is heard,
/// downloaded or looked at again).
#[tauri::command]
async fn vod_chat_offset(app: AppHandle, report_id: String, offset: f64) -> Res<vod::VodReport> {
    blocking(move || {
        not_a_screen()?;
        let report = vod::load_report(&report_id)?;
        let _pin = settings::pin_channel(&report.source.channel_id);
        let _busy = Busy::wait("Re-score a long video with a new chat offset")?;
        let (s, log) = (Settings::load(), logger(app));
        vod::rescore_chat(&s, &report_id, offset, &log)
    })
    .await
}

/// Clips → Long video → Several videos: the queue, oldest first (each video with its own rights, channel, count,
/// length and layout).
#[tauri::command]
fn vod_queue_list() -> Vec<vod_queue::Item> {
    vod_queue::Store::open().list()
}

/// Adds videos to the queue, each pinned to the channel in its source (refused ones stay, saying why); `start` also
/// starts finding their clips in the background.
#[tauri::command]
async fn vod_queue_add(items: Vec<vod_queue::NewItem>, start: Option<bool>) -> Res<Vec<vod_queue::Item>> {
    blocking(move || {
        not_a_screen()?;
        let added = vod_queue::add(items)?;
        emit_vod_queue();
        if start.unwrap_or(false) {
            vod_queue_kick();
        }
        Ok(added)
    })
    .await
}

/// Find clips in all: works through every waiting video, one after another, in the background. Returns how many wait.
#[tauri::command]
async fn vod_queue_start() -> Res<usize> {
    blocking(|| {
        not_a_screen()?;
        vod_queue_kick();
        Ok(vod_queue::Store::open().list().iter().filter(|i| i.status == "waiting").count())
    })
    .await
}

/// Cancels one video (a waiting one at once; a running one stops at its next step). Returns its status.
#[tauri::command]
fn vod_queue_cancel(id: String) -> Res<String> {
    let r = vod_queue::Store::open().cancel(&id).map_err(err);
    emit_vod_queue();
    r
}

/// Takes a finished video off the list (or, with no id, every finished one).
#[tauri::command]
fn vod_queue_remove(id: Option<String>) -> Res<()> {
    let q = vod_queue::Store::open();
    let r = match id {
        Some(id) => q.remove(&id),
        None => q.clear_finished(),
    };
    emit_vod_queue();
    r.map_err(err)
}

/// One report's picks for Make all selected.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VodBatch {
    report_id: String,
    picks: Vec<usize>,
    opts: vod::VodOpts,
}

/// Make all selected: the picks of several analysed videos, each made for its own report's channel (never the one
/// picked in the app now). A video that can't be made says why and the rest carry on.
#[tauri::command]
async fn vod_make_many(app: AppHandle, batches: Vec<VodBatch>) -> Res<Value> {
    blocking(move || {
        anyhow::ensure!(batches.iter().any(|b| !b.picks.is_empty()), "tick at least one moment");
        let first = vod::load_report(&batches[0].report_id).map(|r| r.source.channel_id).unwrap_or_default();
        let picked: usize = batches.iter().map(|b| b.picks.len()).sum();
        let _pin = settings::pin_channel(&first);
        let _busy = Busy::wait(&format!("Make {picked} clip(s) from {} long videos", batches.len()))?;
        let log = logger(app.clone());
        let list: Vec<(String, Vec<usize>, vod::VodOpts)> = batches.into_iter().filter(|b| !b.picks.is_empty()).map(|b| (b.report_id, b.picks, b.opts)).collect();
        let (made, failed) = vod_queue::make_jobs(&list, &|r, picks, o| vod::make(&Settings::load(), r, picks, o, &log));
        for (rid, e) in &failed {
            log(&format!("✖ {rid}: {e}"));
        }
        let _ = app.emit("jobs-changed", ());
        let queued: usize = made.iter().map(|m| m.1.len()).sum();
        let mut done = 0;
        for (channel, ids) in &made {
            let _pin = settings::pin_channel(channel);
            done += run_queue(&app, &Settings::load(), "clips", ids, &log, |_, _| Ok(()));
        }
        Ok(json!({"made": done, "queued": queued, "failed": failed.iter().map(|(r, e)| json!({"reportId": r, "error": e})).collect::<Vec<_>>()}))
    })
    .await
}

/// The video queue's worker is running.
static VODQ_WORKING: AtomicBool = AtomicBool::new(false);

fn emit_vod_queue() {
    if let Some(app) = APP.get() {
        let _ = app.emit("vod-queue", vod_queue::Store::open().list());
    }
}

/// Starts working through the video queue in the background, unless it already is. Each video takes its own turn in
/// the app's heavy-task queue (so other tasks still run in between) and can be stopped on its own.
fn vod_queue_kick() {
    if VODQ_WORKING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let q = vod_queue::Store::open();
        loop {
            vod_queue::work(
                &q,
                &|i| Busy::wait(&format!("Find clips: {}", i.title.chars().take(60).collect::<String>())),
                &|i| {
                    let id = i.id.clone();
                    let log = move |m: &str| {
                        if let Some(app) = APP.get() {
                            let _ = app.emit("log", m.to_string());
                            let _ = app.emit("vod-queue-progress", json!({"id": id, "line": m}));
                        }
                    };
                    vod::analyze(&Settings::load(), &i.source, &i.opts, &log)
                },
                &emit_vod_queue,
            );
            VODQ_WORKING.store(false, Ordering::SeqCst);
            // Added just as it finished: carry on (unless another worker took over).
            if q.peek().is_none() || VODQ_WORKING.swap(true, Ordering::SeqCst) {
                break;
            }
        }
        emit_vod_queue();
    });
}

/// Channel art lives per channel: VideosAIYT_brand<channel id>.
fn brand_dir() -> std::path::PathBuf {
    let c = settings::active_channel();
    out_dir().join("_brand").join(if c.is_empty() { "default".to_string() } else { c })
}

/// Viral research for a niche -> AI channel redesign -> banner + profile picture. Changes nothing on YouTube.
#[tauri::command]
async fn rebrand(app: AppHandle, niche: String, writer: String, image_model: String, pending: bool, story: Option<bool>) -> Res<Value> {
    let story = story.unwrap_or(false);
    fresh();
    blocking(move || {
        not_a_screen()?;
        let (s, log) = (with_choices(Settings::load(), &writer, &image_model), logger(app));
        let (mut videos, mut tags, mut titles) = (vec![], vec![], vec![]);
        if youtube::is_connected() {
            log("Reading this month's viral Shorts in the niche…");
            if !pending {
                titles = youtube::my_titles(&s).unwrap_or_default(); // redesigning the current channel
            }
            (videos, tags) = youtube::trending(&s, &niche).unwrap_or_default();
        }
        log(if pending { "AI is designing your new channel…" } else { "AI is redesigning the channel…" });
        let mut plan = pipeline::rebrand_plan(&s, &niche, &titles, &videos, &tags, story)?;
        let name = plan["names"][0].as_str().unwrap_or(&niche).to_string();
        let initials = plan["initials"].as_str().map(String::from).unwrap_or_else(|| name.chars().take(1).collect());
        // A new channel's kit waits in _brand\_pending until the channel is created and linked.
        let dir = if pending { pending_dir() } else { brand_dir() };
        std::fs::create_dir_all(&dir)?;
        log("Designing banner and profile picture…");
        let style = &plan["style"];
        let tagline = plan["tagline"].as_str().unwrap_or("").to_string();
        // Designed by the image model (logo + art) when one is available; otherwise a clean styled version.
        let kit = media::BrandKit { name: name.clone(), tagline: tagline.clone(), initials: initials.clone(), primary: style["primary"].as_str().unwrap_or("").into(), secondary: style["secondary"].as_str().unwrap_or("").into(), niche: niche.clone(), vibe: style["vibe"].as_str().unwrap_or("").into() };
        plan["art"] = match media::brand_art_ai(&s, &dir, &kit, &log) {
            Ok(()) => "ai".into(),
            Err(e) => {
                log(&format!("  AI art unavailable ({e:#}); making a simple styled version"));
                media::brand_images(&dir, &name, &tagline, &initials, style["primary"].as_str().unwrap_or(""), style["secondary"].as_str().unwrap_or(""))?;
                format!("basic: {e:#}").into()
            }
        };
        plan["banner"] = dir.join("banner.jpg").to_string_lossy().to_string().into();
        plan["avatar"] = dir.join("avatar.png").to_string_lossy().to_string().into();
        plan["top_videos"] = videos.into();
        plan["niche"] = niche.clone().into();
        if pending {
            plan["writer"] = writer.into();
            plan["image_model"] = image_model.into();
            plan["story"] = story.into();
            settings::write_atomic(&settings::config_dir().join("pending_kit.json"), &serde_json::to_string_pretty(&plan)?)?;
        }
        log("Channel plan ready");
        Ok(plan)
    })
    .await
}

#[tauri::command]
fn flux_status() -> Value {
    json!({"ready": tools::flux_ready(), "gemini_key": !Settings::load().gemini_key.trim().is_empty()})
}

/// Downloads local FLUX (~10 GB) in the background; everything else keeps working meanwhile.
#[tauri::command]
async fn setup_flux(app: AppHandle) -> Res<()> {
    if let Some(why) = settings::heavy_pictures_refused(cfg!(target_os = "macos")) {
        return Err(format!("FLUX is {why}"));
    }
    blocking(move || {
        static SETUP: AtomicBool = AtomicBool::new(false);
        if SETUP.swap(true, Ordering::SeqCst) {
            anyhow::bail!("FLUX is already downloading");
        }
        let r = tools::setup_flux(&logger(app));
        SETUP.store(false, Ordering::SeqCst);
        r
    })
    .await
}

/// Where releases are published; the app checks it for a newer version.
const RELEASES: &str = "https://api.github.com/repos/clyde369/aiyt-studio/releases/latest";

/// {current, latest, newer, url}: a newer GitHub release than this build? (Silent if offline.)
#[tauri::command]
async fn check_update() -> Res<Value> {
    blocking(|| {
        let current = env!("CARGO_PKG_VERSION");
        let v: Value = ureq::get(RELEASES).set("User-Agent", "aiyt-studio").call().map_err(llm::http_err)?.into_json()?;
        let latest = v["tag_name"].as_str().unwrap_or("").trim_start_matches('v').to_string();
        let parse = |s: &str| s.split('.').map(|p| p.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
        Ok(json!({"current": current, "latest": latest, "newer": !latest.is_empty() && parse(&latest) > parse(current), "url": v["html_url"]}))
    })
    .await
}

/// Settings with the wizard's choices: a specific AI for every job ("" = keep) and image model.
fn with_choices(mut s: Settings, writer: &str, image_model: &str) -> Settings {
    if !writer.is_empty() {
        s.writer = writer.into();
        s.writer_model.clear();
        s.task_models.clear();
    }
    if !image_model.is_empty() {
        s.image_model = image_model.into();
    }
    s
}

fn pending_dir() -> std::path::PathBuf {
    out_dir().join("_brand").join("_pending")
}

/// The new-channel kit made before the channel existed (None once applied).
#[tauri::command]
fn pending_kit() -> Option<Value> {
    std::fs::read_to_string(settings::config_dir().join("pending_kit.json")).ok().and_then(|x| serde_json::from_str(&x).ok())
}

/// Wizard step 1: AI suggests niches, checks each against this month's real Shorts, and scores the chance of success.
#[tauri::command]
async fn niche_finder(app: AppHandle, writer: String, story: Option<bool>) -> Res<Value> {
    let story = story.unwrap_or(false);
    fresh();
    blocking(move || {
        let (s, log) = (with_choices(Settings::load(), &writer, ""), logger(app));
        log("AI is shortlisting niches…");
        let ideas = pipeline::suggest_niches(&s, story)?;
        let names: Vec<String> = ideas["niches"].as_array().into_iter().flatten().filter_map(|n| n["name"].as_str().map(String::from)).take(8).collect();
        let mut evidence = vec![];
        if youtube::is_connected() {
            for n in &names {
                log(&format!("Checking real Shorts for “{n}”…"));
                let (videos, _) = youtube::trending(&s, n).unwrap_or_default();
                let mut views: Vec<u64> = videos.iter().filter_map(|v| v["views"].as_u64()).collect();
                views.sort_unstable_by(|a, b| b.cmp(a));
                let top10 = &views[..views.len().min(10)];
                let median = top10.get(top10.len() / 2).copied().unwrap_or(0);
                evidence.push(json!({"niche": n, "shorts_found": views.len(), "median_top10_views": median, "best_views": views.first(),
                    "over_100k": views.iter().filter(|v| **v >= 100_000).count(),
                    "examples": videos.iter().take(3).map(|v| v["title"].clone()).collect::<Vec<_>>()}));
            }
        }
        log("AI is scoring each niche…");
        let mut scored = pipeline::score_niches(&s, &ideas, &evidence, story)?;
        scored["live_data"] = (!evidence.is_empty()).into();
        Ok(scored)
    })
    .await
}

/// Wizard final step: the new channel is linked: apply the kit, set its profile, and plan its first shorts.
#[tauri::command]
async fn launch_channel(app: AppHandle) -> Res<String> {
    fresh();
    blocking(move || {
        let log = logger(app.clone());
        let kit = pending_kit().ok_or_else(|| anyhow::anyhow!("no new-channel kit is waiting"))?;
        let mut s = with_choices(Settings::load(), kit["writer"].as_str().unwrap_or(""), kit["image_model"].as_str().unwrap_or(""));
        if !youtube::is_connected() {
            anyhow::bail!("link the new channel first");
        }
        // The kit's art becomes this channel's art.
        std::fs::create_dir_all(brand_dir())?;
        for f in ["banner.jpg", "avatar.png"] {
            let _ = std::fs::copy(pending_dir().join(f), brand_dir().join(f));
        }
        log("Applying the banner, description, keywords and playlists…");
        let kw: Vec<String> = kit["keywords"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|k| k.as_str())
            .map(|k| if k.contains(' ') { format!("\"{}\"", k.replace('"', "")) } else { k.to_string() })
            .collect();
        for w in youtube::apply_branding(&s, kit["description"].as_str().unwrap_or(""), &kw.join(" "), Some(brand_dir().join("banner.jpg").as_path()))? {
            log(&w);
        }
        for p in kit["pillars"].as_array().into_iter().flatten() {
            if let Some(t) = p["name"].as_str() {
                let _ = youtube::create_playlist(&s, t, p["why"].as_str().unwrap_or(""));
            }
        }
        // This channel's profile: niche + voice for every future script.
        let niche = kit["niche"].as_str().unwrap_or("").to_string();
        let pillars: Vec<&str> = kit["pillars"].as_array().into_iter().flatten().filter_map(|p| p["name"].as_str()).collect();
        let mut saved = Settings::load();
        saved.channel_about = format!("{}: {niche}. {} Content pillars: {}.", kit["names"][0].as_str().unwrap_or(""), kit["tagline"].as_str().unwrap_or(""), pillars.join(", "));
        saved.niche_query = niche.clone();
        let story = kit["story"].as_bool() == Some(true);
        saved.story.enabled = story;
        saved.save()?;
        s.channel_about = saved.channel_about.clone();
        s.niche_query = niche;
        s.story = saved.story.clone();
        if story {
            // A story channel starts with research into what stories work in its niche, and its first series.
            log("Finding the stories that work in this niche…");
            let research = story::research(&s, "", &log)?;
            let idea = &research["ideas"][0];
            let se = story::new_series(&s, &format!("{}: {}", idea["title"].as_str().unwrap_or(""), idea["premise"].as_str().unwrap_or("")), &s.story.style)?;
            let _ = std::fs::remove_file(settings::config_dir().join("pending_kit.json"));
            return Ok(format!("Your story channel is set up. Its first series, “{}”, is ready on the Stories page: press Make next part", se.title));
        }
        // Start hunting: the best shorts to launch with, from what is popular in the niche right now.
        log("Finding the best first shorts for the niche…");
        let topics = best_topics(&s, 6, &log).unwrap_or_default();
        growth::add_starter_picks(&topics)?;
        let _ = std::fs::remove_file(settings::config_dir().join("pending_kit.json"));
        let _ = app.emit("smart-pick", topics.len());
        Ok(format!("Your new channel is set up. {} launch ideas are waiting on the Create page", topics.len()))
    })
    .await
}

/// The best topics to make right now for the active channel: follow-ups to shorts that are taking off first,
/// then AI picks from Google trends, YouTube's trending chart and the most popular Shorts in the niche.
fn best_topics(s: &Settings, n: usize, log: &dyn Fn(&str)) -> anyhow::Result<Vec<String>> {
    let mut topics: Vec<String> = growth::picks()
        .into_iter()
        .filter(|p| p["status"] == "new")
        .filter_map(|p| p["topic"].as_str().map(String::from))
        .take(n)
        .collect();
    if topics.len() < n {
        let google = trends::google_trends("US").unwrap_or_default();
        let chart = youtube::trending_chart(s, "US", "").unwrap_or_default();
        let mut s2 = s.clone();
        let niche = trends::niche_query(&mut s2).and_then(|q| youtube::trending(&s2, &q).map(|(v, _)| v)).unwrap_or_default();
        let picks = trends::opportunities(s, &google, &chart, &niche)?;
        topics.extend(picks["picks"].as_array().into_iter().flatten().filter_map(|p| p["topic"].as_str().map(String::from)));
    }
    Ok(fresh_topics(&topics, log).into_iter().take(n).collect())
}

/// ⚡ Make N shorts now for the active channel from the best topics; optionally upload each as soon as it is made.
#[tauri::command]
async fn quick_batch(app: AppHandle, count: usize, auto_upload: bool) -> Res<Vec<String>> {
    blocking(move || {
        posted_by_hand(auto_upload)?;
        let _busy = Busy::wait(&format!("⚡ Make {count} now"))?;
        let (s, log) = (Settings::load(), logger(app.clone()));
        if !youtube::is_connected() {
            anyhow::bail!("link this channel first");
        }
        let ids = if s.story.enabled {
            log(&format!("⚡ Writing the next {count} story parts for this channel…"));
            story::next_parts(&s, count.clamp(1, 10), &log)?
        } else {
            log(&format!("⚡ Finding the {count} best shorts to make for this channel…"));
            let topics = best_topics(&s, count.clamp(1, 10), &log)?;
            for p in growth::picks().iter().filter(|p| topics.iter().any(|t| Some(t.as_str()) == p["topic"].as_str())) {
                let _ = growth::set_status(p["video_id"].as_str().unwrap_or(""), "made");
            }
            topics.iter().map(|t| pipeline::create_job(t, &[])).collect::<anyhow::Result<Vec<_>>>()?
        };
        let _ = app.emit("jobs-changed", ());
        run_queue(&app, &s, "script", &ids, &log, |_, id| {
            if auto_upload {
                upload_one(&s, &UploadItem { id: id.into(), privacy: "public".into(), publish_at: None }, &log)?;
            }
            Ok(())
        });
        Ok(ids)
    })
    .await
}

/// Re-render the art with a different name, tagline or colours.
#[tauri::command]
async fn brand_art(app: AppHandle, name: String, tagline: String, initials: String, primary: String, secondary: String, ai: bool, niche: String, vibe: String, pending: bool, image_model: Option<String>) -> Res<String> {
    blocking(move || {
        not_a_screen()?;
        // A new channel's kit keeps its art in _brand_pending until the channel is linked.
        let dir = if pending { pending_dir() } else { brand_dir() };
        std::fs::create_dir_all(&dir)?;
        if ai {
            let kit = media::BrandKit { name: name.clone(), tagline: tagline.clone(), initials: initials.clone(), primary: primary.clone(), secondary: secondary.clone(), niche, vibe };
            // Channel art is painted by ChatGPT unless another picture model is asked for: it spares the PC's GPU.
            let s = with_choices(Settings::load(), "", image_model.as_deref().filter(|m| !m.is_empty()).unwrap_or("chatgpt"));
            match media::brand_art_ai(&s, &dir, &kit, &logger(app.clone())) {
                Ok(()) => return Ok("ai".into()),
                Err(e) => {
                    media::brand_images(&dir, &name, &tagline, &initials, &primary, &secondary)?;
                    return Ok(format!("basic: {e:#}"));
                }
            }
        }
        media::brand_images(&dir, &name, &tagline, &initials, &primary, &secondary)?;
        Ok("basic".into())
    })
    .await
}

/// Writes description, keywords and (optionally) the banner to the live channel. Only runs when the user clicks Apply.
#[tauri::command]
async fn apply_brand(description: String, keywords: Vec<String>, banner: bool, playlists: Vec<Value>, about: String) -> Res<String> {
    blocking(move || {
        let mut s = Settings::load();
        let kw: Vec<String> = keywords
            .iter()
            .map(|k| k.replace('"', "").trim().to_string())
            .filter(|k| !k.is_empty())
            .map(|k| if k.contains(' ') { format!("\"{k}\"") } else { k })
            .collect();
        let b = brand_dir().join("banner.jpg");
        let warnings = youtube::apply_branding(&s, &description, &kw.join(" "), banner.then_some(b.as_path()))?;
        // One public playlist per content pillar, so the channel page has organised sections from day one.
        let mut made = 0;
        for p in &playlists {
            if let Some(title) = p["name"].as_str().filter(|t| !t.trim().is_empty()) {
                youtube::create_playlist(&s, title, p["why"].as_str().unwrap_or(""))?;
                made += 1;
            }
        }
        // The new channel profile steers every script from now on.
        if !about.trim().is_empty() {
            s.channel_about = about.trim().to_string();
            s.niche_query.clear(); // re-derived from the new profile
            s.save()?;
        }
        let warn: String = warnings.iter().map(|w| format!(". {}", w.trim_end_matches('.'))).collect();
        Ok(format!("Channel updated{}{warn}", if made > 0 { format!(", {made} playlists created") } else { String::new() }))
    })
    .await
}

// ---------- Winning formula + monetization forecast ----------

/// The active channel's formula, or (with `id`) that channel's, tagged with it so a screen keeping a copy knows whose it is.
#[tauri::command]
fn formula_get(id: Option<String>) -> Option<Value> {
    let Some(id) = id.filter(|i| settings::channels().iter().any(|c| &c.id == i)) else { return formula::load() };
    let _pin = settings::pin_channel(&id);
    formula::load().map(|mut f| {
        f["channel"] = id.into();
        f
    })
}

/// Deep analysis of this channel's best shorts against its weakest: the formula, the evidence, new shorts to make.
#[tauri::command]
async fn formula_analyse(app: AppHandle) -> Res<Value> {
    fresh();
    blocking(move || formula::analyse(&Settings::load(), &logger(app))).await
}

/// Makes these topics exactly in the winning formula; each can go up as soon as it is ready.
#[tauri::command]
async fn formula_make(app: AppHandle, topics: Vec<String>, auto_upload: bool) -> Res<usize> {
    blocking(move || {
        posted_by_hand(auto_upload)?;
        let _busy = Busy::wait(&format!("Make {} formula short(s)", topics.len()))?;
        let (s, log) = (Settings::load(), logger(app.clone()));
        let ids = formula::queue(&s, &fresh_topics(&topics, &log), &log)?;
        let _ = app.emit("jobs-changed", ());
        Ok(run_queue(&app, &s, "script", &ids, &log, |_, id| {
            if auto_upload {
                upload_one(&s, &UploadItem { id: id.into(), privacy: "public".into(), publish_at: None }, &log)?;
            }
            Ok(())
        }))
    })
    .await
}

#[tauri::command]
fn formula_auto(on: bool) -> Res<()> {
    not_automated_here().map_err(err)?;
    formula::set_auto(on).map_err(err)
}

/// When each Partner Program tier is reached (current pace vs posting the formula) and the revenue to expect.
#[tauri::command]
async fn forecast() -> Res<Value> {
    fresh();
    blocking(|| formula::forecast(&Settings::load())).await
}
// ---------- Story channels ----------

/// Everything the Stories page shows: this channel's story settings, its series, the last research and the tools.
#[tauri::command]
fn story_status() -> Value {
    let s = Settings::load();
    json!({
        "prefs": s.story, "niche": s.niche_query, "series": story::list(), "research": story::last_research(),
        "auto": {"running": AUTORUNNING.lock().unwrap().contains(&settings::active_channel()), "blocked_until": blocked_until(), "now": youtube::now_secs(), "connected": youtube::is_connected()},
        "tools": {"fast": story::fast_ready(), "node": on_path("node"), "animator": tools::givemotion_ready(), "pictures": tools::comfy_ready(), "gemini_key": !s.gemini_key.trim().is_empty()}
    })
}

#[tauri::command]
fn story_prefs(prefs: settings::StoryPrefs) -> Res<()> {
    let mut s = Settings::load();
    s.story = prefs;
    s.save().map_err(err)
}

/// Installs the story animator (GiveMotion), and with `pictures` the local picture engine for the Slow style.
#[tauri::command]
async fn setup_story_tools(app: AppHandle, pictures: bool) -> Res<()> {
    if let Some(why) = settings::heavy_pictures_refused(cfg!(target_os = "macos")).filter(|_| pictures) {
        return Err(format!("SDXL story pictures are {why}"));
    }
    blocking(move || {
        static SETUP: AtomicBool = AtomicBool::new(false);
        if SETUP.swap(true, Ordering::SeqCst) {
            anyhow::bail!("the story tools are already being set up");
        }
        let log = logger(app);
        let r = tools::setup_givemotion(&log).and_then(|_| if pictures { tools::setup_comfy(&log) } else { Ok(()) });
        SETUP.store(false, Ordering::SeqCst);
        r
    })
    .await
}

/// The most popular story Shorts in the channel's niche, what makes them work, and original series ideas.
#[tauri::command]
async fn story_research(app: AppHandle, niche: Option<String>) -> Res<Value> {
    fresh();
    blocking(move || story::research(&Settings::load(), niche.as_deref().unwrap_or(""), &logger(app))).await
}

#[tauri::command]
async fn story_new(app: AppHandle, idea: String, style: String) -> Res<Value> {
    fresh();
    blocking(move || {
        if idea.trim().is_empty() {
            anyhow::bail!("describe the story idea first");
        }
        logger(app)("AI is creating the series and its characters…");
        Ok(serde_json::to_value(story::new_series(&Settings::load(), &idea, &style)?)?)
    })
    .await
}

/// Writes and makes the next `count` parts of a series; each one can go up as soon as it is ready.
#[tauri::command]
async fn story_make(app: AppHandle, series: String, count: u32, auto_upload: bool) -> Res<usize> {
    blocking(move || {
        posted_by_hand(auto_upload)?;
        let _busy = Busy::wait(&format!("Story: {count} part(s)"))?;
        let (s, log) = (Settings::load(), logger(app.clone()));
        let ids = story::queue_parts(&s, &series, count.clamp(1, 10), &log)?;
        if ids.is_empty() {
            anyhow::bail!("this story is finished: start a new series");
        }
        let _ = app.emit("jobs-changed", ());
        Ok(run_queue(&app, &s, "script", &ids, &log, |_, id| {
            if auto_upload {
                upload_one(&s, &UploadItem { id: id.into(), privacy: "public".into(), publish_at: None }, &log)?;
            }
            Ok(())
        }))
    })
    .await
}

/// More parts for a story that is going well (it can run as long as you like).
#[tauri::command]
fn story_extend(id: String, more: u32) -> Res<Value> {
    story::extend(&id, more).and_then(|se| Ok(serde_json::to_value(se)?)).map_err(err)
}

#[tauri::command]
fn story_delete(id: String) -> Res<()> {
    story::delete(&id).map_err(err)
}

/// Apps opened from Finder get a bare PATH (no Homebrew, no npm globals), so ffmpeg, node, codex and claude would
/// look missing. Add the usual install folders, as a terminal would have them.
fn mac_path() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs: Vec<std::path::PathBuf> = ["/opt/homebrew/bin", "/opt/homebrew/sbin", "/usr/local/bin", "/usr/local/sbin"].iter().map(Into::into).collect();
    for d in [".local/bin", ".npm-global/bin", ".cargo/bin", ".bun/bin", ".volta/bin", ".opencode/bin"] {
        dirs.push(std::path::Path::new(&home).join(d));
    }
    // nvm: the newest installed Node.
    if let Ok(rd) = std::fs::read_dir(std::path::Path::new(&home).join(".nvm/versions/node")) {
        let mut v: Vec<_> = rd.flatten().map(|e| e.path().join("bin")).collect();
        v.sort();
        dirs.extend(v.pop());
    }
    let current = std::env::var_os("PATH").unwrap_or_default();
    let mut all: Vec<std::path::PathBuf> = std::env::split_paths(&current).collect();
    for d in dirs.into_iter().rev() {
        if d.is_dir() && !all.contains(&d) {
            all.insert(0, d);
        }
    }
    if let Ok(p) = std::env::join_paths(all) {
        // Set once at startup, before any other thread exists.
        unsafe { std::env::set_var("PATH", p) };
    }
}

/// Only one AIYT Studio at a time (two copies would run the same automations twice). The first copy holds a local
/// port; a second copy asks it to come to the front and quits. Another program on that port is never mistaken for us.
const INSTANCE_PORT: u16 = if option_env!("AIYT_TEST_COPY").is_some() { 47831 } else { 47821 };

fn single_instance() -> Option<std::net::TcpListener> {
    use std::io::{Read, Write};
    match std::net::TcpListener::bind(("127.0.0.1", INSTANCE_PORT)) {
        Ok(l) => Some(l),
        Err(_) => {
            if let Ok(mut s) = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], INSTANCE_PORT).into(), std::time::Duration::from_secs(2)) {
                let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let _ = s.write_all(b"show\n");
                let mut reply = [0u8; 5];
                if s.read_exact(&mut reply).is_ok() && &reply == b"aiyt\n" {
                    std::process::exit(0); // AIYT Studio is already open: it is now in front
                }
            }
            None // something else uses the port: start normally
        }
    }
}

fn main() {
    mac_path();
    let instance = single_instance();
    tauri::Builder::default()
        .setup(move |app| {
            let _ = APP.set(app.handle().clone());
            // Opening AIYT Studio again brings this window to the front instead of starting a second copy.
            if let Some(lock) = instance {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    use std::io::{Read, Write};
                    for mut s in lock.incoming().flatten() {
                        let mut ask = [0u8; 5];
                        let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                        if s.read_exact(&mut ask).is_ok() && &ask == b"show\n" {
                            let _ = s.write_all(b"aiyt\n");
                            if let Some(w) = handle.get_webview_window("main") {
                                let _ = w.unminimize();
                                let _ = w.show();
                                let _ = w.set_focus();
                            }
                        } else if &ask == b"quit\n" {
                            // A clean exit for updates (only from this computer; refused while shorts are being
                            // made or uploaded). Windows' "close window" message could leave the app half-closed.
                            if BUSY.load(Ordering::SeqCst) || !QUEUE.lock().unwrap().is_empty() {
                                let _ = s.write_all(b"busy\n");
                            } else {
                                let _ = s.write_all(b"bye!\n");
                                handle.exit(0);
                            }
                        }
                    }
                });
            }
            let cfg = app.path().app_config_dir()?;
            let out = app.path().video_dir()?.join("AIYT");
            std::fs::create_dir_all(&cfg)?;
            std::fs::create_dir_all(&out)?;
            let _ = settings::CONFIG_DIR.set(cfg);
            let _ = settings::OUT_DIR.set(out);
            keep_old_voices(); // needs the folders above
            news::unstick();
            vod::forget_raw_comments();
            // The long-video queue picks up where it was (never on a screen: its PC does the work).
            let _ = vod_queue::STARTER.set(vod_queue_kick);
            if not_a_screen().is_ok() && vod_queue::Store::open().resume().unwrap_or(0) > 0 {
                vod_queue_kick();
            }
            remote::start(app.handle().clone());
            // Engagement comments for shorts that went live (scheduled ones go live while the PC may be off).
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(30));
                // A remote screen: the PC runs the automations; the screen only uploads its own queued shorts.
                let screen = remote::client_mode();
                each_channel(|_| {
                    if !screen {
                        post_due_comments(&Settings::load(), &logger(handle.clone()));
                    }
                    retry_pending_uploads(&handle);
                });
                std::thread::sleep(std::time::Duration::from_secs(570));
            });
            // Smart picks: snapshot stats every 30 minutes and plan follow-ups for shorts that take off.
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(90));
                // A remote screen: the PC runs the automations.
                if remote::client_mode() {
                    continue;
                }
                // Outside the autopilot's making hours only the numbers are looked at (the news); the AI follow-up
                // planning waits for those hours so the PC stays light.
                let light = auto::quiet(&Settings::load().autopilot);
                each_channel(|_| {
                    if !youtube::is_connected() || youtube::quota_used() > 0.9 {
                        return;
                    }
                    match growth::check(&Settings::load(), light, &logger(handle.clone())) {
                        Ok((news, picks)) => {
                            if !news.is_empty() {
                                let _ = handle.emit("news", news);
                            }
                            if picks > 0 {
                                let _ = handle.emit("smart-pick", picks);
                            }
                        }
                        Err(e) => logger(handle.clone())(&format!("  news check skipped: {e:#}")),
                    }
                    if light {
                        return;
                    }
                    if let Err(e) = growth::tune_cta(&Settings::load(), &logger(handle.clone())) {
                        let _ = e; // usually just "needs the Analytics permission"; nothing to tune yet
                    }
                });
                std::thread::sleep(std::time::Duration::from_secs(1710));
            });
            // Daily automation: check every minute whether today's batch is due.
            let handle = app.handle().clone();
            // Each channel's runs in its own turn in the queue.
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
                if remote::client_mode() {
                    continue; // a remote screen: the PC runs the automations
                }
                each_channel(|_| {
                    let s = Settings::load();
                    // Full autopilot replaces the per-channel daily batches while it is on.
                    if let Some(day) = auto::due(&s.auto).filter(|_| !s.autopilot.enabled) {
                        if let Err(e) = run_auto_day(&handle, day) {
                            logger(handle.clone())(&format!("✖ daily automation: {e:#}"));
                        }
                    }
                });
            });
            // Full autopilot: every channel, inside the work hours.
            let handle = app.handle().clone();
            std::thread::spawn(move || autopilot_loop(handle));
            // Growth Director: check-ins, the daily brief and today's picks, for every channel (every 10 minutes).
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(120));
                if remote::client_mode() {
                    continue; // a remote screen: the PC runs the automations
                }
                each_channel(|c| {
                    if DIRECTING.lock().unwrap().contains(&c.id) {
                        return;
                    }
                    DIRECTING.lock().unwrap().push(c.id.clone());
                    let (handle, id) = (handle.clone(), c.id.clone());
                    std::thread::spawn(move || {
                        // Cleared even if the pass panics, so the channel's Director keeps running.
                        struct Done(String);
                        impl Drop for Done {
                            fn drop(&mut self) {
                                DIRECTING.lock().unwrap_or_else(|e| e.into_inner()).retain(|x| *x != self.0);
                            }
                        }
                        let _done = Done(id.clone());
                        let _pin = settings::pin_channel(&id);
                        director_pass(&handle);
                    });
                });
                std::thread::sleep(std::time::Duration::from_secs(180));
            });
            // Stories "Auto make & publish": one runner per channel that has it on, sharing the queue.
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(45));
                if remote::client_mode() {
                    continue; // a remote screen: the PC runs the automations
                }
                each_channel(|c| {
                    let s = Settings::load();
                    if !(s.story.enabled && s.story.autorun) || !youtube::is_connected() || youtube::now_secs() < blocked_until() || AUTORUNNING.lock().unwrap().contains(&c.id) {
                        return;
                    }
                    AUTORUNNING.lock().unwrap().push(c.id.clone());
                    let (handle, id) = (handle.clone(), c.id.clone());
                    std::thread::spawn(move || {
                        let _pin = settings::pin_channel(&id);
                        story_autorun(&handle);
                        AUTORUNNING.lock().unwrap().retain(|x| *x != id);
                        let _ = handle.emit("story-changed", ());
                    });
                });
            });
            // One-time: the old single-channel setup becomes the first linked channel (needs network; retried next start if offline).
            if let Err(e) = youtube::migrate_legacy() {
                eprintln!("channel migration skipped: {e:#}");
            }
            let _ = Settings::load(); // selects the active channel for everything below
            ledger::seed_published(&pipeline::list_jobs());
            // A job still "generating" at startup was interrupted by a crash or close.
            for job in pipeline::list_jobs().iter().filter(|j| j["status"] == "generating" || j["status"] == "queued") {
                let id = job["id"].as_str().unwrap_or_default();
                if let Ok(mut st) = pipeline::load_state(id) {
                    st.status = "failed".into();
                    st.error = "interrupted; press Retry".into();
                    let _ = pipeline::save_state(id, &st);
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings, save_settings, app_info, open_link, yt_channel, yt_connect, yt_disconnect, suggest_niches, research,
            generate, retry_job, list_jobs, save_job_meta, delete_job, delete_unfinished, open_job_folder, upload, autopilot, fetch_comments,
            brand_convert::brand_concepts, brand_convert::brand_backup, brand_convert::brand_review, brand_convert::brand_apply, brand_convert::brand_rollback,
            reply_comment, skip_comment, find_clips, channel_clips, twitch_clips, make_clips, vod_analyze, vod_make, vod_report, vod_preview, vod_trim, vod_drafts_get, vod_draft_set, vod_draft_frames, vod_rescore, vod_draft_analysis, vod_drafts_export, vod_queue_list, vod_queue_add, vod_queue_start, vod_queue_cancel, vod_queue_remove, vod_make_many, rebrand, brand_art, apply_brand, cancel_task, usage_summary, list_models, channel_ideas, analytics, preview_voice, kokoro_voices, piper_voices, gpu_status, setup_gpu_voice, trends_now, trend_picks, watch_video, studio_insights, auto_status, auto_run_now, autopilot_status, autopilot_set, autopilot_channel, flow_plan, flow_add, flow_list, flow_chunk, flow_make, smart_picks, dismiss_pick, check_growth, monetization, published_status, list_channels, sync_channels, switch_channel, pending_kit, niche_finder, launch_channel, quick_batch, flux_status, setup_flux, check_update, upload_status, stop_job, reupload, write_package, upload_timers, factory_status, factory_limits, factory_balance, flow_approve, downloads_scan, downloads_read, news_list, news_check, news_seen, news_dismiss, news_make, mission_get, mission_set, notify, vod_chat_offset,
            story_status, story_prefs, setup_story_tools, story_research, story_new, story_make, story_delete, story_extend,
            formula_get, formula_analyse, formula_make, formula_auto, forecast, live_stats, queue_state, queue_remove, channels_overview,
            director_status, director_brief, director_discover, director_add, director_competitor, director_ask, director_set, set_auto_publish, director_make,
            brain_status, brain_set, brain_think, brain_on, voice_overview, voice_suggest, voice_apply, remote_status, remote_enable, remote_reply, remote_client, remote_login, remote_probe, remote_models, remote_download,
            remote_fallback, remote_forward, remote_keep_formula, remote_writer, remote_pc_session, remote_upload_queue, engines_here,
            faceless::faceless_list, faceless::faceless_get, faceless::faceless_start, faceless::faceless_source_add, faceless::faceless_source_remove,
            faceless::faceless_watch, faceless::faceless_set, faceless::faceless_reference_add, faceless::faceless_reference_remove, faceless::faceless_style,
            faceless::faceless_rank, faceless::faceless_drafts, faceless::faceless_brand_report, faceless::faceless_apply, faceless::faceless_cancel,
            faceless::faceless_pilot_start, faceless::faceless_approve, faceless::faceless_mode, faceless::faceless_pause, faceless::faceless_evaluate
        ])
        .build(tauri::generate_context!())
        .expect("error while starting AIYT Studio")
        // The story picture engine is a separate process: never leave it holding the GPU after the app closes.
        .run(|_, event| {
            if let tauri::RunEvent::Exit = event {
                tools::comfy_stop();
            }
        });
}
