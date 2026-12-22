//! Tests of [`crate::photos_readback`]: `photos.uploaded` answers what the host lists,
//! `photos.fetch` runs the host's download as a job (items in the answer with `wait`, the folder
//! and bytes in `jobs.list`, stopped by `jobs.cancel`), both are disabled with the host's reason,
//! and hostile parameters are refused before the host is asked or a job starts.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::*;

/// A host that reads back: it lists one album's items and "downloads" every id it is given.
#[derive(Default)]
struct Fake {
    /// An uploader without reading back (the trait's default).
    no_readback: bool,
    /// The album permissions are missing: this is why.
    albums_not_ready: Option<String>,
    /// `fetch` waits to be cancelled.
    hang: bool,
    /// `fetch` fails with this.
    fail: Option<String>,
    /// `(what, args)` of every call.
    calls: Mutex<Vec<(String, Value)>>,
}

impl PhotosUploader for Fake {
    fn ready(&self) -> std::result::Result<(), String> {
        Ok(())
    }
    fn upload(&self, _: &str, _: Option<&str>, _: &filmcraft_export::Progress) -> std::result::Result<Value, String> {
        Err("no uploads in these tests".into())
    }
    fn albums_ready(&self) -> std::result::Result<(), String> {
        self.albums_not_ready.clone().map_or(Ok(()), Err)
    }
    fn readback(&self) -> Option<&dyn PhotosReadback> {
        if self.no_readback { None } else { Some(self) }
    }
}

impl PhotosReadback for Fake {
    fn uploaded(&self, album: &str) -> std::result::Result<Value, String> {
        self.calls.lock().unwrap().push(("uploaded".into(), json!({"album": album})));
        if album == "Missing" {
            return Err("FilmCraft has made no album `Missing`".into());
        }
        Ok(json!({
            "album": {"id": "AF1QipAlbum", "title": album},
            "items": [{"id": "AF1QipItem1", "filename": "card.png", "mimeType": "image/png", "creationTime": "2026-12-06T10:00:00Z"}],
            "complete": true, "skipped": 0,
        }))
    }

