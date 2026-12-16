//! AutoCut's parts of Export mode, apart from the drawing: the Destinations column and a
//! platform's form, Upload to Google Photos and Upload to YouTube after an export, and the rows
//! AutoCut added to the Media File settings. Upstream's own Export mode (the settings, the queue,
//! the preview, the presets and Quick Export) stays in its panel.
//!
//! - **Destinations** (roadmap B5): Media File, YouTube, YouTube Short and Instagram Reel, each
//!   with its connection ([`rows`]). A platform's form ([`form`]) has the account (Connect:
//!   `youtube.connect` / `instagram.connect`), the metadata ([`PublishForm`]), the file to publish
//!   (the last export unless another is given), the pre-flight (`publish.preflight`, read as a
//!   [`Checklist`], and Export a Fixed Copy, `publish.fixCopy`) and Publish (`publish.run`, a job
//!   with progress).
//! - **After an export**: Upload to Google Photos ([`photos_upload`], `photos.upload`), and Upload
//!   to YouTube to the channel picked here ([`youtube_upload`], `youtube.upload`; Connect a
//!   channel runs `youtube.connect`), each with a status line that follows its job.
//! - **Rows of the Media File settings**: the EXR bit depth ([`exr_depth_names`]), Video is VR
//!   ([`vr_offered`]) and Captions ▸ Export Options ▸ Embed in Output File (CEA-608 and CEA-708,
//!   H.264 and H.265 only: [`caption_mode`]).
//!
//! The state is [`Publishing`], flattened into Export mode's state, so its serde names are where
//! they were (`ui.set {"export": {"destination": "instagramReel", "publish": {…}}}`, `uploadJob`,
//! `youtubeChannel`, …).

use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use filmcraft_engine::export::{ExportSettings, ExrDepth, Format};
use filmcraft_engine::publish::Destination;
use filmcraft_engine::{Job, Session};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// AutoCut's Export mode state (flattened into Export mode's; the serde names are its).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Publishing {
    /// The Google Photos upload started here (`photos.upload` job) and the export it sends.
    pub upload_job: Option<u64>,
    pub upload_path: String,
    /// The YouTube upload started here (`youtube.upload` job) and the export it sends.
    pub youtube_job: Option<u64>,
    pub youtube_path: String,
    /// The channel picked for it (id; empty: the default channel) and its label.
    pub youtube_channel: String,
    pub youtube_channel_label: String,
    /// The `youtube.connect` job started here.
    pub youtube_connect_job: Option<u64>,
    /// The destination picked in the Destinations column (`mediaFile`, `youtube`,
    /// `youtubeShort`, `instagramReel`).
    pub destination: String,
    /// The platform form's state.
    #[serde(rename = "publish")]
    pub form: PublishForm,
}

impl Default for Publishing {
    fn default() -> Self {
        Self {
            upload_job: None,
            upload_path: String::new(),
            youtube_job: None,
            youtube_path: String::new(),
            youtube_channel: String::new(),
            youtube_channel_label: String::new(),
            youtube_connect_job: None,
            destination: Destination::MediaFile.id().into(),
            form: PublishForm::default(),
        }
    }
}

impl Publishing {
    /// The destination picked (Media File unless a platform row was).
    pub fn destination(&self) -> Destination {
        Destination::parse(&self.destination).unwrap_or(Destination::MediaFile)
    }

    /// A platform is picked: its form takes the place of the Media File settings.
    pub fn platform(&self) -> bool {
        self.destination() != Destination::MediaFile
    }

    /// Pick a destination row.
    pub fn pick(&mut self, d: Destination) {
        self.destination = d.id().into();
    }

    /// What the YouTube channel menu shows: the channel picked, or the default one.
    pub fn youtube_channel_shown(&self) -> String {
        if self.youtube_channel.is_empty() { tl!("Default channel").to_string() } else { self.youtube_channel_label.clone() }
    }

    /// Upload to YouTube to this channel (an empty id: the default channel).
    pub fn pick_youtube_channel(&mut self, id: String, label: String) {
        self.youtube_channel = id;
        self.youtube_channel_label = label;
    }
}

/// The platform form's state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PublishForm {
    pub title: String,
    pub description: String,
    /// Comma-separated.
    pub tags: String,
    /// `private` | `unlisted` | `public`.
    pub privacy: String,
    /// The YouTube channel (id; empty: the default) and its label.
    pub channel: String,
    pub channel_label: String,
    pub caption: String,
    pub share_to_feed: bool,
    pub cover_seconds: f64,
    /// The file to publish (empty: the last export).
    pub path: String,
    /// The last pre-flight (`publish.preflight`'s answer) and what it was for
    /// (`<destination>|<path>`).
    pub preflight: Option<Value>,
    pub preflight_for: String,
    /// The publish job started here, its destination and file.
    pub job: Option<u64>,
    pub job_for: String,
    /// The fixed-copy job, and the connect job.
    pub fix_job: Option<u64>,
    pub connect_job: Option<u64>,
}

impl Default for PublishForm {
    fn default() -> Self {
        Self {
            title: String::new(),
            description: String::new(),
            tags: String::new(),
            privacy: "private".into(),
            channel: String::new(),
            channel_label: String::new(),
            caption: String::new(),
            share_to_feed: true,
            cover_seconds: 0.0,
            path: String::new(),
            preflight: None,
            preflight_for: String::new(),
            job: None,
            job_for: String::new(),
            fix_job: None,
            connect_job: None,
        }
    }
}

/// The privacy settings a YouTube upload offers.
pub const PRIVACY: [&str; 3] = ["private", "unlisted", "public"];
/// The most checks of a pre-flight the form lists.
pub const MAX_CHECKS: usize = 64;
/// The longest cover-frame time the Instagram form takes, seconds.
pub const MAX_COVER_SECONDS: f64 = 900.0;

impl PublishForm {
    /// What the channel menu shows: the channel picked, or the default one.
    pub fn channel_shown(&self) -> String {
        if self.channel.is_empty() { tl!("Default channel").to_string() } else { self.channel_label.clone() }
    }

    /// Publish to this channel (an empty id: the default channel).
    pub fn pick_channel(&mut self, id: String, label: String) {
        self.channel = id;
        self.channel_label = label;
    }

    /// Publish the last export again, not the file typed.
    pub fn use_last_export(&mut self) {
        self.path.clear();
    }
}

/// The params `publish.run` gets for the form.
pub fn run_params(form: &PublishForm, d: Destination, path: &str) -> Value {
    let mut p = json!({"destination": d.id(), "path": path});
    match d {
        Destination::InstagramReel => {
            if !form.caption.trim().is_empty() {
                p["caption"] = json!(form.caption);
            }
            p["shareToFeed"] = json!(form.share_to_feed);
            if form.cover_seconds > 0.0 {
                p["coverSeconds"] = json!(form.cover_seconds);
            }
        }
        _ => {
            if !form.title.trim().is_empty() {
                p["title"] = json!(form.title.trim());
            }
            if !form.description.trim().is_empty() {
                p["description"] = json!(form.description);
            }
            let tags: Vec<&str> = form.tags.split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
            if !tags.is_empty() {
                p["tags"] = json!(tags);
            }
            p["privacy"] = json!(if form.privacy.is_empty() { "private" } else { form.privacy.as_str() });
            if !form.channel.is_empty() {
                p["channel"] = json!(form.channel);
            }
        }
    }
    p
}

