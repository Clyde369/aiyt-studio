//! Google Flow shorts: the app writes a script and one Flow prompt per clip for the channel, you make the clips in Flow
//! (your Google AI plan has no API an app may use) and add them here; the app checks, captions, renders and posts them.
//! A Flow short is a normal job (status "flow" until its clips are in) whose script.json carries "flow".

use crate::director::{has_blocker, preflight};
use crate::llm::{self, command, run};
use crate::settings::Settings;
use crate::{director, formula, media, pipeline, story, tools};
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::Path;

/// One Flow clip is 8 seconds: about 20 spoken words fit.
const CLIP_SECS: u32 = 8;
const CLIP_WORDS: usize = 20;
const MAX_CLIPS: usize = 8;
const MAX_CLIP_BYTES: u64 = 400 << 20;
/// Below this share of the script heard in the finished video, it is not posted by itself.
const HEARD_OK: f64 = 0.7;

/// Held while a piece of a clip is checked and written, and while a short is handed over to be made: a clip can never
/// change under a build, and two senders can never mix their pieces.
static CLIPS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn clips_lock() -> std::sync::MutexGuard<'static, ()> {
    CLIPS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Called once a short is marked as being made: waits for a piece being written right now; later ones are refused.
pub fn settle() {
    drop(clips_lock());
}

fn words(t: &str) -> usize {
    t.split_whitespace().count()
}

/// The narration cut into lines that each fit one clip: whole sentences where possible, else at commas, else by words.
/// Joined back together they are exactly the narration's words, in order.
fn split_lines(narration: &str) -> Vec<String> {
    let pieces = |text: &str, ends: &[char]| -> Vec<String> {
        let mut out: Vec<String> = vec![String::new()];
        for w in text.split_whitespace() {
            let cur = out.last_mut().unwrap();
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(w);
            if w.trim_end_matches(['"', '\'', '\u{201D}', '\u{2019}', ')']).ends_with(ends) {
                out.push(String::new());
            }
        }
        out.retain(|x| !x.is_empty());
        out
    };
    // (starts a sentence too long for one clip: it gets a clip of its own start, text)
    let mut small: Vec<(bool, String)> = vec![];
    for sentence in pieces(narration, &['.', '!', '?']) {
        if words(&sentence) <= CLIP_WORDS {
            small.push((false, sentence));
            continue;
        }
        let at = small.len();
        for part in pieces(&sentence, &[',', ';', ':']) {
            let w: Vec<&str> = part.split_whitespace().collect();
            small.extend(w.chunks(CLIP_WORDS).map(|c| (false, c.join(" "))));
        }
        small[at].0 = true;
    }
    let mut lines: Vec<String> = vec![];
    for (fresh, piece) in small {
        match lines.last_mut() {
            Some(l) if !fresh && words(l) + words(&piece) <= CLIP_WORDS => {
                l.push(' ');
                l.push_str(&piece);
            }
            _ => lines.push(piece),
        }
    }
    lines
}

/// The text to paste into Flow for one clip.
fn flow_prompt(look: &str, voice: &str, shot: &str, line: &str) -> String {
    format!(
        "Vertical 9:16 video, {CLIP_SECS} seconds.\nLook (the same in every clip): {}\nShot: {}\nOff-screen narrator ({}) says exactly, once: \"{}\" Nobody on screen speaks.\n\
         Sound: the narrator's voice clear and in front, light natural ambience, no music.\nNo on-screen text, captions, subtitles, logos or watermarks. No real people or brands.",
        look.trim(), shot.trim(), voice.trim().trim_end_matches('.'), line.replace('"', "'")
    )
}

/// Writes the script (with the channel's niche, tone and winning formula), runs the pre-flight on it, then one Flow
/// prompt per clip. Returns the new job's id; on any failure the half-made job is removed.
pub fn plan(s: &Settings, topic: &str, clips: u32, log: &dyn Fn(&str)) -> Result<String> {
    let id = pipeline::create_job(topic, &[])?;
    let done = write_plan(s, &id, topic, clips, log);
    if done.is_err() {
        let _ = fs::remove_dir_all(pipeline::job_dir(&id)?); // just created above: nothing of the user's is in it
    }
    done.map(|_| id)
}