    fn fetch(&self, ids: &[String], out: Option<&str>, progress: &filmcraft_export::Progress) -> std::result::Result<Value, String> {
        self.calls.lock().unwrap().push(("fetch".into(), json!({"ids": ids, "out": out})));
        if let Some(e) = &self.fail {
            return Err(e.clone());
        }
        if self.hang {
            for _ in 0..1000 {
                if progress.cancel.load(Ordering::Relaxed) {
                    return Err("cancelled".into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            return Err("never cancelled".into());
        }
        let folder = out.unwrap_or("/data/google-photos/fetched/1");
        let mut items = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            progress.done.store(i as u64 + 1, Ordering::Relaxed);
            items.push(json!({"id": id, "path": format!("{folder}/item{i}.mp4"), "bytes": 100, "mimeType": "video/mp4"}));
        }
        Ok(json!({"folder": folder, "items": items, "failed": []}))
    }
}

fn session(fake: Fake) -> (Session, Arc<Fake>) {
    let mut s = Session::default();
    let fake = Arc::new(fake);
    s.photos = Some(fake.clone());
    (s, fake)
}

fn job_entry(s: &mut Session, job: u64) -> Value {
    let jobs = s.execute("jobs.list", json!({})).unwrap();
    jobs.as_array().unwrap().iter().find(|j| j["id"] == job).cloned().unwrap()
}

fn wait_finished(s: &mut Session, job: u64) -> Value {
    for _ in 0..2000 {
        let j = job_entry(s, job);
        if j["finished"] == true {
            return j;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("job {job} never finished");
}

fn enabled(s: &mut Session, id: &str) -> Value {
    let listed = s.execute("command.list", json!({})).unwrap();
    listed.as_array().unwrap().iter().find(|c| c["id"] == id).cloned().unwrap()["enabled"].clone()
}

const COMMANDS: [&str; 2] = ["photos.uploaded", "photos.fetch"];

fn good_params() -> Value {
    json!({"album": "AutoCut backup test", "mediaItemIds": ["AF1QipItem1"]})
}

#[test]
fn disabled_with_the_hosts_reason() {
    // no uploader at all
    let mut s = Session::default();
    for id in COMMANDS {
        let e = s.execute(id, good_params()).unwrap_err().to_string();
        assert!(e.contains("not available"), "{id}: {e}");
        assert_eq!(enabled(&mut s, id), false, "{id}");
    }
    // an uploader that does not read back
    let (mut s, fake) = session(Fake { no_readback: true, ..Default::default() });
    for id in COMMANDS {
        let e = s.execute(id, good_params()).unwrap_err().to_string();
        assert!(e.contains("not available"), "{id}: {e}");
        assert_eq!(enabled(&mut s, id), false, "{id}");
    }
    assert!(fake.calls.lock().unwrap().is_empty());
    // signed in without the album permissions: the reason names the fix
    let why = "Google Photos needs your consent: run `filmcraft-cli photos auth --albums`";
    let (mut s, fake) = session(Fake { albums_not_ready: Some(why.into()), ..Default::default() });
    for id in COMMANDS {
        let e = s.execute(id, good_params()).unwrap_err().to_string();
        assert!(e.contains("photos auth --albums"), "{id}: {e}");
        assert_eq!(enabled(&mut s, id), false, "{id}");
    }
    assert!(fake.calls.lock().unwrap().is_empty() && s.jobs.is_empty());
    // ready
    let (mut s, _) = session(Fake::default());
    for id in COMMANDS {
        assert_eq!(enabled(&mut s, id), true, "{id}");
    }
}

#[test]
fn uploaded_answers_what_the_host_lists() {
    let (mut s, fake) = session(Fake::default());
    let r = s.execute("photos.uploaded", json!({"album": "  AutoCut backup test "})).unwrap();
    assert_eq!(r["album"]["title"], "AutoCut backup test", "{r}");
    assert_eq!(r["items"][0]["filename"], "card.png");
    assert_eq!(fake.calls.lock().unwrap().as_slice(), [("uploaded".to_string(), json!({"album": "AutoCut backup test"}))]);
    let e = s.execute("photos.uploaded", json!({"album": "Missing"})).unwrap_err().to_string();
    assert!(e.contains("photos.uploaded") && e.contains("no album `Missing`"), "{e}");
    assert!(s.jobs.is_empty(), "a listing is no job");
}

#[test]
fn hostile_parameters_reach_no_host_and_start_no_job() {
    let (mut s, fake) = session(Fake::default());
    let long_title = "t".repeat(MAX_ALBUM_CHARS + 1);
    for (p, want) in [
        (json!({}), "need `album`"),
        (json!({"album": ""}), "need `album`"),
        (json!({"album": "   "}), "need `album`"),
        (json!({"album": null}), "need `album`"),
        (json!({"album": 5}), "must be a string"),
        (json!({"album": ["Robots"]}), "must be a string"),
        (json!({"album": long_title}), "at most 500"),
    ] {
        let e = s.execute("photos.uploaded", p.clone()).unwrap_err().to_string();
        assert!(e.contains(want), "{p}: {e}");
    }
    let too_many: Vec<String> = (0..MAX_FETCH_ITEMS + 1).map(|i| format!("AF1Qip{i}")).collect();
    let long_id = "a".repeat(MAX_ID_CHARS + 1);
    let long_out = "/x".repeat(MAX_PATH_CHARS);
    for (p, want) in [
        (json!({}), "need `mediaItemIds`"),
        (json!({"mediaItemIds": null}), "need `mediaItemIds`"),
        (json!({"mediaItemIds": []}), "is empty"),
        (json!({"mediaItemIds": "AF1QipItem1"}), "must be a list"),
        (json!({"mediaItemIds": {"id": "AF1QipItem1"}}), "must be a list"),
        (json!({"mediaItemIds": [5]}), "media item id"),
        (json!({"mediaItemIds": [""]}), "media item id"),
        (json!({"mediaItemIds": ["a b"]}), "media item id"),
        (json!({"mediaItemIds": ["../../etc"]}), "media item id"),
        (json!({"mediaItemIds": ["AF1Qip?x=1"]}), "media item id"),
        (json!({"mediaItemIds": ["AF1QipItem1", long_id]}), "media item id"),
        (json!({"mediaItemIds": too_many}), "at most 20000"),
        (json!({"mediaItemIds": ["AF1QipItem1"], "out": ""}), "`out` is empty"),
        (json!({"mediaItemIds": ["AF1QipItem1"], "out": "  "}), "`out` is empty"),
        (json!({"mediaItemIds": ["AF1QipItem1"], "out": 3}), "must be a folder path"),
        (json!({"mediaItemIds": ["AF1QipItem1"], "out": "/tmp/a\u{0}b"}), "not a usable folder"),
        (json!({"mediaItemIds": ["AF1QipItem1"], "out": long_out}), "not a usable folder"),
    ] {
        let e = s.execute("photos.fetch", p.clone()).unwrap_err().to_string();
        assert!(e.contains(want), "{p}: {e}");
    }
    assert!(fake.calls.lock().unwrap().is_empty(), "the host was never asked");
    assert!(s.jobs.is_empty(), "no job started");
}

#[test]
fn fetch_runs_as_a_job_and_reports_the_items() {
    let (mut s, fake) = session(Fake::default());
    let r = s.execute("photos.fetch", json!({"mediaItemIds": [" AF1QipItem1 ", "AF1QipItem2"], "out": "/data/readback", "wait": true})).unwrap();
    assert_eq!(r["fetch"]["items"].as_array().map(Vec::len), Some(2), "{r}");
    assert_eq!(r["fetch"]["items"][1]["path"], "/data/readback/item1.mp4");
    assert_eq!((r["result"]["path"].as_str(), r["result"]["bytes"].as_u64()), (Some("/data/readback"), Some(200)), "{r}");
    assert_eq!(fake.calls.lock().unwrap().as_slice(), [("fetch".to_string(), json!({"ids": ["AF1QipItem1", "AF1QipItem2"], "out": "/data/readback"}))]);
    let job = r["job"].as_u64().unwrap();
    let j = job_entry(&mut s, job);
    assert_eq!((j["done"].as_u64(), j["total"].as_u64()), (Some(2), Some(2)), "{j}");
    assert_eq!(j["status"], "Downloaded 2 item(s) into /data/readback", "{j}");
    assert!(j["label"].as_str().unwrap().contains("2 item(s)"), "{j}");
    assert!(!crate::photos::is_upload(&s, job), "a fetch is no upload");

    // in the background, without `out`: the host picks the folder
    let r = s.execute("photos.fetch", json!({"mediaItemIds": ["AF1QipItem3"]})).unwrap();
    assert!(r.get("fetch").is_none(), "only a blocking call carries the items: {r}");
    let j = wait_finished(&mut s, r["job"].as_u64().unwrap());
    assert!(j["result"].get("error").is_none(), "{j}");
    assert_eq!(j["result"]["path"], "/data/google-photos/fetched/1", "{j}");
    assert_eq!(fake.calls.lock().unwrap().last().unwrap().1["out"], Value::Null);
}

#[test]
fn cancel_stops_the_fetch() {
    let (mut s, _) = session(Fake { hang: true, ..Default::default() });
    let job = s.execute("photos.fetch", json!({"mediaItemIds": ["AF1QipItem1"]})).unwrap()["job"].as_u64().unwrap();
    s.execute("jobs.cancel", json!({"job": job})).unwrap();
    let j = wait_finished(&mut s, job);
    assert_eq!(j["result"]["error"], "cancelled", "{j}");
    assert_eq!(j["status"], "cancelled", "{j}");
}

#[test]
fn a_failed_blocking_fetch_is_the_commands_error() {
    let why = "Google Photos needs your consent: run `filmcraft-cli photos auth --albums`";
    let (mut s, _) = session(Fake { fail: Some(why.into()), ..Default::default() });
    let e = s.execute("photos.fetch", json!({"mediaItemIds": ["AF1QipItem1"], "wait": true})).unwrap_err().to_string();
    assert!(e.contains("photos.fetch") && e.contains("photos auth --albums"), "{e}");
    let j = s.execute("jobs.list", json!({})).unwrap();
    assert_eq!(j[0]["result"]["error"], why, "{j}");
}

/// Who doesn't block still gets what was downloaded, from the finished job.
#[test]
fn a_finished_fetch_says_what_it_downloaded() {
    let (mut s, _) = session(Fake::default());
    let p = json!({"mediaItemIds": ["AF1QipItem1", "AF1QipItem2"], "out": "/data/readback"});
    let r = crate::waited::tests::polled(&mut s, "photos.fetch", p).unwrap();
    assert_eq!(r["fetch"]["items"].as_array().map(Vec::len), Some(2), "{r}");
    assert_eq!(r["result"]["path"], "/data/readback", "{r}");
}
