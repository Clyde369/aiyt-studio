//! Many long videos at once: a queue of VODs whose clips are found one after another in the background (Clips → Long
//! video → Several videos, or automation through `add` and `work`). Saved as vod_queue.json in the config folder, so a
//! restart picks up where it was (each analysis itself also resumes from its source folder).
//!
//! Every item carries its own source, rights and the channel its clips are for (pinned when it was added, never the
//! channel picked in the app when it runs or is made), and its own count, length and layout. The rights gates are the
//! same as for one video (`vod::check_source` when added, then all of `vod::analyze` and `vod::make`): an item that is
//! refused says why, and the rest carry on.

use crate::vod::{self, VodOpts, VodReport, VodSource};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

/// Videos waiting or being looked at, at most.
pub const MAX_OPEN: usize = 100;
/// Finished items kept to look back at (the oldest go first).
const KEEP_DONE: usize = 200;

/// One video to add: where it is, why it may be clipped, which channel it is for (`source.channel_id`), and the
/// count (1-20, 0 = Auto), length and layout of its clips.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct NewItem {
    pub source: VodSource,
    pub opts: VodOpts,
}

/// A queued video. status: waiting | running | done | refused | failed | cancelled.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Item {
    pub id: String,
    pub source: VodSource,
    pub opts: VodOpts,
    pub status: String,
    /// Why it was refused, failed or stopped.
    pub error: String,
    /// The analysis (vod::load_report) once done.
    pub report_id: String,
    pub title: String,
    /// Clips worth making (not blocked) in the report.
    pub found: usize,
    pub added_at: u64,
    pub finished_at: u64,
    /// Cancel was asked for while it ran.
    pub stop: bool,
}

impl Item {
    pub fn open(&self) -> bool {
        self.status == "waiting" || self.status == "running"
    }
}

/// The key `active::stop` uses to stop this item's analysis without stopping anything else.
pub fn work_key(id: &str) -> String {
    format!("vodq-{id}")
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn new_id() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    format!("q{ms}-{}", N.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
}

/// A name to show before the video's own title is known: the file's name, or the link.
fn first_title(src: &VodSource) -> String {
    let p = src.path_or_url.trim();
    if src.kind == "file" {
        p.rsplit(['/', '\\']).next().map(|n| n.rsplit_once('.').map(|x| x.0).unwrap_or(n)).unwrap_or(p).to_string()
    } else {
        p.to_string()
    }
}

/// The video's title from its analysis folder (vod.json), once found.
fn saved_title(report_id: &str) -> Option<String> {
    let out = crate::settings::OUT_DIR.get()?;
    if !report_id.starts_with("vod-") || !report_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out.join("_sources").join(report_id).join("vod.json")).ok()?).ok()?;
    v["title"].as_str().filter(|t| !t.trim().is_empty()).map(str::to_string)
}

/// Rights refusals from the analysis (the link's own details did not back the claim), as opposed to other failures.
fn refusal(msg: &str) -> bool {
    ["can't be downloaded as", "never authorizes", "not one of your linked channels", "choose which of your linked channels", "choose why you may clip"].iter().any(|p| msg.contains(p))
}

/// What became of a finished run.
fn settle(item: &mut Item, r: Result<VodReport>) {
    item.finished_at = now();
    match r {
        Ok(rep) => {
            item.status = "done".into();
            item.error.clear();
            item.found = rep.candidates.iter().filter(|c| !c.blocked).count();
            item.title = saved_title(&rep.id).unwrap_or_else(|| item.title.clone());
            item.report_id = rep.id;
        }
        Err(e) => {
            let msg = format!("{e:#}");
            (item.status, item.error) = if item.stop || msg.contains("cancelled") || msg.contains("removed from the queue") {
                ("cancelled".into(), "Cancelled".into())
            } else if refusal(&msg) {
                ("refused".into(), msg)
            } else {
                ("failed".into(), msg)
            };
        }
    }
    item.stop = false;
}

/// The queue file; every change is read, made and written as one step.
pub struct Store {
    path: PathBuf,
}

static LOCK: Mutex<()> = Mutex::new(());

