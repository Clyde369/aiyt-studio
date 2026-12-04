use super::vod_adapter::{Candidate, Engine, VodOpts, VodReport, VodSource};
use super::*;
use std::cell::RefCell;

const A: &str = "UCaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "UCbbbbbbbbbbbbbbbbbbbbbb";

/// Stands in for the VOD engine: fixed fits per source, and a log of what it was asked to make.
struct Mock {
    fits: Vec<f64>,
    made: RefCell<Vec<(String, Vec<usize>)>>,
    analyzed: RefCell<Vec<VodSource>>,
}

impl Mock {
    fn new(fits: &[f64]) -> Self {
        Mock { fits: fits.to_vec(), made: RefCell::new(vec![]), analyzed: RefCell::new(vec![]) }
    }
}

impl Engine for Mock {
    fn analyze(&self, _s: &Settings, src: &VodSource, _o: &VodOpts, _log: &dyn Fn(&str)) -> Result<VodReport> {
        self.analyzed.borrow_mut().push(src.clone());
        let candidates = self.fits.iter().enumerate().map(|(i, f)| Candidate { start: i as f64 * 100.0, end: i as f64 * 100.0 + 40.0, fit_score: *f, ..Default::default() }).collect();
        // A report that claims another channel: the project pins it back to its own.
        Ok(VodReport { id: format!("r-{}", src.path_or_url), source: VodSource { channel_id: "UCsomeoneelse".into(), ..src.clone() }, duration: 3600.0, candidates, notes: vec![] })
    }

    fn make(&self, _s: &Settings, r: &VodReport, picks: &[usize], _o: &VodOpts, _log: &dyn Fn(&str)) -> Result<Vec<String>> {
        self.made.borrow_mut().push((r.source.channel_id.clone(), picks.to_vec()));
        Ok(picks.iter().map(|i| format!("job-{}-{i}", r.id.len())).collect())
    }
}

