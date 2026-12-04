//! Style References tray: what to borrow from examples (hook, pace, layout, caption density, payoff timing), measured
//! from your own copy of the media where you give one. References are never production sources.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Reference {
    pub id: String,
    pub url: String,
    pub notes: String,
    /// Your own copy of the reference, for local analysis only.
    pub media: String,
    /// pending | available | notes | unavailable
    pub status: String,
    pub reason: String,
    /// What the local analysis measured (cuts a minute, first cut, captions a minute).
    pub measured: Value,
    /// Title and channel, when YouTube could read them.
    pub meta: Value,
}

/// Timestamps of the scene changes in ffmpeg's showinfo output.
pub fn scene_times(stderr: &str) -> Vec<f64> {
    stderr.lines().filter(|l| l.contains("Parsed_showinfo")).filter_map(|l| l.split("pts_time:").nth(1)?.split_whitespace().next()?.parse().ok()).collect()
}

/// Cuts a minute, the first cut and (when the file has a subtitle track) caption lines a minute, from the media file.
pub fn measure(media: &Path) -> anyhow::Result<Value> {
    let dur = crate::media::duration(media)?;
    let (_, err) = crate::llm::run_full(crate::llm::command("ffmpeg").args(["-hide_banner", "-nostats", "-i"]).arg(media).args(["-an", "-vf", "select='gt(scene,0.3)',showinfo", "-f", "null", "-"]), "ffmpeg")?;
    let cuts = scene_times(&String::from_utf8_lossy(&err));
    let subs = crate::llm::run(crate::llm::command("ffprobe").args(["-v", "error", "-select_streams", "s:0", "-count_packets", "-show_entries", "stream=nb_read_packets", "-of", "csv=p=0"]).arg(media), "ffprobe")
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o).trim().parse::<f64>().ok());
    Ok(summary(dur, &cuts, subs))
}

pub fn summary(dur: f64, cuts: &[f64], caption_lines: Option<f64>) -> Value {
    let mins = (dur / 60.0).max(1.0 / 60.0);
    json!({"seconds": dur.round(), "cutsPerMin": (cuts.len() as f64 / mins * 10.0).round() / 10.0, "firstCut": cuts.first().map(|c| (c * 10.0).round() / 10.0),
        "captionsPerMin": caption_lines.map(|n| (n / mins * 10.0).round() / 10.0)})
}

/// Whether a reference can inform the style: measured media or readable metadata, notes alone, or nothing at all.
pub fn status(media_ok: bool, meta_ok: bool, notes: &str) -> (&'static str, String) {
    if media_ok || meta_ok {
        ("available", String::new())
    } else if !notes.trim().is_empty() {
        ("notes", "Only your notes: the video itself could not be read".into())
    } else {
        ("unavailable", "Unavailable: the link could not be read and there are no notes or media to go on".into())
    }
}

/// The house style used when no reference can inform it.
pub fn default_profile() -> Value {
    json!({"hook": "Show the payoff or the question in the first second", "pace": "A cut every 2-4 seconds", "layouts": ["crop"],
        "captionDensity": "Short captions, 3-5 words a line", "payoffTiming": "Payoff before 70% of the clip", "avoid": [], "basedOn": 0,
        "note": "No usable references: house defaults"})
}

/// The writer's prompt: transferable choices only, never scripts, voices, logos, graphics or footage.
pub fn prompt(refs: &[Reference], direction: &str) -> String {
    let list: Vec<Value> = refs.iter().filter(|r| r.status == "available" || r.status == "notes")
        .map(|r| json!({"url": r.url, "notes": r.notes, "measured": r.measured, "meta": r.meta})).collect();
    format!("You distill the editing style of short vertical videos into choices another faceless gameplay channel can reuse.\n\
Direction: {direction}\nReferences (metadata, the user's notes and locally measured numbers): {}\n\
Return JSON only: {{\"hook\": \"what happens in the first second\", \"pace\": \"cut rhythm\", \"layouts\": [\"crop|blur|split\"], \"captionDensity\": \"...\", \"payoffTiming\": \"...\", \"avoid\": [\"...\"]}}.\n\
Describe transferable choices only. Never copy exact scripts, voices, logos, graphics or footage.", serde_json::to_string(&list).unwrap_or_default())
}

/// Merges the writer's answer over the defaults, recording how many references informed it and which were unavailable.
pub fn profile(writer: Option<Value>, refs: &[Reference]) -> Value {
    let used = refs.iter().filter(|r| r.status == "available" || r.status == "notes").count();
    let mut p = default_profile();
    if let (Some(w), true) = (writer, used > 0) {
        for k in ["hook", "pace", "layouts", "captionDensity", "payoffTiming", "avoid"] {
            if !w[k].is_null() {
                p[k] = w[k].clone();
            }
        }
        p["note"] = format!("Distilled from {used} reference(s)").into();
    }
    p["basedOn"] = used.into();
    p["unavailable"] = refs.iter().filter(|r| r.status == "unavailable").map(|r| r.url.clone()).collect::<Vec<_>>().into();
    let cuts: Vec<f64> = refs.iter().filter_map(|r| r.measured["cutsPerMin"].as_f64()).collect();
    if !cuts.is_empty() {
        p["measuredCutsPerMin"] = (cuts.iter().sum::<f64>() / cuts.len() as f64).into();
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_references_are_marked_and_defaults_used() {
        assert_eq!(status(false, false, "").0, "unavailable");
        assert_eq!(status(false, false, "fast cuts, captions on top").0, "notes");
        assert_eq!(status(true, false, "").0, "available");
        let gone = Reference { url: "https://instagram.com/reel/x".into(), status: "unavailable".into(), ..Default::default() };
        // No reference at all, or only unavailable ones: house defaults, and the writer's guess is ignored.
        let p = profile(Some(json!({"hook": "made up"})), std::slice::from_ref(&gone));
        assert_eq!(p["basedOn"], 0);
        assert_eq!(p["hook"], default_profile()["hook"]);
        assert_eq!(p["unavailable"], json!(["https://instagram.com/reel/x"]));
        assert_eq!(profile(None, &[])["note"], "No usable references: house defaults");
        let ok = Reference { url: "u".into(), status: "available".into(), measured: summary(60.0, &[1.0, 3.0, 5.0], Some(30.0)), ..Default::default() };
        let p = profile(Some(json!({"hook": "question on screen at 0s"})), &[ok, gone]);
        assert_eq!((p["basedOn"].as_u64(), p["hook"].as_str()), (Some(1), Some("question on screen at 0s")));
        assert_eq!(p["measuredCutsPerMin"], 3.0);
    }

    #[test]
    fn scene_cuts_are_read_from_ffmpeg() {
        let err = "[Parsed_showinfo_1 @ 0x1] n:   0 pts:  12800 pts_time:0.5     duration\n[Parsed_showinfo_1 @ 0x1] n:   1 pts: 64000 pts_time:2.5 x\nframe=  10";
        assert_eq!(scene_times(err), vec![0.5, 2.5]);
        let m = summary(30.0, &[0.5, 2.5], None);
        assert_eq!((m["cutsPerMin"].as_f64(), m["firstCut"].as_f64(), m["captionsPerMin"].is_null()), (Some(4.0), Some(0.5), true));
    }
}