/// A Reel caption's counts against Instagram's limits (`n/2200 · #tags/30 · @mentions/20`), and
/// whether one is over.
pub fn caption_count(caption: &str) -> (String, bool) {
    use filmcraft_engine::instagram::{MAX_CAPTION_CHARS, MAX_HASHTAGS, MAX_MENTIONS, caption_counts};
    let (tags, mentions) = caption_counts(caption);
    let n = caption.chars().count();
    let over = n > MAX_CAPTION_CHARS || tags > MAX_HASHTAGS || mentions > MAX_MENTIONS;
    (format!("{n}/{MAX_CAPTION_CHARS} · #{tags}/{MAX_HASHTAGS} · @{mentions}/{MAX_MENTIONS}"), over)
}

// ---------------------------------------------------------------------------------------------
// jobs
// ---------------------------------------------------------------------------------------------

/// Job `id` of the session.
fn job_of(session: &Session, id: Option<u64>) -> Option<Job> {
    id.and_then(|id| session.jobs.iter().find(|j| j.id == id)).cloned()
}

fn running(j: Option<&Job>) -> bool {
    j.is_some_and(|j| !j.progress.finished.load(Ordering::Relaxed))
}

fn error_of(j: &Job) -> Option<String> {
    j.progress.error.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn status_of(j: &Job) -> String {
    j.progress.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// ` · 2:05 left`: the time a job has left, as it follows a percentage.
fn left(d: std::time::Duration) -> String {
    tlf!(" · {time} left", time = filmcraft_engine::export::format_eta(d))
}

/// What a running or finished job says under its button.
#[derive(Clone, Debug, PartialEq)]
pub struct JobLine {
    pub running: bool,
    /// 0..1.
    pub fraction: f32,
    /// Its status while it runs, else its error (empty: nothing to say).
    pub text: String,
}

fn job_line(j: &Job) -> JobLine {
    let running = running(Some(j));
    JobLine { running, fraction: j.progress.fraction().clamp(0.0, 1.0), text: if running { status_of(j) } else { error_of(j).unwrap_or_default() } }
}

/// How a status line reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Its job is running.
    Busy,
    Failed,
    Done,
    /// Why it cannot run.
    Faint,
}

/// A status line under a button: what its job is doing or did, or why it cannot run.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusLine {
    /// Empty: nothing to say.
    pub text: String,
    pub tone: Tone,
    /// The progress bar (0..1) while the job runs.
    pub progress: Option<f32>,
    /// What was published or uploaded (only the service's own https pages).
    pub link: Option<String>,
}

impl StatusLine {
    fn new(text: String, tone: Tone) -> Self {
        Self { text, tone, progress: None, link: None }
    }
}

/// An upload's progress: `Uploading… 40% · 2:05 left`, and its bar.
fn uploading(j: &Job) -> StatusLine {
    let f = j.progress.fraction().clamp(0.0, 1.0);
    let pct = format!("{:.0}", f * 100.0);
    let left = j.progress.eta().map(left).unwrap_or_default();
    StatusLine { progress: Some(f), ..StatusLine::new(tlf!("Uploading… {pct}%", pct) + &left, Tone::Busy) }
}

/// `link` when it is one of `prefixes`' pages.
fn safe_link(link: Option<&str>, prefixes: &[&str]) -> Option<String> {
    link.filter(|u| prefixes.iter().any(|p| u.starts_with(p))).map(str::to_string)
}

// ---------------------------------------------------------------------------------------------
// the Destinations column
// ---------------------------------------------------------------------------------------------

/// A destination's connection, as its row says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    /// The Media File: nothing to connect.
    NotNeeded,
    Connected,
    /// This app cannot publish there.
    NotAvailable,
    NotConnected,
}

impl Connection {
    /// From `publish::connect_state`.
    pub fn of(state: &Value) -> Self {
        match (state["needed"].as_bool(), state["ready"].as_bool(), state["available"].as_bool()) {
            (Some(false), _, _) => Connection::NotNeeded,
            (_, Some(true), _) => Connection::Connected,
            (_, _, Some(false)) => Connection::NotAvailable,
            _ => Connection::NotConnected,
        }
    }

    /// What the row says (nothing for the Media File).
    pub fn word(self) -> &'static str {
        match self {
            Connection::NotNeeded => "",
            Connection::Connected => tl!("Connected"),
            Connection::NotAvailable => tl!("Not available"),
            Connection::NotConnected => tl!("Not connected"),
        }
    }
}

/// One row of the Destinations column.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub destination: Destination,
    pub picked: bool,
    pub connection: Connection,
    /// Its automation label: "<Label>: <connection>" (the Media File: its label).
    pub label: String,
}

/// The Destinations column's rows.
pub fn rows(session: &Session, p: &Publishing) -> Vec<Row> {
    let picked = p.destination();
    Destination::ALL
        .into_iter()
        .map(|d| {
            let connection = Connection::of(&filmcraft_engine::publish::connect_state(session, d));
            let word = connection.word();
            let label = if word.is_empty() { d.label().to_string() } else { format!("{}: {word}", d.label()) };
            Row { destination: d, picked: d == picked, connection, label }
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// a platform's form
// ---------------------------------------------------------------------------------------------

/// Connect, offered while the account is not connected (YouTube: always, as another channel can
/// be added).
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectOffer {
    /// `youtube.connect` or `instagram.connect`.
    pub command: &'static str,
    pub enabled: bool,
    /// Why it cannot connect (empty: it can).
    pub why: String,
}

impl ConnectOffer {
    /// The button's text.
    pub fn label(&self) -> &'static str {
        if self.command == "youtube.connect" { tl!("Connect a channel") } else { tl!("Connect") }
    }
}

/// A platform's form, read from the session for one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Form {
    pub destination: Destination,
    /// The account is connected.
    pub ready: bool,
    /// "Connected", or why not.
    pub account: String,
    pub connect: Option<ConnectOffer>,
    /// The sign-in started here.
    pub connect_line: Option<JobLine>,
    /// The file to publish (the one given, else the last export) and the last export.
    pub file: Option<String>,
    pub last_export: Option<String>,
    /// The pre-flight of this destination and file, when one was run.
    pub preflight: Option<Value>,
    /// Export a Fixed Copy is offered: a copy can mend every failure (not a length or a shape).
    pub fix_offered: bool,
    pub fix_line: Option<JobLine>,
    /// Publishing, making the fixed copy, signing in.
    pub busy: bool,
    pub fixing: bool,
    pub connecting: bool,
    /// Why Publish is off (None: it is on).
    pub why_not: Option<String>,
    /// The publish job of this destination and file.
    pub publish_line: Option<StatusLine>,
    /// `<destination>|<file>`: what a pre-flight or a publish is for.
    pub key: String,
}

impl Form {
    /// Check can run: there is a file, and no fixed copy is being made.
    pub fn can_check(&self) -> bool {
        self.file.is_some() && !self.fixing
    }

    /// Export a Fixed Copy can run.
    pub fn can_fix(&self) -> bool {
        !self.fixing && !self.busy
    }

    /// Publish's text.
    pub fn run_label(&self) -> &'static str {
        match self.destination {
            Destination::InstagramReel => tl!("Publish Reel"),
            _ => tl!("Upload to YouTube"),
        }
    }

    /// "Use the last export" is offered: another file is typed, and there is a last export.
    pub fn offers_last_export(&self, p: &Publishing) -> Option<&str> {
        self.last_export.as_deref().filter(|last| !p.form.path.is_empty() && p.form.path != *last)
    }

    /// A job of the form runs: draw again soon.
    pub fn wants_repaint(&self) -> bool {
        self.busy || self.fixing || self.connecting
    }
}