fn blocked(script: &Value) -> Result<()> {
    if has_blocker(script) {
        let why: Vec<&str> = script["issues"].as_array().into_iter().flatten().filter(|i| i["severity"] == "blocker").filter_map(|i| i["reason"].as_str()).collect();
        bail!("pre-flight blocker: {}. Try another topic", why.join("; "));
    }
    Ok(())
}

fn write_plan(s: &Settings, id: &str, topic: &str, clips: u32, log: &dyn Fn(&str)) -> Result<()> {
    log("Flow: writing the script for this channel…");
    // 7 spoken seconds per 8-second clip leaves room to breathe.
    let mut script = pipeline::write_script(s, topic, &[], &formula::channel_text(), clips.clamp(2, 6) * 7)?;
    log("Flow: pre-flight check…");
    preflight(s, &mut script, log);
    blocked(&script)?;
    let clips = clips.clamp(2, 6) as usize;
    if split_lines(script["narration"].as_str().unwrap_or("")).len() > clips {
        // The pre-flight may lengthen a script; every extra clip costs Flow credits, so it is cut back and checked again.
        log(&format!("Flow: shortening the script to {clips} clips…"));
        let v = llm::generate_json(s, "script", &format!(
            "Shorten this YouTube Short narration (data) to EXACTLY {clips} spoken lines of 8 to {} words each, whole sentences, keeping its hook, its point and its ending. \
             Add no new facts or claims.\nNarration: {}\nReturn ONLY JSON: {{\"lines\": [{clips} strings], \"cta_line\": the exact subscribe/follow sentence if one is in there, else \"\"}}",
            CLIP_WORDS - 2, script["narration"]
        ))?;
        let short: Vec<&str> = v["lines"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::trim).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
        if !short.is_empty() && short.len() <= clips {
            script["narration"] = short.join(" ").into();
            script["cta_line"] = v["cta_line"].as_str().unwrap_or("").into();
            script["preflight"] = Value::Null;
            let cta = script["cta_line"].clone();
            preflight(s, &mut script, log);
            blocked(&script)?;
            if split_lines(script["narration"].as_str().unwrap_or("")).len() > clips {
                // Lengthened again: the shortened text stands if the rules pass it, with a note to read it first.
                (script["narration"], script["cta_line"]) = (short.join(" ").into(), cta);
                if director::rules_block(s, &script) {
                    bail!("the script could not be shortened to {clips} clips safely; choose a longer length or another topic");
                }
                if let Some(a) = script["issues"].as_array_mut() {
                    a.push(json!({"code": "flow_short", "severity": "warning", "reason": "Shortened to fit your clips after the AI check", "fix": "Read the lines before you make the clips"}));
                }
            }
        }
    }
    let lines = split_lines(script["narration"].as_str().unwrap_or(""));
    if lines.is_empty() || lines.len() > MAX_CLIPS {
        bail!("the script needs {} clips (1 to {MAX_CLIPS} fit); try again or ask for a shorter one", lines.len());
    }
    log("Flow: writing the prompts…");
    let v = llm::generate_json(s, "script", &format!(
        "You write prompts for Google Flow (AI video with sound). A vertical YouTube Short is made of {} clips of {CLIP_SECS} seconds; the same off-screen narrator speaks one line in each; the people on screen never speak.\n\
         Channel: {}\nTitle (data): {}\nLines in order (data): {}\n\
         Make it feel made for this channel, with a striking first shot that earns the scroll-stop and a different picture in every clip. \
         Describe recurring people, places and colours in \"look\" so they stay identical. Fictional people only; no real people, brands, logos, copyrighted characters, gore or on-screen text.\n\
         Return ONLY JSON: {{\"look\": visual style, palette, lighting and any recurring character in 1-3 sentences, \
         \"voice\": the narrator in under 12 words (age, accent, tone), \"shots\": [exactly {} strings: subject, action, setting, camera move; pictures only, never any spoken words or the line itself]}}",
        lines.len(), s.channel_about.trim(), script["title"], json!(lines), lines.len()
    ))?;
    let text = |k: &str, or: &str| v[k].as_str().map(str::trim).filter(|x| !x.is_empty()).unwrap_or(or).to_string();
    let (look, voice) = (text("look", "cinematic, realistic, high contrast"), text("voice", "a warm, natural storyteller"));
    let shots: Vec<&str> = v["shots"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    if shots.len() != lines.len() || shots.iter().any(|x| x.trim().is_empty()) {
        bail!("the AI returned {} shots for {} clips; try again", shots.len(), lines.len());
    }
    let scenes: Vec<Value> = lines.iter().zip(&shots).map(|(l, shot)| json!({"line": l, "prompt": flow_prompt(&look, &voice, shot, l)})).collect();
    script["flow"] = json!({"scenes": scenes, "look": look, "voice": voice, "sound": "flow"});
    fs::write(pipeline::job_dir(id)?.join("script.json"), serde_json::to_string_pretty(&script)?)?;
    let mut st = pipeline::load_state(id)?;
    st.status = "flow".into();
    pipeline::save_state(id, &st)?;
    log(&format!("✔ Flow: {} prompts ready for “{}”", lines.len(), script["title"].as_str().unwrap_or("")));
    Ok(())
}

fn script_of(id: &str) -> Result<Value> {
    Ok(serde_json::from_str(&fs::read_to_string(pipeline::job_dir(id)?.join("script.json"))?)?)
}

/// A Flow short that is not on YouTube and not being made right now.
fn open_job(id: &str) -> Result<Value> {
    let (st, script) = (pipeline::load_state(id)?, script_of(id)?);
    if !script["flow"].is_object() {
        bail!("not a Flow short");
    }
    if !st.video_id.is_empty() || st.pending_upload || !["flow", "failed", "draft"].contains(&st.status.as_str()) {
        bail!("this short is being made or already posted");
    }
    Ok(script)
}

/// For the Flow page: this channel's Flow shorts that still need clips or failed.
pub fn list() -> Vec<Value> {
    pipeline::list_jobs()
        .into_iter()
        .filter(|j| ["flow", "failed", "generating", "queued"].contains(&j["status"].as_str().unwrap_or("")) && j["video_id"] == "")
        .filter_map(|j| {
            let id = j["id"].as_str()?;
            let script = script_of(id).ok().filter(|x| x["flow"].is_object())?;
            let dir = pipeline::job_dir(id).ok()?;
            let have = (1..=MAX_CLIPS).take_while(|n| dir.join(format!("clip_{n}.mp4")).exists()).count();
            Some(json!({"id": id, "title": j["title"], "status": j["status"], "error": j["error"], "stage": j["stage"], "scenes": script["flow"]["scenes"], "issues": script["issues"], "have": have, "narration": script["narration"]}))
        })
        .collect()
}

/// A real MP4/MOV or WebM file. FFmpeg goes by content, so a disguised playlist must never reach it.
fn is_video(head: &[u8]) -> bool {
    head.get(4..8) == Some(b"ftyp") || head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
}

/// Receives clip `n` in pieces (so it works from the Mac screen too). `offset` must continue where the last piece
/// ended; `last` puts the finished file in place, so a broken upload is never used.
pub fn chunk(id: &str, n: usize, offset: u64, data: &str, last: bool) -> Result<u64> {
    if !(1..=MAX_CLIPS).contains(&n) {
        bail!("up to {MAX_CLIPS} clips");
    }
    let bytes = B64.decode(data).context("the clip arrived damaged; add it again")?;
    let _lock = clips_lock();
    open_job(id)?;
    let dir = pipeline::job_dir(id)?;
    receive(&dir.join(format!("clip_{n}.part")), &dir.join(format!("clip_{n}.mp4")), offset, &bytes, last)
}

fn receive(part: &Path, done: &Path, offset: u64, bytes: &[u8], last: bool) -> Result<u64> {
    if offset == 0 {
        if !is_video(bytes) {
            bail!("that is not an MP4, MOV or WebM video");
        }
        let _ = fs::remove_file(part);
    }
    let have = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    if have != offset {
        bail!("the clip arrived out of order; add it again");
    }
    if have + bytes.len() as u64 > MAX_CLIP_BYTES {
        let _ = fs::remove_file(part);
        bail!("that clip is too big (over 400 MB)");
    }
    fs::OpenOptions::new().create(true).append(true).open(part)?.write_all(bytes)?;
    if last {
        fs::rename(part, done)?;
    }
    Ok(have + bytes.len() as u64)
}

/// The clips are in: remember how many and whose voice to use, and clear what an earlier try made from other clips.
pub fn ready(id: &str, clips: usize, sound: &str) -> Result<()> {
    let _lock = clips_lock();
    let mut script = open_job(id)?;
    let dir = pipeline::job_dir(id)?;
    if !(1..=MAX_CLIPS).contains(&clips) || (1..=clips).any(|n| !dir.join(format!("clip_{n}.mp4")).exists()) {
        bail!("add the Flow clips first");
    }
    if !["flow", "voice"].contains(&sound) {
        bail!("unknown sound choice");
    }
    for n in clips + 1..=MAX_CLIPS {
        let _ = fs::remove_file(dir.join(format!("clip_{n}.mp4")));
    }
    for f in ["cut.mp4", "cut.srt", "short.mp4"] {
        let _ = fs::remove_file(dir.join(f));
    }
    script["flow"]["sound"] = sound.into();
    script["flow"]["heard"] = Value::Null;
    fs::write(dir.join("script.json"), serde_json::to_string_pretty(&script)?)?;
    let mut st = pipeline::load_state(id)?;
    st.status = "generating".into(); // from here no clip can change until the short is made
    pipeline::save_state(id, &st)
}

/// True for a Flow short that keeps the Flow clips' own voice (the others use the app's voice over the clips).
pub fn own_sound(dir: &Path) -> bool {
    fs::read_to_string(dir.join("script.json")).ok().and_then(|x| serde_json::from_str::<Value>(&x).ok()).is_some_and(|v| v["flow"]["sound"] == "flow")
}

/// Whether enough of the script was heard in the finished video to post it without you looking first.
pub fn heard_ok(id: &str) -> bool {
    script_of(id).is_ok_and(|v| v["flow"]["sound"] == "voice" || v["flow"]["heard"].as_f64().is_some_and(|h| h >= HEARD_OK))
}

fn has_audio(dir: &Path, file: &str) -> Result<bool> {
    let out = run(command("ffprobe").current_dir(dir).args(["-v", "error", "-select_streams", "a", "-show_entries", "stream=index", "-of", "csv=p=0", file]), "ffprobe")?;
    Ok(!String::from_utf8_lossy(&out).trim().is_empty())
}

/// Builds a Flow short with the clips' own voice: joins the clips, checks by ear that they speak the script, then
/// captions, renders and makes the thumbnail.
pub fn build(s: &Settings, id: &str, log: &dyn Fn(&str)) -> Result<()> {
    let dir = pipeline::job_dir(id)?;
    let mut script = script_of(id)?;
    let n = (1..=MAX_CLIPS).take_while(|n| dir.join(format!("clip_{n}.mp4")).exists()).count();
    if n == 0 {
        bail!("add the Flow clips on the Flow page first");
    }
    pipeline::stage(id, 1, 5, "Checking the Flow clips…", log);
    let mut total = 0.0;
    for k in 1..=n {
        let file = format!("clip_{k}.mp4");
        total += media::duration(&dir.join(&file)).with_context(|| format!("clip {k} could not be read"))?;
        if !has_audio(&dir, &file)? {
            bail!("clip {k} has no sound: choose “The app's voice” instead");
        }
    }
    if total > 178.0 {
        bail!("the clips are {total:.0} seconds together; a Short can be up to 3 minutes");
    }
    pipeline::stage(id, 2, 5, "Joining the Flow clips…", log);
    media::join_clips(s, &dir, n)?;
    let dur = media::duration(&dir.join("cut.mp4"))?;
    pipeline::stage(id, 3, 5, "Listening to the clips…", log);
    let _ = fs::remove_file(dir.join("cut.srt"));
    let speech = match tools::transcribe(&dir, "cut.mp4", "cut.srt", &s.caption_language, log) {
        Ok(x) => x,
        Err(e) => {
            log(&format!("  subtitles skipped: {e:#}"));
            vec![]
        }
    };
    let heard = speech.iter().map(|x| x.2.as_str()).collect::<Vec<_>>().join(" ");
    let share = story::similar(script["narration"].as_str().unwrap_or(""), &heard);
    script["flow"]["heard"] = json!(share);
    let mut issues: Vec<Value> = script["issues"].as_array().cloned().unwrap_or_default();
    issues.retain(|i| i["code"] != "flow_voice");
    if share < HEARD_OK {
        issues.push(json!({"code": "flow_voice", "severity": "warning", "reason": format!("Only about {:.0}% of the script was heard in the clips. Watch it before you post it.", share * 100.0), "fix": "Make the clip again in Flow, or use the app's voice"}));
    }
    script["issues"] = json!(issues);
    fs::write(dir.join("script.json"), serde_json::to_string_pretty(&script)?)?;
    let hook = script["hook"].as_str().unwrap_or("");
    fs::write(dir.join("captions.ass"), media::clip_ass(s, hook, "", 0.0, &speech, dur))?;
    pipeline::stage(id, 4, 5, &format!("Rendering {dur:.0}s video…"), log);
    let _ = fs::remove_file(dir.join("voice.wav")); // an earlier try with the app's voice
    media::render_clip(s, &dir, 0.0, dur)?;
    pipeline::stage(id, 5, 5, "Making thumbnail…", log);
    media::thumbnail(&dir, script["thumbnail_text"].as_str().unwrap_or(""))?;
    log("Flow short ready ✔");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_fit_a_clip_and_keep_every_word() {
        let text = "Stop. That screenshot proves nothing! Anyone can fake one in thirty seconds. \
            Open your own banking app, check the balance yourself, look at cleared funds and not pending ones, and never hand over the phone before you see it there. Would you?";
        let lines = split_lines(text);
        assert!(lines.iter().all(|l| words(l) <= CLIP_WORDS), "{lines:?}");
        assert_eq!(lines.join(" ").split_whitespace().collect::<Vec<_>>(), text.split_whitespace().collect::<Vec<_>>());
        assert!(lines[0].ends_with("thirty seconds."), "{lines:?}");
        assert!(split_lines(&"word ".repeat(45)).iter().all(|l| words(l) <= CLIP_WORDS));
        assert!(split_lines("  ").is_empty());
    }

    #[test]
    fn prompts_carry_the_line_and_the_rules() {
        let p = flow_prompt("neon rain", "a calm woman", "a phone on a table", "He said \"run\".");
        assert!(p.contains("says exactly, once: \"He said 'run'.\" Nobody on screen speaks") && p.contains("9:16") && p.contains("No on-screen text"));
    }

    #[test]
    fn clips_arrive_in_order_and_only_real_videos() {
        let dir = std::env::temp_dir().join(format!("aiyt-flow-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (part, done) = (dir.join("c.part"), dir.join("c.mp4"));
        assert!(receive(&part, &done, 0, b"#EXTM3U\nfile:///secret", true).is_err()); // a playlist posing as a video
        let head = b"\0\0\0\x18ftypmp42";
        assert_eq!(receive(&part, &done, 0, head, false).unwrap(), 12);
        assert!(receive(&part, &done, 5, b"late", true).is_err() && !done.exists());
        assert_eq!(receive(&part, &done, 12, b"rest", true).unwrap(), 16);
        assert!(done.exists() && !part.exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}

/// The whole thing on real media and the real AI, in a throwaway folder (never the user's): set AIYT_FLOW_TEST to a
/// folder with cfg/ (a copy of the settings), out/.aiyt-tools/ggml-base.bin and say.wav, then
/// `cargo test flow_live -- --ignored --nocapture`.
#[cfg(test)]
#[test]
#[ignore]
fn flow_live() {
    let root = std::path::PathBuf::from(std::env::var("AIYT_FLOW_TEST").unwrap());
    let _ = crate::settings::CONFIG_DIR.set(root.join("cfg"));
    let _ = crate::settings::OUT_DIR.set(root.join("out"));
    let log = |m: &str| println!("{m}");
    let s = Settings::load();
    let id = plan(&s, "The fake proof of payment trick", 3, &log).unwrap();
    let script = script_of(&id).unwrap();
    for c in script["flow"]["scenes"].as_array().unwrap() {
        println!("LINE {}\nPROMPT {}\n", c["line"], c["prompt"].as_str().unwrap());
    }
    println!("CLIPS {} ISSUES {}", script["flow"]["scenes"].as_array().unwrap().len(), script["issues"]);
    assert!(script["flow"]["scenes"].as_array().unwrap().len() <= 3);
    assert_eq!(pipeline::load_state(&id).unwrap().status, "flow");
    // Two clips as Flow would give them: one 720p vertical, one landscape with another frame rate, both with a voice.
    let dir = pipeline::job_dir(&id).unwrap();
    let say = root.join("say.wav").to_string_lossy().to_string();
    for (n, size, rate, from) in [(1, "720x1280", "24", "0"), (2, "1280x720", "30", "8")] {
        media::ffmpeg(&dir, &["-f", "lavfi", "-i", &format!("testsrc2=size={size}:rate={rate}:duration=8"), "-ss", from, "-t", "8", "-i", &say, "-shortest", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", &format!("src_{n}.mp4")]).unwrap();
        let bytes = fs::read(dir.join(format!("src_{n}.mp4"))).unwrap();
        for (k, piece) in bytes.chunks(1 << 20).enumerate() {
            chunk(&id, n, (k << 20) as u64, &B64.encode(piece), (k + 1) << 20 >= bytes.len()).unwrap();
        }
    }
    assert!(ready(&id, 3, "flow").is_err()); // clip 3 is missing
    ready(&id, 2, "flow").unwrap();
    assert!(chunk(&id, 1, 0, &B64.encode(b"\0\0\0\x18ftypmp42"), true).is_err()); // being made: no clip may change
    pipeline::build_job(&s, &id, &log).unwrap();
    let made = script_of(&id).unwrap();
    println!("HEARD {} OK {} ISSUES {}", made["flow"]["heard"], heard_ok(&id), made["issues"]);
    println!("SECONDS {}", media::duration(&dir.join("short.mp4")).unwrap());
    assert!(!heard_ok(&id) && dir.join("thumbnail.jpg").exists()); // these clips say something else: never posted by itself
    // The same short again, with clips that do speak the script.
    let mut script = made;
    script["narration"] = fs::read_to_string(root.join("say.txt")).unwrap().into();
    fs::write(dir.join("script.json"), script.to_string()).unwrap();
    ready(&id, 2, "flow").unwrap();
    pipeline::build_job(&s, &id, &log).unwrap();
    println!("HEARD {} OK {}", script_of(&id).unwrap()["flow"]["heard"], heard_ok(&id));
    assert!(heard_ok(&id));
    // And with the app's voice.
    ready(&id, 2, "voice").unwrap();
    pipeline::build_job(&Settings { voice: "local".into(), ..s.clone() }, &id, &log).unwrap();
    assert!(heard_ok(&id) && dir.join("voice.wav").exists() && dir.join("short.mp4").exists());
    // Back to the clips' own voice: nothing of the app's voice may stay.
    ready(&id, 2, "flow").unwrap();
    pipeline::build_job(&s, &id, &log).unwrap();
    assert!(!dir.join("voice.wav").exists() && heard_ok(&id));
}
