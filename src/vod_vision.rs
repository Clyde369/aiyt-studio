//! Looking at frames around the shortlisted moments with Apple's Vision (built into macOS, run through JavaScript for
//! Automation, nothing to install): an image feature print per frame (how much the picture changed), faces (the
//! facecam box, and reactions), and the text on screen (HUD, captions, menus). Elsewhere the frames are only read by
//! the OS's own OCR and the rest is reported as a missing signal.

use crate::vod::OcrLine;
use anyhow::{bail, Result};
use base64::Engine;
use serde_json::Value;
use std::path::PathBuf;

/// One frame as Vision saw it. `print`: the feature print (empty when not computed); boxes are 0-1 from the top left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub file: String,
    pub print: Vec<f32>,
    pub faces: Vec<[f64; 4]>,
    pub lines: Vec<OcrLine>,
}

/// Feature print, face rectangles and text recognition on every image, one JSON object per line.
const VISION_JXA: &str = r#"ObjC.import('Foundation'); ObjC.import('Vision');
function run(argv) {
  var out = [];
  for (var i = 0; i < argv.length; i++) {
    var o = { file: argv[i], faces: [], lines: [], fp: '' };
    try {
      var h = $.VNImageRequestHandler.alloc.initWithURLOptions($.NSURL.fileURLWithPath(argv[i]), $({}));
      var fp = $.VNGenerateImageFeaturePrintRequest.alloc.init;
      var fr = $.VNDetectFaceRectanglesRequest.alloc.init;
      var tr = $.VNRecognizeTextRequest.alloc.init;
      tr.recognitionLevel = 0;
      tr.usesLanguageCorrection = false;
      if (h.performRequestsError($([fp, fr, tr]), null)) {
        if (fp.results.count > 0) { var f = fp.results.objectAtIndex(0); if (f.elementType == 1) o.fp = f.data.base64EncodedStringWithOptions(0).js; }
        for (var k = 0; k < fr.results.count; k++) { var b = fr.results.objectAtIndex(k).boundingBox; o.faces.push({ x: b.origin.x, y: 1 - b.origin.y - b.size.height, w: b.size.width, h: b.size.height }); }
        for (var k = 0; k < tr.results.count; k++) {
          var r = tr.results.objectAtIndex(k), c = r.topCandidates(1).objectAtIndex(0), l = { text: c.string.js, conf: c.confidence };
          try { var b = r.boundingBox; l.x = b.origin.x; l.y = 1 - b.origin.y - b.size.height; l.w = b.size.width; l.h = b.size.height; } catch (e) {}
          o.lines.push(l);
        }
      }
    } catch (e) {}
    out.push(JSON.stringify(o));
  }
  return out.join('\n');
}"#;

/// Vision's output -> one `Seen` per image. Lines that are not JSON are skipped.
pub fn parse(out: &str) -> Vec<Seen> {
    let mut res = vec![];
    for line in out.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
        let Some(file) = v["file"].as_str() else { continue };
        let f = |o: &Value, k: &str| o[k].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
        let faces = v["faces"].as_array().into_iter().flatten().map(|o| [f(o, "x"), f(o, "y"), f(o, "w"), f(o, "h")]).collect();
        let lines = v["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| {
                let text = l["text"].as_str()?.trim().to_string();
                (!text.is_empty()).then(|| OcrLine { text, conf: l["conf"].as_f64().unwrap_or(1.0), bbox: [f(l, "x"), f(l, "y"), f(l, "w"), f(l, "h")] })
            })
            .collect();
        res.push(Seen { file: file.to_string(), print: decode_print(v["fp"].as_str().unwrap_or("")), faces, lines });
    }
    res
}