/// A finished fixed copy becomes the file to publish, with its own pre-flight.
fn adopt_fixed_copy(session: &Session, p: &mut Publishing, d: Destination) {
    let Some(j) = job_of(session, p.form.fix_job) else { return };
    if running(Some(&j)) || error_of(&j).is_some() {
        return;
    }
    let out = filmcraft_engine::publish::outcome_json(session, j.id);
    if let Some(path) = out["path"].as_str() {
        p.form.path = path.to_string();
        p.form.preflight_for = format!("{}|{path}", d.id());
        p.form.preflight = Some(out["preflight"].clone()).filter(|v| !v.is_null());
        p.form.fix_job = None;
    }
}

/// The publish job's status line: its progress, its error, or the link to what it published.
fn publish_line(session: &Session, j: &Job) -> StatusLine {
    if running(Some(j)) {
        return StatusLine { progress: Some(j.progress.fraction().clamp(0.0, 1.0)), ..StatusLine::new(status_of(j), Tone::Busy) };
    }
    if let Some(e) = error_of(j) {
        return StatusLine::new(e, Tone::Failed);
    }
    let out = filmcraft_engine::youtube::outcome_json(session, j.id);
    let out = if out.is_null() { filmcraft_engine::instagram::outcome_json(session, j.id) } else { out };
    let link = safe_link(out["url"].as_str().or(out["permalink"].as_str()), &["https://www.youtube.com/", "https://www.instagram.com/"]);
    StatusLine { link, ..StatusLine::new(status_of(j), Tone::Done) }
}

/// Read the platform form of the destination picked (a finished fixed copy becomes the file).
pub fn form(session: &Session, p: &mut Publishing) -> Form {
    let d = p.destination();
    adopt_fixed_copy(session, p, d);
    let state = filmcraft_engine::publish::connect_state(session, d);
    let ready = state["ready"].as_bool() == Some(true);
    let last_export = filmcraft_engine::photos::last_export(session);
    let given = p.form.path.trim();
    let file = if given.is_empty() { last_export.clone() } else { Some(given.to_string()) };
    let key = format!("{}|{}", d.id(), file.clone().unwrap_or_default());
    let preflight = p.form.preflight.as_ref().filter(|_| p.form.preflight_for == key).cloned();
    let job = job_of(session, p.form.job);
    let fix_job = job_of(session, p.form.fix_job);
    let connect_job = job_of(session, p.form.connect_job);
    let (busy, fixing, connecting) = (running(job.as_ref()), running(fix_job.as_ref()), running(connect_job.as_ref()));
    // YouTube connects one channel per sign-in (another can always be added); Instagram one account
    let youtube = state["connect"].as_str() == Some("youtube.connect");
    let connect = state["connect"].as_str().filter(|_| youtube || !ready).map(|_| ConnectOffer {
        command: if youtube { "youtube.connect" } else { "instagram.connect" },
        enabled: state["canConnect"].as_bool() == Some(true) && !connecting,
        why: state["connectWhy"].as_str().unwrap_or_default().to_string(),
    });
    let connect_line = connect.as_ref().and(connect_job.as_ref()).map(job_line);
    let fix_offered = preflight.as_ref().is_some_and(|pre| pre["fixable"].is_string() && pre["unfixable"].as_array().is_none_or(Vec::is_empty));
    let why_not = if d.publish_command().is_none() {
        Some(tl!("the Media File is the export itself").to_string())
    } else if !ready {
        Some(state["why"].as_str().unwrap_or(tl!("not connected")).to_string())
    } else if file.is_none() {
        Some(tl!("Export first, or type the path of a video").to_string())
    } else if preflight.is_none() {
        Some(tl!("Check the file first").to_string())
    } else if preflight.as_ref().is_some_and(|pre| pre["ok"] != true) {
        Some(tl!("Fix what the check found first").to_string())
    } else if busy {
        Some(tl!("Publishing…").to_string())
    } else {
        None
    };
    let publish_line = job.as_ref().filter(|_| p.form.job_for == key).map(|j| publish_line(session, j));
    Form {
        destination: d,
        ready,
        account: if ready { tl!("Connected").to_string() } else { state["why"].as_str().unwrap_or_default().to_string() },
        connect,
        connect_line,
        file,
        last_export,
        preflight,
        fix_offered,
        fix_line: fix_job.as_ref().map(job_line),
        busy,
        fixing,
        connecting,
        why_not,
        publish_line,
        key,
    }
}

/// Check the file (`publish.preflight`): the status line when the check could not run.
pub fn check(session: &mut Session, p: &mut Publishing, form: &Form) -> Option<String> {
    let path = form.file.as_ref()?;
    match session.execute("publish.preflight", json!({"destination": form.destination.id(), "path": path})) {
        Ok(v) => {
            p.form.preflight = Some(v);
            p.form.preflight_for = form.key.clone();
            None
        }
        Err(e) => {
            p.form.preflight = None;
            Some(e.to_string())
        }
    }
}

/// Connect the account (`youtube.connect` / `instagram.connect`: a sign-in in the browser, a
/// job): the status line.
pub fn connect(session: &mut Session, p: &mut Publishing, form: &Form) -> Option<String> {
    let offer = form.connect.as_ref()?;
    Some(match session.execute(offer.command, json!({})) {
        Ok(v) => {
            p.form.connect_job = v["job"].as_u64();
            tl!("Finish the sign-in in your browser").into()
        }
        Err(e) => e.to_string(),
    })
}

/// Export a Fixed Copy (`publish.fixCopy`, a job): the status line when it could not start.
pub fn fix_copy(session: &mut Session, p: &mut Publishing, form: &Form) -> Option<String> {
    let path = form.file.as_ref()?;
    match session.execute("publish.fixCopy", json!({"destination": form.destination.id(), "path": path})) {
        Ok(v) => {
            p.form.fix_job = v["job"].as_u64();
            None
        }
        Err(e) => Some(e.to_string()),
    }
}