impl Store {
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Store { path: path.into() }
    }

    /// The app's queue (config folder).
    pub fn open() -> Self {
        Self::at(crate::settings::config_dir().join("vod_queue.json"))
    }

    fn read(&self) -> Vec<Item> {
        std::fs::read_to_string(&self.path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    fn edit<T>(&self, f: impl FnOnce(&mut Vec<Item>) -> Result<T>) -> Result<T> {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut items = self.read();
        let out = f(&mut items)?;
        crate::settings::write_atomic(&self.path, &serde_json::to_string_pretty(&items)?)?;
        Ok(out)
    }

    pub fn list(&self) -> Vec<Item> {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.read()
    }

    /// Adds videos (each checked against the rights gates that need nothing downloaded: one that fails is kept as
    /// refused, with the reason). The same video for the same channel already waiting is not added twice. Returns the
    /// items added. `linked`: the ids of your linked channels.
    pub fn add(&self, new: Vec<NewItem>, linked: &[String]) -> Result<Vec<Item>> {
        if new.is_empty() {
            bail!("add at least one video");
        }
        self.edit(|items| {
            let mut added = vec![];
            for n in new {
                let mut src = n.source;
                src.path_or_url = src.path_or_url.trim().to_string();
                if src.path_or_url.is_empty() || src.path_or_url.len() > 2000 {
                    continue;
                }
                if items.iter().chain(added.iter()).any(|i: &Item| i.open() && i.source.kind == src.kind && i.source.path_or_url == src.path_or_url && i.source.channel_id == src.channel_id) {
                    continue;
                }
                if items.iter().filter(|i| i.open()).count() + added.iter().filter(|i: &&Item| i.open()).count() >= MAX_OPEN {
                    bail!("the queue holds up to {MAX_OPEN} videos at once: let some finish first");
                }
                let mut opts = n.opts;
                opts.count = opts.count.min(vod::MAX_CLIPS as u32);
                let (status, error) = match vod::check_source(&src, linked) {
                    Ok(()) => ("waiting".to_string(), String::new()),
                    Err(e) => ("refused".to_string(), format!("{e:#}")),
                };
                let finished_at = if status == "refused" { now() } else { 0 };
                added.push(Item { id: new_id(), title: first_title(&src), source: src, opts, status, error, added_at: now(), finished_at, ..Default::default() });
            }
            items.extend(added.iter().cloned());
            // Only the newest finished items are kept.
            let done: Vec<usize> = (0..items.len()).filter(|i| !items[*i].open()).collect();
            if done.len() > KEEP_DONE {
                let mut old: Vec<usize> = done.clone();
                old.sort_by_key(|i| items[*i].finished_at);
                let drop: std::collections::HashSet<String> = old[..done.len() - KEEP_DONE].iter().map(|i| items[*i].id.clone()).collect();
                items.retain(|i| !drop.contains(&i.id));
            }
            Ok(added)
        })
    }

    /// Cancel one item: a waiting one is cancelled at once; a running one is asked to stop (its analysis stops at its
    /// next step and the item ends as cancelled). Returns the item's status afterwards.
    pub fn cancel(&self, id: &str) -> Result<String> {
        let status = self.edit(|items| {
            let Some(i) = items.iter_mut().find(|i| i.id == id) else { bail!("that video is no longer in the queue") };
            match i.status.as_str() {
                "waiting" => {
                    (i.status, i.error, i.finished_at) = ("cancelled".into(), "Cancelled".into(), now());
                }
                "running" => i.stop = true,
                _ => {}
            }
            Ok(i.status.clone())
        })?;
        if status == "running" {
            crate::active::stop(&work_key(id), false);
        }
        Ok(status)
    }

    /// Takes a finished (or cancelled) item off the list. A running one must be cancelled first.
    pub fn remove(&self, id: &str) -> Result<()> {
        self.edit(|items| {
            if items.iter().any(|i| i.id == id && i.status == "running") {
                bail!("cancel it first: its clips are being found right now");
            }
            items.retain(|i| i.id != id);
            Ok(())
        })
    }

    /// Takes every finished item off the list.
    pub fn clear_finished(&self) -> Result<()> {
        self.edit(|items| {
            items.retain(Item::open);
            Ok(())
        })
    }

    /// After a restart: what was running waits again (or ends as cancelled if Cancel was pressed). Returns how many wait.
    pub fn resume(&self) -> Result<usize> {
        self.edit(|items| {
            for i in items.iter_mut().filter(|i| i.status == "running") {
                if i.stop {
                    (i.status, i.error, i.stop, i.finished_at) = ("cancelled".into(), "Cancelled".into(), false, now());
                } else {
                    i.status = "waiting".into();
                }
            }
            Ok(items.iter().filter(|i| i.status == "waiting").count())
        })
    }

    /// The next item to look at, oldest first.
    pub fn peek(&self) -> Option<Item> {
        self.list().into_iter().find(|i| i.status == "waiting")
    }

    /// Takes the next waiting item for a run (it shows as running).
    fn claim_next(&self) -> Result<Option<Item>> {
        self.edit(|items| {
            Ok(items.iter_mut().find(|i| i.status == "waiting").map(|i| {
                (i.status, i.stop) = ("running".into(), false);
                i.error.clear();
                i.clone()
            }))
        })
    }

    fn finish(&self, id: &str, r: Result<VodReport>) -> Result<()> {
        self.edit(|items| {
            if let Some(i) = items.iter_mut().find(|i| i.id == id) {
                settle(i, r);
            }
            Ok(())
        })
    }
}

/// Starts the app's worker (set at start-up), which runs `work` in the background.
pub static STARTER: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// For automation (e.g. the Faceless autopilot) and the Clips page: adds videos, each for the channel in its
/// `source.channel_id`, with the same rights gates as one video; refused ones are kept with the reason. Returns the items
/// added. Call `start` to find their clips; each done item's `report_id` then goes to vod::make (or vod_make_many).
pub fn add(items: Vec<NewItem>) -> Result<Vec<Item>> {
    let linked: Vec<String> = crate::settings::channels().into_iter().map(|c| c.id).collect();
    Store::open().add(items, &linked)
}

/// Finds the clips of every waiting video in the background (no-op if that already runs, or before the app started).
#[allow(dead_code)] // the automation entry point (the Faceless autopilot calls it later); the page uses vod_queue_start
pub fn start() {
    if let Some(f) = STARTER.get() {
        f();
    }
}

/// Runs the queue until nothing waits: each item in its turn (`turn`: waits for the app's heavy-task queue and holds
/// that turn while the guard it returns lives), then `analyze`. Both run with the thread pinned to the item's own
/// channel. `changed` after every change of status. Returns how many were done.
pub fn work<G>(store: &Store, turn: &dyn Fn(&Item) -> Result<G>, analyze: &dyn Fn(&Item) -> Result<VodReport>, changed: &dyn Fn()) -> usize {
    let mut done = 0;
    while let Some(next) = store.peek() {
        let held = {
            let _pin = crate::settings::pin_channel(&next.source.channel_id);
            turn(&next)
        };
        let held = match held {
            Ok(g) => g,
            Err(e) => {
                // Taken out of the app's queue, or this computer can't make clips: that item ends, the rest carry on.
                let ended = store.edit(|items| {
                    if let Some(i) = items.iter_mut().find(|i| i.id == next.id && i.status == "waiting") {
                        settle(i, Err(e));
                    }
                    Ok(())
                });
                changed();
                if ended.is_err() {
                    break; // the queue can't be saved: stop rather than go round again
                }
                continue;
            }
        };
        // Cancelled while it waited its turn: the turn goes to the next one instead.
        let Ok(Some(item)) = store.claim_next() else { break };
        changed();
        let r = {
            let _pin = crate::settings::pin_channel(&item.source.channel_id);
            match crate::active::start(&work_key(&item.id)) {
                Ok(_work) => analyze(&item),
                Err(e) => Err(e),
            }
        };
        drop(held);
        if r.is_ok() {
            done += 1;
        }
        if store.finish(&item.id, r).is_err() {
            break;
        }
        changed();
    }
    done
}

/// One made batch per report: (the report's channel, the new clip jobs), and the reports that could not be made, with
/// why. Each is made for its own report's channel (pinned while it is made); `make` is vod::make in the app.
pub fn make_jobs(batches: &[(String, Vec<usize>, VodOpts)], make: &dyn Fn(&VodReport, &[usize], &VodOpts) -> Result<Vec<String>>) -> (Vec<(String, Vec<String>)>, Vec<(String, String)>) {
    let (mut made, mut failed) = (vec![], vec![]);
    for (rid, picks, opts) in batches {
        let r = vod::load_report(rid).and_then(|rep| {
            let _pin = crate::settings::pin_channel(&rep.source.channel_id);
            make(&rep, picks, opts).map(|ids| (rep.source.channel_id.clone(), ids))
        });
        match r {
            Ok(x) => made.push(x),
            Err(e) => failed.push((rid.clone(), format!("{e:#}"))),
        }
    }
    (made, failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("aiyt-vodq-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("vod_queue.json")
    }

    fn link(url: &str, rights: &str, ch: &str) -> NewItem {
        NewItem { source: VodSource { kind: "url".into(), path_or_url: url.into(), rights: rights.into(), authorized_by: None, channel_id: ch.into(), ..Default::default() }, opts: VodOpts { count: 2, length: "30-45".into(), layout: "blur".into(), ..Default::default() } }
    }

    fn report(id: &str) -> VodReport {
        let c = |blocked| vod::Candidate { fit_score: 60, blocked, ..Default::default() };
        VodReport { id: id.into(), candidates: vec![c(false), c(false), c(true)], ..Default::default() }
    }

    fn linked() -> Vec<String> {
        vec!["c1".into(), "c2".into()]
    }

    #[test]
    fn adds_persists_and_refuses_per_item() {
        let p = temp("add");
        let s = Store::at(&p);
        let added = s
            .add(
                vec![
                    link("https://www.youtube.com/watch?v=aaa", "ccby", "c1"),
                    // A link never authorizes downloading someone else's video: refused, with the reason, at once.
                    link("https://www.youtube.com/watch?v=bbb", "authorized", "c1"),
                    // Not one of the linked channels.
                    link("https://www.youtube.com/watch?v=ccc", "ccby", "zz"),
                    // A Twitch link can't be checked as Creative Commons.
                    link("https://www.twitch.tv/videos/1", "ccby", "c2"),
                    link("https://www.youtube.com/watch?v=ddd", "own", "c2"),
                    // The same video for the same channel, while still waiting: not added twice.
                    link("https://www.youtube.com/watch?v=aaa", "ccby", "c1"),
                ],
                &linked(),
            )
            .unwrap();
        let st: Vec<&str> = added.iter().map(|i| i.status.as_str()).collect();
        assert_eq!(st, ["waiting", "refused", "refused", "refused", "waiting"]);
        assert!(added[1].error.contains("never authorizes"), "{}", added[1].error);
        assert!(added[2].error.contains("linked channels"), "{}", added[2].error);
        assert!(added[3].error.contains("Twitch"), "{}", added[3].error);
        // Saved: a new Store on the same file (the app restarted) sees the same queue, in order.
        let again = Store::at(&p).list();
        assert_eq!(again.len(), 5);
        assert_eq!(again.iter().map(|i| i.id.clone()).collect::<Vec<_>>(), added.iter().map(|i| i.id.clone()).collect::<Vec<_>>());
        assert_eq!(again[0].opts.count, 2);
        assert_eq!(again[0].title, "https://www.youtube.com/watch?v=aaa");
        // A count above 20 is kept at 20; nothing to add is an error.
        let mut big = link("https://www.youtube.com/watch?v=eee", "ccby", "c1");
        big.opts.count = 99;
        assert_eq!(s.add(vec![big], &linked()).unwrap()[0].opts.count, 20);
        assert!(s.add(vec![], &linked()).is_err());
    }

    #[test]
    fn a_refused_item_does_not_block_the_others_and_each_runs_for_its_own_channel() {
        let p = temp("run");
        let s = Store::at(&p);
        s.add(
            vec![
                link("https://www.youtube.com/watch?v=one", "ccby", "c1"),
                link("https://www.youtube.com/watch?v=two", "authorized", "c1"),
                link("https://www.youtube.com/watch?v=nocc", "ccby", "c2"),
                link("https://www.youtube.com/watch?v=three", "own", "c2"),
            ],
            &linked(),
        )
        .unwrap();
        let seen = RefCell::new(vec![]);
        let turns = RefCell::new(vec![]);
        let changes = RefCell::new(0);
        let done = work(
            &s,
            &|i: &Item| {
                turns.borrow_mut().push((i.source.path_or_url.clone(), crate::settings::active_channel()));
                Ok(())
            },
            &|i: &Item| {
                // Pinned to the item's channel, whatever the app has picked.
                seen.borrow_mut().push((i.source.path_or_url.clone(), crate::settings::active_channel()));
                if i.source.path_or_url.ends_with("nocc") {
                    // What vod::analyze says when YouTube does not mark the link Creative Commons.
                    bail!("YouTube does not mark this video Creative Commons (CC BY), so it can't be downloaded as CC");
                }
                Ok(report(&format!("vod-{}", i.source.path_or_url.rsplit('=').next().unwrap())))
            },
            &|| *changes.borrow_mut() += 1,
        );
        assert_eq!(done, 2);
        assert_eq!(
            *seen.borrow(),
            vec![("https://www.youtube.com/watch?v=one".to_string(), "c1".to_string()), ("https://www.youtube.com/watch?v=nocc".into(), "c2".into()), ("https://www.youtube.com/watch?v=three".into(), "c2".into())]
        );
        assert!(turns.borrow().iter().all(|(u, c)| (u.ends_with("one") && c == "c1") || (!u.ends_with("one") && c == "c2")), "{:?}", turns.borrow());
        // Back to no pin once it is done.
        assert_eq!(crate::settings::active_channel(), crate::settings::selected_channel());
        let l = s.list();
        let by = |u: &str| l.iter().find(|i| i.source.path_or_url.ends_with(u)).unwrap().clone();
        assert_eq!((by("one").status.as_str(), by("one").report_id.as_str(), by("one").found), ("done", "vod-one", 2));
        assert_eq!(by("two").status, "refused");
        assert_eq!(by("nocc").status, "refused");
        assert!(by("nocc").error.contains("Creative Commons"));
        assert_eq!(by("three").status, "done");
        assert_eq!(by("three").source.channel_id, "c2");
        assert_eq!(*changes.borrow(), 6); // running + done, three times
    }

    #[test]
    fn resume_puts_a_run_cut_short_back_in_line() {
        let p = temp("resume2");
        let s = Store::at(&p);
        s.add(vec![link("https://www.youtube.com/watch?v=r1", "ccby", "c1"), link("https://www.youtube.com/watch?v=r2", "ccby", "c1"), link("https://www.youtube.com/watch?v=r3", "ccby", "c1")], &linked()).unwrap();
        // First run: r1 done, then the process dies while r2 runs (simulated by a panic caught here).
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            work(
                &s,
                &|_: &Item| Ok(()),
                &|i: &Item| {
                    if i.source.path_or_url.ends_with("r2") {
                        panic!("app quit");
                    }
                    Ok(report("vod-r1"))
                },
                &|| {},
            )
        }));
        assert!(r.is_err());
        // "Restart": a new Store on the same file.
        let s = Store::at(&p);
        let l = s.list();
        assert_eq!(l.iter().map(|i| i.status.as_str()).collect::<Vec<_>>(), ["done", "running", "waiting"]);
        assert_eq!(s.resume().unwrap(), 2);
        let order = RefCell::new(vec![]);
        let done = work(
            &s,
            &|_: &Item| Ok(()),
            &|i: &Item| {
                order.borrow_mut().push(i.source.path_or_url.clone());
                Ok(report(&format!("vod-{}", &i.source.path_or_url[i.source.path_or_url.len() - 2..])))
            },
            &|| {},
        );
        assert_eq!(done, 2);
        assert_eq!(*order.borrow(), ["https://www.youtube.com/watch?v=r2", "https://www.youtube.com/watch?v=r3"]); // r1 is not redone
        assert!(s.list().iter().all(|i| i.status == "done"));
    }

    #[test]
    fn cancel_stops_one_item_only() {
        let p = temp("cancel");
        let s = Store::at(&p);
        let added = s.add(vec![link("https://www.youtube.com/watch?v=c1", "ccby", "c1"), link("https://www.youtube.com/watch?v=c2", "ccby", "c1"), link("https://www.youtube.com/watch?v=c3", "ccby", "c1")], &linked()).unwrap();
        // A waiting one is cancelled at once and never runs.
        assert_eq!(s.cancel(&added[2].id).unwrap(), "cancelled");
        let ran = RefCell::new(vec![]);
        let done = work(
            &s,
            &|_: &Item| Ok(()),
            &|i: &Item| {
                ran.borrow_mut().push(i.source.path_or_url.clone());
                if i.source.path_or_url.ends_with("c1") {
                    // Cancel pressed while it runs: the analysis notices at its next step (llm::check_cancel).
                    assert_eq!(s.cancel(&i.id).unwrap(), "running");
                    // (llm::cancelled() and check_cancel() see this too; the global Cancel flag is left alone.)
                    assert!(crate::active::stopped(), "this item's work is told to stop");
                    bail!("cancelled");
                }
                assert!(!crate::active::stopped(), "the next item starts fresh");
                Ok(report("vod-c2"))
            },
            &|| {},
        );
        assert_eq!(done, 1);
        assert_eq!(ran.borrow().len(), 2);
        let l = s.list();
        assert_eq!(l.iter().map(|i| i.status.as_str()).collect::<Vec<_>>(), ["cancelled", "done", "cancelled"]);
        assert!(!l[0].stop);
        // Finished ones can be taken off the list; a running one can't.
        s.remove(&added[0].id).unwrap();
        assert_eq!(s.list().len(), 2);
        s.clear_finished().unwrap();
        assert!(s.list().is_empty());
        assert!(s.cancel("nope").is_err());
    }

    #[test]
    fn taken_out_of_the_app_queue_ends_that_item_only() {
        let p = temp("turn");
        let s = Store::at(&p);
        s.add(vec![link("https://www.youtube.com/watch?v=t1", "ccby", "c1"), link("https://www.youtube.com/watch?v=t2", "ccby", "c1")], &linked()).unwrap();
        let done = work(&s, &|i: &Item| if i.source.path_or_url.ends_with("t1") { bail!("removed from the queue") } else { Ok(()) }, &|_: &Item| Ok(report("vod-t2")), &|| {});
        assert_eq!(done, 1);
        assert_eq!(s.list().iter().map(|i| i.status.as_str()).collect::<Vec<_>>(), ["cancelled", "done"]);
    }

    #[test]
    fn a_file_title_is_its_name() {
        let f = VodSource { kind: "file".into(), path_or_url: "C:\\Videos\\Night run.part2.mp4".into(), ..Default::default() };
        assert_eq!(first_title(&f), "Night run.part2");
        let f = VodSource { kind: "file".into(), path_or_url: "/Users/me/Movies/stream".into(), ..Default::default() };
        assert_eq!(first_title(&f), "stream");
    }
}

