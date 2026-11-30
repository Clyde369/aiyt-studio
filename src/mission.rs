//! The goal every AI in the app works to (monetize and grow, without spam) and what each channel is. Both can be edited
//! on the News page; `preface` puts them in front of every writing, research and clip prompt (see `llm::generate`).

use crate::settings::{self, write_atomic};
use anyhow::Result;
use serde_json::{json, Value};

const MAX: usize = 4000;

pub const GOAL: &str = "MISSION: reach YouTube monetization legitimately and as fast as is sustainable, grow a loyal audience and earn well from it. \
A profitable media business, not a content spammer: never trade originality, accuracy or monetization eligibility for volume.\n\
WHAT COUNTS, in order: people choosing to watch instead of swiping; retention; average view duration and percentage; rewatches; shares and engagement; \
subscribers gained; returning viewers; qualified views; long-term watch time and revenue.\n\
SHAPE: 0-1 s hook, 1-3 s curiosity, a meaningful middle, a satisfying payoff. No intros, logos or filler. About 8 s for spectacles, 16-32 s for \
education and finance, 30-60 s or more only when the value holds. Loop only when it makes the video better.\n\
VOICE AND TEXT: speech starts at once, natural, short powerful sentences. Titles and covers promise only what the video delivers.\n\
NEVER: invented facts, measurements, statistics, trends or algorithm rules (mark anything unverified as a hypothesis); guaranteed results or returns; \
misleading titles; fake testimonials; made-up footage shown as a real event; reuploads or other people's work; near-identical mass-made videos; \
keyword stuffing; any promise that a video will go viral. Say what is fiction, hypothetical or AI-made.\n\
METHOD: about 60% proven formulas, 30% variations, 10% experiments, changing one thing at a time.";

/// (part of the channel's name, what the channel is)
const CHANNELS: [(&str, &str); 6] = [
    ("cash creator", "Money, financial education, wealth, economics and financial psychology for an English-speaking international audience. Premium, cinematic, intelligent storytelling with a natural, authoritative male narrator. Surprising financial facts, mathematical thought experiments, misconceptions, relatable money mistakes. Avoid generic motivational quotes, fake wealth promises, misinformation and repetitive luxury footage."),
    ("dreadbyte", "Original fictional horror: psychological, analog, found-footage and cosmic. Immersive, unpredictable, atmospheric; silence, whispers or narration. Recurring monsters and fictional archives. Avoid graphic gore, real-world claims presented as true and repetitive jump scares."),
    ("calming calls", "Relaxation, ASMR, satisfying visuals, ambient and natural sound. Audio quality comes first; normally no voice. Original soundscapes, satisfying mechanical processes, unusual natural places, seamless. Avoid low-effort loops and near-identical videos."),
    ("lift-off", "Astronomy, space exploration, discoveries and hypothetical cosmic scenarios. Cinematic space documentaries with deep, captivating narration. Verified facts and terrifying cosmic phenomena; always separate fact from speculation and hypothetical visuals."),
    ("wattwise", "DIY engineering: engineering, mechanics, technology, manufacturing and practical science. Engaging educational demonstrations with clear, intelligent narration: how machines work, mechanical principles, innovative designs. Never present AI-made mechanical behaviour or invented measurements as real."),
    ("scam check", "How scams work and how to spot and avoid them, for South Africans. Clear, calm, practical. Only well-known scam patterns and official advice; never accuse a real person or business."),
];

fn load() -> Value {
    std::fs::read_to_string(settings::config_dir().join("mission.json")).ok().and_then(|x| serde_json::from_str(&x).ok()).unwrap_or_else(|| json!({}))
}

fn own(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|x| !x.is_empty())
}

fn built_in(title: &str) -> &'static str {
    let t = title.to_lowercase().replace("lift off", "lift-off");
    CHANNELS.iter().find(|c| t.contains(c.0)).map_or("", |c| c.1)
}

/// The goal and the active channel's identity, as edited or built in.
pub fn get() -> Value {
    let (m, id) = (load(), settings::active_channel());
    let title = crate::director::channel_title();
    json!({"goal": own(&m["goal"]).unwrap_or(GOAL), "title": title, "channel": own(&m["channels"][&id]).unwrap_or(built_in(&title))})
}

/// Saves the edited texts; one that is empty or unchanged stays the built-in one.
pub fn set(goal: &str, channel: &str) -> Result<()> {
    let mut m = load();
    let edited = |x: &str, built: &str| {
        let x: String = x.replace("\r\n", "\n").trim().chars().take(MAX).collect();
        if x == built { String::new() } else { x }
    };
    m["goal"] = edited(goal, GOAL).into();
    m["channels"][settings::active_channel()] = edited(channel, built_in(&crate::director::channel_title())).into();
    write_atomic(&settings::config_dir().join("mission.json"), &serde_json::to_string_pretty(&m)?)
}

/// Goes before every prompt that decides what gets made or how. Replies to viewers do not need it.
pub fn preface(task: &str) -> String {
    if task == "replies" {
        return String::new();
    }
    let m = get();
    let channel = own(&m["channel"]).map(|c| format!("CHANNEL IDENTITY ({}): {c}\n", m["title"].as_str().unwrap_or(""))).unwrap_or_default();
    format!("STANDING GOAL (the task below decides the output format):\n{}\n{channel}\nTASK:\n", m["goal"].as_str().unwrap_or(GOAL))
}

#[cfg(test)]
#[test]
fn every_channel_has_its_identity() {
    for t in ["Lift-Off", "Lift Off", "WattWise Home", "Cash Creator", "DreadByte", "Calming Calls", "Scam Check SA"] {
        assert!(!built_in(t).is_empty(), "{t}");
    }
    assert_eq!(built_in("Someone else"), "");
}
