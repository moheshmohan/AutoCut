//! Client for the desktop app's JSON-lines control protocol. A connection per request in flight,
//! reused once its reply is in. An idle connection that the app closed, or soon will, is dropped for
//! a fresh one before use, and a request that was never written is resent once; any later failure is
//! returned, not retried, because the app may have run the command.
//!
//! **Signing in** (`docs/control-protocol.md`). Each new connection first sends upstream's `auth`
//! request with the token (`FILMCRAFT_CONTROL_TOKEN`, else the app's token file), and its requests
//! then carry no token. An app that predates `auth` (AutoCut 0.16.0 and earlier) answers it with
//! its per-request refusal, `control authentication failed`, and closes the connection; the
//! client then opens another and sends the token on every request, as those apps require, and
//! keeps doing so for the rest of its life (newer apps take that too). A refused token
//! (`authentication required`) is final and says where the token came from.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Mutex;

use crate::{AutomationError, control_token};

/// How often a blocking export's app job is polled.
const JOB_POLL: Duration = Duration::from_millis(250);
/// The command a job is polled with.
const JOBS_LIST: &str = "jobs.list";
/// Idle connections kept for reuse; the app serves at most 16 at once.
const MAX_IDLE: usize = 4;
/// How long a connection is kept without a request. The app closes one after 120 s
/// (`apps/filmcraft/src/control_server.rs`), so a connection near that age could be closed between
/// the check and the write, and the request on it could then not be resent safely.
const IDLE_LIFE: Duration = Duration::from_secs(90);
/// How the app's reply to a request without its token begins (`apps/filmcraft/src/control_server.rs`).
/// An app that predates `auth` answers an `auth` request with it too.
const AUTH_FAILED: &str = "control authentication failed";
/// The method that signs a connection in, and the app's refusal of it (upstream's wording).
const AUTH_METHOD: &str = "auth";
const AUTH_REQUIRED: &str = "authentication required";
/// How long the app has to answer `auth`.
const SIGN_IN_WAIT: Duration = Duration::from_secs(10);
/// How long a request waits for its reply.
const REPLY_WAIT: Duration = Duration::from_secs(90);
/// Longest reply to `auth` read; the app's is under 100 bytes.
const MAX_SIGN_IN_REPLY: u64 = 64 * 1024;
/// Longest reply line read, so a program on the port that never ends its line can't make the
/// client allocate without bound. The app's biggest replies (a long project's inspection) are a
/// few MB.
const MAX_REPLY: u64 = 256 * 1024 * 1024;

/// How this client's connections sign in: not known before the first one.
const MODE_UNKNOWN: u8 = 0;
/// `auth` once per connection.
const MODE_AUTH: u8 = 1;
/// The token on every request (an app that predates `auth`).
const MODE_PER_LINE: u8 = 2;

/// A connection to the app: its buffered read half and its write half.
type Conn = (BufReader<tokio::net::tcp::OwnedReadHalf>, tokio::net::tcp::OwnedWriteHalf);

/// A connection with no request in flight: whether it sends the token on every request, and since
/// when it has been idle.
struct Idle {
    conn: Conn,
    per_line: bool,
    since: Instant,
}

/// How an `auth` request was answered.
enum SignIn {
    Authenticated,
    /// The app predates `auth`: it wants the token on every request.
    PredatesAuth,
    /// The app refused the token; its error.
    Refused(String),
}

/// Why a new connection could not be opened: [`Open::Retry`] when it went away during the
/// sign-in (an app restarting), worth one fresh connection; anything else is final.
enum Open {
    Retry(AutomationError),
    Final(AutomationError),
}

pub struct BridgeClient {
    addr: String,
    /// Inherited from the same owner-controlled environment as the desktop app.
    token: Option<String>,
    /// Without [`Self::token`], the owner-only file the app wrote its token to
    /// ([`crate::control_token`]); read for each new connection, so a restarted app's new token is
    /// used.
    token_file: Option<std::path::PathBuf>,
    /// Connections with no request in flight. A request takes one (or opens one) for its whole
    /// round trip and puts it back only once the reply is read, so a slow or abandoned request
    /// never holds up the others or leaves its late reply for the next one to read (#1538).
    idle: Mutex<Vec<Idle>>,
    next_id: AtomicU64,
    /// [`MODE_UNKNOWN`], [`MODE_AUTH`] or [`MODE_PER_LINE`]: what the app took last.
    mode: AtomicU8,
}