/// A real run of the queue in a temp folder (nothing of the app's own folders is written): queues the CC BY links in
/// AIYT_VODQ_URLS (comma separated), finds the clips of each one after another, then makes AIYT_VODQ_PER clips of each
/// with Make all selected's path (make_jobs). Outputs (clips, a frame of each, the queue and reports) go to AIYT_VODQ_OUT.
/// cargo test vodq_real -- --ignored --nocapture
#[cfg(test)]
#[test]
#[ignore]
fn vodq_real() {
    use crate::settings::{self, Settings};
    use std::fs;
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
    let tmp = PathBuf::from(env("AIYT_VODQ_TMP", "/tmp/aiyt-clipbatch-real"));
    let _ = settings::OUT_DIR.set(tmp.join("out"));
    let _ = settings::CONFIG_DIR.set(tmp.join("cfg"));
    fs::create_dir_all(tmp.join("out")).unwrap();
    fs::create_dir_all(tmp.join("cfg")).unwrap();
    // The app's settings, read only (writer, voice): copied into the temp folder.
    let real = PathBuf::from(std::env::var("HOME").unwrap()).join("Library/Application Support/com.aiyt.studio/settings.json");
    if real.exists() && !tmp.join("cfg/settings.json").exists() {
        fs::copy(&real, tmp.join("cfg/settings.json")).unwrap();
    }
    let channel = env("AIYT_VODQ_CHANNEL", "UCqueueTest");
    settings::save_channels(&[settings::ChannelEntry { id: channel.clone(), title: "Queue test".into(), ..Default::default() }]).unwrap();
    let per: usize = env("AIYT_VODQ_PER", "2").parse().unwrap();
    let out = PathBuf::from(env("AIYT_VODQ_OUT", "/tmp/aiyt-clipbatch-real/result"));
    fs::create_dir_all(&out).unwrap();
    let log = |m: &str| println!("{m}");
    let s = || {
        let mut s = Settings::load();
        s.image_model = "chatgpt".into();
        s
    };
    let items: Vec<NewItem> = env("AIYT_VODQ_URLS", "")
        .split(',')
        .filter(|u| !u.trim().is_empty())
        .map(|u| NewItem {
            source: VodSource { kind: "url".into(), path_or_url: u.trim().into(), rights: "ccby".into(), authorized_by: None, channel_id: channel.clone(), ..Default::default() },
            opts: VodOpts { count: per as u32, length: env("AIYT_VODQ_LENGTH", "30-45"), layout: env("AIYT_VODQ_LAYOUT", "blur"), ..Default::default() },
        })
        .collect();
    assert!(!items.is_empty(), "set AIYT_VODQ_URLS");
    let q = Store::open();
    let added = add(items).unwrap();
    println!("queued: {:?}", added.iter().map(|i| (&i.title, &i.status)).collect::<Vec<_>>());
    let t0 = std::time::Instant::now();
    let done = work(&q, &|_| Ok(()), &|i| vod::analyze(&s(), &i.source, &i.opts, &|m| println!("[{}] {m}", i.title.chars().take(40).collect::<String>())), &|| {
        println!("queue: {:?}", q.list().iter().map(|i| format!("{} {}", i.status, i.title.chars().take(40).collect::<String>())).collect::<Vec<_>>());
    });
    println!("analysed {done} in {:.0} s", t0.elapsed().as_secs_f64());
    fs::write(out.join("queue.json"), serde_json::to_string_pretty(&q.list()).unwrap()).unwrap();
    let batches: Vec<(String, Vec<usize>, VodOpts)> = q
        .list()
        .into_iter()
        .filter(|i| i.status == "done")
        .map(|i| {
            let r = vod::load_report(&i.report_id).unwrap();
            fs::write(out.join(format!("{}-report.json", i.report_id)), serde_json::to_string_pretty(&r).unwrap()).unwrap();
            ((i.report_id.clone()), (0..r.candidates.len()).filter(|k| !r.candidates[*k].blocked).take(per).collect(), i.opts.clone())
        })
        .collect();
    let (mut made, failed) = make_jobs(&batches, &|r, picks, o| vod::make(&s(), r, picks, o, &log));
    println!("made {made:?}, failed {failed:?}");
    // Clips of an earlier run to make again (e.g. a section download YouTube cut short): AIYT_VODQ_REBUILD=<job id>,…
    for id in env("AIYT_VODQ_REBUILD", "").split(',').filter(|x| !x.trim().is_empty()) {
        let _ = fs::remove_file(crate::pipeline::job_dir(id.trim()).unwrap().join("section.mp4"));
        made.push((channel.clone(), vec![id.trim().to_string()]));
    }
    for (ch, ids) in &made {
        let _pin = settings::pin_channel(ch);
        for id in ids {
            let st = crate::pipeline::load_state(id).unwrap();
            assert_eq!(st.channel_id, channel, "each clip is for its item's channel");
            if let Err(e) = crate::pipeline::build_job(&s(), id, &log) {
                println!("clip {id} failed: {e:#}");
                continue;
            }
            let dir = crate::pipeline::job_dir(id).unwrap();
            let name = format!("{}-part{}", st.vod, st.part);
            let _ = fs::copy(dir.join("short.mp4"), out.join(format!("{name}.mp4")));
            let _ = fs::copy(dir.join("script.json"), out.join(format!("{name}-text.json")));
            let _ = fs::copy(dir.join("job.json"), out.join(format!("{name}-job.json")));
            let _ = crate::media::ffmpeg(&out, &["-ss", "3", "-i", &format!("{name}.mp4"), "-frames:v", "1", "-y", &format!("{name}-frame.png")]);
        }
    }
}