/// Publish (`publish.run`, a job): the status line when it could not start.
pub fn publish(session: &mut Session, p: &mut Publishing, form: &Form) -> Option<String> {
    let path = form.file.as_ref()?;
    match session.execute("publish.run", run_params(&p.form, form.destination, path)) {
        Ok(v) => {
            p.form.job = v["job"].as_u64();
            p.form.job_for = form.key.clone();
            None
        }
        Err(e) => Some(e.to_string()),
    }
}

/// How a check or the whole pre-flight came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
    Info,
}

/// One check of the pre-flight.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    /// Its id (`duration`, `aspect`, …), for its automation id.
    pub id: String,
    pub status: CheckStatus,
    /// "<label>: <value>": what the file has.
    pub line: String,
    /// What the destination takes, and the fix (shown unless it passed).
    pub need: Option<String>,
    pub fix: Option<String>,
    /// Its automation label: "<status>: <label> — <value>".
    pub label: String,
}

/// The pre-flight as the form lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Checklist {
    /// "Ready to publish", with its warnings, or the problems to fix.
    pub summary: String,
    /// Fail: problems to fix; Warn: ready, with warnings; Pass: ready.
    pub status: CheckStatus,
    /// At most [`MAX_CHECKS`].
    pub checks: Vec<Check>,
}

/// Read a pre-flight (`publish.preflight`'s answer).
pub fn checklist(pre: &Value) -> Checklist {
    let (errors, warnings) = (pre["errors"].as_u64().unwrap_or(0), pre["warnings"].as_u64().unwrap_or(0));
    let (summary, status) = if errors > 0 {
        (tlf!("{n} problem(s) to fix before publishing", n = errors), CheckStatus::Fail)
    } else if warnings > 0 {
        (tlf!("Ready to publish, with {n} warning(s)", n = warnings), CheckStatus::Warn)
    } else {
        (tl!("Ready to publish").to_string(), CheckStatus::Pass)
    };
    let checks = pre["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_CHECKS)
        .map(|c| {
            let raw = c["status"].as_str().unwrap_or("info");
            let status = match raw {
                "pass" => CheckStatus::Pass,
                "warn" => CheckStatus::Warn,
                "fail" => CheckStatus::Fail,
                _ => CheckStatus::Info,
            };
            let (label, value) = (c["label"].as_str().unwrap_or_default(), c["value"].as_str().unwrap_or_default());
            let open = raw != "pass";
            Check {
                id: c["id"].as_str().unwrap_or("check").to_string(),
                status,
                line: format!("{label}: {value}"),
                need: c["need"].as_str().filter(|_| open).map(str::to_string),
                fix: c["fix"].as_str().filter(|_| open).map(str::to_string),
                label: format!("{raw}: {label} — {value}"),
            }
        })
        .collect();
    Checklist { summary, status, checks }
}

// ---------------------------------------------------------------------------------------------
// YouTube channels
// ---------------------------------------------------------------------------------------------

/// A connected YouTube channel.
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    pub id: String,
    pub title: String,
    /// `@handle`, or empty.
    pub handle: String,
}

impl Channel {
    /// "Title (@handle)", or the title.
    pub fn label_with_handle(&self) -> String {
        if self.handle.is_empty() { self.title.clone() } else { format!("{} ({})", self.title, self.handle) }
    }
}

/// This app can publish to YouTube (it has a publisher; a channel may still need connecting).
pub fn has_youtube(session: &Session) -> bool {
    session.youtube.publisher.is_some()
}

/// The connected channels (read from disk: ask only while the channel menu is open).
pub fn channels(session: &Session) -> Vec<Channel> {
    let Some(publisher) = &session.youtube.publisher else { return Vec::new() };
    channels_of(&publisher.channels().unwrap_or(Value::Null))
}

