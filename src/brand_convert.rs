//! Explicit-channel branding drafts. No operation enables publishing or changes the active channel.
use crate::{
    llm, media,
    settings::{self, Settings},
    youtube,
};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

static EDIT: Mutex<()> = Mutex::new(());
const FIELDS: &[&str] = &[
    "local",
    "description",
    "keywords",
    "banner",
    "name",
    "handle",
    "avatar",
];
const MARKS: &[&str] = &[
    "minecraft",
    "mojang",
    "fortnite",
    "epic games",
    "rockstar",
    "grand theft auto",
    "gta",
    "twitch",
    "ninja",
    "pokimane",
    "xqc",
    "mrbeast",
    "ishowspeed",
    "kai cenat",
];
fn component(s: &str) -> Result<()> {
    if s.is_empty()
        || s.len() > 100
        || !s
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        bail!("invalid channel, concept or backup ID");
    }
    Ok(())
}
fn channel_root(id: &str) -> Result<PathBuf> {
    component(id)?;
    Ok(settings::config_dir().join("channels").join(id))
}
fn read(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
fn save(path: &Path, v: &Value) -> Result<()> {
    fs::create_dir_all(path.parent().context("missing parent")?)?;
    settings::write_atomic(path, &serde_json::to_string_pretty(v)?)
}
fn stamp() -> String {
    format!(
        "{}-{}",
        youtube::now_secs(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos()
    )
}
fn lock(root: &Path, id: &str, create: bool) -> Result<()> {
    let project = root.join("faceless.json");
    let fallback = root.join("convert/brand-lock.json");
    if project.exists() {
        let p = read(&project)?;
        if p["channelId"] != id || p["status"] == "canceled" {
            bail!("conversion is canceled or locked to another channel");
        }
    } else if fallback.exists() {
        if read(&fallback)?["channelId"] != id {
            bail!("brand project is locked to another channel");
        }
    } else if create {
        save(&fallback, &json!({"channelId": id}))?;
    } else {
        bail!("missing locked branding project");
    }
    Ok(())
}
fn concept(root: &Path, cid: &str, id: &str) -> Result<Value> {
    component(cid)?;
    let v = read(&root.join("convert/concepts").join(cid).join("concept.json"))?;
    if v["channelId"] != id || v["id"] != cid {
        bail!("concept belongs to another channel");
    }
    Ok(v)
}
fn flags(v: &Value) -> Vec<String> {
    let text = format!("{} {}", v["names"], v["handles"]).to_lowercase();
    MARKS
        .iter()
        .filter(|m| text.contains(**m))
        .map(|m| format!("Review official mark: {m}"))
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Direction {
    genre: String,
    format: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    art_source: String,
    avatar_path: Option<String>,
    banner_path: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approved {
    fields: Vec<String>,
    confirm_channel_id: String,
}

/// Minimal mocked transport boundary: tests exercise the same apply/read-back logic without HTTP.
trait Branding {
    fn snapshot(&self) -> Result<Value>;
    fn update(&self, field: &str, value: &Value, art: &Path) -> Result<Value>;
    fn download(&self, url: &str, dest: &Path) -> Result<()>;
}
struct YouTube(Settings);
impl Branding for YouTube {
    fn snapshot(&self) -> Result<Value> {
        youtube::brand_snapshot(&self.0)
    }
    fn update(&self, field: &str, value: &Value, art: &Path) -> Result<Value> {
        youtube::brand_update_field(&self.0, field, value, art)
    }
    fn download(&self, url: &str, dest: &Path) -> Result<()> {
        // API-provided images only. Never follow a local/network URL from a draft file.
        if !url.starts_with("https://") {
            bail!("branding image URL is not HTTPS");
        }
        let mut r = ureq::get(url)
            .timeout(std::time::Duration::from_secs(30))
            .call()
            .map_err(llm::http_err)?
            .into_reader();
        let mut bytes = Vec::new();
        use std::io::Read;
        r.by_ref()
            .take(10 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 10 * 1024 * 1024 {
            bail!("branding image is too large");
        }
        fs::write(dest, bytes)?;
        Ok(())
    }
}
fn verify_target(id: &str, confirm: &str, before: &Value) -> Result<()> {
    if confirm != id || before["channelId"] != id {
        bail!("channel confirmation or OAuth channel mismatch; nothing applied");
    }
    Ok(())
}
fn backup(root: &Path, id: &str, api: &dyn Branding) -> Result<Value> {
    let before = api.snapshot()?;
    verify_target(id, id, &before)?;
    let bid = format!("backup-{}", stamp());
    let dir = root.join("convert").join(&bid);
    fs::create_dir_all(&dir)?;
    let profile = root.join("profile.json");
    // Keep the exact bytes as well as readable JSON; rollback preserves unknown profile fields.
    let local = if profile.exists() {
        Some(fs::read_to_string(&profile)?)
    } else {
        None
    };
    let mut images = json!({});
    for field in ["banner", "avatar"] {
        if let Some(url) = before[field].as_str().filter(|x| !x.is_empty()) {
            let path = dir.join(format!("{field}.image"));
            images[field] = match api.download(url, &path) {
                Ok(()) => json!({"path": path, "saved": true}),
                Err(e) => json!({"saved": false, "error": e.to_string()}),
            };
        }
    }
    let v = json!({"backupId": bid, "channelId": id, "profile": local, "youtube": before, "images": images});
    save(&root.join("convert").join(format!("{bid}.json")), &v)?;
    Ok(v)
}
fn item(scope: &str, field: &str, status: &str, detail: &str) -> Value {
    json!({"scope":scope,"field":field,"status":status,"detail":detail})
}
fn studio(id: &str) -> String {
    format!("https://studio.youtube.com/channel/{id}/editing/details")
}
fn disable_publishing(profile: &mut Value) {
    profile["auto_publish"] = false.into();
    profile["pilot_on"] = false.into();
    if profile["auto"].is_object() {
        profile["auto"]["enabled"] = false.into();
    }
    if profile["story"].is_object() {
        profile["story"]["autorun"] = false.into();
    }
}
fn restore_profile(root: &Path, b: &Value) -> Result<()> {
    let path = root.join("profile.json");
    if let Some(bytes) = b["profile"].as_str() {
        settings::write_atomic(&path, bytes)?;
    } else if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}
fn apply(
    root: &Path,
    id: &str,
    c: &Value,
    approved: &Approved,
    api: &dyn Branding,
) -> Result<Value> {
    lock(root, id, false)?;
    if approved.fields.is_empty()
        || approved
            .fields
            .iter()
            .any(|f| !FIELDS.contains(&f.as_str()))
    {
        bail!("select valid fields");
    }
    if !flags(c).is_empty() {
        bail!("name/handle contains an official mark; regenerate before applying");
    }
    verify_target(id, &approved.confirm_channel_id, &api.snapshot()?)?;
    let b = backup(root, id, api)?;
    let dir = root
        .join("convert/concepts")
        .join(c["id"].as_str().context("concept missing id")?);
    let export = root.join("convert/exports").join(stamp());
    fs::create_dir_all(&export)?;
    for file in ["banner.jpg", "avatar.png", "concept.json"] {
        fs::copy(dir.join(file), export.join(file))?;
    }
    fs::write(
        export.join("STUDIO-STEPS.txt"),
        format!(
            "Open {}\nSet the name and handle from concept.json. Upload avatar.png under Profile. Review banner.jpg. These Studio-only changes have NOT been applied by AIYT.\n",
            studio(id)
        ),
    )?;
    let mut rows = Vec::new();
    let mut ok = true;
    for field in &approved.fields {
        match field.as_str() {
            "local" => {
                let p = root.join("profile.json");
                let mut profile = if p.exists() {
                    read(&p)?
                } else {
                    serde_json::to_value(settings::ChannelProfile::default())?
                };
                profile["channel_about"] = c["about"].clone();
                profile["niche_query"] = c["direction"]["genre"].clone();
                profile["style_hook_color"] = c["palette"][0].clone();
                profile["style_accent"] = c["palette"][1].clone();
                disable_publishing(&mut profile);
                match save(&p, &profile) {
                    Ok(()) => rows.push(item(
                        "local",
                        field,
                        "applied-verified",
                        "profile saved; publishing off",
                    )),
                    Err(e) => {
                        ok = false;
                        rows.push(item("local", field, "failed", &e.to_string()));
                    }
                }
            }
            "description" | "keywords" | "banner" => {
                let value = match field.as_str() {
                    "description" => c["about"].clone(),
                    "keywords" => c["keywords"].clone(),
                    _ => Value::Null,
                };
                // Recheck the token immediately before each mutation as well as at entry.
                let result = lock(root, id, false)
                    .and_then(|_| api.snapshot())
                    .and_then(|v| verify_target(id, id, &v))
                    .and_then(|_| api.update(field, &value, &dir.join("banner.jpg")));
                match result {
                    Err(e) => {
                        ok = false;
                        let mut row = item("youtube", field, "failed", &e.to_string());
                        match api.snapshot() {
                            Ok(after) if after["channelId"] == id => {
                                row["observedBefore"] = b["youtube"][field].clone();
                                row["observedAfter"] = after[field].clone();
                                row["changed"] = json!(after[field] != b["youtube"][field]);
                                row["detail"] =
                                    format!("{e}; read-back recorded the current value").into();
                            }
                            _ => {
                                row["changed"] = Value::Null;
                                row["detail"] =
                                    format!("{e}; remote outcome unknown, inspect Studio").into();
                            }
                        }
                        rows.push(row);
                    }
                    Ok(expected) => match api.snapshot() {
                        Ok(v) if v["channelId"] == id && v[field] == expected => rows.push(item(
                            "youtube",
                            field,
                            "applied-verified",
                            "read back from YouTube",
                        )),
                        _ => {
                            ok = false;
                            rows.push(item(
                                "youtube",
                                field,
                                "applied-unverified",
                                "update returned success, read-back did not match",
                            ));
                        }
                    },
                }
            }
            _ => rows.push(item(
                "youtube",
                field,
                "studio-step",
                "exported; set manually in YouTube Studio",
            )),
        }
    }
    // A partial remote write never enables publishing; turn existing local publication gates off too.
    if !ok {
        let p = root.join("profile.json");
        let mut profile = if p.exists() {
            read(&p)?
        } else {
            serde_json::to_value(settings::ChannelProfile::default())?
        };
        disable_publishing(&mut profile);
        save(&p, &profile)?;
        if !rows.iter().any(|r| r["field"] == "local") {
            rows.push(item(
                "local",
                "publishing",
                "applied-verified",
                "publishing gates disabled after partial failure",
            ));
        }
    }
    let report = json!({"ok":ok,"publishing":false,"channelId":id,"backupId":b["backupId"],"fields":rows,"studioUrl":studio(id),"exportDir":export});
    save(&root.join("convert/last-brand-result.json"), &report)?;
    Ok(report)
}

fn image_dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24 && &bytes[12..16] == b"IHDR" {
        return Ok((
            u32::from_be_bytes(bytes[16..20].try_into()?),
            u32::from_be_bytes(bytes[20..24].try_into()?),
        ));
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        let mut i = 2;
        while i + 3 < bytes.len() {
            if bytes[i] != 0xff {
                break;
            }
            let marker = bytes[i + 1];
            i += 2;
            if marker == 0xda || marker == 0xd9 {
                break;
            }
            let n = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if n < 2 || i + n > bytes.len() {
                break;
            }
            if [0xc0, 0xc1, 0xc2].contains(&marker) && n >= 7 {
                return Ok((
                    u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32,
                    u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32,
                ));
            }
            i += n;
        }
    }
    bail!("art must be a PNG or JPEG image")
}
fn validate_art(bytes: &[u8], banner: bool) -> Result<()> {
    if bytes.len() > 6 * 1024 * 1024 {
        bail!("art must be at most 6 MiB");
    }
    let (w, h) = image_dimensions(bytes)?;
    if if banner {
        (w, h) != (2560, 1440)
    } else {
        w != h || !(800..=4096).contains(&w)
    } {
        bail!("banner must be 2560x1440; avatar must be square, 800–4096 pixels");
    }
    Ok(())
}
fn import_art(dir: &Path, source: &str, banner: bool) -> Result<()> {
    let path = Path::new(source);
    if fs::metadata(path)?.len() > 6 * 1024 * 1024 {
        bail!("art must be at most 6 MiB");
    }
    let bytes = fs::read(path)?;
    validate_art(&bytes, banner)?;
    let input = dir.join(if banner {
        "import-banner"
    } else {
        "import-avatar"
    });
    fs::write(&input, bytes)?;
    // Decode and normalize; format signatures alone do not prove an image is readable.
    let name = if banner { "banner.jpg" } else { "avatar.png" };
    media::ffmpeg(
        dir,
        &[
            "-i",
            input.file_name().unwrap().to_str().unwrap(),
            "-frames:v",
            "1",
            name,
        ],
    )
}
fn data_image(path: &Path) -> Result<String> {
    Ok(format!(
        "data:image/{};base64,{}",
        if path.extension().is_some_and(|x| x == "png") {
            "png"
        } else {
            "jpeg"
        },
        STANDARD.encode(fs::read(path)?)
    ))
}
fn previews(mut c: Value, dir: &Path) -> Result<Value> {
    c["bannerPreview"] = data_image(&dir.join("banner.jpg"))?.into();
    c["avatarPreview"] = data_image(&dir.join("avatar.png"))?.into();
    Ok(c)
}
fn template_concepts(d: &Direction) -> Vec<Value> {
    ["Frame Ledger","Quiet Momentum"].iter().enumerate().map(|(i,n)| json!({"names":[n,format!("{n} Lab")],"handles":[format!("@{}",n.replace(' ',"").to_lowercase())],"promise":format!("Original {} with a clear payoff",d.format),"about":format!("Independent {} analysis: {}. Original commentary; no affiliation with a game publisher or streamer.",d.genre,d.format),"series":["The overlooked detail","One moment explained","What changes next"],"palette":if i==0 {vec!["#3dbaa8","#243b64"]} else {vec!["#e6ad55","#573b68"]},"thumbnailStyle":"One clear gameplay detail, framed without covering the HUD","captionPreset":"Two lines, high contrast, keep the HUD clear","titleFormula":"The [detail] that changed [outcome]","keywords":format!("{} {} original analysis",d.genre,d.format)})).collect()
}
fn choose_art(requested: &str, codex: bool, local: bool) -> &'static str {
    match requested {
        "import" => "import",
        "template" => "template",
        "local" if local => "local",
        "chatgpt" if codex => "chatgpt",
        "" if codex => "chatgpt",
        _ => "template",
    }
}
// The renderer is injected here so fallback failure paths are tested without running an image model.
fn art_or_template(ai: Result<()>, template: impl FnOnce() -> Result<()>) -> Result<bool> {
    if ai.is_ok() {
        return Ok(false);
    }
    template()?;
    Ok(true)
}
fn generate(id: &str, d: Direction) -> Result<Value> {
    let _guard = EDIT.lock().unwrap();
    let root = channel_root(id)?;
    lock(&root, id, true)?;
    let _pin = settings::pin_channel(id);
    let s = Settings::load();
    let prompt = format!(
        "Return JSON {{\"concepts\":[two objects]}}. Each object: names (2 original names), handles (2 original handles), promise, about (under 1000 characters), series (3 repeatable series), palette (2 hex colours), thumbnailStyle, captionPreset, titleFormula, keywords (string under 500 characters). Direction data: {}. Do not copy any official game/streamer marks or imply affiliation. Names and handles must not contain official game, publisher or streamer names; independent descriptive names only. No promises of income or virality.",
        json!({"genre":d.genre,"format":d.format,"notes":d.notes})
    );
    let mut texts = template_concepts(&d);
    let mut writer = "template";
    if let Ok(v) = llm::generate_json(&s, "research", &prompt) {
        if let Some(a) = v["concepts"].as_array().filter(|a| {
            a.len() == 2
                && a.iter().all(|c| {
                    c["names"]
                        .as_array()
                        .is_some_and(|n| !n.is_empty() && n.iter().all(Value::is_string))
                        && c["handles"].is_array()
                        && c["series"].as_array().is_some_and(|s| s.len() == 3)
                        && c["palette"].as_array().is_some_and(|p| p.len() == 2)
                        && [
                            "about",
                            "promise",
                            "keywords",
                            "thumbnailStyle",
                            "captionPreset",
                            "titleFormula",
                        ]
                        .iter()
                        .all(|k| c[*k].is_string())
                })
        }) {
            texts = a.clone();
            writer = "selected-writer";
        }
    }
    let codex = llm::command("codex")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    let local = !cfg!(target_os = "macos")
        && crate::gpu_status()["nvidia"] == true
        && crate::tools::flux_ready();
    let source = choose_art(&d.art_source, codex, local);
    let mut concepts = Vec::new();
    for (i, mut c) in texts.into_iter().enumerate() {
        let cid = format!("concept-{}-{i}", stamp());
        let dir = root.join("convert/concepts").join(&cid);
        fs::create_dir_all(&dir)?;
        c["id"] = cid.into();
        c["channelId"] = id.into();
        c["direction"] = json!({"genre":d.genre,"format":d.format,"notes":d.notes});
        c["reviewFlags"] = json!(flags(&c));
        c["writerSource"] = writer.into();
        let kit = media::BrandKit {
            name: c["names"][0].as_str().unwrap_or("Frame Ledger").into(),
            tagline: c["promise"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(70)
                .collect(),
            initials: if i == 0 { "FL" } else { "QM" }.into(),
            primary: c["palette"][0].as_str().unwrap_or("#3dbaa8").into(),
            secondary: c["palette"][1].as_str().unwrap_or("#243b64").into(),
            niche: format!(
                "Independent abstract geometric art for {}. No game/streamer logos, official marks or implied affiliation",
                d.format
            ),
            vibe: "clean original geometric".into(),
        };
        let mut actual = source;
        if source == "import" {
            import_art(
                &dir,
                d.banner_path.as_deref().context("choose a banner path")?,
                true,
            )?;
            import_art(
                &dir,
                d.avatar_path.as_deref().context("choose an avatar path")?,
                false,
            )?;
        } else {
            let ai = if source == "chatgpt" || source == "local" {
                let mut art = s.clone();
                art.image_model = if source == "chatgpt" {
                    "chatgpt"
                } else {
                    "flux"
                }
                .into();
                media::brand_art_ai(&art, &dir, &kit, &|_| {})
            } else {
                Err(anyhow::anyhow!("template selected"))
            };
            if art_or_template(ai, || {
                for f in ["banner_raw.png", "avatar_raw.png"] {
                    if dir.join(f).exists() {
                        fs::remove_file(dir.join(f))?;
                    }
                }
                media::brand_images(
                    &dir,
                    &kit.name,
                    &kit.tagline,
                    &kit.initials,
                    &kit.primary,
                    &kit.secondary,
                )
            })? {
                actual = "template";
            }
        }
        c["artSource"] = actual.into();
        c["banner"] = json!(dir.join("banner.jpg"));
        c["avatar"] = json!(dir.join("avatar.png"));
        c["safeArea"] = json!({"bannerWidth":2560,"bannerHeight":1440,"width":1546,"height":423,"x":507,"y":508.5});
        save(&dir.join("concept.json"), &c)?;
        concepts.push(previews(c, &dir)?);
    }
    Ok(json!({"channelId":id,"concepts":concepts,"publishing":false}))
}

#[tauri::command]
pub async fn brand_concepts(channel_id: String, direction: Direction) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        generate(&channel_id, direction).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
pub async fn brand_backup(channel_id: String) -> Result<Value, String> {
    run(channel_id, |root, id, api| {
        lock(root, id, false)?;
        backup(root, id, api)
    })
    .await
}
#[tauri::command]
pub async fn brand_review(channel_id: String, concept_id: String) -> Result<Value, String> {
    run(channel_id,move |root,id,api| {
    lock(root,id,false)?; let c=concept(root,&concept_id,id)?; let mut before=api.snapshot()?; verify_target(id,id,&before)?;
    let cache=root.join("convert/before-preview");fs::create_dir_all(&cache)?;
    for field in ["banner","avatar"] {
        if let Some(url)=before[field].as_str().filter(|u|!u.is_empty()) {
            let path=cache.join(format!("{field}.jpg"));
            if api.download(url,&path).is_ok() {if let Ok(data)=data_image(&path) {before[format!("{field}Preview")]=data.into();}}
        }
    }
    Ok(json!({"channelId":id,"channelName":before["title"],"before":before,"localBefore":if root.join("profile.json").exists(){read(&root.join("profile.json"))?}else{Value::Null},"after":previews(c,&root.join("convert/concepts").join(concept_id))?}))
}).await
}
#[tauri::command]
pub async fn brand_apply(
    channel_id: String,
    concept_id: String,
    approved: Approved,
) -> Result<Value, String> {
    run(channel_id, move |root, id, api| {
        let c = concept(root, &concept_id, id)?;
        apply(root, id, &c, &approved, api)
    })
    .await
}
#[tauri::command]
pub async fn brand_rollback(channel_id: String, backup_id: String) -> Result<Value, String> {
    run(channel_id, move |root, id, api| {
        rollback(root, id, &backup_id, api)
    })
    .await
}
fn rollback(root: &Path, id: &str, backup_id: &str, api: &dyn Branding) -> Result<Value> {
    component(backup_id)?;
    lock(root, id, false)?;
    let b = read(&root.join("convert").join(format!("{backup_id}.json")))?;
    if b["channelId"] != id {
        bail!("backup belongs to another channel");
    }
    // Local recovery remains possible while signed out/offline. Never remotely write without identity verification.
    if api
        .snapshot()
        .and_then(|v| verify_target(id, id, &v))
        .is_ok()
    {
        backup(root, id, api)?;
    } else {
        let profile = root.join("profile.json");
        let local = if profile.exists() {
            Some(fs::read_to_string(profile)?)
        } else {
            None
        };
        save(
            &root
                .join("convert")
                .join(format!("local-recovery-{}.json", stamp())),
            &json!({"channelId":id,"profile":local}),
        )?;
    }
    restore_profile(root, &b)?;
    let mut rows = vec![item(
        "local",
        "profile",
        "applied-verified",
        "restored saved profile",
    )];
    let mut ok = true;
    for field in ["description", "keywords", "banner"] {
        let value = &b["youtube"][field];
        let result = api
            .snapshot()
            .and_then(|v| verify_target(id, id, &v))
            .and_then(|_| {
                api.update(
                    field,
                    value,
                    Path::new(b["images"]["banner"]["path"].as_str().unwrap_or("")),
                )
            });
        match result {
            Ok(expected) => match api.snapshot() {
                Ok(v) if v["channelId"] == id && v[field] == expected => rows.push(item(
                    "youtube",
                    field,
                    "applied-verified",
                    "restored and read back",
                )),
                _ => {
                    ok = false;
                    rows.push(item(
                        "youtube",
                        field,
                        "applied-unverified",
                        "restoration read-back failed",
                    ));
                }
            },
            Err(e) => {
                ok = false;
                rows.push(item("youtube", field, "failed", &e.to_string()));
            }
        }
    }
    for field in ["name", "handle", "avatar"] {
        rows.push(item(
            "youtube",
            field,
            "studio-step",
            "restore from backup in Studio; not applied",
        ));
    }
    if !ok && root.join("profile.json").exists() {
        let p = root.join("profile.json");
        let mut v = read(&p)?;
        disable_publishing(&mut v);
        save(&p, &v)?;
        rows.push(item(
            "local",
            "publishing",
            "applied-verified",
            "publishing gates disabled after partial rollback",
        ));
    }
    Ok(
        json!({"ok":ok,"publishing":false,"channelId":id,"backupId":backup_id,"fields":rows,"studioUrl":studio(id)}),
    )
}

async fn run<F>(id: String, f: F) -> Result<Value, String>
where
    F: FnOnce(&Path, &str, &dyn Branding) -> Result<Value> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = EDIT.lock().unwrap();
        let root = channel_root(&id)?;
        let _pin = settings::pin_channel(&id);
        let api = YouTube(Settings::load());
        f(&root, &id, &api)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e: anyhow::Error| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    struct Mock {
        state: RefCell<Value>,
        calls: RefCell<Vec<String>>,
        fail: Option<&'static str>,
    }
    impl Mock {
        fn new() -> Self {
            Self {
                state: RefCell::new(
                    json!({"channelId":"UC_test","title":"Before","description":"old","keywords":"old","banner":"https://example.test/old-banner","avatar":""}),
                ),
                calls: RefCell::new(vec![]),
                fail: None,
            }
        }
    }
    impl Branding for Mock {
        fn snapshot(&self) -> Result<Value> {
            Ok(self.state.borrow().clone())
        }
        fn update(&self, f: &str, v: &Value, art: &Path) -> Result<Value> {
            self.calls.borrow_mut().push(f.into());
            if self.fail == Some(f) {
                bail!("mock update refused");
            }
            let expected = if f == "banner" {
                if !art.is_file() {
                    bail!("no saved banner image");
                }
                json!("https://example.test/banner")
            } else {
                v.clone()
            };
            self.state.borrow_mut()[f] = expected.clone();
            Ok(expected)
        }
        fn download(&self, _: &str, dest: &Path) -> Result<()> {
            fs::write(dest, b"mock downloaded art")?;
            Ok(())
        }
    }
    fn fixture() -> (PathBuf, Value) {
        let root = std::env::temp_dir().join(format!("aiyt-brand-test-{}", stamp()));
        fs::create_dir_all(&root).unwrap();
        save(
            &root.join("convert/brand-lock.json"),
            &json!({"channelId":"UC_test"}),
        )
        .unwrap();
        save(&root.join("profile.json"),&json!({"channel_about":"old local","auto_publish":true,"pilot_on":true,"custom":"preserve"})).unwrap();
        let d = Direction {
            genre: "Puzzle".into(),
            format: "mechanic breakdown".into(),
            notes: String::new(),
            art_source: "template".into(),
            avatar_path: None,
            banner_path: None,
        };
        let mut c = template_concepts(&d).remove(0);
        c["channelId"] = "UC_test".into();
        c["id"] = "test-concept".into();
        c["direction"] = json!({"genre":"Puzzle"});
        let dir = root.join("convert/concepts/test-concept");
        save(&dir.join("concept.json"), &c).unwrap();
        fs::write(dir.join("avatar.png"), b"mock art").unwrap();
        fs::write(dir.join("banner.jpg"), b"mock art").unwrap();
        (root, c)
    }
    fn approved(fields: &[&str]) -> Approved {
        Approved {
            fields: fields.iter().map(|s| s.to_string()).collect(),
            confirm_channel_id: "UC_test".into(),
        }
    }
    #[test]
    fn wrong_confirmation_refuses_without_writes() {
        let (root, c) = fixture();
        let api = Mock::new();
        let mut a = approved(&["description"]);
        a.confirm_channel_id = "UC_other".into();
        assert!(apply(&root, "UC_test", &c, &a, &api).is_err());
        assert!(api.calls.borrow().is_empty());
        assert!(!root.join("convert/last-brand-result.json").exists());
    }
    #[test]
    fn wrong_oauth_channel_refuses_without_writes() {
        let (root, c) = fixture();
        let api = Mock::new();
        api.state.borrow_mut()["channelId"] = "UC_other".into();
        assert!(apply(&root, "UC_test", &c, &approved(&["description"]), &api).is_err());
        assert!(api.calls.borrow().is_empty());
    }
    #[test]
    fn canceled_or_mismatched_project_refuses() {
        let (root, c) = fixture();
        let api = Mock::new();
        for p in [
            json!({"channelId":"UC_other","status":"draft"}),
            json!({"channelId":"UC_test","status":"canceled"}),
        ] {
            save(&root.join("faceless.json"), &p).unwrap();
            assert!(apply(&root, "UC_test", &c, &approved(&["description"]), &api).is_err());
        }
        assert!(api.calls.borrow().is_empty());
    }
    #[test]
    fn partial_update_reports_exact_fields_and_disables_publishing() {
        let (root, c) = fixture();
        let mut api = Mock::new();
        api.fail = Some("banner");
        let r = apply(
            &root,
            "UC_test",
            &c,
            &approved(&["description", "banner", "avatar"]),
            &api,
        )
        .unwrap();
        assert_eq!(r["ok"], false);
        assert_eq!(r["publishing"], false);
        assert_eq!(r["fields"][0]["field"], "description");
        assert_eq!(r["fields"][0]["status"], "applied-verified");
        assert_eq!(r["fields"][1]["status"], "failed");
        assert_eq!(r["fields"][1]["changed"], false);
        assert_eq!(r["fields"][2]["status"], "studio-step");
        assert_eq!(r["fields"][3]["field"], "publishing");
        assert_eq!(api.state.borrow()["description"], c["about"]);
        assert_eq!(
            api.state.borrow()["banner"],
            "https://example.test/old-banner"
        );
        let p = read(&root.join("profile.json")).unwrap();
        assert_eq!(p["auto_publish"], false);
        assert_eq!(p["pilot_on"], false);
        assert_eq!(p["custom"], "preserve");
    }
    #[test]
    fn studio_fields_are_exported_never_applied() {
        let (root, c) = fixture();
        let api = Mock::new();
        let r = apply(
            &root,
            "UC_test",
            &c,
            &approved(&["name", "handle", "avatar"]),
            &api,
        )
        .unwrap();
        assert!(api.calls.borrow().is_empty());
        for f in r["fields"].as_array().unwrap() {
            assert_eq!(f["status"], "studio-step");
        }
        assert!(
            Path::new(r["exportDir"].as_str().unwrap())
                .join("avatar.png")
                .exists()
        );
    }
    #[test]
    fn backup_and_rollback_restore_exact_local_bytes() {
        let (root, c) = fixture();
        let original = fs::read(root.join("profile.json")).unwrap();
        let api = Mock::new();
        let b = backup(&root, "UC_test", &api).unwrap();
        apply(&root, "UC_test", &c, &approved(&["local"]), &api).unwrap();
        assert_ne!(original, fs::read(root.join("profile.json")).unwrap());
        let result = rollback(&root, "UC_test", b["backupId"].as_str().unwrap(), &api).unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(original, fs::read(root.join("profile.json")).unwrap());
        assert_eq!(api.state.borrow()["description"], "old");
    }
    #[test]
    fn rollback_keeps_local_recovery_available_when_oauth_changes() {
        let (root, c) = fixture();
        let api = Mock::new();
        let b = backup(&root, "UC_test", &api).unwrap();
        apply(&root, "UC_test", &c, &approved(&["local"]), &api).unwrap();
        api.state.borrow_mut()["channelId"] = "UC_other".into();
        let result = rollback(&root, "UC_test", b["backupId"].as_str().unwrap(), &api).unwrap();
        assert_eq!(result["ok"], false);
        assert!(api.calls.borrow().is_empty());
        let local = read(&root.join("profile.json")).unwrap();
        assert_eq!(local["channel_about"], "old local");
        assert_eq!(local["auto_publish"], false);
    }
    #[test]
    fn official_mark_flagged() {
        assert!(
            !flags(&json!({"names":["Minecraft Official"],"handles":["@ordinary"]})).is_empty()
        );
        assert!(
            flags(&json!({"names":["Quiet Momentum"],"handles":["@quietmomentum"]})).is_empty()
        );
    }
    #[test]
    fn unavailable_art_falls_back_to_template() {
        assert_eq!(choose_art("", false, false), "template");
        assert_eq!(choose_art("chatgpt", false, false), "template");
        assert_eq!(choose_art("local", false, false), "template");
        assert_eq!(choose_art("", true, false), "chatgpt");
        let rendered = std::cell::Cell::new(false);
        assert!(
            art_or_template(Err(anyhow::anyhow!("ChatGPT/local unavailable")), || {
                rendered.set(true);
                Ok(())
            })
            .unwrap()
        );
        assert!(
            rendered.get(),
            "template renderer must run after unavailable art"
        );
        assert!(!art_or_template(Ok(()), || panic!("must not replace successful art")).unwrap());
    }
    #[test]
    fn imports_validate_format_size_and_dimensions() {
        assert!(validate_art(b"not a picture", true).is_err());
        let png = |w: u32, h: u32| {
            let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
            b.extend(w.to_be_bytes());
            b.extend(h.to_be_bytes());
            b
        };
        assert!(validate_art(&png(2560, 1440), true).is_ok());
        assert!(validate_art(&png(800, 800), false).is_ok());
        assert!(validate_art(&png(800, 800), true).is_err());
        assert!(validate_art(&png(799, 799), false).is_err());
        assert!(validate_art(&png(800, 801), false).is_err());
        assert!(validate_art(&vec![0; 6 * 1024 * 1024 + 1], false).is_err());
    }
}
