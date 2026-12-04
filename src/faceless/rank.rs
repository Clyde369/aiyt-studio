//! Genre/format scorecard and pilot evaluation: plain arithmetic over the numbers gathered, so the same inputs always
//! give the same ranking. The writer may suggest options and estimates; it never decides a gate.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A pilot needs this many Shorts from cleared footage.
pub const PILOT_SUPPLY: usize = 5;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct OptionIn {
    pub genre: String,
    pub format: String,
    pub notes: String,
    /// The writer's estimate of room for original commentary (0-100), if it gave one.
    pub commentary: Option<f64>,
    /// The writer's guess at audience fit (0-100), used only when the channel's own numbers say nothing.
    pub audience_guess: Option<f64>,
}

/// What the channel's own authorized analytics say.
#[derive(Clone, Debug, Default)]
pub struct Own {
    pub ok: bool,
    /// Own Shorts looked at, and the days they span ("" when none).
    pub shorts: usize,
    pub window: String,
    pub median_views: f64,
    /// Per genre (lower case): (own Shorts about it, their median views).
    pub by_genre: Vec<(String, usize, f64)>,
}

/// Public examples for one genre (supporting evidence only).
#[derive(Clone, Debug, Default)]
pub struct Public {
    pub n: usize,
    pub median_views: f64,
    pub window: String,
}

/// Cleared footage available for one genre.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Supply {
    pub cleared: usize,
    /// Usable moments: the engine's viable candidates once analyzed, otherwise about one per 5 minutes of footage.
    pub moments: usize,
    pub local_files: usize,
    pub very_long: usize,
    /// Mean fit of the best analyzed moments (None before analysis).
    pub analyzed_fit: Option<f64>,
    /// Uncleared links that only identify a source.
    pub identify_only: usize,
}