/// The channels of a `youtube.channels` answer.
pub fn channels_of(list: &Value) -> Vec<Channel> {
    list["channels"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| Channel {
            id: c["id"].as_str().unwrap_or_default().to_string(),
            title: c["title"].as_str().unwrap_or_default().to_string(),
            handle: c["handle"].as_str().unwrap_or_default().to_string(),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// after an export: Upload to Google Photos, Upload to YouTube
// ---------------------------------------------------------------------------------------------

/// The file name of `path` (the path when it has none).
fn file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string())
}

/// Upload to Google Photos, offered once an export has finished.
#[derive(Clone, Debug, PartialEq)]
pub struct PhotosUpload {
    /// The last export, and its file name.
    pub path: String,
    pub file: String,
    /// This export is being uploaded.
    pub busy: bool,
    /// Why it cannot upload: Google Photos is not connected (or not allowed to upload), or does
    /// not take the file's type.
    pub why_not: Option<String>,
    /// This export's upload, else why it cannot upload.
    pub line: Option<StatusLine>,
}

impl PhotosUpload {
    pub fn enabled(&self) -> bool {
        self.why_not.is_none() && !self.busy
    }

    /// The button's automation label: why it is off, or its name.
    pub fn label(&self) -> &str {
        self.why_not.as_deref().unwrap_or(tl!("Upload to Google Photos"))
    }
}

/// Upload to Google Photos for the last export (None: nothing exported yet).
pub fn photos_upload(session: &Session, p: &Publishing) -> Option<PhotosUpload> {
    let path = filmcraft_engine::photos::last_export(session)?;
    // the upload of this export, if one was started here
    let job = job_of(session, p.upload_job.filter(|_| p.upload_path == path));
    let busy = running(job.as_ref());
    let why_not = filmcraft_engine::photos::can_upload(session).err().or_else(|| session.photos.as_ref().and_then(|photos| photos.accepts(&path).err()));
    let line = match &job {
        Some(j) if busy => Some(uploading(j)),
        Some(j) => Some(match error_of(j) {
            Some(e) => StatusLine::new(tlf!("Upload failed: {e}", e), Tone::Failed),
            None => {
                let item = filmcraft_engine::photos::upload_json(session, j.id);
                let link = safe_link(item["productUrl"].as_str(), &["https://photos.google.com/"]);
                StatusLine { link, ..StatusLine::new(tl!("Uploaded to Google Photos").to_string(), Tone::Done) }
            }
        }),
        None => why_not.clone().map(|w| StatusLine::new(w, Tone::Faint)),
    };
    Some(PhotosUpload { file: file_name(&path), path, busy, why_not, line })
}

/// Upload the export to Google Photos (`photos.upload`, a job): the status line.
pub fn upload_to_photos(session: &mut Session, p: &mut Publishing, up: &PhotosUpload) -> String {
    match session.execute("photos.upload", json!({"path": up.path})) {
        Ok(v) => {
            p.upload_job = v["job"].as_u64();
            p.upload_path = up.path.clone();
            tlf!("Uploading {file} to Google Photos", file = up.file)
        }
        Err(e) => e.to_string(),
    }
}

/// Upload to YouTube, offered once an export has finished in an app that can publish there.
#[derive(Clone, Debug, PartialEq)]
pub struct YoutubeUpload {
    /// The last export, its file name, and the video's title (the file's name, at most 100
    /// characters).
    pub path: String,
    pub file: String,
    pub title: String,
    /// This export is being uploaded; a channel is being connected.
    pub busy: bool,
    pub connect_busy: bool,
    /// Why it cannot upload (no channel connected).
    pub why_not: Option<String>,
    /// Why Connect a channel is off.
    pub connect_why: Option<String>,
    /// The sign-in while it runs, else this export's upload, else why it cannot upload.
    pub line: Option<StatusLine>,
}

impl YoutubeUpload {
    pub fn can_connect(&self) -> bool {
        self.connect_why.is_none() && !self.connect_busy
    }

    pub fn can_upload(&self) -> bool {
        self.why_not.is_none() && !self.busy
    }

    /// Connect a channel's automation label: why it is off, or its name.
    pub fn connect_label(&self) -> &str {
        self.connect_why.as_deref().unwrap_or(tl!("Connect a channel"))
    }

    /// Upload to YouTube's automation label: why it is off, or its name.
    pub fn upload_label(&self) -> &str {
        self.why_not.as_deref().unwrap_or(tl!("Upload to YouTube"))
    }
}

/// The YouTube status line: the sign-in while it runs, else the upload of this export, else the
/// sign-in's end, else why it cannot upload.
fn youtube_line(session: &Session, connecting: Option<&Job>, job: Option<&Job>, why_not: Option<&str>) -> StatusLine {
    let (connect_busy, busy) = (running(connecting), running(job));
    match (connecting, job) {
        (Some(c), _) if connect_busy => StatusLine::new(status_of(c), Tone::Busy),
        (_, Some(j)) if busy => uploading(j),
        (_, Some(j)) => match error_of(j) {
            Some(e) => StatusLine::new(tlf!("Upload failed: {e}", e), Tone::Failed),
            None => {
                let video = filmcraft_engine::youtube::outcome_json(session, j.id);
                let link = safe_link(video["url"].as_str(), &["https://www.youtube.com/"]);
                StatusLine { link, ..StatusLine::new(tl!("Uploaded to YouTube").to_string(), Tone::Done) }
            }
        },
        (Some(c), None) => match error_of(c) {
            Some(e) => StatusLine::new(e, Tone::Failed),
            None => StatusLine::new(status_of(c), Tone::Done),
        },
        (None, None) => StatusLine::new(why_not.unwrap_or_default().to_string(), Tone::Faint),
    }
}

/// Upload to YouTube for the last export (None: nothing exported yet, or no YouTube here).
pub fn youtube_upload(session: &Session, p: &Publishing) -> Option<YoutubeUpload> {
    let path = filmcraft_engine::photos::last_export(session)?;
    let publisher = session.youtube.publisher.as_ref()?;
    let job = job_of(session, p.youtube_job.filter(|_| p.youtube_path == path));
    let connecting = job_of(session, p.youtube_connect_job);
    let why_not = filmcraft_engine::youtube::can_upload(session).err();
    let title = std::path::Path::new(&path).file_stem().map(|f| f.to_string_lossy().to_string()).unwrap_or_default().chars().take(100).collect();
    Some(YoutubeUpload {
        file: file_name(&path),
        title,
        busy: running(job.as_ref()),
        connect_busy: running(connecting.as_ref()),
        connect_why: publisher.connect_ready().err(),
        line: Some(youtube_line(session, connecting.as_ref(), job.as_ref(), why_not.as_deref())),
        why_not,
        path,
    })
}

/// The `youtube.upload` params: private, titled like the file, to the channel picked.
pub fn youtube_params(p: &Publishing, path: &str, title: &str) -> Value {
    let mut v = json!({"path": path, "title": if title.trim().is_empty() { "FilmCraft export" } else { title }});
    if !p.youtube_channel.is_empty() {
        v["channel"] = json!(p.youtube_channel);
    }
    v
}

/// Connect a channel (`youtube.connect`: Google's account chooser in the browser, a job): the
/// status line.
pub fn connect_youtube(session: &mut Session, p: &mut Publishing) -> String {
    match session.execute("youtube.connect", json!({})) {
        Ok(v) => {
            p.youtube_connect_job = v["job"].as_u64();
            tl!("Pick the channel in Google's account chooser in your browser").into()
        }
        Err(e) => e.to_string(),
    }
}

/// Upload the export to YouTube (`youtube.upload`, a job): the status line.
pub fn upload_to_youtube(session: &mut Session, p: &mut Publishing, up: &YoutubeUpload) -> String {
    match session.execute("youtube.upload", youtube_params(p, &up.path, &up.title)) {
        Ok(v) => {
            p.youtube_job = v["job"].as_u64();
            p.youtube_path = up.path.clone();
            tlf!("Uploading {file} to YouTube", file = up.file)
        }
        Err(e) => e.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// rows of the Media File settings: EXR bit depth, Video is VR, embedded captions
// ---------------------------------------------------------------------------------------------

/// An EXR bit depth's name.
pub fn exr_depth_name(d: ExrDepth) -> &'static str {
    match d {
        ExrDepth::Half => tl!("16-bit half float"),
        ExrDepth::Float => tl!("32-bit float"),
    }
}

/// The EXR bit depths' names, in the menu's order.
pub fn exr_depth_names() -> Vec<&'static str> {
    ExrDepth::ALL.iter().map(|&d| exr_depth_name(d)).collect()
}

/// Choose the EXR bit depth at `i` in the menu (another index changes nothing).
pub fn set_exr_depth(s: &mut ExportSettings, i: usize) {
    if let Some(&d) = ExrDepth::ALL.get(i) {
        s.exr_depth = d;
    }
}

/// Video is VR (a 2:1 whole-sphere picture, marked as 360° video in the movie) is offered for
/// these formats.
pub fn vr_offered(f: Format) -> bool {
    matches!(f, Format::H264 | Format::Hevc | Format::Av1 | Format::ProRes | Format::DnxHr | Format::Apv | Format::Mjpeg | Format::Uncompressed)
}

/// The export is VR: as set, else as the sequence is (`seq_vr`: a 360° sequence).
pub fn vr_on(s: &ExportSettings, seq_vr: bool) -> bool {
    s.vr.unwrap_or(seq_vr)
}

/// Turn Video is VR on or off; unset when that is what the sequence is anyway.
pub fn set_vr(s: &mut ExportSettings, on: bool, seq_vr: bool) {
    s.vr = (on != seq_vr).then_some(on);
}

/// Captions can be embedded in the output file (CEA-608 and CEA-708 in the video stream): H.264
/// and H.265 only.
pub fn can_embed(f: Format) -> bool {
    f.is_h26x()
}

/// Captions ▸ Export Options: None, Burn Captions Into Video, Create Sidecar File and Embed in
/// Output File.
pub fn caption_mode_names() -> [&'static str; 4] {
    [tl!("None"), tl!("Burn Captions Into Video"), tl!("Create Sidecar File"), tl!("Embed in Output File")]
}

/// How many of [`caption_mode_names`] the format offers (embedding: H.264 and H.265 only).
pub fn caption_modes_offered(f: Format) -> usize {
    if can_embed(f) { 4 } else { 3 }
}

/// The Export Options chosen, as an index of [`caption_mode_names`].
pub fn caption_mode(s: &ExportSettings) -> usize {
    if s.burn_captions {
        1
    } else if s.caption_sidecar.is_some() {
        2
    } else if s.embed_captions {
        3
    } else {
        0
    }
}

/// Choose Export Options `i` (an index of [`caption_mode_names`]; a sidecar keeps its format,
/// SubRip by default).
pub fn set_caption_mode(s: &mut ExportSettings, i: usize) {
    s.burn_captions = i == 1;
    s.caption_sidecar = (i == 2).then(|| s.caption_sidecar.clone().unwrap_or_else(|| "srt".into()));
    s.embed_captions = i == 3;
}

/// Captions ▸ File Format of a sidecar (`export.captions.format.option.<i>`): the `captionSidecar`
/// value and its label. SubRip and WebVTT keep the first places; SCC and MCC (the time-coded
/// broadcast formats, MCC also with a packet on every frame) follow.
pub fn sidecar_formats() -> [(&'static str, &'static str); 4] {
    [
        ("srt", tl!("SubRip Subtitle (.srt)")),
        ("vtt", tl!("WebVTT (.vtt)")),
        ("scc", tl!("SCC closed captions (.scc)")),
        ("mcc", tl!("MCC closed captions (.mcc)")),
    ]
}

/// A format that cannot carry embedded captions takes the choice away.
pub fn keep_embedding_possible(s: &mut ExportSettings) {
    if !can_embed(s.format) {
        s.embed_captions = false;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use filmcraft_engine::instagram::{InstagramPublisher, ReelRequest};

    use super::*;

    #[test]
    fn the_form_becomes_publish_params() {
        let mut f = PublishForm { caption: "Robots #ai".into(), cover_seconds: 2.0, share_to_feed: false, ..Default::default() };
        let p = run_params(&f, Destination::InstagramReel, "/x/a.mp4");
        assert_eq!(p, json!({"destination": "instagramReel", "path": "/x/a.mp4", "caption": "Robots #ai", "shareToFeed": false, "coverSeconds": 2.0}));
        f.title = "  Every robot ".into();
        f.tags = "robots, , expo ".into();
        f.channel = "UCx".into();
        let p = run_params(&f, Destination::YoutubeShort, "/x/a.mp4");
        assert_eq!(
            p,
            json!({"destination": "youtubeShort", "path": "/x/a.mp4", "title": "Every robot", "tags": ["robots", "expo"], "privacy": "private", "channel": "UCx"})
        );
        f.privacy.clear();
        assert_eq!(run_params(&f, Destination::Youtube, "/x/a.mp4")["privacy"], "private", "no privacy is private");
    }

    /// The state keeps the serde names Export mode had (agents use them with `ui.set`).
    #[test]
    fn the_state_keeps_its_serde_names() {
        let v = serde_json::to_value(Publishing::default()).unwrap();
        for k in ["uploadJob", "uploadPath", "youtubeJob", "youtubePath", "youtubeChannel", "youtubeChannelLabel", "youtubeConnectJob", "destination"] {
            assert!(v.get(k).is_some(), "{k} in {v}");
        }
        assert_eq!(v["destination"], "mediaFile");
        assert_eq!(v["publish"]["privacy"], "private");
        assert_eq!(v["publish"]["shareToFeed"], true);
        let mut patched = v.clone();
        crate::models::merge(&mut patched, &json!({"destination": "instagramReel", "publish": {"caption": "Hi", "coverSeconds": 2}}));
        let p: Publishing = serde_json::from_value(patched).unwrap();
        assert_eq!((p.destination(), p.form.caption.as_str(), p.form.cover_seconds), (Destination::InstagramReel, "Hi", 2.0));
        assert!(p.platform());
    }

    #[test]
    fn rows_say_each_connection_and_the_pick() {
        let s = Session::default();
        let mut p = Publishing { destination: "nowhere".into(), ..Default::default() };
        assert_eq!(p.destination(), Destination::MediaFile, "an unknown destination is the Media File");
        assert!(!p.platform());
        let rows = rows(&s, &p);
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["Media File", "YouTube: Not available", "YouTube Short: Not available", "Instagram Reel: Not available"]);
        assert!(rows[0].picked && rows[0].connection == Connection::NotNeeded && rows[0].connection.word().is_empty());
        p.pick(Destination::YoutubeShort);
        assert_eq!(p.destination, "youtubeShort");
        let rows = super::rows(&s, &p);
        assert_eq!(rows.iter().filter(|r| r.picked).map(|r| r.destination).collect::<Vec<_>>(), [Destination::YoutubeShort]);
        assert_eq!(Connection::of(&json!({"needed": true, "ready": true})), Connection::Connected);
        assert_eq!(Connection::of(&json!({"needed": true, "ready": false, "available": true})), Connection::NotConnected);
        assert_eq!(Connection::of(&json!("hostile")), Connection::NotConnected);
    }

    #[derive(Default)]
    struct Ig {
        ready: bool,
    }

    impl InstagramPublisher for Ig {
        fn connect_ready(&self) -> Result<(), String> {
            Ok(())
        }
        fn ready(&self) -> Result<(), String> {
            if self.ready { Ok(()) } else { Err("Instagram is not connected".into()) }
        }
        fn account(&self) -> Result<Value, String> {
            Ok(json!({}))
        }
        fn connect(&self, _: &filmcraft_engine::export::Progress) -> Result<Value, String> {
            Ok(json!({}))
        }
        fn disconnect(&self) -> Result<Value, String> {
            Ok(json!({}))
        }
        fn limits(&self) -> Result<Value, String> {
            Ok(json!({}))
        }
        fn check(&self, _: &ReelRequest) -> Result<Value, String> {
            Ok(json!({}))
        }
        fn publish(&self, _: &ReelRequest, _: &filmcraft_engine::export::Progress) -> Result<Value, String> {
            Ok(json!({}))
        }
    }

    fn job(s: &mut Session, id: u64, finished: bool, error: Option<&str>) -> Arc<filmcraft_engine::export::Progress> {
        let progress = Arc::new(filmcraft_engine::export::Progress::default());
        progress.finished.store(finished, Ordering::Relaxed);
        *progress.error.lock().unwrap() = error.map(str::to_string);
        s.jobs.push(Job { id, label: "publish".into(), progress: progress.clone(), result: Arc::new(Mutex::new(None)) });
        progress
    }

    /// Publish says why it is off, in order: the account, the file, the check, its findings, a
    /// publish running.
    #[test]
    fn publish_says_why_it_is_off() {
        let mut s = Session::default();
        let mut p = Publishing::default();
        p.pick(Destination::InstagramReel);
        let f = form(&s, &mut p);
        assert_eq!(f.why_not.as_deref(), Some("Instagram is not available in this app"));
        assert_eq!((f.account.as_str(), f.connect.is_some(), f.ready), ("Instagram is not available in this app", false, false));
        // not connected: Connect is offered
        s.instagram.publisher = Some(Arc::new(Ig::default()));
        let f = form(&s, &mut p);
        assert_eq!(f.why_not.as_deref(), Some("Instagram is not connected"));
        let offer = f.connect.clone().expect("Connect");
        assert_eq!((offer.command, offer.enabled, offer.label()), ("instagram.connect", true, "Connect"));
        // connected: Connect goes (one Instagram account), the file comes next
        s.instagram.publisher = Some(Arc::new(Ig { ready: true }));
        let f = form(&s, &mut p);
        assert!(f.ready && f.connect.is_none());
        assert_eq!(f.why_not.as_deref(), Some("Export first, or type the path of a video"));
        assert!(!f.can_check());
        p.form.path = " /x/reel.mp4 ".into();
        let f = form(&s, &mut p);
        assert_eq!((f.file.as_deref(), f.key.as_str()), (Some("/x/reel.mp4"), "instagramReel|/x/reel.mp4"));
        assert_eq!(f.why_not.as_deref(), Some("Check the file first"));
        assert!(f.can_check() && f.offers_last_export(&p).is_none(), "no last export to go back to");
        // a check of another file does not count
        p.form.preflight = Some(json!({"ok": true}));
        p.form.preflight_for = "instagramReel|/x/other.mp4".into();
        assert_eq!(form(&s, &mut p).why_not.as_deref(), Some("Check the file first"));
        p.form.preflight_for = "instagramReel|/x/reel.mp4".into();
        p.form.preflight = Some(json!({"ok": false, "fixable": "a copy at 30 fps", "unfixable": []}));
        let f = form(&s, &mut p);
        assert_eq!(f.why_not.as_deref(), Some("Fix what the check found first"));
        assert!(f.fix_offered && f.can_fix());
        p.form.preflight = Some(json!({"ok": false, "fixable": "a copy", "unfixable": ["duration"]}));
        assert!(!form(&s, &mut p).fix_offered, "no copy mends a length");
        p.form.preflight = Some(json!({"ok": true}));
        let f = form(&s, &mut p);
        assert_eq!((f.why_not.clone(), f.run_label()), (None, "Publish Reel"));
        // a publish running
        let progress = job(&mut s, 7, false, None);
        *progress.status.lock().unwrap() = "uploading".into();
        p.form.job = Some(7);
        p.form.job_for = f.key.clone();
        let f = form(&s, &mut p);
        assert_eq!(f.why_not.as_deref(), Some("Publishing…"));
        assert!(f.busy && f.wants_repaint() && !f.can_fix());
        let line = f.publish_line.expect("the publish line");
        assert_eq!((line.text.as_str(), line.tone, line.progress), ("uploading", Tone::Busy, Some(0.0)));
        // …which failed
        progress.finished.store(true, Ordering::Relaxed);
        *progress.error.lock().unwrap() = Some("the token expired".into());
        let line = form(&s, &mut p).publish_line.unwrap();
        assert_eq!((line.text.as_str(), line.tone), ("the token expired", Tone::Failed));
        // another file's publish is not this one's
        p.form.job_for = "instagramReel|/x/other.mp4".into();
        assert!(form(&s, &mut p).publish_line.is_none());
        // the Media File is the export itself
        p.pick(Destination::MediaFile);
        assert_eq!(form(&s, &mut p).why_not.as_deref(), Some("the Media File is the export itself"));
    }

    #[test]
    fn a_finished_fixed_copy_becomes_the_file() {
        let mut s = Session::default();
        let mut p = Publishing::default();
        p.pick(Destination::InstagramReel);
        p.form.path = "/x/reel.mp4".into();
        // a failed copy stays a failure under its button
        job(&mut s, 3, true, Some("the encoder stopped"));
        p.form.fix_job = Some(3);
        let f = form(&s, &mut p);
        assert_eq!(f.fix_line, Some(JobLine { running: false, fraction: 0.0, text: "the encoder stopped".into() }));
        assert_eq!(p.form.path, "/x/reel.mp4");
        // a finished one: its file, and its own pre-flight
        job(&mut s, 4, true, None);
        s.publish.outcomes.insert(4, Arc::new(Mutex::new(Some(json!({"path": "/x/reel-fixed.mp4", "preflight": {"ok": true}})))));
        p.form.fix_job = Some(4);
        let f = form(&s, &mut p);
        assert_eq!((p.form.path.as_str(), p.form.fix_job, f.file.as_deref()), ("/x/reel-fixed.mp4", None, Some("/x/reel-fixed.mp4")));
        assert_eq!(f.preflight, Some(json!({"ok": true})), "checked already");
        assert_eq!(p.form.preflight_for, "instagramReel|/x/reel-fixed.mp4");
    }

    #[test]
    fn the_checklist_reads_the_preflight() {
        let pre = json!({"errors": 1, "warnings": 2, "checks": [
            {"id": "duration", "status": "fail", "label": "Duration", "value": "1.0 s", "need": "3 s to 15 min", "fix": "Make it longer"},
            {"id": "codec", "status": "pass", "label": "Codec", "value": "H.264", "need": "H.264", "fix": "never shown"},
            {"status": "odd", "label": "Loudness"},
        ]});
        let c = checklist(&pre);
        assert_eq!((c.summary.as_str(), c.status), ("1 problem(s) to fix before publishing", CheckStatus::Fail));
        let [dur, codec, odd] = c.checks.as_slice() else { panic!("{:?}", c.checks) };
        assert_eq!(
            (dur.status, dur.line.as_str(), dur.need.as_deref(), dur.fix.as_deref()),
            (CheckStatus::Fail, "Duration: 1.0 s", Some("3 s to 15 min"), Some("Make it longer"))
        );
        assert_eq!(dur.label, "fail: Duration — 1.0 s");
        assert_eq!((codec.need.clone(), codec.fix.clone()), (None, None), "a pass needs no fix");
        assert_eq!((odd.id.as_str(), odd.status, odd.label.as_str()), ("check", CheckStatus::Info, "odd: Loudness — "));
        assert_eq!(checklist(&json!({"warnings": 1})).summary, "Ready to publish, with 1 warning(s)");
        assert_eq!((checklist(&json!(null)).summary.as_str(), checklist(&json!(null)).status), ("Ready to publish", CheckStatus::Pass));
        let many = json!({"checks": vec![json!({"status": "pass"}); 500]});
        assert_eq!(checklist(&many).checks.len(), MAX_CHECKS, "a hostile list is capped");
    }

    #[test]
    fn caption_counts_and_channels() {
        assert_eq!(caption_count("Robots #ai"), ("10/2200 · #1/30 · @0/20".to_string(), false));
        let tags: String = (0..31).map(|i| format!("#t{i} ")).collect();
        assert!(caption_count(&tags).1, "over the hashtags");
        let list = json!({"channels": [{"id": "UC1", "title": "Workshop", "handle": "@workshop"}, {"id": "UC2", "title": "Second"}, "hostile"]});
        let ch = channels_of(&list);
        assert_eq!(ch.iter().map(Channel::label_with_handle).collect::<Vec<_>>(), ["Workshop (@workshop)", "Second", ""]);
        assert!(channels(&Session::default()).is_empty() && !has_youtube(&Session::default()));
        let mut p = Publishing::default();
        assert_eq!((p.youtube_channel_shown(), p.form.channel_shown()), ("Default channel".to_string(), "Default channel".to_string()));
        p.pick_youtube_channel("UC1".into(), "Workshop (@workshop)".into());
        p.form.pick_channel("UC2".into(), "Second".into());
        assert_eq!((p.youtube_channel_shown(), p.form.channel_shown()), ("Workshop (@workshop)".to_string(), "Second".to_string()));
        p.form.path = "/x/a.mp4".into();
        p.form.use_last_export();
        assert!(p.form.path.is_empty());
    }

    #[test]
    fn youtube_uploads_are_private_and_titled_like_the_file() {
        let mut p = Publishing::default();
        assert_eq!(youtube_params(&p, "/x/Robots.mp4", "Robots"), json!({"path": "/x/Robots.mp4", "title": "Robots"}));
        assert_eq!(youtube_params(&p, "/x/.mp4", "  ")["title"], "FilmCraft export");
        p.youtube_channel = "UC1".into();
        assert_eq!(youtube_params(&p, "/x/a.mp4", "a")["channel"], "UC1");
    }

    /// The YouTube status line: the sign-in while it runs, else the upload, else the sign-in's
    /// end, else why it cannot upload.
    #[test]
    fn the_youtube_line_follows_the_sign_in_and_the_upload() {
        let mut s = Session::default();
        let sign_in = job(&mut s, 1, false, None);
        *sign_in.status.lock().unwrap() = "Waiting for the browser".into();
        let upload = job(&mut s, 2, false, None);
        upload.total.store(4, Ordering::Relaxed);
        upload.done.store(1, Ordering::Relaxed);
        let (c, u) = (s.jobs[0].clone(), s.jobs[1].clone());
        let line = youtube_line(&s, Some(&c), Some(&u), None);
        assert_eq!((line.text.as_str(), line.tone, line.progress), ("Waiting for the browser", Tone::Busy, None), "the sign-in first");
        sign_in.finished.store(true, Ordering::Relaxed);
        let line = youtube_line(&s, Some(&c), Some(&u), None);
        assert_eq!((line.tone, line.progress), (Tone::Busy, Some(0.25)));
        assert!(line.text.starts_with("Uploading… 25%"), "{}", line.text);
        upload.finished.store(true, Ordering::Relaxed);
        let line = youtube_line(&s, Some(&c), Some(&u), None);
        assert_eq!((line.text.as_str(), line.tone, line.link.clone()), ("Uploaded to YouTube", Tone::Done, None));
        s.youtube.outcomes.insert(2, Arc::new(Mutex::new(Some(json!({"url": "https://www.youtube.com/watch?v=x"})))));
        assert_eq!(youtube_line(&s, None, Some(&u), None).link.as_deref(), Some("https://www.youtube.com/watch?v=x"));
        s.youtube.outcomes.insert(2, Arc::new(Mutex::new(Some(json!({"url": "https://elsewhere.example/x"})))));
        assert_eq!(youtube_line(&s, None, Some(&u), None).link, None, "only YouTube's own pages");
        *upload.error.lock().unwrap() = Some("quota".into());
        assert_eq!(youtube_line(&s, None, Some(&u), None).text, "Upload failed: quota");
        *sign_in.error.lock().unwrap() = Some("cancelled".into());
        assert_eq!((youtube_line(&s, Some(&c), None, None).text.as_str(), youtube_line(&s, Some(&c), None, None).tone), ("cancelled", Tone::Failed));
        let line = youtube_line(&s, None, None, Some("No channel connected"));
        assert_eq!((line.text.as_str(), line.tone), ("No channel connected", Tone::Faint));
    }

    #[test]
    fn uploads_wait_for_an_export() {
        let s = Session::default();
        let p = Publishing::default();
        assert!(photos_upload(&s, &p).is_none() && youtube_upload(&s, &p).is_none());
        let up = PhotosUpload { path: "/x/a.mp4".into(), file: "a.mp4".into(), busy: false, why_not: Some("not connected".into()), line: None };
        assert_eq!((up.enabled(), up.label()), (false, "not connected"));
        assert_eq!(file_name("/x/Robots.mp4"), "Robots.mp4");
    }

    #[test]
    fn the_rows_of_the_media_file_settings() {
        let mut s = ExportSettings::default();
        // EXR bit depth: a hostile index changes nothing
        set_exr_depth(&mut s, 1);
        assert_eq!(s.exr_depth, ExrDepth::Float);
        set_exr_depth(&mut s, 99);
        assert_eq!(s.exr_depth, ExrDepth::Float);
        assert_eq!(exr_depth_names(), ["16-bit half float", "32-bit float"]);
        // Video is VR: unset when it is what the sequence is
        assert!(vr_offered(Format::H264) && !vr_offered(Format::ExrSequence));
        assert!(!vr_on(&s, false) && vr_on(&s, true));
        set_vr(&mut s, true, false);
        assert_eq!(s.vr, Some(true));
        set_vr(&mut s, true, true);
        assert_eq!(s.vr, None);
        set_vr(&mut s, false, true);
        assert_eq!((s.vr, vr_on(&s, true)), (Some(false), false));
        // embedded captions: H.264 and H.265 only
        s.format = Format::H264;
        assert_eq!(caption_modes_offered(s.format), 4);
        set_caption_mode(&mut s, 3);
        assert!(s.embed_captions && !s.burn_captions && s.caption_sidecar.is_none());
        assert_eq!(caption_mode(&s), 3);
        set_caption_mode(&mut s, 2);
        assert_eq!((caption_mode(&s), s.caption_sidecar.as_deref(), s.embed_captions), (2, Some("srt"), false));
        set_caption_mode(&mut s, 1);
        assert_eq!(caption_mode(&s), 1);
        set_caption_mode(&mut s, 3);
        s.format = Format::ProRes;
        keep_embedding_possible(&mut s);
        assert_eq!((s.embed_captions, caption_mode(&s), caption_modes_offered(s.format)), (false, 0, 3));
        assert_eq!(caption_mode_names()[3], "Embed in Output File");
    }
}
