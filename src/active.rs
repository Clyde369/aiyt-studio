//! What is being done to which short right now (made, uploaded), so one short can be stopped or deleted in the middle of
//! it without stopping the others.

use anyhow::{bail, Result};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

#[derive(Default)]
struct Work {
    note: String,
    stop: bool,
    delete: bool,
}

static WORK: Mutex<BTreeMap<String, Work>> = Mutex::new(BTreeMap::new());

thread_local! {
    static JOB: RefCell<String> = const { RefCell::new(String::new()) };
}

fn lock() -> MutexGuard<'static, BTreeMap<String, Work>> {
    WORK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Held while a short is worked on; the thread's checks (`stopped`) are about this short.
pub struct Guard(String);

pub fn start(id: &str) -> Result<Guard> {
    let mut w = lock();
    if w.contains_key(id) {
        bail!("this short is already being worked on");
    }
    w.insert(id.into(), Work::default());
    JOB.with(|j| *j.borrow_mut() = id.into());
    Ok(Guard(id.into()))
}

impl Drop for Guard {
    fn drop(&mut self) {
        JOB.with(|j| j.borrow_mut().clear());
        // Erased while it still counts as active, so nothing else can start on it in between.
        if lock().get(&self.0).is_some_and(|w| w.delete) {
            // Never throws away the record of a video that did, or may have, reached YouTube.
            let open = crate::pipeline::job_dir(&self.0).is_ok_and(|d| d.join(crate::youtube::UNFINISHED).exists());
            if !open && crate::pipeline::load_state(&self.0).is_ok_and(|st| st.video_id.is_empty()) {
                let _ = crate::pipeline::erase(&self.0);
            }
        }
        lock().remove(&self.0);
    }
}

/// What to show on the card of the short this thread works on.
pub fn note(text: &str) {
    JOB.with(|j| {
        if let Some(w) = lock().get_mut(j.borrow().as_str()) {
            w.note = text.into();
        }
    });
}

/// (what is being done, whether it is being deleted); None = nothing is being done to it.
pub fn state(id: &str) -> Option<(String, bool)> {
    lock().get(id).map(|w| (if w.stop { "Stopping…".into() } else { w.note.clone() }, w.delete))
}

/// Asks the work on this short to stop (and the short to be deleted then). False = nothing is being done to it.
pub fn stop(id: &str, delete: bool) -> bool {
    match lock().get_mut(id) {
        Some(w) => {
            w.stop = true;
            w.delete |= delete;
            true
        }
        None => false,
    }
}

/// The short this thread works on was asked to stop.
pub fn stopped() -> bool {
    JOB.with(|j| lock().get(j.borrow().as_str()).is_some_and(|w| w.stop))
}

#[cfg(test)]
#[test]
fn one_short_is_stopped_not_the_others() {
    assert!(!stop("act-a", false) && !stopped());
    let a = start("act-a").unwrap();
    assert!(start("act-a").is_err()); // never two at once on one short
    note("Uploading 5%");
    assert_eq!(state("act-a"), Some(("Uploading 5%".into(), false)));
    assert!(!std::thread::spawn(|| { let _b = start("act-b").unwrap(); stop("act-a", false); stopped() }).join().unwrap());
    assert!(stopped() && state("act-a").unwrap().0 == "Stopping…");
    drop(a);
    assert!(!stopped() && state("act-a").is_none());
    let _again = start("act-a").unwrap();
    assert!(!stopped()); // a new try starts fresh
}