impl BridgeClient {
    /// `addr` such as `127.0.0.1:9877` (loopback only). The token is `FILMCRAFT_CONTROL_TOKEN`
    /// from the environment, else the token the app wrote for its port
    /// ([`crate::control_token::path`]); each connection signs in with it (see the module docs).
    pub fn new(addr: impl Into<String>) -> Result<Self, AutomationError> {
        let addr = addr.into();
        let host = addr.rsplit_once(':').map(|(h, _)| h).unwrap_or(&addr);
        if !matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1") {
            return Err(AutomationError::BadRequest(format!("bridge address must be loopback, got `{addr}`")));
        }
        let token_file = control_token::port_of(&addr).and_then(control_token::path);
        Ok(Self {
            addr,
            token: control_token::from_env(),
            token_file,
            idle: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
            mode: AtomicU8::new(MODE_UNKNOWN),
        })
    }

    /// The token sent with each request: the environment's, else the one in the app's file.
    async fn credential(&self) -> Option<String> {
        if let Some(t) = &self.token {
            return Some(t.clone());
        }
        let file = tokio::fs::File::open(self.token_file.as_ref()?).await.ok()?;
        let mut text = String::new();
        file.take(256).read_to_string(&mut text).await.ok()?;
        control_token::parse(&text)
    }

    /// The app's refusal of a request's token, saying where the token came from and what to do.
    fn refused(&self, sent: bool, error: &str) -> AutomationError {
        let file = self.token_file.as_ref().map_or_else(|| "the app's token file".to_string(), |p| p.display().to_string());
        let source = match (&self.token, sent) {
            (Some(_), _) => format!("{} from the environment", control_token::ENV),
            (None, true) => file,
            (None, false) => {
                return AutomationError::Bridge(format!(
                    "{error}: no control token (no {} in the environment, none in {file}); start the app with `--control <port>` or FILMCRAFT_CONTROL_PORT, which writes it there",
                    control_token::ENV
                ));
            }
        };
        AutomationError::Bridge(format!(
            "{error}: the app at {} refused the token ({source}); restart the app, or unset a stale {}",
            self.addr,
            control_token::ENV
        ))
    }

    /// Run engine command `id` in the app. A blocking export (`file.exportMedia` with
    /// `wait: true`, see [`crate::long_job::LONG_COMMANDS`]) is started as an app job and polled
    /// here until it finishes, so the app keeps repainting (its status bar shows the progress) and
    /// answering other requests, and no request waits on the control server's 60 s reply limit
    /// (#91, #92). The reply is the same as a blocking export's: `{job, path, result}` (plus
    /// [`crate::long_job::JOB_EXTRAS`]: `offlineMedia`, an upload's `upload`), or the job's error.
    pub async fn execute(&self, id: &str, mut params: Value) -> Result<Value, AutomationError> {
        if id == JOBS_LIST {
            return self.jobs().await;
        }
        if !crate::long_job::is_long(id, &params) {
            return self.call("engine.execute", json!({"command": id, "params": params})).await;
        }
        crate::long_job::job_params(id, &mut params);
        let mut start = self.call("engine.execute", json!({"command": id, "params": params})).await?;
        // (the engine knows what some answer, and when their job is all done)
        start = match filmcraft_engine::waited::Waiter::new(id, start) {
            Ok(mut w) => loop {
                tokio::time::sleep(JOB_POLL).await;
                let jobs = self.jobs().await?;
                let job = w.job();
                let entry = jobs.as_array().and_then(|a| a.iter().find(|j| j["id"].as_u64() == Some(job)));
                let answer = entry.map_or_else(|| Some(Err(format!("{id}: job {job} is gone"))), |j| w.see(j));
                if let Some(r) = answer {
                    return r.map_err(AutomationError::App);
                }
            },
            Err(start) => start,
        };
        let Some((job, ingest)) = crate::long_job::started_job(&start) else { return Ok(start) };
        let done = loop {
            tokio::time::sleep(JOB_POLL).await;
            let jobs = self.jobs().await?;
            let Some(j) = jobs.as_array().and_then(|a| a.iter().find(|j| j["id"].as_u64() == Some(job))).cloned() else {
                break Value::Null;
            };
            if j["finished"].as_bool() == Some(true) {
                break j;
            }
        };
        let result = done.get("result").cloned().unwrap_or(Value::Null);
        if let Some(e) = result.get("error").and_then(Value::as_str) {
            if ingest {
                crate::long_job::add_error(&mut start, &format!("ingest: {e}"));
                return Ok(start);
            }
            let what = if crate::long_job::exports(id) { "export".to_string() } else { format!("`{id}`") };
            return Err(AutomationError::App(format!("{what} failed: {e}")));
        }
        if let Some(o) = start.as_object_mut() {
            o.insert("result".into(), result);
            for k in crate::long_job::JOB_EXTRAS {
                if let Some(v) = done.get(*k) {
                    o.insert((*k).into(), v.clone());
                }
            }
        }
        Ok(start)
    }

    /// The app's `jobs.list`, asked for a second time when the first answer is lost: it is what
    /// every wait polls, and one lost poll must not end the wait for an export that carries on in
    /// the app. The list takes no parameters and starts nothing, so asking twice does no more than
    /// asking once; no other command is asked for twice.
    async fn jobs(&self) -> Result<Value, AutomationError> {
        let list = || self.call("engine.execute", json!({"command": JOBS_LIST, "params": {}}));
        match list().await {
            Err(AutomationError::Bridge(_)) => list().await,
            answered => answered,
        }
    }

    /// Call a control method; returns `result` or the app's error.
    ///
    /// Only a request that was never written is resent. Once the app may have read it, the command
    /// may have run, and the app keeps no request ids to drop a repeat, so a later failure (no
    /// reply, timeout, a reply it would not send) is reported instead of run twice.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, AutomationError> {
        for attempt in 0..2 {
            // A retry gets a fresh connection: the failed one may have been closed by an app restart.
            let idle = if attempt == 0 { self.take_idle().await } else { None };
            let (mut conn, per_line) = match idle {
                Some(c) => c,
                None => match self.open().await {
                    Ok(c) => c,
                    Err(Open::Retry(_)) if attempt == 0 => continue,
                    Err(Open::Retry(e) | Open::Final(e)) => return Err(e),
                },
            };
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            // A signed-in connection's requests carry no token; an app that predates `auth`
            // wants it on every one (`null` when there is none, as before).
            let token = if per_line { self.credential().await } else { None };
            let mut request = json!({"id": id, "method": method, "params": params});
            if per_line {
                request["token"] = json!(token);
            }
            let line = format!("{request}\n");
            if let Err((e, sent)) = write_request(&mut conn.1, line.as_bytes()).await {
                // Bytes that reached the socket may reach the app, which runs a request left
                // without its newline when the connection closes, so only an unsent one is resent.
                if attempt == 0 && !sent {
                    continue;
                }
                let e = self.transport_error(&e);
                return Err(if sent { self.unanswered(e) } else { e });
            }
            let v = self.read_reply(&mut conn, id, REPLY_WAIT, MAX_REPLY).await.map_err(|e| self.unanswered(e))?;
            let error = v.get("error").and_then(Value::as_str).unwrap_or("error");
            // the app closes a connection whose token it refused: it is not kept
            if v.get("ok").and_then(Value::as_bool) != Some(true) && error.starts_with(AUTH_FAILED) {
                return Err(self.refused(token.is_some(), error));
            }
            let mut idle = self.idle.lock().await;
            if idle.len() < MAX_IDLE {
                idle.push(Idle { conn, per_line, since: Instant::now() });
            }
            drop(idle);
            return if v.get("ok").and_then(Value::as_bool) == Some(true) {
                Ok(v.get("result").cloned().unwrap_or(Value::Null))
            } else {
                Err(AutomationError::App(error.to_string()))
            };
        }
        Err(AutomationError::Bridge("unreachable".into()))
    }

    /// An idle connection that is still open, with whether it sends the token on every request.
    /// Nothing is owed on one, so a connection that reads as closed, failed or holding stray bytes
    /// (the app restarted or hung up since its last reply) is dropped here, before a request is
    /// written to it and then cannot be safely resent; so is one idle for [`IDLE_LIFE`].
    async fn take_idle(&self) -> Option<(Conn, bool)> {
        let mut idle = self.idle.lock().await;
        while let Some(Idle { mut conn, per_line, since }) = idle.pop() {
            // still pending at the zero deadline: open and quiet
            if since.elapsed() < IDLE_LIFE && tokio::time::timeout(Duration::ZERO, conn.0.fill_buf()).await.is_err() {
                return Some((conn, per_line));
            }
        }
        None
    }

    /// A new connection, signed in: with `auth` (`false`: its requests carry no token), or, to an
    /// app that predates `auth`, a plain one whose requests carry the token (`true`).
    async fn open(&self) -> Result<(Conn, bool), Open> {
        if self.mode.load(Ordering::Relaxed) != MODE_PER_LINE {
            let mut conn = self.connect().await.map_err(Open::Final)?;
            let token = self.credential().await;
            match self.sign_in(&mut conn, token.as_deref()).await? {
                SignIn::Authenticated => {
                    self.mode.store(MODE_AUTH, Ordering::Relaxed);
                    return Ok((conn, false));
                }
                SignIn::Refused(error) => return Err(Open::Final(self.refused(token.is_some(), &error))),
                // that connection is closed by the app: another, with the token on every request
                SignIn::PredatesAuth => self.mode.store(MODE_PER_LINE, Ordering::Relaxed),
            }
        }
        Ok((self.connect().await.map_err(Open::Final)?, true))
    }

    /// Send `auth` with `token` (empty when there is none, which the app refuses) and read the
    /// answer.
    async fn sign_in(&self, conn: &mut Conn, token: Option<&str>) -> Result<SignIn, Open> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let line = format!("{}\n", json!({"id": id, "method": AUTH_METHOD, "params": {"token": token.unwrap_or("")}}));
        conn.1.write_all(line.as_bytes()).await.map_err(|e| Open::Retry(self.transport_error(&e)))?;
        let reply = match self.read_reply(conn, id, SIGN_IN_WAIT, MAX_SIGN_IN_REPLY).await {
            Ok(v) => v,
            // the app going away mid-sign-in (restarting) is worth one fresh connection; another
            // program on the port, or no answer in time, is final
            Err(e) if e.to_string() == self.closed_without_reply().to_string() => return Err(Open::Retry(e)),
            Err(e) => return Err(Open::Final(e)),
        };
        if reply.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(SignIn::Authenticated);
        }
        let error = reply.get("error").and_then(Value::as_str).unwrap_or("error");
        if error.starts_with(AUTH_FAILED) {
            Ok(SignIn::PredatesAuth)
        } else if error.starts_with(AUTH_REQUIRED) {
            Ok(SignIn::Refused(error.to_string()))
        } else {
            // e.g. "too many control connections"
            Err(Open::Final(AutomationError::App(error.to_string())))
        }
    }

    /// Read the reply to request `id`: one line of at most `max` bytes within `wait`, checked to be
    /// the control server's (`{"ok": …}`; a success echoes `id`).
    async fn read_reply(&self, conn: &mut Conn, id: u64, wait: Duration, max: u64) -> Result<Value, AutomationError> {
        let mut buf = String::new();
        let n = tokio::time::timeout(wait, (&mut conn.0).take(max.saturating_add(1)).read_line(&mut buf))
            .await
            .map_err(|_| AutomationError::Bridge("timeout".into()))?
            .map_err(|e| self.transport_error(&e))?;
        if n == 0 {
            return Err(self.closed_without_reply());
        }
        if u64::try_from(n).unwrap_or(u64::MAX) > max {
            return Err(AutomationError::Bridge(format!("{} sent a reply longer than {max} bytes", self.addr)));
        }
        let v: Value = serde_json::from_str(&buf).map_err(|_| AutomationError::Bridge(self.wrong_server()))?;
        // A reply the app never sends (another program on the port, e.g. a different tool's
        // server) used to surface as a bare parse or `ok` error. The app echoes the request's `id`
        // on success; its own `ok: false` rejects (bad token, junk line) may carry none.
        let known = match v.get("ok") {
            Some(Value::Bool(true)) => v.get("id") == Some(&json!(id)),
            Some(Value::Bool(false)) => true,
            _ => false,
        };
        if !known {
            return Err(AutomationError::Bridge(self.wrong_server()));
        }
        Ok(v)
    }

    /// The peer answered, but not as the control server does (`{"ok": ...}` per line, a success
    /// echoing the request's `id`): another program owns the port.
    fn wrong_server(&self) -> String {
        format!("{} is not a FilmCraft control server: something else is listening on this port", self.addr)
    }

    /// The peer hung up without answering (a clean close, or a reset).
    fn closed_without_reply(&self) -> AutomationError {
        AutomationError::Bridge(format!("{} closed the connection without a reply", self.addr))
    }

    /// `e`, a failure after the request was sent, saying that it is not known whether it ran
    /// (another program on the port ran nothing).
    fn unanswered(&self, e: AutomationError) -> AutomationError {
        match e {
            AutomationError::Bridge(why) if why != self.wrong_server() => {
                AutomationError::Bridge(format!("{why}; the request was sent, so it may have run: it was not sent again, look at the app before you repeat it"))
            }
            e => e,
        }
    }

    /// A failed read or write: a peer that went away is named as such.
    fn transport_error(&self, e: &std::io::Error) -> AutomationError {
        if matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::NotConnected) {
            self.closed_without_reply()
        } else {
            AutomationError::Bridge(e.to_string())
        }
    }

    async fn connect(&self) -> Result<Conn, AutomationError> {
        let s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&self.addr))
            .await
            .map_err(|_| AutomationError::Bridge(format!("timed out connecting to {}", self.addr)))?
            .map_err(|e| AutomationError::Bridge(format!("cannot connect to {} ({e}); start the app with `filmcraft --control <port>`", self.addr)))?;
        let (r, w) = s.into_split();
        Ok((BufReader::new(r), w))
    }
}

