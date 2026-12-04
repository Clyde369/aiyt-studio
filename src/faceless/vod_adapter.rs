//! The one seam to the VOD engine (src/vod.rs): the shapes here follow its contract.
use crate::settings::Settings;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct VodSource {
    /// file | url
    pub kind: String,
    pub path_or_url: String,
    /// own | ccby | authorized
    pub rights: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorized_by: Option<String>,
    pub channel_id: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct VodOpts {
    /// 0 (Auto) | 3 | 5 | 8 | 10
    pub count: u32,
    /// 15-30 | 30-45 | 45-60 | 60-90
    pub length: String,
    /// crop | blur | split
    pub layout: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facecam: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Candidate {
    pub start: f64,
    pub end: f64,
    pub fit_score: f64,
    pub evidence: Vec<Value>,
    pub reasons: Vec<Value>,
    pub cut_plan: Value,
    pub commentary_plan: Vec<Value>,
    pub flags: Vec<Value>,
    pub blocked: bool,
}

impl Candidate {
    /// Fit on 0-100 whichever scale the engine reports (0-1 or 0-100).
    pub fn fit(&self) -> f64 {
        if self.fit_score > 0.0 && self.fit_score <= 1.0 { self.fit_score * 100.0 } else { self.fit_score }
    }

    /// Rights and serious review flags are hard gates: no fit score offsets them.
    pub fn gated(&self) -> bool {
        self.blocked
            || self.flags.iter().any(|f| {
                let t = if f.is_string() { f.as_str().unwrap_or("").to_lowercase() } else { format!("{} {}", f["severity"], f["kind"]).to_lowercase() };
                t.contains("serious") || t.contains("block") || t.contains("rights")
            })
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct VodReport {
    pub id: String,
    pub source: VodSource,
    pub duration: f64,
    pub candidates: Vec<Candidate>,
    pub notes: Vec<String>,
}

/// What the faceless project needs from the engine (the real one, or a stand-in in tests).
pub trait Engine {
    fn analyze(&self, s: &Settings, src: &VodSource, o: &VodOpts, log: &dyn Fn(&str)) -> Result<VodReport>;
    fn make(&self, s: &Settings, r: &VodReport, picks: &[usize], o: &VodOpts, log: &dyn Fn(&str)) -> Result<Vec<String>>;
}

pub struct Vod;

impl Engine for Vod {
    fn analyze(&self, s: &Settings, src: &VodSource, o: &VodOpts, log: &dyn Fn(&str)) -> Result<VodReport> {
        let r = crate::vod::analyze(s, &convert(src)?, &convert(o)?, log)?;
        convert(&r)
    }

    fn make(&self, s: &Settings, r: &VodReport, picks: &[usize], o: &VodOpts, log: &dyn Fn(&str)) -> Result<Vec<String>> {
        crate::vod::make(s, &convert(r)?, picks, &convert(o)?, log)
    }
}

/// Both sides serialize to the same camelCase JSON, so one round-trip converts between them.
fn convert<A: Serialize, B: for<'a> Deserialize<'a>>(a: &A) -> Result<B> {
    Ok(serde_json::from_value(serde_json::to_value(a)?)?)
}