/// One `Seen` back in Vision's own output format (cached per moment, so a re-score never looks again).
pub fn to_json(x: &Seen) -> String {
    let fp = base64::engine::general_purpose::STANDARD.encode(x.print.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>());
    let faces: Vec<Value> = x.faces.iter().map(|b| serde_json::json!({"x": b[0], "y": b[1], "w": b[2], "h": b[3]})).collect();
    let lines: Vec<Value> = x.lines.iter().map(|l| serde_json::json!({"text": l.text, "conf": l.conf, "x": l.bbox[0], "y": l.bbox[1], "w": l.bbox[2], "h": l.bbox[3]})).collect();
    serde_json::json!({"file": x.file, "faces": faces, "lines": lines, "fp": fp}).to_string()
}

/// A feature print as Vision stores it (little-endian 32-bit floats, base64) -> its values.
pub fn decode_print(b64: &str) -> Vec<f32> {
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else { return vec![] };
    bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

/// How different two frames look (Euclidean distance of their feature prints; about 0.2 for the same shot, 0.6+ for
/// a new one). None when either has no print.
pub fn distance(a: &[f32], b: &[f32]) -> Option<f64> {
    (!a.is_empty() && a.len() == b.len()).then(|| a.iter().zip(b).map(|(x, y)| ((x - y) as f64).powi(2)).sum::<f64>().sqrt())
}

/// Vision on these images (macOS only). Err elsewhere, or when it can't run: the caller falls back to plain OCR.
pub fn look(files: &[PathBuf]) -> Result<Vec<Seen>> {
    if files.is_empty() {
        return Ok(vec![]);
    }
    if !cfg!(target_os = "macos") {
        bail!("Apple Vision is only on macOS");
    }
    let mut all = vec![];
    // In batches, so one argument list never grows too long.
    for chunk in files.chunks(200) {
        crate::llm::check_cancel()?;
        let out = crate::llm::run(crate::llm::command("osascript").args(["-l", "JavaScript", "-e", VISION_JXA]).args(chunk), "macOS Vision")?;
        all.extend(parse(&String::from_utf8_lossy(&out)));
    }
    Ok(all)
}

// ---------- what the frames mean ----------

/// Controller or keyboard prompts a menu or phone screen shows ("SELECT X", "BACK O", "EXIT Esc").
const PROMPTS: [&str; 16] = ["select", "back", "exit", "confirm", "cancel", "close", "accept", "options", "reminders", "settings", "quit", "return", "navigate", "scroll", "zoom", "toggle"];

/// A menu, phone or pause screen rather than play: at least two short button prompts ("SELECT X" and "BACK O"), or
/// one prompt beside a word like "Gallery"/"Contacts"/"Inventory" that only a menu shows.
pub fn ui_screen(lines: &[OcrLine]) -> bool {
    let words = |t: &str| t.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect::<Vec<_>>();
    let prompts = lines
        .iter()
        .filter(|l| {
            let w = words(&l.text);
            !w.is_empty() && w.len() <= 3 && PROMPTS.contains(&w[0].as_str()) && w[1..].iter().all(|x| x.chars().count() <= 5)
        })
        .count();
    const SCREENS: [&str; 10] = ["gallery", "contacts", "inventory", "messages", "notifications", "no notifications", "camera roll", "inbox", "settings", "achievements"];
    let screen = lines.iter().any(|l| {
        let t = words(&l.text).join(" ");
        SCREENS.contains(&t.as_str())
    });
    prompts >= 2 || (prompts >= 1 && screen)
}

/// Lines of text in the middle of the picture (not the chat overlay or HUD at the edges).
pub fn central_text(lines: &[OcrLine]) -> usize {
    lines.iter().filter(|l| l.conf >= 0.3).filter(|l| {
        let (cx, cy) = (l.bbox[0] + l.bbox[2] / 2.0, l.bbox[1] + l.bbox[3] / 2.0);
        (0.22..=0.85).contains(&cx) && (0.12..=0.88).contains(&cy)
    }).count()
}

/// Skill, upgrade and inventory screens ("RUNIC ATTACKS") have no button words to go by: a picture that stays the same
/// (feature print change under 0.3) for at least 3 frames in a row while a lot of text (5+ lines) sits in its middle.
/// `frames`: (change from the frame before, central text lines). Returns which frames are such a screen.
pub fn static_ui(frames: &[(Option<f64>, usize)]) -> Vec<bool> {
    let n = frames.len();
    let mut out = vec![false; n];
    let still = |i: usize| frames[i].1 >= 4 && (i == 0 || frames[i].0.is_some_and(|c| c < 0.3));
    let mut i = 0;
    while i < n {
        if !(frames[i].1 >= 4) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < n && still(j) {
            j += 1;
        }
        if j - i >= 3 && frames[i..j].iter().filter(|f| f.1 >= 5).count() * 2 >= j - i {
            out[i..j].iter_mut().for_each(|x| *x = true);
        }
        i = j;
    }
    out
}

/// The facecam: a small face that stays in one place in at least 40% of the frames (a webcam overlay, not a character
/// walking past), widened to the overlay around it and kept inside the picture. [x, y, w, h], 0-1 from the top left.
pub fn facecam(frames: &[Vec<[f64; 4]>]) -> Option<[f64; 4]> {
    let n = frames.len();
    if n < 3 {
        return None;
    }
    let small: Vec<[f64; 4]> = frames.iter().flatten().filter(|b| b[2] < 0.22 && b[3] < 0.35).copied().collect();
    let center = |b: &[f64; 4]| (b[0] + b[2] / 2.0, b[1] + b[3] / 2.0);
    // The face position most frames agree on.
    let best = small
        .iter()
        .map(|b| {
            let (cx, cy) = center(b);
            let hits = frames.iter().filter(|f| f.iter().any(|o| o[2] < 0.22 && o[3] < 0.35 && (center(o).0 - cx).abs() < 0.05 && (center(o).1 - cy).abs() < 0.06)).count();
            (hits, *b)
        })
        .max_by(|a, b| a.0.cmp(&b.0))?;
    if (best.0 as f64) < 0.4 * n as f64 {
        return None;
    }
    let (cx, cy) = center(&best.1);
    let same: Vec<&[f64; 4]> = small.iter().filter(|o| (center(o).0 - cx).abs() < 0.05 && (center(o).1 - cy).abs() < 0.06).collect();
    let avg = |k: usize| same.iter().map(|b| b[k]).sum::<f64>() / same.len() as f64;
    let (fw, fh) = (avg(2), avg(3));
    let (fx, fy) = (avg(0) + fw / 2.0, avg(1) + fh / 2.0);
    let (w, h) = ((fw * 3.2).clamp(0.12, 0.45), (fh * 2.4).clamp(0.15, 0.6));
    let x = (fx - w / 2.0).clamp(0.0, 1.0 - w);
    let y = (fy - h / 2.0).clamp(0.0, 1.0 - h);
    let r = |v: f64| (v * 1000.0).round() / 1000.0;
    Some([r(x), r(y), r(w), r(h)])
}

/// Is this face the facecam's (its center inside the facecam box)?
pub fn in_box(face: &[f64; 4], b: &[f64; 4]) -> bool {
    let (cx, cy) = (face[0] + face[2] / 2.0, face[1] + face[3] / 2.0);
    cx >= b[0] && cx <= b[0] + b[2] && cy >= b[1] && cy <= b[1] + b[3]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> OcrLine {
        OcrLine { text: text.into(), conf: 1.0, bbox: [0.9, 0.9, 0.05, 0.03] }
    }

    #[test]
    fn vision_output_is_read() {
        let fp = base64::engine::general_purpose::STANDARD.encode([1.0f32, 2.0, 3.0].iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>());
        let out = format!("{{\"file\":\"/t/a.jpg\",\"faces\":[{{\"x\":0.17,\"y\":0.86,\"w\":0.08,\"h\":0.14}}],\"lines\":[{{\"text\":\"SELECT X\",\"conf\":0.9,\"x\":0.92,\"y\":0.9,\"w\":0.05,\"h\":0.02}},{{\"text\":\"  \"}}],\"fp\":\"{fp}\"}}\nnot json\n");
        let seen = parse(&out);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].print, vec![1.0, 2.0, 3.0]);
        assert_eq!(seen[0].faces, vec![[0.17, 0.86, 0.08, 0.14]]);
        assert_eq!(seen[0].lines.len(), 1);
        assert_eq!(parse(&to_json(&seen[0])), seen);
        assert_eq!(distance(&[0.0, 0.0], &[3.0, 4.0]), Some(5.0));
        assert_eq!(distance(&[], &[1.0]), None);
    }

    #[test]
    fn phone_and_pause_menus_are_told_from_play() {
        // What Vision read on the tanning-bed clip's phone screen, and on play a second later.
        assert!(ui_screen(&[line("Gallery"), line("Find Nate's plans"), line("SELECT X"), line("BACK O")]));
        assert!(ui_screen(&[line("Reminders"), line("No Notifications"), line("REMINDERS O"), line("SELECT X"), line("EXIT O")]));
        assert!(!ui_screen(&[line("Uh... it's stuck. We'll push together on three, okay?")]));
        assert!(!ui_screen(&[line("Leave the gym"), line("Jason"), line("I'm waiting outside by the doors")]));
        assert!(!ui_screen(&[line("Go back to the car before it leaves")]));
    }

    #[test]
    fn b8_a_still_skill_screen_full_of_text_is_a_menu() {
        let mid = |n: usize| (0..n).map(|k| OcrLine { text: format!("Runic attack {k}"), conf: 0.9, bbox: [0.4, 0.3 + 0.03 * k as f64, 0.2, 0.02] }).collect::<Vec<_>>();
        let chat = (0..8).map(|k| OcrLine { text: format!("viewer{k}: lol"), conf: 0.9, bbox: [0.0, 0.1 + 0.03 * k as f64, 0.15, 0.02] }).collect::<Vec<_>>();
        assert_eq!(central_text(&mid(6)), 6);
        assert_eq!(central_text(&chat), 0);
        // RUNIC ATTACKS: still for 4 frames, 6 lines of text in the middle; then play resumes (big change, little text).
        let f = vec![(None, 1), (Some(0.9), 6), (Some(0.1), 6), (Some(0.12), 7), (Some(0.08), 6), (Some(0.8), 1), (Some(0.4), 0)];
        assert_eq!(static_ui(&f), vec![false, true, true, true, true, false, false]);
        // A talking head with chat on screen (no central text) or a busy moving HUD is not a menu.
        assert!(static_ui(&[(None, 0), (Some(0.1), 0), (Some(0.1), 1), (Some(0.1), 0)]).iter().all(|x| !x));
        assert!(static_ui(&[(None, 6), (Some(0.5), 6), (Some(0.6), 6), (Some(0.5), 6)]).iter().all(|x| !x));
        assert!(static_ui(&[(None, 6), (Some(0.1), 6)]).iter().all(|x| !x)); // too short a run
    }

    #[test]
    fn the_facecam_is_a_face_that_stays_put() {
        let cam = [0.17, 0.86, 0.08, 0.14];
        let mut frames: Vec<Vec<[f64; 4]>> = (0..10).map(|k| vec![[cam[0] + 0.005 * (k % 3) as f64, cam[1], cam[2], cam[3]]]).collect();
        frames[3].push([0.40, 0.20, 0.07, 0.12]); // a character in the game
        frames[4].clear(); // the streamer looked away
        let b = facecam(&frames).unwrap();
        assert!(in_box(&cam, &b) && !in_box(&[0.40, 0.20, 0.07, 0.12], &b), "{b:?}");
        assert!(b[0] >= 0.0 && b[1] + b[3] <= 1.0 + 1e-9 && b[2] > cam[2] * 2.0, "{b:?}");
        // Faces that wander (characters) are no facecam.
        let wander: Vec<Vec<[f64; 4]>> = (0..10).map(|k| vec![[0.1 * k as f64, 0.3, 0.08, 0.14]]).collect();
        assert_eq!(facecam(&wander), None);
        assert_eq!(facecam(&[vec![cam]]), None);
    }
}