/// Write a whole request. On failure, also says whether any of its bytes were sent.
async fn write_request<W: AsyncWrite + Unpin>(w: &mut W, bytes: &[u8]) -> Result<(), (std::io::Error, bool)> {
    let mut left = bytes;
    let mut sent = false;
    while !left.is_empty() {
        match w.write(left).await {
            Ok(0) => return Err((std::io::ErrorKind::WriteZero.into(), sent)),
            Ok(n) => {
                sent = true;
                left = left.get(n..).unwrap_or_default();
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err((e, sent)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::net::TcpListener;

    /// The app's answer to `auth`, when `req` is one: it signs the connection in.
    fn signed_in(req: &Value) -> Option<String> {
        (req["method"] == AUTH_METHOD).then(|| format!("{}\n", json!({"id": req["id"], "ok": true, "result": {"authenticated": true}})))
    }

    /// A stand-in for the app's control server: the export starts job 7, which `jobs.list` reports
    /// running twice and then finished with `result`. Every request after `auth` is recorded.
    async fn fake_app(result: Value) -> (String, Arc<Mutex<Vec<Value>>>) {
        fake_app_with(result, None).await
    }

    /// [`fake_app`] whose finished job also lists `extra` (`offlineMedia`, `upload`, …).
    async fn fake_app_with(result: Value, extra: Option<(&'static str, Value)>) -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let mut lines = BufReader::new(r).lines();
            let mut polls = 0;
            while let Ok(Some(line)) = lines.next_line().await {
                let req: Value = serde_json::from_str(&line).unwrap();
                if let Some(reply) = signed_in(&req) {
                    w.write_all(reply.as_bytes()).await.unwrap();
                    continue;
                }
                log.lock().await.push(req.clone());
                let reply = match req["params"]["command"].as_str() {
                    Some("file.exportMedia" | "photos.upload") => json!({"job": 7, "path": "/tmp/out.mov"}),
                    Some("file.import") => json!({"items": [2], "errors": [], "ingest": {"copied": [], "job": {"job": 7}}}),
                    Some("clip.hyperlapse360") => json!({"clips": [5], "stabilize": {"job": 7}}),
                    Some("insta360.download") => json!({"job": 7, "names": ["VID_093"]}),
                    Some("media.upscale") => json!({"off": [3]}),
                    Some("jobs.list") => {
                        polls += 1;
                        let finished = polls >= 3;
                        let mut j = json!({"id": 7, "finished": finished, "result": if finished { result.clone() } else { Value::Null }});
                        if let Some((k, v)) = extra.clone().filter(|_| finished) {
                            j[k] = v;
                        }
                        json!([j])
                    }
                    _ => json!(null),
                };
                let line = format!("{}\n", json!({"id": req["id"], "ok": true, "result": reply}));
                w.write_all(line.as_bytes()).await.unwrap();
            }
        });
        (addr, seen)
    }

    /// A blocking bridge export runs as an app job (#91, #92): the app never sees `wait: true` (it
    /// would encode on its UI thread and the reply would time out after 60 s), and the caller still
    /// gets the finished result.
    #[tokio::test]
    async fn a_blocking_export_is_polled_as_a_job() {
        let (addr, seen) = fake_app(json!({"frames": 642})).await;
        let b = BridgeClient::new(addr).unwrap();
        let r = b.execute("file.exportMedia", json!({"path": "/tmp/out.mov", "wait": true})).await.unwrap();
        assert_eq!(r, json!({"job": 7, "path": "/tmp/out.mov", "result": {"frames": 642}}));
        let seen = seen.lock().await;
        assert_eq!(seen[0]["params"]["params"]["wait"], json!(false));
        assert!(seen.iter().all(|q| q["params"]["params"]["wait"] != json!(true)));
        assert_eq!(seen.iter().filter(|q| q["params"]["command"] == "file.exportMedia").count(), 1, "started once");
        assert_eq!(seen.iter().filter(|q| q["params"]["command"] == "jobs.list").count(), 3);
    }

    /// The offline media a polled export drew comes back as in a blocking export's reply (#1054).
    #[tokio::test]
    async fn a_polled_export_reports_its_offline_media() {
        let off = json!([{"item": 8, "status": "missing"}]);
        let (addr, _) = fake_app_with(json!({"frames": 3}), Some(("offlineMedia", off.clone()))).await;
        let b = BridgeClient::new(addr).unwrap();
        let r = b.execute("file.exportMedia", json!({"path": "/tmp/out.mov", "wait": true})).await.unwrap();
        assert_eq!(r["offlineMedia"], off, "{r}");
    }

    /// A Google Photos upload in the app is polled the same way; its media item comes back.
    #[tokio::test]
    async fn a_polled_upload_reports_its_media_item() {
        let item = json!({"mediaItemId": "M1", "productUrl": "https://photos.google.com/lr/photo/M1"});
        let (addr, seen) = fake_app_with(json!({"bytes": 10}), Some(("upload", item.clone()))).await;
        let b = BridgeClient::new(addr).unwrap();
        let r = b.execute("photos.upload", json!({"path": "/tmp/out.mov", "wait": true})).await.unwrap();
        assert_eq!(r, json!({"job": 7, "path": "/tmp/out.mov", "result": {"bytes": 10}, "upload": item}));
        assert_eq!(seen.lock().await[0]["params"]["params"]["wait"], json!(false), "the app runs it as a job");
    }

    #[tokio::test]
    async fn a_failed_blocking_export_is_an_error() {
        let (addr, _) = fake_app(json!({"error": "encode: disk full"})).await;
        let b = BridgeClient::new(addr).unwrap();
        let e = b.execute("file.exportMedia", json!({"path": "/tmp/out.mov", "wait": true})).await.unwrap_err();
        assert!(e.to_string().contains("export failed: encode: disk full"), "{e}");
    }

    /// A waited import leaves the app free while it transcodes, like an export: its ingest runs as
    /// a job this side polls. The import is done by then, so a failed job is one of its `errors`.
    #[tokio::test]
    async fn a_waited_import_is_polled_as_a_job() {
        for (result, errors) in [(json!({"frames": 8}), json!([])), (json!({"error": "disk full"}), json!(["ingest: disk full"]))] {
            let (addr, seen) = fake_app(result).await;
            let b = BridgeClient::new(addr).unwrap();
            let r = b.execute("file.import", json!({"paths": ["/tmp/a.mov"], "wait": true})).await.unwrap();
            assert_eq!((&r["items"], &r["errors"]), (&json!([2]), &errors), "{r}");
            let seen = seen.lock().await;
            assert_eq!(seen[0]["params"]["params"]["wait"], json!(false));
            assert_eq!(seen.iter().filter(|q| q["params"]["command"] == "jobs.list").count(), 3);
        }
    }

    /// The tools whose waited answer has a form of its own are polled as well, and answer in that
    /// form; one that had nothing to do started no job, and its answer is the answer.
    #[tokio::test]
    async fn tools_with_an_answer_of_their_own_are_polled_as_jobs() {
        let steady = json!({"clips": [{"clip": 5}]});
        let (addr, seen) = fake_app_with(json!({"frames": 9}), Some(("vr360", steady.clone()))).await;
        let b = BridgeClient::new(addr).unwrap();
        let r = b.execute("clip.hyperlapse360", json!({"clips": [5], "wait": true})).await.unwrap();
        assert_eq!(r, json!({"clips": [5], "stabilize": {"job": 7, "result": steady}}));
        assert!(seen.lock().await.iter().all(|q| q["params"]["params"]["wait"] != json!(true)), "the app never waits");

        let got = json!({"downloads": [{"name": "VID_093"}], "recordings": [{"item": 4}]});
        let (addr, seen) = fake_app_with(json!({}), Some(("insta360", got))).await;
        let b = BridgeClient::new(addr).unwrap();
        let r = b.execute("insta360.download", json!({"names": ["VID_093"], "wait": true})).await.unwrap();
        assert_eq!(r, json!({"job": 7, "names": ["VID_093"], "downloads": [{"name": "VID_093"}], "recordings": [{"item": 4}]}));
        assert_eq!(seen.lock().await[0]["params"]["params"], json!({"names": ["VID_093"], "wait": false, "import": true}), "the app imports what it fetched");

        let (addr, _) = fake_app_with(json!({}), Some(("vr360", json!({"error": "nothing was changed: stopped"})))).await;
        let b = BridgeClient::new(addr).unwrap();
        let e = b.execute("clip.hyperlapse360", json!({"wait": true})).await.unwrap_err().to_string();
        assert!(e.contains("nothing was changed"), "{e}");

        let (addr, seen) = fake_app(json!({})).await;
        let b = BridgeClient::new(addr).unwrap();
        assert_eq!(b.execute("media.upscale", json!({"off": true, "wait": true})).await.unwrap(), json!({"off": [3]}));
        assert_eq!(seen.lock().await.len(), 1, "no job to ask for");
    }

    /// A stand-in for the app that serves any number of connections and answers each request on
    /// its own, as the app does: `slow` after `slow_reply` (never when `None`), anything else at
    /// once with its command id. The ids of the requests it receives are sent to the returned channel.
    async fn slow_app(slow_reply: Option<Duration>) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (seen, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    let (r, w) = s.into_split();
                    let w = Arc::new(Mutex::new(w));
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let req: Value = serde_json::from_str(&line).unwrap();
                        if let Some(reply) = signed_in(&req) {
                            let _ = w.lock().await.write_all(reply.as_bytes()).await;
                            continue;
                        }
                        let cmd = req["params"]["command"].as_str().unwrap_or_default().to_string();
                        let _ = seen.send(cmd.clone());
                        let delay = if cmd == "slow" { slow_reply } else { Some(Duration::ZERO) };
                        let w = w.clone();
                        tokio::spawn(async move {
                            let Some(d) = delay else { return };
                            tokio::time::sleep(d).await;
                            let line = format!("{}\n", json!({"id": req["id"], "ok": true, "result": cmd}));
                            let _ = w.lock().await.write_all(line.as_bytes()).await;
                        });
                    }
                });
            }
        });
        (addr, rx)
    }

    /// A command the app is slow to answer holds up only itself: a later call is answered at once
    /// instead of queueing behind it, and behind every call queued after it (#1538).
    #[tokio::test]
    async fn a_slow_command_does_not_block_later_calls() {
        let (addr, mut seen) = slow_app(None).await;
        let b = Arc::new(BridgeClient::new(addr).unwrap());
        let slow = tokio::spawn({
            let b = b.clone();
            async move { b.execute("slow", json!({})).await }
        });
        assert_eq!(seen.recv().await.as_deref(), Some("slow"));
        let fast = tokio::time::timeout(Duration::from_secs(5), b.execute("fast", json!({}))).await;
        assert_eq!(fast.expect("the later call waited on the slow one").unwrap(), json!("fast"));
        slow.abort();
    }

    /// A call given up while it waits leaves no late reply on a connection for the next call to read
    /// as its own (#1538).
    #[tokio::test]
    async fn an_abandoned_call_leaves_no_late_reply_behind() {
        let (addr, mut seen) = slow_app(Some(Duration::from_millis(100))).await;
        let b = Arc::new(BridgeClient::new(addr).unwrap());
        let slow = tokio::spawn({
            let b = b.clone();
            async move { b.execute("slow", json!({})).await }
        });
        assert_eq!(seen.recv().await.as_deref(), Some("slow"));
        slow.abort();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(b.execute("fast", json!({})).await.unwrap(), json!("fast"));
    }

    /// A stand-in for another program's server (the Blender MCP add-on defaults to a nearby port):
    /// it answers every line, just never as the control server would.
    async fn foreign_app(reply: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let reply = reply.to_string();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let reply = reply.clone();
                tokio::spawn(async move {
                    let (r, mut w) = s.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(_)) = lines.next_line().await {
                        let _ = w.write_all(format!("{reply}\n").as_bytes()).await;
                    }
                });
            }
        });
        addr
    }

    /// A reply that is not the control server's used to surface as `bad reply: ...` (a JSON parse
    /// error) or a bare `app: error`; the port's real owner is named instead (upstream 6e2c74c09).
    /// A success must echo the request's id (upstream 34f041558).
    #[tokio::test]
    async fn a_reply_from_another_program_is_named() {
        for reply in [
            "{\"status\": \"error\", \"message\": \"unknown command\"}",
            "{\"jsonrpc\": \"2.0\", \"id\": 1, \"result\": {}}",
            "not json at all",
            "{\"ok\": true}",
            "{\"ok\": true, \"id\": 9999}",
        ] {
            let addr = foreign_app(reply).await;
            let b = BridgeClient::new(addr.clone()).unwrap();
            let e = b.call("ui.inspect", json!({})).await.unwrap_err().to_string();
            assert!(e.contains("not a FilmCraft control server") && e.contains(&addr), "{reply}: {e}");
        }
    }

    /// The app's own unsolicited rejects (`{"ok": false, "error": ...}`) carry no `id`: they reach
    /// the caller as the app's error, not as a foreign server.
    #[tokio::test]
    async fn an_error_reply_without_an_id_is_the_apps_own_error() {
        let addr = foreign_app("{\"ok\": false, \"error\": \"too many control connections\"}").await;
        let b = BridgeClient::new(addr).unwrap();
        let e = b.call("ui.inspect", json!({})).await.unwrap_err();
        assert_eq!(e.to_string(), AutomationError::App("too many control connections".into()).to_string());
    }

    /// A peer that hangs up silently is named too, not "EOF while parsing a value". Closing after
    /// reading the request sends a clean FIN; closing without reading may send a reset.
    #[tokio::test]
    async fn a_connection_closed_without_reply_is_named() {
        for read_first in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            tokio::spawn(async move {
                while let Ok((s, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        if read_first {
                            let (r, _w) = s.into_split();
                            let _ = BufReader::new(r).lines().next_line().await;
                        }
                    });
                }
            });
            let b = BridgeClient::new(addr).unwrap();
            let e = b.call("ui.inspect", json!({})).await.unwrap_err();
            assert!(e.to_string().contains("closed the connection without a reply"), "read_first={read_first}: {e}");
        }
    }

    /// A stand-in for an app that reads a request and hangs up without answering it: the first
    /// `lost` requests of `command`; the others are answered with their command id. The commands
    /// it receives (not the `auth` requests) are sent to the returned channel.
    async fn losing_app(command: &'static str, lost: i64) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (seen, rx) = tokio::sync::mpsc::unbounded_channel();
        let left = Arc::new(std::sync::atomic::AtomicI64::new(lost));
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let (seen, left) = (seen.clone(), left.clone());
                tokio::spawn(async move {
                    let (r, mut w) = s.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let req: Value = serde_json::from_str(&line).unwrap();
                        if let Some(reply) = signed_in(&req) {
                            let _ = w.write_all(reply.as_bytes()).await;
                            continue;
                        }
                        let cmd = req["params"]["command"].as_str().unwrap_or_default().to_string();
                        let _ = seen.send(cmd.clone());
                        if cmd == command && left.fetch_sub(1, Ordering::SeqCst) > 0 {
                            return;
                        }
                        let result = match cmd.as_str() {
                            "file.exportMedia" => json!({"job": 7}),
                            "jobs.list" => json!([{"id": 7, "finished": true, "result": {"frames": 5}}]),
                            _ => json!(cmd),
                        };
                        let _ = w.write_all(format!("{}\n", json!({"id": req["id"], "ok": true, "result": result})).as_bytes()).await;
                    }
                });
            }
        });
        (addr, rx)
    }

    /// Everything `rx` holds shortly after now.
    async fn received(rx: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> Vec<String> {
        tokio::time::sleep(Duration::from_millis(100)).await;
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    /// A request the app has read may have run, so a failure after that is reported, not resent:
    /// the resend used to run the command (an edit, an export, an upload) a second time. The same
    /// on a new connection and on a reused one.
    #[tokio::test]
    async fn a_request_the_app_read_is_not_resent() {
        let (addr, mut seen) = losing_app("timeline.addTitle", 2).await;
        let b = BridgeClient::new(addr).unwrap();
        for before in [None, Some("sequence.inspect")] {
            if let Some(id) = before {
                b.execute(id, json!({})).await.unwrap();
                assert_eq!(b.idle.lock().await.len(), 1, "the next request goes out on this connection");
            }
            let e = b.execute("timeline.addTitle", json!({})).await.unwrap_err().to_string();
            assert!(e.contains("closed the connection without a reply") && e.contains("may have run"), "{e}");
            let got = received(&mut seen).await;
            assert_eq!(got.iter().filter(|c| *c == "timeline.addTitle").count(), 1, "after {before:?} the app got {got:?}");
        }
    }

    /// A long command's job is started once, whether its answer comes back or not, and one lost
    /// poll does not end the wait for it: `jobs.list` alone is asked for again.
    #[tokio::test]
    async fn a_lost_poll_is_asked_again_and_a_lost_start_is_not() {
        let export = json!({"path": "/tmp/out.mov", "wait": true});
        let (addr, mut seen) = losing_app("jobs.list", 1).await;
        let b = BridgeClient::new(addr).unwrap();
        let r = b.execute("file.exportMedia", export.clone()).await.unwrap();
        assert_eq!(r["result"]["frames"], 5, "{r}");
        assert_eq!(received(&mut seen).await, ["file.exportMedia", "jobs.list", "jobs.list"]);
        // an app that is gone for good ends the wait
        let (addr, mut seen) = losing_app("jobs.list", 2).await;
        let b = BridgeClient::new(addr).unwrap();
        assert!(b.execute("jobs.list", json!({})).await.is_err());
        assert_eq!(received(&mut seen).await.len(), 2);
        let (addr, mut seen) = losing_app("file.exportMedia", 1).await;
        let b = BridgeClient::new(addr).unwrap();
        assert!(b.execute("file.exportMedia", export).await.is_err());
        assert_eq!(received(&mut seen).await, ["file.exportMedia"], "a second export must not start");
    }

    /// A socket that takes `room` bytes, then fails as a hung-up peer does.
    struct Cut {
        room: usize,
    }

    impl AsyncWrite for Cut {
        fn poll_write(mut self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
            let n = buf.len().min(self.room);
            self.room -= n;
            std::task::Poll::Ready(if n == 0 { Err(std::io::ErrorKind::BrokenPipe.into()) } else { Ok(n) })
        }
        fn poll_flush(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// The object can reach the app without its newline, and the app runs it at end of stream,
    /// so a write cut short anywhere after its first byte must not count as unsent.
    #[tokio::test]
    async fn a_request_cut_short_counts_as_sent() {
        let line = format!("{}\n", json!({"id": 1, "method": "engine.execute", "params": {}}));
        let (_, sent) = write_request(&mut Cut { room: line.len() - 1 }, line.as_bytes()).await.unwrap_err();
        assert!(sent, "a request missing only its newline was reported unsent");
        let (_, sent) = write_request(&mut Cut { room: 0 }, line.as_bytes()).await.unwrap_err();
        assert!(!sent, "a request no byte of which was written was reported sent");
        write_request(&mut Cut { room: line.len() }, line.as_bytes()).await.unwrap();
    }

    /// An idle connection the app closed since its last reply (an app restart, or its 120 s limit
    /// on quiet connections) is not used: the next call goes out on a fresh connection, once, and
    /// succeeds.
    #[tokio::test]
    async fn an_idle_connection_the_app_closed_is_replaced() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (closed, mut closes) = tokio::sync::mpsc::unbounded_channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let (r, mut w) = s.into_split();
                let mut lines = BufReader::new(r).lines();
                // one request per connection, then hang up
                while let Ok(Some(line)) = lines.next_line().await {
                    let req: Value = serde_json::from_str(&line).unwrap();
                    if let Some(reply) = signed_in(&req) {
                        let _ = w.write_all(reply.as_bytes()).await;
                        continue;
                    }
                    log.lock().await.push(req["method"].clone());
                    let _ = w.write_all(format!("{}\n", json!({"id": req["id"], "ok": true, "result": "done"})).as_bytes()).await;
                    break;
                }
                drop((lines, w));
                let _ = closed.send(());
            }
        });
        let b = BridgeClient::new(addr).unwrap();
        for _ in 0..3 {
            assert_eq!(b.call("ui.inspect", json!({})).await.unwrap(), json!("done"));
            closes.recv().await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(seen.lock().await.len(), 3, "each call arrived once");
    }

    /// A connection idle for nearly as long as the app keeps one is not used, even while it still
    /// reads as open: the app could close it just before the request reaches it.
    #[tokio::test]
    async fn a_connection_idle_for_long_is_replaced() {
        let (addr, seen) = auth_app("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef").await;
        let mut b = BridgeClient::new(addr).unwrap();
        b.token = Some("0123456789abcdef".repeat(4));
        b.call("ui.inspect", json!({})).await.unwrap();
        b.call("ui.inspect", json!({})).await.unwrap();
        let Some(old) = Instant::now().checked_sub(IDLE_LIFE) else { return };
        for i in b.idle.lock().await.iter_mut() {
            i.since = old;
        }
        b.call("ui.inspect", json!({})).await.unwrap();
        let methods: Vec<Value> = seen.lock().await.iter().map(|r| r["method"].clone()).collect();
        assert_eq!(methods, ["auth", "ui.inspect", "ui.inspect", "auth", "ui.inspect"]);
        assert_eq!(b.idle.lock().await.len(), 1, "the old connection is dropped");
    }

    /// Everything else is forwarded unchanged.
    #[tokio::test]
    async fn other_commands_are_forwarded() {
        let (addr, seen) = fake_app(Value::Null).await;
        let b = BridgeClient::new(addr).unwrap();
        b.execute("file.exportMedia", json!({"path": "/tmp/out.mov"})).await.unwrap();
        b.execute("sequence.inspect", json!({})).await.unwrap();
        let seen = seen.lock().await;
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1]["params"]["command"], "sequence.inspect");
    }

    /// A stand-in for an app that takes `auth` (AutoCut after 0.16.0, upstream): every line is
    /// recorded; `auth` with `token` signs the connection in, any other first line is refused
    /// (`authentication required`, connection closed); then every request is answered with its
    /// method.
    async fn auth_app(token: &'static str) -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let log = log.clone();
                tokio::spawn(async move {
                    let (r, mut w) = s.into_split();
                    let mut lines = BufReader::new(r).lines();
                    let mut signed_in = false;
                    while let Ok(Some(line)) = lines.next_line().await {
                        let req: Value = serde_json::from_str(&line).unwrap();
                        log.lock().await.push(req.clone());
                        let reply = if signed_in {
                            json!({"id": req["id"], "ok": true, "result": req["method"]})
                        } else if req["method"] == AUTH_METHOD && req["params"]["token"] == token {
                            signed_in = true;
                            json!({"id": req["id"], "ok": true, "result": {"authenticated": true}})
                        } else {
                            let _ = w.write_all(format!("{}\n", json!({"id": 0, "ok": false, "error": AUTH_REQUIRED})).as_bytes()).await;
                            return;
                        };
                        let _ = w.write_all(format!("{reply}\n").as_bytes()).await;
                    }
                });
            }
        });
        (addr, seen)
    }

    /// Against an app that takes `auth`, the token crosses the wire once per connection, in the
    /// `auth` request; the requests after it carry none, and a reused connection signs in once.
    #[tokio::test]
    async fn the_credential_is_sent_once_per_connection_in_an_auth_request() {
        const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let (addr, seen) = auth_app(TOKEN).await;
        let mut b = BridgeClient::new(addr).unwrap();
        // Inject directly to avoid mutating the process environment in parallel tests.
        b.token = Some(TOKEN.into());
        assert_eq!(b.call("ui.inspect", json!({})).await.unwrap(), json!("ui.inspect"));
        b.execute("file.saveAs", json!({"path": "/owner/project.fcproj"})).await.unwrap();
        b.idle.lock().await.clear();
        assert_eq!(b.call("ui.elements", json!({})).await.unwrap(), json!("ui.elements"));
        let seen = seen.lock().await;
        let methods: Vec<&str> = seen.iter().map(|r| r["method"].as_str().unwrap()).collect();
        assert_eq!(methods, ["auth", "ui.inspect", "engine.execute", "auth", "ui.elements"]);
        for (i, r) in seen.iter().enumerate() {
            assert_eq!(r.get("token"), None, "no per-line token on line {i}: {r}");
        }
        assert_eq!((seen[0]["params"]["token"].as_str(), seen[3]["params"]["token"].as_str()), (Some(TOKEN), Some(TOKEN)));
        assert_eq!(seen[2]["params"]["params"]["path"], "/owner/project.fcproj");
        assert_eq!(b.mode.load(Ordering::Relaxed), MODE_AUTH);
    }

    /// An app that takes `auth` but refuses the token: the error says where the token came from,
    /// and nothing is tried on another connection (no fall back to the per-line token).
    #[tokio::test]
    async fn a_refused_auth_says_what_to_do_and_is_final() {
        let (addr, seen) = auth_app("fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210").await;
        let mut b = BridgeClient::new(addr).unwrap();
        b.token = Some("0123456789abcdef".repeat(4));
        let e = b.call("ui.inspect", json!({})).await.unwrap_err().to_string();
        assert!(e.contains(AUTH_REQUIRED) && e.contains("refused the token") && e.contains(control_token::ENV), "{e}");
        assert_eq!(seen.lock().await.len(), 1, "one `auth`, nothing else");
        // no token at all: the error says where it is looked for
        let dir = tempfile::tempdir().unwrap();
        b.token = None;
        b.token_file = Some(dir.path().join("9877.token"));
        let e = b.call("ui.inspect", json!({})).await.unwrap_err().to_string();
        assert!(e.contains("no control token") && e.contains("9877.token"), "{e}");
        assert_eq!(seen.lock().await[1]["params"]["token"], "", "an empty token is sent, and refused");
    }

    /// A connection that the app closes during `auth` (it is restarting) is replaced once; a
    /// second close is reported.
    #[tokio::test]
    async fn a_sign_in_cut_off_retries_on_a_fresh_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let worker = tokio::spawn(async move {
            // the first connection reads the sign-in and hangs up
            {
                let (s, _) = listener.accept().await.unwrap();
                let (r, _w) = s.into_split();
                let _ = BufReader::new(r).lines().next_line().await;
            }
            // the second answers the sign-in and the request
            let (s, _) = listener.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let mut lines = BufReader::new(r).lines();
            let mut methods = Vec::new();
            for _ in 0..2 {
                let req: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                w.write_all(format!("{}\n", json!({"id": req["id"], "ok": true, "result": "done"})).as_bytes()).await.unwrap();
                methods.push(req["method"].clone());
            }
            methods
        });
        let mut b = BridgeClient::new(addr).unwrap();
        b.token = Some("0123456789abcdef".repeat(4));
        assert_eq!(b.call("ui.inspect", json!({})).await.unwrap(), json!("done"));
        assert_eq!(worker.await.unwrap(), [json!("auth"), json!("ui.inspect")]);
    }

    /// An app that predates `auth` (AutoCut 0.16.0): it refuses the `auth` request as a request
    /// without its token and closes the connection; the client then sends the token on every
    /// request, on a fresh connection, from then on.
    #[tokio::test]
    async fn an_app_that_predates_auth_gets_the_token_on_every_request() {
        let token = "0123456789abcdef".repeat(4);
        let (addr, seen) = guarded_app(Arc::new(std::sync::Mutex::new(token.clone()))).await;
        let mut b = BridgeClient::new(addr).unwrap();
        b.token = Some(token.clone());
        assert_eq!(b.call("ui.inspect", json!({})).await.unwrap(), json!("ui.inspect"));
        b.execute("file.saveAs", json!({"path": "/owner/project.fcproj"})).await.unwrap();
        b.idle.lock().await.clear();
        assert_eq!(b.call("ui.elements", json!({})).await.unwrap(), json!("ui.elements"));
        let seen = seen.lock().await;
        let methods: Vec<&str> = seen.iter().map(|r| r["method"].as_str().unwrap()).collect();
        assert_eq!(methods, ["auth", "ui.inspect", "engine.execute", "ui.elements"], "asked once, then per request");
        assert!(seen[1..].iter().all(|request| request["token"] == token));
        assert_eq!(seen[2]["params"]["params"]["path"], "/owner/project.fcproj");
        assert_eq!(b.mode.load(Ordering::Relaxed), MODE_PER_LINE);
    }

    /// Hostile or broken answers to `auth` are errors, never a panic or a sign-in: no reply line
    /// end, a line past the limit, the wrong id, a non-JSON line.
    #[tokio::test]
    async fn broken_answers_to_auth_are_errors() {
        for reply in [
            "{\"ok\": true, \"id\": 12345}\n".to_string(),
            "{\"ok\": \"yes\"}\n".to_string(),
            "\u{0}\u{1}\n".to_string(),
            format!("{{\"ok\": false, \"error\": \"{}\"}}\n", "x".repeat(70_000)),
            "{\"ok\": true".to_string(),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            let answer = reply.clone();
            tokio::spawn(async move {
                while let Ok((s, _)) = listener.accept().await {
                    let answer = answer.clone();
                    tokio::spawn(async move {
                        let (r, mut w) = s.into_split();
                        let mut lines = BufReader::new(r).lines();
                        if let Ok(Some(_)) = lines.next_line().await {
                            let _ = w.write_all(answer.as_bytes()).await;
                        }
                    });
                }
            });
            let mut b = BridgeClient::new(addr).unwrap();
            b.token = Some("0123456789abcdef".repeat(4));
            let e = tokio::time::timeout(Duration::from_secs(30), b.call("ui.inspect", json!({}))).await.expect("answered in time");
            assert!(e.is_err(), "{reply:?} signed in");
            assert_ne!(b.mode.load(Ordering::Relaxed), MODE_AUTH, "{reply:?}");
        }
    }

    /// A stand-in for an app that predates `auth` (AutoCut 0.16.0), with its token check: a request
    /// with `token` is answered, any other gets the app's refusal and its connection is closed.
    async fn guarded_app(token: Arc<std::sync::Mutex<String>>) -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let (log, token) = (log.clone(), token.clone());
                tokio::spawn(async move {
                    let (r, mut w) = s.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let req: Value = serde_json::from_str(&line).unwrap();
                        log.lock().await.push(req.clone());
                        let expected = token.lock().unwrap().clone();
                        if req["token"].as_str() != Some(expected.as_str()) {
                            let _ = w
                                .write_all(format!("{}\n", json!({"ok": false, "error": "control authentication failed; closing the connection"})).as_bytes())
                                .await;
                            return;
                        }
                        let _ = w.write_all(format!("{}\n", json!({"id": req["id"], "ok": true, "result": req["method"]})).as_bytes()).await;
                    }
                });
            }
        });
        (addr, seen)
    }

    /// Without a token in the environment the client sends the one the app wrote for its port, and
    /// after the app restarts with a new token (and a new file) the new one.
    #[tokio::test]
    async fn the_token_comes_from_the_apps_file_and_follows_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("9877.token");
        let first = control_token::generate().unwrap();
        control_token::publish(&file, &first).unwrap();
        let token = Arc::new(std::sync::Mutex::new(first.clone()));
        let (addr, seen) = guarded_app(token.clone()).await;
        let mut b = BridgeClient::new(addr).unwrap();
        b.token = None;
        b.token_file = Some(file.clone());
        assert_eq!(b.call("ui.inspect", json!({})).await.unwrap(), json!("ui.inspect"));
        let second = control_token::generate().unwrap();
        *token.lock().unwrap() = second.clone();
        control_token::publish(&file, &second).unwrap();
        assert_eq!(b.call("ui.elements", json!({})).await.unwrap(), json!("ui.elements"));
        let seen = seen.lock().await;
        // the first line asked for `auth`, which this app predates
        assert_eq!(seen[0]["method"], AUTH_METHOD);
        assert_eq!(seen[1]["token"], first);
        assert_eq!(seen.last().unwrap()["token"], second);
    }

    /// The same against an app that takes `auth`: a restarted app's new token, from its new file,
    /// signs the next connection in.
    #[tokio::test]
    async fn auth_follows_a_restart_to_the_new_token() {
        const FIRST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        const SECOND: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("9877.token");
        control_token::publish(&file, FIRST).unwrap();
        let (first_app, _) = auth_app(FIRST).await;
        let mut b = BridgeClient::new(first_app).unwrap();
        b.token = None;
        b.token_file = Some(file.clone());
        assert_eq!(b.call("ui.inspect", json!({})).await.unwrap(), json!("ui.inspect"));
        // "restart": another app on another port, the file rewritten
        let (second_app, seen) = auth_app(SECOND).await;
        control_token::publish(&file, SECOND).unwrap();
        b.addr = second_app;
        b.idle.lock().await.clear();
        assert_eq!(b.call("ui.elements", json!({})).await.unwrap(), json!("ui.elements"));
        assert_eq!(seen.lock().await[0]["params"]["token"], SECOND);
    }

    /// No token anywhere: the app refuses the request, and the error says where the token is
    /// looked for and how the app puts it there; a wrong one says it was refused.
    #[tokio::test]
    async fn a_missing_or_refused_token_says_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("9877.token");
        let token = Arc::new(std::sync::Mutex::new(control_token::generate().unwrap()));
        let (addr, seen) = guarded_app(token).await;
        let mut b = BridgeClient::new(addr).unwrap();
        b.token = None;
        b.token_file = Some(file.clone());
        let e = b.call("ui.inspect", json!({})).await.unwrap_err().to_string();
        assert!(e.contains("control authentication failed") && e.contains("no control token") && e.contains(&file.display().to_string()), "{e}");
        assert_eq!(seen.lock().await[0]["token"], Value::Null, "nothing to send");
        control_token::publish(&file, &control_token::generate().unwrap()).unwrap();
        let e = b.call("ui.inspect", json!({})).await.unwrap_err().to_string();
        assert!(e.contains("refused the token"), "{e}");
    }
}