fn root(name: &str) -> PathBuf {
    let r = std::env::temp_dir().join(format!("aiyt-faceless-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&r);
    std::fs::create_dir_all(&r).unwrap();
    r
}

fn file_source(dir: &Path, name: &str) -> Source {
    let f = dir.join(name);
    std::fs::write(&f, b"x").unwrap();
    Source { kind: "file".into(), path_or_url: f.to_string_lossy().into(), rights: "own".into(), title: name.into(), genre: "Minecraft".into(), ..Default::default() }
}

fn ready(r: &Path, id: &str, fits: &[f64]) -> (Project, Mock) {
    let mut p = start(r, id, "Chan", "@chan", true).unwrap();
    add_source(&mut p, file_source(r, &format!("{id}.mp4"))).unwrap();
    p.direction = Some(Direction { genre: "Minecraft".into(), format: "mechanic breakdown".into(), notes: String::new() });
    let m = Mock::new(fits);
    drafts(&mut p, &Settings::default(), &m, &|_| {}).unwrap();
    (p, m)
}

#[test]
fn switching_channels_mid_wizard_never_writes_to_the_wrong_one() {
    let r = root("switch");
    let (mut a, m) = ready(&r, A, &[90.0, 85.0, 80.0, 75.0, 70.0]);
    save(&r, A, &a).unwrap();
    start(&r, B, "Other", "@other", true).unwrap();
    let b_before = std::fs::read_to_string(project_path(&r, B).unwrap()).unwrap();
    // The app is switched to B (and a job thread pinned to it) while A's wizard is open.
    let _pin = settings::pin_channel(B);
    assert!(apply(&mut a, B).unwrap_err().to_string().contains("not this project's channel"));
    assert_eq!(a.status, "draft");
    apply(&mut a, A).unwrap();
    save(&r, A, &a).unwrap();
    // A project never lands in another channel's file, and a project can't be moved.
    assert!(save(&r, B, &a).is_err());
    assert!(update(&r, A, |p| {
        p.channel_id = B.into();
        Ok(())
    }).is_err());
    assert_eq!(load(&r, A).unwrap().status, "applied");
    assert_eq!(std::fs::read_to_string(project_path(&r, B).unwrap()).unwrap(), b_before, "B untouched");
    // Every source analyzed and every Short made is pinned to A, even when the engine's report says otherwise.
    assert!(m.analyzed.borrow().iter().all(|s| s.channel_id == A));
    assert!(m.made.borrow().iter().all(|(c, _)| c == A));
    pilot_start(&mut a, &Settings::default(), &m, A, &|_| {}).unwrap();
    assert!(pilot_start(&mut a, &Settings::default(), &m, B, &|_| {}).is_err());
    assert!(set_mode(&mut a, "auto", false, B).is_err());
    assert!(m.made.borrow().iter().all(|(c, _)| c == A));
    // The file C reads holds the locked id and the status.
    let raw: Value = serde_json::from_str(&std::fs::read_to_string(project_path(&r, A).unwrap()).unwrap()).unwrap();
    assert_eq!((raw["channelId"].as_str(), raw["status"].as_str()), (Some(A), Some("applied")));
}

#[test]
fn a_hot_genre_with_only_identifying_links_stays_blocked() {
    let r = root("blocked");
    let mut p = start(&r, A, "Chan", "@chan", true).unwrap();
    for i in 0..3 {
        let link = Source { kind: "url".into(), path_or_url: format!("https://www.youtube.com/watch?v=gta6viral{i:02}"), rights: "none".into(), title: "GTA 6 insane".into(), genre: "GTA 6".into(), ..Default::default() };
        let s = add_source(&mut p, link).unwrap();
        assert!(!s.cleared && s.note.contains("needs a cleared file"));
    }
    let mut mc = file_source(&r, "mc.mp4");
    mc.duration = 3600.0;
    add_source(&mut p, mc).unwrap();
    let own = rank::Own { ok: true, shorts: 50, median_views: 500.0, ..Default::default() };
    let public = |g: &str| Some(rank::Public { n: 30, median_views: if g == "gta 6" { 3e6 } else { 3e3 }, window: "30 days".into() });
    let opts = [rank::OptionIn { genre: "GTA 6".into(), format: "detail breakdown".into(), ..Default::default() }, rank::OptionIn { genre: "Minecraft".into(), format: "mechanic breakdown".into(), ..Default::default() }];
    let card = rank::scorecard(&opts, &own, &public, &|g| supply(&p, g), &[]);
    let gta = card["options"].as_array().unwrap().iter().find(|o| o["genre"] == "GTA 6").unwrap().clone();
    assert_eq!(gta["status"], "blocked");
    assert_eq!(gta["supply"]["identifyOnly"], 3);
    assert_eq!(card["best"], "Minecraft + mechanic breakdown");
}

#[test]
fn rights_gates_and_references_are_not_sources() {
    let c = |kind: &str, rights: &str, by: &str, verified: bool| clearance(&Source { kind: kind.into(), path_or_url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(), rights: rights.into(), authorized_by: by.into(), verified, ..Default::default() }).0;
    assert!(c("file", "own", "", false) && c("file", "authorized", "Streamer X, Discord 3 May", false));
    assert!(!c("file", "ccby", "", false), "CC BY needs the YouTube link");
    let link = |u: &str, rights: &str| clearance(&Source { kind: "url".into(), path_or_url: u.into(), rights: rights.into(), verified: true, ..Default::default() });
    assert!(link("https://youtu.be/dQw4w9WgXcQ", "ccby").0);
    assert!(!link("https://www.twitch.tv/videos/123", "own").0 && link("https://kick.com/x/videos/1", "ccby").1.contains("add the file"));
    assert!(!c("file", "authorized", " ", false), "an authorization needs a who");
    assert!(!c("url", "none", "", false) && !c("url", "authorized", "X", true), "a pasted link only identifies a source");
    assert!(!c("url", "ccby", "", false) && c("url", "ccby", "", true), "CC BY only once YouTube confirms it");
    assert!(!c("url", "own", "", false) && c("url", "own", "", true));
    let r = root("refs");
    let mut p = start(&r, A, "Chan", "@chan", true).unwrap();
    p.references.push(style::Reference { url: "https://youtube.com/shorts/viral".into(), status: "available".into(), ..Default::default() });
    p.direction = Some(Direction { genre: "x".into(), format: "y".into(), notes: String::new() });
    assert!(drafts(&mut p, &Settings::default(), &Mock::new(&[90.0]), &|_| {}).unwrap_err().to_string().contains("no cleared sources"));
    assert_eq!(supply(&p, "").cleared, 0);
}

#[test]
fn no_viable_clips_makes_nothing() {
    let r = root("noclips");
    let mut p = start(&r, A, "Chan", "@chan", true).unwrap();
    add_source(&mut p, file_source(&r, "loud.mp4")).unwrap();
    p.direction = Some(Direction { genre: "Minecraft".into(), format: "x".into(), notes: String::new() });
    let m = Mock::new(&[40.0, 55.0, 59.9]);
    drafts(&mut p, &Settings::default(), &m, &|_| {}).unwrap();
    assert!(p.pilot_plan.is_empty() && p.previews.is_empty() && m.made.borrow().is_empty());
    assert!(p.notes.iter().any(|n| n.starts_with("No viable clips")));
    assert!(apply(&mut p, A).is_err(), "nothing to apply");
    // A blocked moment never counts, whatever its fit.
    let mut g = Candidate { fit_score: 99.0, blocked: true, ..Default::default() };
    assert!(g.gated());
    (g.blocked, g.flags) = (false, vec![json!({"severity": "serious", "kind": "music"})]);
    assert!(g.gated());
    assert_eq!(Candidate { fit_score: 0.82, ..Default::default() }.fit(), 82.0);
    // Two good moments: the pilot is two Shorts, not padded to five.
    let mut p = start(&r, B, "Chan", "@chan", true).unwrap();
    add_source(&mut p, file_source(&r, "two.mp4")).unwrap();
    p.direction = Some(Direction { genre: "Minecraft".into(), format: "x".into(), notes: String::new() });
    drafts(&mut p, &Settings::default(), &Mock::new(&[90.0, 20.0, 88.0, 30.0]), &|_| {}).unwrap();
    assert_eq!((p.pilot_plan.len(), p.previews.len()), (2, 2));
}

#[test]
fn a_canceled_conversion_leaves_nothing_applied() {
    let r = root("cancel");
    let (mut p, m) = ready(&r, A, &[90.0, 85.0, 80.0, 75.0, 70.0, 65.0]);
    assert_eq!((p.previews.len(), p.pilot_plan.len()), (3, 5));
    let made = m.made.borrow().len();
    cancel(&mut p).unwrap();
    save(&r, A, &p).unwrap();
    assert_eq!((p.status.as_str(), p.mode.as_str(), p.scheduled, p.auto_on()), ("canceled", "", false, false));
    assert!(apply(&mut p, A).is_err() && pilot_start(&mut p, &Settings::default(), &m, A, &|_| {}).is_err() && set_mode(&mut p, "auto", true, A).is_err());
    assert_eq!(m.made.borrow().len(), made, "no pilot Short made after cancel");
    assert!(p.pilot.is_empty());
    let mut fresh = auto_turn(&mut p, &Settings::default(), &m, 3, &|_| {}, &|t| t.to_vec(), &|_, _| panic!("a canceled project never looks for sources")).unwrap();
    assert!(fresh.is_empty());
    // Starting again starts clean; an applied conversion can't be canceled (it is switched off instead).
    let again = start(&r, A, "Chan", "@chan", true).unwrap();
    assert!(again.status == "draft" && again.sources.is_empty() && again.pilot_plan.is_empty());
    let (mut q, _) = ready(&r, B, &[90.0]);
    apply(&mut q, B).unwrap();
    assert!(cancel(&mut q).is_err());
    fresh.clear();
}

#[test]
fn auto_mode_makes_nothing_below_the_fit_threshold() {
    let r = root("threshold");
    let (mut p, _) = ready(&r, A, &[95.0]);
    apply(&mut p, A).unwrap();
    pilot_start(&mut p, &Settings::default(), &Mock::new(&[]), A, &|_| {}).unwrap();
    set_mode(&mut p, "auto", false, A).unwrap();
    add_source(&mut p, file_source(&r, "new.mp4")).unwrap();
    let low = Mock::new(&[30.0, 59.0, 45.0]);
    let ids = auto_turn(&mut p, &Settings::default(), &low, 3, &|_| {}, &|t| t.to_vec(), &|_, _| {}).unwrap();
    assert!(ids.is_empty() && low.made.borrow().is_empty());
    assert_eq!(low.analyzed.borrow().len(), 1, "the new source was analyzed once");
    // One good moment among filler: only that one, never padded up to the target.
    add_source(&mut p, file_source(&r, "newer.mp4")).unwrap();
    let mixed = Mock::new(&[30.0, 82.0, 40.0]);
    let ids = auto_turn(&mut p, &Settings::default(), &mixed, 3, &|_| {}, &|t| t.to_vec(), &|_, _| {}).unwrap();
    assert_eq!((ids.len(), mixed.made.borrow()[0].1.clone()), (1, vec![1]));
    // Made once only: the next turn finds nothing new.
    assert!(auto_turn(&mut p, &Settings::default(), &mixed, 3, &|_| {}, &|t| t.to_vec(), &|_, _| {}).unwrap().is_empty());
    // A topic already on the channel (the autopilot's de-dup) is left out too.
    add_source(&mut p, file_source(&r, "dup.mp4")).unwrap();
    assert!(auto_turn(&mut p, &Settings::default(), &Mock::new(&[90.0]), 3, &|_| {}, &|_| vec![], &|_, _| {}).unwrap().is_empty());
}

#[test]
fn auto_mode_never_runs_for_channels_that_did_not_opt_in() {
    let r = root("optin");
    let never = |_: &mut Project, _: &dyn Fn(&str)| panic!("no source search for a channel that did not opt in");
    let (mut p, _) = ready(&r, A, &[95.0, 90.0]);
    let m = Mock::new(&[99.0]);
    let run = |p: &mut Project| auto_turn(p, &Settings::default(), &m, 3, &|_| {}, &|t| t.to_vec(), &never).unwrap();
    // A draft, even one with the mode forced, an applied Manual one, and one whose brand update failed.
    p.mode = "auto".into();
    assert!(run(&mut p).is_empty());
    apply(&mut p, A).unwrap();
    pilot_start(&mut p, &Settings::default(), &Mock::new(&[]), A, &|_| {}).unwrap();
    set_mode(&mut p, "manual", true, A).unwrap();
    assert!(!p.auto_on() && run(&mut p).is_empty());
    p.brand_report = json!({"ok": false, "publishing": false});
    assert!(set_mode(&mut p, "auto", false, A).unwrap_err().to_string().contains("brand update reported a failure"));
    p.mode = "auto".into();
    assert!(run(&mut p).is_empty());
    assert!(m.made.borrow().is_empty() && m.analyzed.borrow().is_empty());
    // Opt-ins come after the pilot: not before it started.
    let (mut q, _) = ready(&r, B, &[95.0]);
    apply(&mut q, B).unwrap();
    assert!(set_mode(&mut q, "auto", false, B).is_err());
}

#[test]
fn the_cooldown_queue_holds_and_then_posts() {
    let now = 1_800_000_000;
    let queued = json!({"id": "j1", "title": "t", "status": "draft", "pending_upload": true, "video_id": ""});
    let v = pilot_state(&queued, now + 3600, now);
    assert_eq!(v["state"], "cooldown");
    assert!(v["detail"].as_str().unwrap().contains("posts by itself after YouTube's cooldown"));
    assert_eq!(pilot_state(&queued, 0, now)["detail"], "Waiting in the upload queue: posts on the next queue turn");
    let posted = json!({"id": "j1", "status": "scheduled", "pending_upload": false, "video_id": "abc", "publish_at": youtube::to_rfc3339(now + 7200)});
    assert_eq!(pilot_state(&posted, 0, now)["state"], "scheduled");
    assert_eq!(pilot_state(&json!({"id": "j1", "status": "uploaded", "video_id": "abc"}), 0, now)["state"], "live");
    assert_eq!(pilot_state(&json!({"id": "j2", "status": "draft", "video_id": ""}), 0, now)["state"], "approve");
}

#[test]
fn a_watched_folder_adds_new_files_with_its_rights() {
    let r = root("watch");
    let dir = r.join("drop");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("stream1.mp4"), b"x").unwrap();
    std::fs::write(dir.join("notes.txt"), b"x").unwrap();
    let mut p = start(&r, A, "Chan", "@chan", true).unwrap();
    p.watch = Some(Watch { path: dir.to_string_lossy().into(), rights: "authorized".into(), authorized_by: "Streamer X, email 2 Dec".into(), genre: "Fortnite".into() });
    assert_eq!(scan_watch(&mut p), 1);
    assert_eq!(scan_watch(&mut p), 0, "each file once");
    let s = &p.sources[0];
    assert!(s.cleared && s.rights == "authorized" && s.from == "watch" && s.genre == "Fortnite");
    std::fs::write(dir.join("stream2.MOV"), b"x").unwrap();
    assert_eq!(scan_watch(&mut p), 1);
}

#[test]
fn links_name_their_video() {
    assert_eq!(video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1").as_deref(), Some("dQw4w9WgXcQ"));
    assert_eq!(video_id("https://youtu.be/dQw4w9WgXcQ").as_deref(), Some("dQw4w9WgXcQ"));
    assert_eq!(video_id("https://youtube.com/live/dQw4w9WgXcQ?si=x").as_deref(), Some("dQw4w9WgXcQ"));
    assert_eq!(video_id("https://instagram.com/reel/DgJa2-UPeiL"), None);
}

#[test]
fn a_refused_source_is_not_analyzed_every_turn() {
    struct Refuse(RefCell<usize>);
    impl Engine for Refuse {
        fn analyze(&self, _s: &Settings, _src: &VodSource, _o: &VodOpts, _log: &dyn Fn(&str)) -> Result<VodReport> {
            *self.0.borrow_mut() += 1;
            anyhow::bail!("Creative Commons needs the YouTube link")
        }
        fn make(&self, _s: &Settings, _r: &VodReport, _p: &[usize], _o: &VodOpts, _log: &dyn Fn(&str)) -> Result<Vec<String>> {
            panic!("nothing to make")
        }
    }
    let r = root("refused");
    let (mut p, _) = ready(&r, A, &[95.0]);
    apply(&mut p, A).unwrap();
    pilot_start(&mut p, &Settings::default(), &Mock::new(&[]), A, &|_| {}).unwrap();
    set_mode(&mut p, "auto", false, A).unwrap();
    add_source(&mut p, file_source(&r, "refused.mp4")).unwrap();
    let e = Refuse(RefCell::new(0));
    for _ in 0..3 {
        assert!(auto_turn(&mut p, &Settings::default(), &e, 3, &|_| {}, &|t| t.to_vec(), &|_, _| {}).unwrap().is_empty());
    }
    assert_eq!(*e.0.borrow(), 1);
    assert!(p.sources.iter().any(|s| s.note.contains("Creative Commons needs")));
}