fn clamp(x: f64) -> f64 {
    x.clamp(0.0, 100.0).round()
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

pub fn median_of(v: &[f64]) -> f64 {
    median(v.to_vec())
}

fn commentary_room(format: &str) -> f64 {
    let f = format.to_lowercase();
    if ["breakdown", "explain", "analysis", "guide", "mechanic", "detail", "tutorial", "why"].iter().any(|k| f.contains(k)) {
        80.0
    } else if ["reaction", "compilation", "highlight", "funny", "fail"].iter().any(|k| f.contains(k)) {
        40.0
    } else {
        60.0
    }
}

/// Scores each option and ranks it: eligible options by total, then the blocked ones (a gate is never outscored).
pub fn scorecard(options: &[OptionIn], own: &Own, public: &dyn Fn(&str) -> Option<Public>, supply: &dyn Fn(&str) -> Supply, missing_all: &[String]) -> Value {
    let sparse = !own.ok || own.shorts < 10;
    let mut rows: Vec<Value> = options.iter().filter(|o| !o.genre.trim().is_empty()).take(5).map(|o| {
        let g = o.genre.trim().to_lowercase();
        let sup = supply(&g);
        let pubx = public(&g);
        let mine = own.by_genre.iter().find(|(k, _, _)| *k == g).cloned();
        let mut missing: Vec<String> = missing_all.to_vec();
        let mut reasons: Vec<(f64, String)> = vec![];

        let demand = match &pubx {
            Some(p) if p.n > 0 => {
                let base = 20.0 * (p.median_views.max(1.0).log10() - 2.0);
                let own_boost = mine.as_ref().filter(|m| m.1 >= 3 && own.median_views > 0.0 && m.2 > own.median_views).map_or(0.0, |_| 10.0);
                clamp(base + own_boost)
            }
            _ => {
                missing.push(format!("no public examples for {}", o.genre.trim()));
                0.0
            }
        };
        let audience = match &mine {
            Some((_, n, med)) if *n >= 3 && own.median_views > 0.0 => {
                reasons.push((5.0, format!("{n} of your Shorts are about {}: {:.0}% of your usual views", o.genre.trim(), med / own.median_views * 100.0)));
                clamp(50.0 * med / own.median_views)
            }
            _ => {
                missing.push(format!("too few of your own Shorts about {} to measure fit", o.genre.trim()));
                o.audience_guess.map(|x| x.min(70.0)).unwrap_or(50.0)
            }
        };
        let footage = clamp(sup.analyzed_fit.unwrap_or((sup.moments as f64 * 10.0).min(100.0)));
        let commentary = clamp(o.commentary.unwrap_or_else(|| commentary_room(&o.format)));
        let mac = clamp(100.0 - if sup.local_files == 0 { 30.0 } else { 0.0 } - if sup.very_long > 0 { 20.0 } else { 0.0 });
        let total = (0.25 * demand + 0.25 * audience + 0.2 * footage + 0.15 * commentary + 0.15 * mac).round();

        let blocked = if sup.cleared == 0 {
            Some(if sup.identify_only > 0 {
                format!("No cleared sources for {}: {} link(s) only identify a source and need a cleared file", o.genre.trim(), sup.identify_only)
            } else {
                format!("No cleared sources for {}", o.genre.trim())
            })
        } else if sup.moments < PILOT_SUPPLY {
            Some(format!("Only {} usable moment(s) in cleared footage; a pilot needs {PILOT_SUPPLY}", sup.moments))
        } else {
            None
        };
        if let Some(p) = pubx.as_ref().filter(|p| p.n > 0) {
            reasons.push((demand, format!("Public Shorts in {} get a median of {:.0} views ({} examples, {}); supporting evidence only", o.genre.trim(), p.median_views, p.n, p.window)));
        }
        reasons.push((footage, format!("{} cleared source(s), about {} usable moment(s)", sup.cleared, sup.moments)));
        reasons.push((commentary, format!("Room for original commentary: {commentary:.0}/100")));
        if mac < 100.0 {
            reasons.push((mac, format!("Mac makeability {mac:.0}/100{}{}", if sup.local_files == 0 { ": no local files, downloads needed" } else { "" }, if sup.very_long > 0 { ": very long sources" } else { "" })));
        }
        reasons.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut top: Vec<String> = blocked.iter().cloned().collect();
        top.extend(reasons.into_iter().map(|r| r.1).take(3 - top.len()));
        let own_n = mine.as_ref().map_or(0, |m| m.1);
        let confidence = if !own.ok || own_n < 10 { "low" } else if own_n < 30 { "medium" } else { "high" };
        missing.sort();
        missing.dedup();
        json!({
            "genre": o.genre.trim(), "format": o.format.trim(), "label": format!("{} + {}", o.genre.trim(), o.format.trim()), "notes": o.notes,
            "status": if blocked.is_some() { "blocked" } else { "eligible" }, "blocked": blocked,
            "scores": {"demand": demand, "audienceFit": audience, "footage": footage, "commentary": commentary, "mac": mac}, "total": total,
            "sample": {"own": own.shorts, "ownInGenre": own_n, "public": pubx.as_ref().map_or(0, |p| p.n)},
            "window": {"own": own.window, "public": pubx.as_ref().map(|p| p.window.clone()).unwrap_or_default()},
            "missing": missing, "confidence": confidence, "reasons": top,
            "supply": {"cleared": sup.cleared, "moments": sup.moments, "identifyOnly": sup.identify_only},
        })
    }).collect();
    rows.sort_by(|a, b| (a["status"] == "blocked").cmp(&(b["status"] == "blocked")).then(b["total"].as_f64().unwrap_or(0.0).total_cmp(&a["total"].as_f64().unwrap_or(0.0))));
    let best = rows.iter().find(|r| r["status"] == "eligible").map(|r| r["label"].clone());
    let recommendation = match (&best, sparse) {
        (None, _) => "Nothing is eligible yet: add cleared footage (your recordings, official exports, or an authorized creator's files) for one of these.".to_string(),
        (Some(b), true) => format!("Pilot recommendation: try {} with 5 Shorts. There is too little of your own data to predict results; the pilot is how you find out.", b.as_str().unwrap_or("")),
        (Some(b), false) => format!("Best supported: {}. Fit and demand are estimates from your own Shorts first and public examples second, not a forecast of views or income.", b.as_str().unwrap_or("")),
    };
    json!({"options": rows, "kind": if sparse { "pilot" } else { "ranked" }, "recommendation": recommendation, "best": best})
}

/// One Short's first 7 days.
#[derive(Clone, Copy, Debug, Default)]
pub struct Week {
    pub engaged: f64,
    pub retention: f64,
    pub subs: f64,
}

fn subs_per_k(w: &[Week]) -> f64 {
    let e: f64 = w.iter().map(|x| x.engaged).sum();
    if e > 0.0 { w.iter().map(|x| x.subs).sum::<f64>() * 1000.0 / e } else { 0.0 }
}

/// Keep, adjust or switch after the pilot, with reasons. Advice only: nothing is changed or rebranded from it.
pub fn evaluate(pilot: &[Week], baseline: &[Week]) -> Value {
    if pilot.len() < PILOT_SUPPLY {
        return json!({"verdict": "wait", "reasons": [format!("{} of {PILOT_SUPPLY} pilot Shorts have 7 days of data so far", pilot.len())]});
    }
    let eng = median(pilot.iter().map(|w| w.engaged).collect());
    let ret = pilot.iter().map(|w| w.retention).sum::<f64>() / pilot.len() as f64;
    let spk = subs_per_k(pilot);
    let mut reasons = vec![];
    let verdict = if baseline.is_empty() {
        reasons.push("No earlier Shorts on this channel to compare with: judged on the pilot alone".to_string());
        reasons.push(format!("Median first-7-day engaged views {eng:.0}, average retention {ret:.0}%, {spk:.1} subscribers per 1,000 engaged views"));
        if ret >= 70.0 && spk >= 1.0 { "keep" } else if ret < 40.0 && eng < 100.0 { "switch" } else { "adjust" }
    } else {
        let beng = median(baseline.iter().map(|w| w.engaged).collect());
        let bret = baseline.iter().map(|w| w.retention).sum::<f64>() / baseline.len() as f64;
        let bspk = subs_per_k(baseline);
        let ratio = if beng > 0.0 { eng / beng } else { f64::INFINITY };
        reasons.push(format!("Engaged views: median {eng:.0} vs {beng:.0} for your previous {} Shorts ({:.0}%)", baseline.len(), if ratio.is_finite() { ratio * 100.0 } else { 100.0 }));
        reasons.push(format!("Retention: {ret:.0}% vs {bret:.0}%"));
        reasons.push(format!("Subscribers per 1,000 engaged views: {spk:.1} vs {bspk:.1}"));
        if ratio >= 1.0 && ret >= bret - 5.0 { "keep" } else if ratio < 0.5 && ret < bret { "switch" } else { "adjust" }
    };
    let advice = match verdict {
        "keep" => "Keep the direction and grow the queue.",
        "switch" => "Try the next option on the scorecard. Nothing is rebranded automatically.",
        _ => "Keep the genre but adjust: sharper first-second hooks, shorter clips, or more original commentary.",
    };
    json!({"verdict": verdict, "advice": advice, "reasons": reasons, "pilot": {"engagedMedian": eng, "retention": ret, "subsPer1k": spk, "n": pilot.len()}, "baselineN": baseline.len()})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opt(g: &str, f: &str) -> OptionIn {
        OptionIn { genre: g.into(), format: f.into(), ..Default::default() }
    }

    #[test]
    fn a_hot_genre_without_cleared_sources_stays_blocked() {
        let own = Own { ok: true, shorts: 40, window: "2026-09-01 to 2026-12-01".into(), median_views: 1000.0, by_genre: vec![("gta 6".into(), 12, 9000.0)] };
        let public = |g: &str| Some(if g == "gta 6" { Public { n: 30, median_views: 5_000_000.0, window: "last 30 days".into() } } else { Public { n: 30, median_views: 2_000.0, window: "last 30 days".into() } });
        let supply = |g: &str| if g == "minecraft" { Supply { cleared: 2, moments: 8, local_files: 2, ..Default::default() } } else { Supply { identify_only: 3, ..Default::default() } };
        let v = scorecard(&[opt("GTA 6", "detail breakdown"), opt("Minecraft", "mechanic breakdown")], &own, &public, &supply, &[]);
        let rows = v["options"].as_array().unwrap();
        let gta = rows.iter().find(|r| r["genre"] == "GTA 6").unwrap();
        let mc = rows.iter().find(|r| r["genre"] == "Minecraft").unwrap();
        assert_eq!(gta["status"], "blocked");
        assert!(gta["total"].as_f64().unwrap() > mc["total"].as_f64().unwrap(), "it scores higher, and is still blocked");
        assert!(gta["blocked"].as_str().unwrap().contains("need a cleared file"));
        assert_eq!(rows[0]["genre"], "Minecraft", "a blocked option never ranks above an eligible one");
        assert_eq!(v["best"], "Minecraft + mechanic breakdown");
        assert_eq!(gta["label"], "GTA 6 + detail breakdown");
        // Too little cleared footage for 5 Shorts is a gate too.
        let thin = |_: &str| Supply { cleared: 1, moments: 3, local_files: 1, ..Default::default() };
        let v = scorecard(&[opt("Minecraft", "x")], &own, &public, &thin, &[]);
        assert_eq!(v["options"][0]["status"], "blocked");
        assert!(v["best"].is_null() && v["recommendation"].as_str().unwrap().starts_with("Nothing is eligible"));
    }

    #[test]
    fn sparse_analytics_give_a_pilot_recommendation() {
        let own = Own { ok: true, shorts: 3, window: "2026-11-01 to 2026-12-01".into(), median_views: 120.0, by_genre: vec![] };
        let supply = |_: &str| Supply { cleared: 2, moments: 9, local_files: 2, ..Default::default() };
        let v = scorecard(&[opt("Minecraft", "mechanic breakdown"), opt("Fortnite", "comeback explanation"), opt("Valorant", "clutch replay")], &own, &|_| None, &supply, &["channel analytics: only 3 Shorts".into()]);
        assert_eq!(v["kind"], "pilot");
        assert!(v["recommendation"].as_str().unwrap().starts_with("Pilot recommendation"));
        for r in v["options"].as_array().unwrap() {
            assert_eq!(r["confidence"], "low");
            assert_eq!(r["sample"]["own"], 3);
            assert!(r["missing"].as_array().unwrap().iter().any(|m| m.as_str().unwrap().contains("no public examples")));
            assert!(r["reasons"].as_array().unwrap().len() <= 3 && !r["reasons"].as_array().unwrap().is_empty());
            let text = r.to_string().to_lowercase();
            assert!(!text.contains("income") && !text.contains("revenue") && !text.contains("$"), "never an income projection");
        }
        // Analytics not available at all: also a pilot.
        let v = scorecard(&[opt("Minecraft", "x")], &Own::default(), &|_| None, &supply, &[]);
        assert_eq!(v["kind"], "pilot");
    }

    #[test]
    fn the_pilot_is_judged_against_earlier_shorts() {
        let w = |e: f64, r: f64, s: f64| Week { engaged: e, retention: r, subs: s };
        assert_eq!(evaluate(&[w(100.0, 80.0, 1.0); 4], &[])["verdict"], "wait");
        let base = vec![w(1000.0, 60.0, 2.0); 8];
        assert_eq!(evaluate(&[w(1500.0, 65.0, 4.0); 5], &base)["verdict"], "keep");
        assert_eq!(evaluate(&[w(300.0, 40.0, 0.0); 5], &base)["verdict"], "switch");
        assert_eq!(evaluate(&[w(800.0, 62.0, 1.0); 5], &base)["verdict"], "adjust");
        let v = evaluate(&[w(1000.0, 75.0, 2.0); 5], &[]);
        assert_eq!(v["verdict"], "keep");
        assert!((v["pilot"]["subsPer1k"].as_f64().unwrap() - 2.0).abs() < 1e-9);
        assert!(v["advice"].as_str().unwrap().len() > 10);
    }
}
