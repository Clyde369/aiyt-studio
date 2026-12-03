//! Which voice each channel speaks with, and which one fits it best: a built-in suggestion from the channel's identity,
//! replaced by the AI's own pick once it has looked (asked once per channel and kept in voice_tip.json).

use crate::settings::{channel_dir, write_atomic, Settings};
use crate::{llm, tools};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::fs;

/// (part of the channel's name, Kokoro voice, why)
const BUILT_IN: [(&str, &str, &str); 6] = [
    ("cash creator", "bm_george", "a steady, authoritative male narrator, as the channel brief asks"),
    ("dreadbyte", "bm_daniel", "a calm, low British male: slow and unsettling for horror"),
    ("calming calls", "af_nicole", "the softest, breathiest voice, for the few shorts that need speech"),
    ("lift-off", "am_onyx", "a deep male voice for documentary-style space stories"),
    ("wattwise", "am_michael", "a friendly, clear male for explaining how machines work"),
    ("scam check", "bf_emma", "a clear, calm British female: easy to trust for warnings"),
];

/// The voice this channel's shorts are made with: (engine, voice).
pub fn current(s: &Settings) -> (String, String) {
    let id = match s.voice.as_str() {
        "kokoro" => s.kokoro_voice.clone(),
        "piper" => s.piper_voice.clone(),
        "gemini" => s.gemini_voice.clone(),
        _ => String::new(),
    };
    (s.voice.clone(), id)
}

fn valid(engine: &str, voice: &str) -> bool {
    match engine {
        "kokoro" => tools::KOKORO_VOICES.contains(&voice),
        "piper" => tools::PIPER_VOICES.contains(&voice),
        _ => false,
    }
}

fn built_in(title: &str) -> Option<Value> {
    let t = title.to_lowercase().replace("lift off", "lift-off");
    BUILT_IN.iter().find(|b| t.contains(b.0)).map(|b| json!({"engine": "kokoro", "voice": b.1, "why": b.2, "by": "built-in"}))
}

/// The suggestion for the pinned channel: the AI's when it has one, else the built-in one (or null).
pub fn tip(title: &str) -> Value {
    fs::read_to_string(channel_dir().join("voice_tip.json")).ok().and_then(|x| serde_json::from_str::<Value>(&x).ok())
        .filter(|v| valid(v["engine"].as_str().unwrap_or(""), v["voice"].as_str().unwrap_or("")))
        .or_else(|| built_in(title))
        .unwrap_or(Value::Null)
}

pub fn has_ai_tip() -> bool {
    channel_dir().join("voice_tip.json").exists()
}

/// Asks the AI which local voice fits the pinned channel, and keeps its answer.
pub fn ask(s: &Settings, title: &str) -> Result<Value> {
    let kinds = |v: &str| match &v[..2] { "af" => "US female", "am" => "US male", "bf" => "UK female", "bm" => "UK male", _ => "" };
    let kokoro: Vec<String> = tools::KOKORO_VOICES.iter().map(|v| format!("{v} ({})", kinds(v))).collect();
    let v = llm::generate_json(s, "research", &format!(
        "Pick the one voice that best fits this YouTube Shorts channel's narration, from the voices below. Think of its audience, tone and topics.\n\
         Channel: {title}\nAbout it: {}\nKokoro voices (natural, preferred): {}\nPiper voices (lighter, more robotic): {}\n\
         Return ONLY JSON: {{\"engine\": \"kokoro\" or \"piper\", \"voice\": the exact id, \"why\": one short sentence a viewer would understand}}",
        s.channel_about.trim(), kokoro.join(", "), tools::PIPER_VOICES.join(", ")
    ))?;
    let (engine, voice) = (v["engine"].as_str().unwrap_or(""), v["voice"].as_str().unwrap_or(""));
    if !valid(engine, voice) {
        bail!("the AI picked a voice that does not exist ({engine} {voice})");
    }
    let why: String = v["why"].as_str().unwrap_or("").chars().take(200).collect();
    let tip = json!({"engine": engine, "voice": voice, "why": why, "by": "ai", "at": crate::youtube::now_secs()});
    write_atomic(&channel_dir().join("voice_tip.json"), &tip.to_string())?;
    Ok(tip)
}

/// Makes this the pinned channel's voice for every short from now on (and its story narrator, for Kokoro).
pub fn apply(engine: &str, voice: &str) -> Result<()> {
    if !valid(engine, voice) {
        bail!("unknown voice");
    }
    let mut s = Settings::load();
    s.voice = engine.into();
    if engine == "kokoro" {
        s.kokoro_voice = voice.into();
        s.story.narrator_voice = voice.into();
    } else {
        s.piper_voice = voice.into();
    }
    s.save()
}

#[cfg(test)]
#[test]
fn every_channel_gets_a_real_voice() {
    for t in ["Cash Creator", "DreadByte", "Calming Calls", "Lift-Off", "Lift Off", "WattWise Home", "Scam Check SA"] {
        let b = built_in(t).unwrap();
        assert!(valid(b["engine"].as_str().unwrap(), b["voice"].as_str().unwrap()), "{t}");
    }
    assert!(built_in("Ghostie.").is_none() && !valid("kokoro", "nobody") && !valid("gemini", "Puck") && valid("piper", "en_US-lessac-medium"));
    let s = Settings { voice: "piper".into(), piper_voice: "en_GB-alan-medium".into(), ..Default::default() };
    assert_eq!(current(&s), ("piper".into(), "en_GB-alan-medium".into()));
}
