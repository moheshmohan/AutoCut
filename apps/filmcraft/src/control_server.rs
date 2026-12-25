//! Localhost JSON-lines control server (one request per line, one reply per line). Loopback only.
//!
//! A connection proves it may drive the app in one of two ways (`docs/control-protocol.md`):
//! - **`auth` first** (upstream FilmCraft's protocol): the first request is
//!   `{"method": "auth", "params": {"token": …}}`; after `{"ok": true, "result": {"authenticated": true}}`
//!   the connection's requests carry no token. A refused `auth` gets `authentication required` and
//!   the connection is closed. After it, a line that is not a request gets an error (`id` null when
//!   none can be read) and the connection goes on, up to [`MAX_BAD_LINES`] such lines; a repeated
//!   `auth` gets `already authenticated`. Upstream's challenge handshake (`auth.challenge`) is not
//!   taken: it is refused like a bad `auth`.
//! - **The token on every request** (AutoCut's own, unchanged): every request carries the token as
//!   a top-level `token`; one without it is refused before it is dispatched.
//!
//! Until a connection is signed in, the server only ever reads requests: a line that is not a JSON
//! object with a string `method` (an HTTP request line from a browser's cross-origin `fetch`, a
//! stray `nc`, binary junk) gets one error reply and the connection is closed, so nothing after it
//! is executed. On a connection that sends the token on every request that stays so for every
//! line. Lines are bounded ([`MAX_LINE`]) and so is the number of open connections
//! ([`MAX_CONNECTIONS`]); junk never reaches the UI thread. A peer has [`FIRST_REQUEST_TIMEOUT`] in
//! all to send its first request, so blank lines can't hold a connection slot. The credential is
//! the one in `FILMCRAFT_CONTROL_TOKEN`, or (AutoCut) without one, a fresh token written to an
//! owner-only file for local clients ([`start`]).

use std::cell::Cell;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use filmcraft_automation::control_token;
use filmcraft_ui_egui::ControlRequest;
use filmcraft_ui_egui::control::{NOT_RUN, Queued};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

/// Longest accepted request line (bytes, without the newline). Requests are small JSON objects;
/// anything longer is refused and the connection closed.
pub const MAX_LINE: usize = 4 * 1024 * 1024;
/// Connections served at once; further ones get an error line and are closed.
pub const MAX_CONNECTIONS: usize = 16;
/// A peer that stops sending or reading must eventually give back its connection slot.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(120);
/// From connecting to its first authenticated request, a peer has this long in all: every read
/// before that request shares the one deadline, so blank lines or a line sent a byte at a time
/// don't extend it (clients send their request as soon as they connect).
const FIRST_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a request waits for the app's reply ([`NOT_RUN`] names it).
const REPLY_LIMIT: Duration = Duration::from_secs(60);
/// Bytes of a reply buffered before they go to the socket: a small reply is one write, a large one
/// a few, never a second whole copy in memory.
const REPLY_BUFFER: usize = 64 * 1024;

/// Start the server on `port`. Its token is `FILMCRAFT_CONTROL_TOKEN` when that is set; otherwise
/// (AutoCut) a fresh one is made for this run and written to the owner-only token file of the
/// port ([`control_token::path`]), where the owner's local clients find it, so a launch with just
/// `FILMCRAFT_CONTROL_PORT` needs no token step. Also returns why the server is not listening
/// (`None` when it is), for `ui.inspect` -> `control`.
pub fn start(port: u16, ctx: egui::Context) -> (Receiver<ControlRequest>, Option<String>) {
    if let Some(token) = control_token::from_env() {
        return start_with_token(port, ctx, Some(token));
    }
    let token = match control_token::generate() {
        Ok(token) => token,
        Err(e) => {
            let why = format!("control server disabled: no token: {e}");
            eprintln!("filmcraft: {why}");
            return (channel::<ControlRequest>().1, Some(why));
        }
    };
    let file = control_token::path(port);
    if file.is_none() {
        eprintln!("filmcraft: no folder for the control token (no home folder); clients need FILMCRAFT_CONTROL_TOKEN");
    }
    start_listener(port, ctx, Some(token), file)
}

fn start_with_token(port: u16, ctx: egui::Context, token: Option<String>) -> (Receiver<ControlRequest>, Option<String>) {
    start_listener(port, ctx, token, None)
}

/// Bind `port` and serve it with `token`; then, when `publish` names a file, write the token there
/// for local clients. The file is written only once the port is this app's, so a second app on a
/// port in use never replaces the first one's token. Returns why the server is not listening
/// (`None` when it is).
fn start_listener(port: u16, ctx: egui::Context, token: Option<String>, publish: Option<PathBuf>) -> (Receiver<ControlRequest>, Option<String>) {
    let (tx, rx) = channel::<ControlRequest>();
    // An inherited environment variable shares the credential with the owner's bridge process
    // without exposing it in command-line arguments or logs; a generated one goes to a file only
    // the owner can read.
    let Some(token) = token.filter(|t| control_token::is_valid(t)) else {
        let why = "control server disabled: FILMCRAFT_CONTROL_TOKEN must contain 64 random hex characters (see docs/control-protocol.md)";
        eprintln!("filmcraft: {why}");
        return (rx, Some(why.into()));
    };
    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            let why = format!("control server could not bind 127.0.0.1:{port}: {}", bind_error(&e));
            eprintln!("filmcraft: {why}");
            return (rx, Some(why));
        }
    };
    if let Some(file) = publish {
        match control_token::publish(&file, &token) {
            Ok(()) => {
                eprintln!("filmcraft: control token for local clients in {}", file.display());
                *PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner) = Some((file, token.clone()));
            }
            Err(e) => eprintln!("filmcraft: could not write the control token to {} ({e}); clients need FILMCRAFT_CONTROL_TOKEN", file.display()),
        }
    }
    eprintln!("filmcraft: control server listening on 127.0.0.1:{port}");
    std::thread::spawn(move || accept_loop(listener, tx, ctx, token));
    (rx, None)
}

/// A bind failure in words a user or agent can act on: a port another program already holds is
/// named as such.
fn bind_error(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::AddrInUse {
        "the port is already in use (another program is bound to it; pick a free port)".into()
    } else {
        e.to_string()
    }
}

/// The token file this run wrote, and its token.
static PUBLISHED: Mutex<Option<(PathBuf, String)>> = Mutex::new(None);

/// Remove the token file this run wrote, unless another app on the port has replaced it. Called
/// when the app quits; after a crash the file stays, holding a token nothing accepts any more.
pub fn withdraw_token() {
    if let Some((file, token)) = PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner).take() {
        control_token::withdraw(&file, &token);
    }
}

fn accept_loop(listener: TcpListener, tx: Sender<ControlRequest>, ctx: egui::Context, token: String) {
    let open = Arc::new(AtomicUsize::new(0));
    for mut stream in listener.incoming().flatten() {
        if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            open.fetch_sub(1, Ordering::SeqCst);
            let _ = write_line(&mut stream, &json!({"ok": false, "error": "too many control connections"}));
            continue;
        }
        let tx = tx.clone();
        let ctx = ctx.clone();
        let token = token.clone();
        // The slot is given back when the guard drops: after `serve` returns, if it panics, or if
        // the thread can't be started (the closure, and with it the guard, is dropped).
        let slot = Slot(Arc::clone(&open));
        let spawned = std::thread::Builder::new().name("control-conn".into()).spawn(move || {
            let _slot = slot;
            serve(stream, &tx, &ctx, &token);
        });
        if let Err(e) = spawned {
            eprintln!("filmcraft: control server could not start a connection thread: {e}");
        }
    }
}

/// One counted connection; decrements the open-connection count when dropped.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn serve(stream: TcpStream, tx: &Sender<ControlRequest>, ctx: &egui::Context, token: &str) {
    if let Err(e) = serve_with_timeouts(stream, tx, ctx, token, FIRST_REQUEST_TIMEOUT, CONNECTION_TIMEOUT) {
        eprintln!("filmcraft: could not configure control connection: {e}");
    }
}

/// The app's reply to a request, waited for `limit` at most. A request it has not got to by then is
/// withdrawn, so it can't run later, when its caller may have sent it again; one it is still
/// running goes on, and its caller is told `timeout`.
fn wait_for_reply(reply: &Receiver<Value>, queued: &Queued, limit: Duration) -> Value {
    reply.recv_timeout(limit).unwrap_or_else(|e| {
        match e {
            RecvTimeoutError::Timeout if queued.withdraw() => {
                log::warn!("control request withdrawn: the app did not get to it within {}s", limit.as_secs());
                return json!({"ok": false, "error": NOT_RUN});
            }
            RecvTimeoutError::Timeout => log::warn!("control request got no reply within {}s: {e}", limit.as_secs()),
            RecvTimeoutError::Disconnected => log::warn!("control request reply channel closed before a response arrived: {e}"),
        }
        json!({"ok": false, "error": "timeout"})
    })
}

/// Serve one connection: `first_request` in all for the first authenticated request, then at most
/// `idle` per read; writes time out after `idle`. An error setting a socket timeout is returned.
fn serve_with_timeouts(
    stream: TcpStream,
    tx: &Sender<ControlRequest>,
    ctx: &egui::Context,
    token: &str,
    first_request: Duration,
    idle: Duration,
) -> std::io::Result<()> {
    stream.set_write_timeout(Some(idle))?;
    let read = stream.try_clone()?;
    // A deadline the clock can't represent: no first-request limit beyond the idle one.
    let deadline = Instant::now().checked_add(first_request);
    if deadline.is_none() {
        read.set_read_timeout(Some(idle))?;
    }
    let timeout_error = Cell::new(None);
    let input = FirstRequestDeadline { socket: read, deadline, timeout_error: &timeout_error };
    let handle = |method, params| {
        let (req, rrx) = ControlRequest::new(method, params);
        let queued = req.queued();
        // (logged without the request: its method, params and token are the caller's)
        if tx.send(req).is_err() {
            log::warn!("control request dropped: the app no longer receives requests");
            return None;
        }
        ctx.request_repaint();
        Some(wait_for_reply(&rrx, &queued, REPLY_LIMIT))
    };
    serve_requests(BufReader::new(input), stream, token, |input: &mut FirstRequestDeadline<'_>| input.admit(idle), FirstRequestDeadline::expired, handle);
    timeout_error.take().map_or(Ok(()), Err)
}

/// A connection's input whose reads share one deadline until the peer is admitted.
struct FirstRequestDeadline<'a> {
    socket: TcpStream,
    /// `None` once the peer sent an authenticated request.
    deadline: Option<Instant>,
    /// The error from setting the socket's read timeout, returned by [`serve_with_timeouts`].
    timeout_error: &'a Cell<Option<std::io::Error>>,
}

impl FirstRequestDeadline<'_> {
    fn set_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.socket.set_read_timeout(timeout).map_err(|e| {
            let kind = e.kind();
            self.timeout_error.set(Some(e));
            kind.into()
        })
    }

    /// The peer sent an authenticated request: from now on each read waits at most `idle`. A
    /// request admitted after the first-request deadline (read just after it, say) returns
    /// `TimedOut` instead, and the deadline stays in place.
    fn admit(&mut self, idle: Duration) -> std::io::Result<()> {
        if self.expired() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.deadline = None;
        self.set_timeout(Some(idle))
    }

    /// Whether the first-request deadline has passed and no request was admitted before it.
    fn expired(&self) -> bool {
        self.deadline.is_some_and(|deadline| Instant::now() >= deadline)
    }
}

impl Read for FirstRequestDeadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(deadline) = self.deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            self.set_timeout(Some(left))?;
        }
        self.socket.read(buf)
    }
}

/// The method of upstream's first frame, which signs a connection in.
pub const AUTH_METHOD: &str = "auth";
/// Upstream's challenge handshake (HMAC proofs): not taken here, refused like a bad `auth`.
pub const CHALLENGE_METHOD: &str = "auth.challenge";
/// The reply to a refused `auth` (upstream's wording), after which the connection is closed.
pub const AUTH_REQUIRED: &str = "authentication required";
/// The reply to another `auth` on an authenticated connection, which goes on.
pub const ALREADY_AUTHENTICATED: &str = "already authenticated";
/// How the refusal of a request without the per-line token begins. The bridge tells it from
/// [`AUTH_REQUIRED`] to find an app that predates `auth`.
pub const AUTH_FAILED: &str = "control authentication failed";
/// Lines that are not requests a signed-in connection may send before it is closed, so junk
/// can't keep a connection busy for ever.
pub const MAX_BAD_LINES: usize = 8;
const MISSING_METHOD: &str = "not a control request (missing string `method`)";

/// How a connection proved it may drive the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Auth {
    /// Nothing admitted yet: the first request decides.
    Pending,
    /// Signed in with an `auth` first frame; its requests carry no token.
    Session,
    /// The token on every request (AutoCut's own way).
    PerLine,
}

/// One connection's state.
struct Conn {
    auth: Auth,
    /// Lines that were not requests, on a signed-in connection.
    bad_lines: usize,
}

/// What one line asks of the connection.
#[derive(Debug, PartialEq)]
enum Step {
    Skip,
    /// Answer and go on.
    Answer(Value),
    /// Answer and close the connection (before anything was admitted: no answer once the
    /// first-request deadline has passed).
    Refuse(Value),
    /// Dispatch to the window.
    Run {
        id: Value,
        method: String,
        params: Value,
    },
}

/// A refusal in the shape of a per-line-token connection's (no `id`), saying the connection is
/// closed.
fn closing(reason: &str) -> Value {
    json!({"ok": false, "error": format!("{reason}; closing the connection")})
}

/// The reply to a refused `auth` frame (upstream's shape: id 0).
fn auth_required() -> Value {
    json!({"id": 0, "ok": false, "error": AUTH_REQUIRED})
}

/// The line as a JSON object; `Ok(None)` for a blank line; otherwise why it is not a request.
fn request_object(bytes: &[u8]) -> Result<Option<serde_json::Map<String, Value>>, String> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Err("not a control request (invalid UTF-8)".into());
    };
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(obj)) => Ok(Some(obj)),
        Ok(_) => Err("not a control request (expected a JSON object)".into()),
        Err(e) => Err(format!("bad JSON ({e}); expected one JSON request object per line")),
    }
}

/// Whether `supplied` is the session's token (compared in constant time).
fn token_matches(supplied: Option<&Value>, token: &str) -> bool {
    supplied.and_then(Value::as_str).is_some_and(|s| bool::from(s.as_bytes().ct_eq(token.as_bytes())))
}

/// What `bytes`, the connection's next line, asks; and how the connection is admitted when this
/// line is the first one accepted.
fn step(conn: &mut Conn, bytes: &[u8], token: &str) -> (Option<Auth>, Step) {
    match conn.auth {
        Auth::Pending => first_step(bytes, token),
        Auth::PerLine => (None, per_line_step(bytes, token)),
        Auth::Session => (None, session_step(conn, bytes)),
    }
}

/// The first request decides how the connection authenticates: `auth` with the token in its
/// params signs it in; any other request must carry the token itself.
fn first_step(bytes: &[u8], token: &str) -> (Option<Auth>, Step) {
    let obj = match request_object(bytes) {
        Ok(Some(obj)) => obj,
        Ok(None) => return (None, Step::Skip),
        Err(reason) => return (None, Step::Refuse(closing(&reason))),
    };
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return (None, Step::Refuse(closing(MISSING_METHOD)));
    };
    match method {
        AUTH_METHOD => {
            if !token_matches(obj.get("params").and_then(|p| p.get("token")), token) {
                return (None, Step::Refuse(auth_required()));
            }
            let id = obj.get("id").filter(|id| !id.is_null()).cloned().unwrap_or(json!(0));
            (Some(Auth::Session), Step::Answer(json!({"id": id, "ok": true, "result": {"authenticated": true}})))
        }
        CHALLENGE_METHOD => (
            None,
            Step::Refuse(json!({"id": 0, "ok": false, "error": format!(
                "{AUTH_REQUIRED}: this app does not take the challenge handshake; send {{\"method\": \"auth\", \"params\": {{\"token\": …}}}} first (docs/control-protocol.md)"
            )})),
        ),
        _ => match per_line_step(bytes, token) {
            run @ Step::Run { .. } => (Some(Auth::PerLine), run),
            other => (None, other),
        },
    }
}

/// A request that must carry the token itself (AutoCut's per-line way), unchanged since before
/// `auth`, except that `auth` itself is answered as already authenticated.
fn per_line_step(bytes: &[u8], token: &str) -> Step {
    match parse_line(bytes, token) {
        Line::Blank => Step::Skip,
        Line::Reject(e) => Step::Refuse(json!({"ok": false, "error": e})),
        Line::Request { id, method, .. } if method == AUTH_METHOD || method == CHALLENGE_METHOD => {
            Step::Answer(json!({"id": id, "ok": false, "error": ALREADY_AUTHENTICATED}))
        }
        Line::Request { id, method, params } => Step::Run { id, method, params },
    }
}

/// A request on a signed-in connection: no token needed (one sent anyway is ignored). A line that
/// is not a request is answered with an error and skipped, up to [`MAX_BAD_LINES`] of them.
fn session_step(conn: &mut Conn, bytes: &[u8]) -> Step {
    let (id, reason) = match request_object(bytes) {
        Ok(None) => return Step::Skip,
        Err(reason) => (Value::Null, reason),
        Ok(Some(obj)) => {
            let id = obj.get("id").cloned().unwrap_or(Value::Null);
            match obj.get("method").and_then(Value::as_str) {
                Some(AUTH_METHOD | CHALLENGE_METHOD) => return Step::Answer(json!({"id": id, "ok": false, "error": ALREADY_AUTHENTICATED})),
                Some(method) => {
                    let params = obj.get("params").cloned().unwrap_or(json!({}));
                    return Step::Run { id, method: method.to_string(), params };
                }
                None => (id, MISSING_METHOD.to_string()),
            }
        }
    };
    conn.bad_lines = conn.bad_lines.saturating_add(1);
    if conn.bad_lines > MAX_BAD_LINES {
        return Step::Refuse(
            json!({"id": id, "ok": false, "error": format!("{reason}; more than {MAX_BAD_LINES} lines were not requests, closing the connection")}),
        );
    }
    Step::Answer(json!({"id": id, "ok": false, "error": reason}))
}

/// One parsed line of a connection that sends the token on every request.
enum Line {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Blank,
    /// Not a request: reply with this error and close the connection.
    Reject(String),
}

fn parse_line(bytes: &[u8], token: &str) -> Line {
    let obj = match request_object(bytes) {
        Ok(Some(obj)) => obj,
        Ok(None) => return Line::Blank,
        Err(reason) => return Line::Reject(format!("{reason}; closing the connection")),
    };
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Line::Reject(format!("{MISSING_METHOD}; closing the connection"));
    };
    // Authenticate every request before constructing or enqueueing a ControlRequest. A valid
    // earlier request must not authorize a later one with a missing or incorrect credential.
    if !token_matches(obj.get("token"), token) {
        return Line::Reject(format!("{AUTH_FAILED}; closing the connection"));
    }
    Line::Request { id: obj.get("id").cloned().unwrap_or(Value::Null), method: method.to_string(), params: obj.get("params").cloned().unwrap_or(json!({})) }
}

#[derive(Debug, PartialEq, Eq)]
enum ReadFailure {
    Timeout,
    Rejected(String),
}

/// Read one `\n`-terminated line of at most `max` bytes into `buf` (newline stripped, and a `\r`
/// before it). The `\r\n` or `\n` does not count toward `max`.
/// `Ok(false)` at end of stream; `Err` when the line is too long or the read fails.
fn read_bounded_line(reader: &mut impl BufRead, buf: &mut Vec<u8>, max: usize) -> Result<bool, ReadFailure> {
    buf.clear();
    // `take` bounds the bytes buffered for one line: a peer can't make us allocate more than
    // `max + 2`, the line and its `\r\n`.
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(2);
    let n = reader.take(limit).read_until(b'\n', buf).map_err(|e| match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => ReadFailure::Timeout,
        _ => ReadFailure::Rejected(e.to_string()),
    })?;
    if n == 0 {
        return Ok(false);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    if buf.len() > max {
        return Err(ReadFailure::Rejected(format!("request line longer than {max} bytes; closing the connection")));
    }
    // A complete line, or the last line without a newline, then end of stream.
    Ok(true)
}

/// Serve requests from `read`, answering on `out`, until the peer closes, sends something that is
/// not a request, or `handle` returns `None` (app gone). `handle` gets `(method, params)` and
/// returns the reply object (the request's `id` is added here).
#[cfg(test)]
fn serve_lines<R: Read, W: Write>(read: R, out: W, token: &str, handle: impl FnMut(String, Value) -> Option<Value>) {
    serve_requests(BufReader::new(read), out, token, |_| Ok(()), |_| false, handle);
}

/// The request loop of [`serve_with_timeouts`] (and the tests' `serve_lines`): `admit` runs once,
/// on the input, when the first request is accepted (an `auth` that signs the connection in, or a
/// request carrying the token) and before it is answered or dispatched; an error from it closes the
/// connection. Before anything is admitted, a rejection closes the connection without a reply when
/// `expired` says the first-request deadline has passed.
fn serve_requests<R: Read, W: Write>(
    mut reader: BufReader<R>,
    mut out: W,
    token: &str,
    mut admit: impl FnMut(&mut R) -> std::io::Result<()>,
    expired: impl Fn(&R) -> bool,
    mut handle: impl FnMut(String, Value) -> Option<Value>,
) {
    let mut buf = Vec::new();
    let mut conn = Conn { auth: Auth::Pending, bad_lines: 0 };
    loop {
        let next = match read_bounded_line(&mut reader, &mut buf, MAX_LINE) {
            Ok(false) => return,
            // Expiration is not a request: a pooled client must see EOF and reconnect, rather
            // than read a stale error reply. A partial line must not be parsed on timeout.
            Err(ReadFailure::Timeout) => return,
            // A signed-in connection's replies always carry an `id` (null when none was read).
            Err(ReadFailure::Rejected(e)) if conn.auth == Auth::Session => Step::Refuse(json!({"id": null, "ok": false, "error": e})),
            Err(ReadFailure::Rejected(e)) => Step::Refuse(json!({"ok": false, "error": e})),
            Ok(true) => {
                let (admit_as, next) = step(&mut conn, &buf, token);
                if let Some(auth) = admit_as {
                    if admit(reader.get_mut()).is_err() {
                        return;
                    }
                    conn.auth = auth;
                }
                next
            }
        };
        match next {
            Step::Skip => {}
            Step::Answer(reply) => {
                if write_line(&mut out, &reply).is_err() {
                    return;
                }
            }
            Step::Run { id, method, params } => {
                let Some(mut r) = handle(method, params) else { return };
                if let Some(o) = r.as_object_mut() {
                    o.insert("id".into(), id);
                }
                if write_line(&mut out, &r).is_err() {
                    return;
                }
            }
            Step::Refuse(reply) => {
                if conn.auth == Auth::Pending && expired(reader.get_ref()) {
                    return;
                }
                let _ = write_line(&mut out, &reply);
                return;
            }
        }
    }
}

/// Write `reply` and its newline to `out` through a buffer, then flush. `writeln!` with a JSON
/// value writes each string, number and separator separately, which is one system call apiece on
/// an unbuffered socket.
fn write_line(out: &mut impl Write, reply: &Value) -> std::io::Result<()> {
    let mut buffered = BufWriter::with_capacity(REPLY_BUFFER, out);
    serde_json::to_writer(&mut buffered, reply).map_err(std::io::Error::other)?;
    buffered.write_all(b"\n")?;
    buffered.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// [`serve_with_timeouts`] with one time for the first request and for each later read.
    fn serve_with_timeout(stream: TcpStream, tx: &Sender<ControlRequest>, ctx: &egui::Context, token: &str, timeout: Duration) -> std::io::Result<()> {
        serve_with_timeouts(stream, tx, ctx, token, timeout, timeout)
    }

    fn run(input: &[u8]) -> (Vec<Value>, Vec<String>) {
        let mut out = Vec::new();
        let mut calls = Vec::new();
        serve_lines(input, &mut out, TOKEN, |m, _p| {
            calls.push(m);
            Some(json!({"ok": true, "result": null}))
        });
        let replies = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect();
        (replies, calls)
    }

    /// A request the app never got to is withdrawn and says it did not run; one it took says
    /// `timeout`, as it may still be running.
    #[test]
    fn a_request_the_app_never_got_to_is_withdrawn() {
        let (req, reply) = ControlRequest::new("engine.execute", json!({}));
        let queued = req.queued();
        let answer = wait_for_reply(&reply, &queued, Duration::from_millis(1));
        assert_eq!(answer, json!({"ok": false, "error": NOT_RUN}));
        assert!(!NOT_RUN.contains("timeout"), "callers wait on for a command that timed out");
        assert!(!queued.withdraw(), "once");

        let (req, reply) = ControlRequest::new("engine.execute", json!({}));
        req.reply.send(json!({"ok": true})).unwrap();
        assert_eq!(wait_for_reply(&reply, &req.queued(), Duration::from_millis(1)), json!({"ok": true}));
    }

    #[test]
    fn requests_are_answered_in_order_with_ids() {
        let input = format!(
            "{{\"token\":\"{TOKEN}\",\"id\":1,\"method\":\"a\"}}\n\n{{\"token\":\"{TOKEN}\",\"id\":2,\"method\":\"b\",\"params\":{{}}}}\r\n{{\"token\":\"{TOKEN}\",\"method\":\"c\"}}"
        );
        let (r, calls) = run(input.as_bytes());
        assert_eq!(calls, ["a", "b", "c"]);
        assert_eq!(r.len(), 3);
        assert_eq!(r[0]["id"], 1);
        assert_eq!(r[1]["id"], 2);
        assert_eq!(r[2]["id"], Value::Null);
    }

    #[test]
    fn http_request_closes_before_the_body_runs() {
        // A browser's cross-origin `fetch` POST (issue #119): the request line is rejected and the
        // connection closed, so the JSON body is never executed.
        let http = b"POST / HTTP/1.1\r\nHost: 127.0.0.1:9876\r\nOrigin: https://attacker.example\r\nContent-Type: text/plain\r\n\r\n\
            {\"id\":7,\"method\":\"engine.execute\",\"params\":{\"command\":\"file.openDemoProject\",\"params\":{}}}\n";
        let (r, calls) = run(http);
        assert!(calls.is_empty(), "nothing may run: {calls:?}");
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["ok"], false);
        assert!(r[0]["error"].as_str().unwrap().contains("closing the connection"));
    }

    #[test]
    fn non_request_json_closes_the_connection() {
        for junk in [
            &b"[1,2]\n{\"method\":\"a\"}\n"[..],
            b"{\"id\":1}\n{\"method\":\"a\"}\n",
            b"{\"method\":5}\n{\"method\":\"a\"}\n",
            b"\xff\xfe\n{\"method\":\"a\"}\n",
        ] {
            let (r, calls) = run(junk);
            assert!(calls.is_empty(), "{calls:?}");
            assert_eq!(r.len(), 1);
            assert_eq!(r[0]["ok"], false);
        }
    }

    #[test]
    fn a_request_before_junk_still_runs() {
        let input = format!("{{\"token\":\"{TOKEN}\",\"method\":\"a\"}}\nGET / HTTP/1.1\n{{\"token\":\"{TOKEN}\",\"method\":\"b\"}}\n");
        let (r, calls) = run(input.as_bytes());
        assert_eq!(calls, ["a"]);
        assert_eq!(r.len(), 2);
        assert_eq!(r[1]["ok"], false);
    }

    #[test]
    fn overlong_line_is_refused() {
        // One byte over the limit, then a valid request: neither runs.
        let mut input = vec![b'x'; MAX_LINE + 1];
        input.extend_from_slice(b"\n{\"method\":\"a\"}\n");
        let (r, calls) = run(&input);
        assert!(calls.is_empty(), "{calls:?}");
        assert_eq!(r.len(), 1);
        assert!(r[0]["error"].as_str().unwrap().contains("longer than"));
    }

    #[test]
    fn line_at_the_limit_is_accepted() {
        let mut buf = Vec::new();
        let line = vec![b'a'; 10];
        let mut input = line.clone();
        input.push(b'\n');
        assert_eq!(read_bounded_line(&mut &input[..], &mut buf, 10), Ok(true));
        assert_eq!(buf, line);
        assert!(read_bounded_line(&mut &[b'a'; 11][..], &mut buf, 10).is_err());
        // The cap counts the line without its `\r\n` or `\n` (craft-libs 5cd5f78e1e).
        let mut crlf = line.clone();
        crlf.extend_from_slice(b"\r\n");
        assert_eq!(read_bounded_line(&mut &crlf[..], &mut buf, 10), Ok(true));
        assert_eq!(buf, line);
        for ending in [&b"\n"[..], b"\r\n"] {
            let mut over = vec![b'a'; 11];
            over.extend_from_slice(ending);
            assert!(matches!(read_bounded_line(&mut &over[..], &mut buf, 10), Err(ReadFailure::Rejected(_))));
        }
    }

    /// A request line of exactly [`MAX_LINE`] bytes is served whether it ends in `\n` or `\r\n`.
    #[test]
    fn a_request_of_max_line_bytes_is_served_with_either_ending() {
        let head = format!("{{\"token\":\"{TOKEN}\",\"method\":\"a\",\"params\":{{\"pad\":\"");
        let tail = "\"}}";
        let mut line = head.into_bytes();
        line.resize(MAX_LINE - tail.len(), b'x');
        line.extend_from_slice(tail.as_bytes());
        assert_eq!(line.len(), MAX_LINE);
        for ending in [&b"\n"[..], b"\r\n"] {
            let mut input = line.clone();
            input.extend_from_slice(ending);
            let (r, calls) = run(&input);
            assert_eq!(calls, ["a"], "ending {ending:?}");
            assert_eq!(r[0]["ok"], true);
        }
    }

    /// Replies go out through a buffer: one write per small reply, a few buffer-sized writes for a
    /// large one, never a write per JSON token (craft-libs 1f52a13a8e).
    #[test]
    fn replies_reach_the_writer_in_few_bounded_writes() {
        struct Writes(Vec<Vec<u8>>);
        impl Write for Writes {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.push(buf.to_vec());
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let input = format!("{}\n{}\n", json!({"id": 1, "method": "tree", "token": TOKEN}), json!({"id": 2, "method": "tree"}));
        let mut writes = Writes(Vec::new());
        serve_lines(input.as_bytes(), &mut writes, TOKEN, |_, _| Some(json!({"ok": true, "result": {"names": ["a", "b", "c"], "sizes": [1, 2, 3]}})));
        assert_eq!(writes.0.len(), 2, "one write for the reply and one for the rejection");
        for line in &writes.0 {
            assert_eq!(line.last(), Some(&b'\n'));
            serde_json::from_slice::<Value>(line).unwrap();
        }
        let items: Vec<u32> = (0..100_000).collect();
        let mut writes = Writes(Vec::new());
        let input = format!("{}\n", json!({"method": "tree", "token": TOKEN}));
        serve_lines(input.as_bytes(), &mut writes, TOKEN, |_, _| Some(json!({"ok": true, "result": items})));
        let total: usize = writes.0.iter().map(Vec::len).sum();
        assert!(writes.0.len() < items.len() / 100);
        assert!(writes.0.iter().all(|w| w.len() < total));
        let reply: Value = serde_json::from_slice(&writes.0.concat()).unwrap();
        assert_eq!(reply["result"].as_array().map(Vec::len), Some(items.len()));
    }

    /// Blank lines sent faster than the idle time don't keep a peer that never sends a request:
    /// every read before the first request shares one deadline (craft-libs a168d6c376).
    #[test]
    fn blank_lines_do_not_extend_the_first_request_deadline() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = channel::<ControlRequest>();
        let (done, finished) = channel();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let r = serve_with_timeouts(stream, &tx, &egui::Context::default(), TOKEN, Duration::from_millis(300), Duration::from_secs(10));
            done.send(()).unwrap();
            r
        });
        let mut client = TcpStream::connect(addr).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let started = Instant::now();
        let mut closed = false;
        while started.elapsed() < Duration::from_secs(4) {
            if finished.try_recv().is_ok() {
                closed = true;
                break;
            }
            if client.write_all(b"\n").is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let closed = closed || finished.recv_timeout(Duration::from_millis(500)).is_ok();
        drop(client);
        assert!(server.join().unwrap().is_ok());
        assert!(closed, "blank lines held the connection past the first-request deadline");
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        assert!(rx.try_recv().is_err(), "nothing is dispatched");
    }

    /// The first-request deadline is checked when a request is admitted (a request read just after
    /// it is not dispatched) and before each read (input waiting on the socket does not extend
    /// it); a line rejected after it gets no reply (craft-libs ed13755385 and 513526a4dc).
    #[test]
    fn nothing_is_admitted_read_or_answered_after_the_first_request_deadline() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.write_all(b"\n\n").unwrap();
        let (stream, _) = listener.accept().unwrap();
        let timeout_error = Cell::new(None);
        let mut input = FirstRequestDeadline { socket: stream.try_clone().unwrap(), deadline: Some(Instant::now()), timeout_error: &timeout_error };
        assert_eq!(input.read(&mut [0; 8]).unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(input.expired());
        assert_eq!(input.admit(Duration::from_secs(1)).unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(input.deadline.is_some(), "the deadline stays");
        assert!(timeout_error.take().is_none());
        input.deadline = None;
        assert!(!input.expired());
        let long = format!("{}\n", "x".repeat(MAX_LINE + 1));
        let bad_auth = format!("{}\n", auth(json!(1), json!("wrong")));
        let challenge = format!("{}\n", json!({"method": "auth.challenge", "params": {"clientNonce": "00"}}));
        for line in [&b"{broken}\n"[..], &b"{\"method\":\"x\",\"token\":\"wrong\"}\n"[..], long.as_bytes(), bad_auth.as_bytes(), challenge.as_bytes()] {
            let mut out = Vec::new();
            serve_requests(BufReader::new(line), &mut out, TOKEN, |_| Ok(()), |_| true, |_, _| panic!("must not dispatch"));
            assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
        }
        // a good `auth` read after the deadline is not admitted, and gets no answer
        let good_auth = format!("{}\n{}\n", auth(json!(1), json!(TOKEN)), json!({"method": "x"}));
        let mut out = Vec::new();
        serve_requests(
            BufReader::new(good_auth.as_bytes()),
            &mut out,
            TOKEN,
            |_| Err(std::io::ErrorKind::TimedOut.into()),
            |_| true,
            |_, _| panic!("must not dispatch"),
        );
        assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
    }

    /// After its first authenticated request a peer has the idle time per read, not what was left
    /// of the first-request deadline.
    #[test]
    fn after_its_first_request_a_peer_waits_the_idle_time() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = channel::<ControlRequest>();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            serve_with_timeouts(stream, &tx, &egui::Context::default(), TOKEN, Duration::from_secs(600), Duration::from_millis(100))
        });
        let mut client = TcpStream::connect(addr).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        writeln!(client, "{}", json!({"id": 1, "token": TOKEN, "method": "first"})).unwrap();
        let request = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(request.method, "first");
        request.reply.send(json!({"ok": true})).unwrap();
        let mut rest = String::new();
        client.read_to_string(&mut rest).expect("the server closes the idle connection");
        assert_eq!(serde_json::from_str::<Value>(rest.trim()).unwrap(), json!({"ok": true, "id": 1}));
        assert!(server.join().unwrap().is_ok());
    }

    /// A port another program holds is named in plain words (upstream 6e2c74c09), for the log and
    /// `ui.inspect` -> `control`.
    #[test]
    fn a_port_in_use_is_named() {
        let held = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        let (rx, why) = start_with_token(port, egui::Context::default(), Some(TOKEN.into()));
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
        let why = why.unwrap();
        assert!(why.contains("already in use") && why.contains(&port.to_string()), "{why}");
    }

    #[test]
    fn tcp_connection_is_closed_after_junk() {
        // End to end over a real loopback socket (the transport the app uses).
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let read = s.try_clone().unwrap();
            serve_lines(read, s, TOKEN, |_, _| Some(json!({"ok": true})));
        });
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(format!("{{\"token\":\"{TOKEN}\",\"id\":7,\"method\":\"x\"}}\nhello\n{{\"token\":\"{TOKEN}\",\"method\":\"y\"}}\n").as_bytes()).unwrap();
        let mut text = String::new();
        c.read_to_string(&mut text).unwrap(); // returns at EOF: the server closed the connection
        server.join().unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].contains("\"id\":7"));
        assert!(lines[1].contains("closing the connection"));
    }

    #[test]
    fn extra_connections_are_refused() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, _rx) = channel::<ControlRequest>();
        std::thread::spawn(move || accept_loop(listener, tx, egui::Context::default(), TOKEN.into()));
        // Idle connections are accepted in order and held open.
        let held: Vec<TcpStream> = (0..16).map(|_| TcpStream::connect(addr).unwrap()).collect();
        let mut extra = TcpStream::connect(addr).unwrap();
        extra.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut line = String::new();
        BufReader::new(&mut extra).read_line(&mut line).unwrap();
        assert!(line.contains("too many control connections"), "{line}");
        drop(held);
    }

    /// Idle and unterminated requests must release a counted connection without client EOF.
    fn timed_out_connection_releases_slot(partial: &[u8]) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let open = Arc::new(AtomicUsize::new(1));
        let counted = Arc::clone(&open);
        let (tx, rx) = channel::<ControlRequest>();
        let (done, finished) = channel();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            {
                let _slot = Slot(counted);
                serve_with_timeout(stream, &tx, &egui::Context::default(), TOKEN, Duration::from_millis(100)).unwrap();
            }
            done.send(()).unwrap();
        });
        let mut client = TcpStream::connect(addr).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        client.write_all(partial).unwrap();
        let completion = finished.recv_timeout(Duration::from_secs(5));
        let mut unsolicited = String::new();
        if completion.is_ok() {
            client.read_to_string(&mut unsolicited).unwrap();
        }
        // Always unblock and join the test worker before asserting, even on the unfixed server.
        let unexpected_command = rx.try_recv().is_ok();
        drop(rx);
        drop(client);
        server.join().unwrap();
        assert!(completion.is_ok(), "an idle peer held its connection slot until the client closed");
        assert!(unsolicited.is_empty(), "expiration must not leave a stale reply for a pooled client: {unsolicited}");
        assert_eq!(open.load(Ordering::SeqCst), 0);
        assert!(!unexpected_command, "an incomplete request must not reach the UI queue");
    }

    #[test]
    /// A silent unauthenticated peer must not retain control-server capacity.
    fn idle_connection_releases_its_slot() {
        timed_out_connection_releases_slot(b"");
    }

    #[test]
    /// Sending a partial JSON line must not bypass idle expiration.
    fn unterminated_request_releases_its_slot() {
        timed_out_connection_releases_slot(b"{\"method\":");
    }

    #[test]
    /// A timeout is not EOF: valid JSON without its newline must not be dispatched.
    fn valid_unterminated_request_is_not_dispatched() {
        let request = json!({"id": 1, "token": TOKEN, "method": "ui.inspect"}).to_string();
        timed_out_connection_releases_slot(request.as_bytes());
    }

    #[test]
    /// Waiting for the UI is separate from socket idleness; buffered requests remain answerable.
    fn idle_timeout_does_not_cancel_a_pending_ui_reply() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = channel::<ControlRequest>();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            serve_with_timeout(stream, &tx, &egui::Context::default(), TOKEN, Duration::from_millis(100)).unwrap();
        });
        let mut client = TcpStream::connect(addr).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut read = BufReader::new(client.try_clone().unwrap());
        // Buffer complete requests, as the bridge does. Queue both before waiting for replies:
        // client scheduling after reply 1 must not create a genuine idle gap in this test.
        let requests: String = [1, 2].into_iter().map(|id| format!("{}\n", json!({"token": TOKEN, "id": id, "method": "ui.inspect"}))).collect();
        client.write_all(requests.as_bytes()).unwrap();
        for id in [1, 2] {
            let request = rx.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|e| panic!("request {id} did not reach the UI: {e}"));
            // Deliberately exceed the read timeout while the server is awaiting a UI reply.
            std::thread::sleep(Duration::from_millis(250));
            request.reply.send(json!({"ok": true})).unwrap();
            let mut line = String::new();
            read.read_line(&mut line).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), json!({"id": id, "ok": true}));
        }
        client.shutdown(std::net::Shutdown::Write).unwrap();
        server.join().unwrap();
    }

    #[test]
    /// An active client can send another request after consuming its previous reply.
    fn active_connection_can_be_reused() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = channel::<ControlRequest>();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            serve_with_timeout(stream, &tx, &egui::Context::default(), TOKEN, Duration::from_secs(5)).unwrap();
        });
        let mut client = TcpStream::connect(addr).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut read = BufReader::new(client.try_clone().unwrap());
        for id in [1, 2] {
            let line = format!("{}\n", json!({"token": TOKEN, "id": id, "method": "ui.inspect"}));
            client.write_all(line.as_bytes()).unwrap();
            rx.recv_timeout(Duration::from_secs(5)).unwrap().reply.send(json!({"ok": true})).unwrap();
            let mut reply = String::new();
            read.read_line(&mut reply).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&reply).unwrap(), json!({"id": id, "ok": true}));
        }
        client.shutdown(std::net::Shutdown::Write).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn missing_or_invalid_token_leaves_the_listener_closed() {
        for token in [None, Some(String::new()), Some("a".repeat(63)), Some("a".repeat(65)), Some("z".repeat(64))] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            drop(listener);
            let (rx, why) = start_with_token(port, egui::Context::default(), token);
            assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
            assert!(why.is_some_and(|w| w.contains("FILMCRAFT_CONTROL_TOKEN")));
            let _still_available = TcpListener::bind(("127.0.0.1", port)).unwrap();
        }
    }

    #[test]
    fn unauthenticated_save_as_closes_before_any_command_runs() {
        for token in
            [Value::Null, json!(false), json!(42), json!([]), json!({}), json!(""), json!("a".repeat(64)), json!(&TOKEN[..63]), json!(format!("{TOKEN}0"))]
        {
            let mut request = json!({"id": 1, "method": "engine.execute", "params": {"command": "file.saveAs", "params": {"path": "/owner/project.fcproj"}}});
            if !token.is_null() {
                request["token"] = token;
            }
            // A valid request after a rejected one must never execute, either.
            let input = format!("{request}\n{}\n", json!({"token": TOKEN, "method": "ui.inspect"}));
            let (replies, calls) = run(input.as_bytes());
            assert!(calls.is_empty());
            assert_eq!(replies, [json!({"ok": false, "error": "control authentication failed; closing the connection"})]);
        }
    }

    #[test]
    fn authentication_is_required_on_every_request() {
        let input = format!(
            "{}\n{}\n{}\n",
            json!({"token": TOKEN, "method": "ui.inspect"}),
            json!({"method": "app.quit"}),
            json!({"token": TOKEN, "method": "app.quit"})
        );
        let (replies, calls) = run(input.as_bytes());
        assert_eq!(calls, ["ui.inspect"]);
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[1]["ok"], false);
    }

    #[test]
    fn tcp_authentication_happens_before_enqueueing() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = channel::<ControlRequest>();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            serve(s, &tx, &egui::Context::default(), TOKEN);
        });
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(b"{\"method\":\"engine.execute\",\"params\":{\"command\":\"file.saveAs\",\"params\":{\"path\":\"/owner/project.fcproj\"}}}\n").unwrap();
        c.shutdown(std::net::Shutdown::Write).unwrap();
        let mut reply = String::new();
        c.read_to_string(&mut reply).unwrap();
        server.join().unwrap();
        assert!(reply.contains("control authentication failed"));
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }

    #[test]
    fn authenticated_tcp_request_reaches_the_ui_queue() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = channel::<ControlRequest>();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            serve(s, &tx, &egui::Context::default(), TOKEN);
        });
        let params = json!({"command": "file.saveAs", "params": {"path": "/owner/project.fcproj"}});
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        writeln!(c, "{}", json!({"id": 7, "token": TOKEN, "method": "engine.execute", "params": params})).unwrap();
        c.shutdown(std::net::Shutdown::Write).unwrap();
        let request = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(request.method, "engine.execute");
        assert_eq!(request.params, params);
        request.reply.send(json!({"ok": true})).unwrap();
        let mut reply = String::new();
        c.read_to_string(&mut reply).unwrap();
        server.join().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&reply).unwrap(), json!({"id": 7, "ok": true}));
    }

    /// An `auth` frame in upstream's form.
    fn auth(id: Value, token: Value) -> String {
        json!({"id": id, "method": "auth", "params": {"token": token}}).to_string()
    }

    /// Upstream's protocol: an `auth` first frame signs the connection in, and its requests then
    /// carry no token; the reply to `auth` echoes its id (0 when it has none).
    #[test]
    fn an_auth_first_frame_signs_the_connection_in() {
        let input = format!(
            "{}\n{}\n\n{}\r\n{}\n",
            auth(json!(1), json!(TOKEN)),
            json!({"id": 2, "method": "a"}),
            json!({"method": "b", "params": {}}),
            json!({"id": "x", "method": "c"})
        );
        let (r, calls) = run(input.as_bytes());
        assert_eq!(calls, ["a", "b", "c"]);
        assert_eq!(r[0], json!({"id": 1, "ok": true, "result": {"authenticated": true}}));
        assert_eq!((r[1]["id"].clone(), r[2]["id"].clone(), r[3]["id"].clone()), (json!(2), Value::Null, json!("x")));
        for id in [None, Some(Value::Null)] {
            let mut frame = json!({"method": "auth", "params": {"token": TOKEN}});
            if let Some(id) = id {
                frame["id"] = id;
            }
            let (r, _) = run(format!("{frame}\n").as_bytes());
            assert_eq!(r, [json!({"id": 0, "ok": true, "result": {"authenticated": true}})]);
        }
    }

    /// A refused `auth` gets upstream's `authentication required` (id 0) and the connection is
    /// closed: nothing after it runs, not even a request carrying the right per-line token.
    #[test]
    fn a_refused_auth_frame_closes_the_connection() {
        let frames = [
            json!({"id": 1, "method": "auth"}).to_string(),
            json!({"id": 1, "method": "auth", "params": null}).to_string(),
            json!({"id": 1, "method": "auth", "params": []}).to_string(),
            json!({"id": 1, "method": "auth", "params": "token"}).to_string(),
            json!({"id": 1, "method": "auth", "params": {}}).to_string(),
            json!({"id": 1, "method": "auth", "token": TOKEN, "params": {}}).to_string(),
            auth(json!(1), Value::Null),
            auth(json!(1), json!(42)),
            auth(json!(1), json!([TOKEN])),
            auth(json!(1), json!({"token": TOKEN})),
            auth(json!(1), json!("")),
            auth(json!(1), json!(&TOKEN[..63])),
            auth(json!(1), json!(format!("{TOKEN}0"))),
            auth(json!(1), json!(TOKEN.to_uppercase())),
            auth(json!(1), json!("f".repeat(64))),
        ];
        for frame in frames {
            let input = format!("{frame}\n{}\n{}\n", json!({"token": TOKEN, "method": "a"}), json!({"method": "b"}));
            let (r, calls) = run(input.as_bytes());
            assert!(calls.is_empty(), "{frame}: {calls:?}");
            assert_eq!(r, [json!({"id": 0, "ok": false, "error": AUTH_REQUIRED})], "{frame}");
        }
    }

    /// Upstream's challenge handshake is not taken: the refusal says what to send instead.
    #[test]
    fn the_challenge_handshake_is_refused_with_what_to_send() {
        let input = format!("{}\n{}\n", json!({"id": 0, "method": "auth.challenge", "params": {"clientNonce": "00"}}), json!({"token": TOKEN, "method": "a"}));
        let (r, calls) = run(input.as_bytes());
        assert!(calls.is_empty());
        assert_eq!(r.len(), 1);
        let e = r[0]["error"].as_str().unwrap();
        assert!(e.starts_with(AUTH_REQUIRED) && e.contains("\"auth\""), "{e}");
    }

    /// Once signed in, another `auth` (or the challenge) is answered `already authenticated` and
    /// the connection goes on; so does a per-line-token connection asked to `auth`.
    #[test]
    fn a_second_auth_is_already_authenticated() {
        let input = format!(
            "{}\n{}\n{}\n{}\n",
            auth(json!(1), json!(TOKEN)),
            auth(json!(2), json!(TOKEN)),
            json!({"id": 3, "method": "auth.challenge"}),
            json!({"id": 4, "method": "a"})
        );
        let (r, calls) = run(input.as_bytes());
        assert_eq!(calls, ["a"]);
        assert_eq!(r[1], json!({"id": 2, "ok": false, "error": ALREADY_AUTHENTICATED}));
        assert_eq!(r[2], json!({"id": 3, "ok": false, "error": ALREADY_AUTHENTICATED}));
        assert_eq!(r[3]["id"], 4);
        let input = format!(
            "{}\n{}\n{}\n",
            json!({"token": TOKEN, "method": "a"}),
            json!({"token": TOKEN, "id": 2, "method": "auth", "params": {"token": TOKEN}}),
            json!({"token": TOKEN, "method": "b"})
        );
        let (r, calls) = run(input.as_bytes());
        assert_eq!(calls, ["a", "b"]);
        assert_eq!(r[1], json!({"id": 2, "ok": false, "error": ALREADY_AUTHENTICATED}));
    }

    /// After `auth`, a line that is not a request gets an error with a null id (or the id it has)
    /// and the connection goes on, as upstream's does; a token sent anyway is not checked.
    #[test]
    fn after_auth_a_line_that_is_not_a_request_is_answered_and_skipped() {
        let mut input = format!("{}\n", auth(json!(1), json!(TOKEN))).into_bytes();
        for junk in [&b"not json"[..], b"[1, 2]", b"{\"id\": 5}", b"{\"id\": 6, \"method\": 7}", b"\xff\xfe", b"GET / HTTP/1.1"] {
            input.extend_from_slice(junk);
            input.push(b'\n');
        }
        input.extend_from_slice(format!("{}\n", json!({"id": 9, "token": "wrong", "method": "a"})).as_bytes());
        let (r, calls) = run(&input);
        assert_eq!(calls, ["a"]);
        assert_eq!(r.len(), 8);
        let ids: Vec<Value> = r[1..7].iter().map(|x| x["id"].clone()).collect();
        assert_eq!(ids, [Value::Null, Value::Null, json!(5), json!(6), Value::Null, Value::Null]);
        assert!(r[1..7].iter().all(|x| x["ok"] == false && x["error"].as_str().is_some_and(|e| !e.contains("closing"))), "{r:?}");
        assert_eq!(r[7], json!({"id": 9, "ok": true, "result": null}));
    }

    /// Junk on a signed-in connection is bounded: past [`MAX_BAD_LINES`] lines the connection is
    /// closed, and an overlong line closes it at once (its reply carries a null id).
    #[test]
    fn after_auth_junk_and_overlong_lines_close_the_connection() {
        let mut input = format!("{}\n", auth(json!(1), json!(TOKEN)));
        for _ in 0..=MAX_BAD_LINES {
            input.push_str("junk\n");
        }
        input.push_str(&format!("{}\n", json!({"method": "a"})));
        let (r, calls) = run(input.as_bytes());
        assert!(calls.is_empty());
        assert_eq!(r.len(), MAX_BAD_LINES + 2);
        assert!(r.last().unwrap()["error"].as_str().unwrap().contains("closing the connection"));
        let mut input = format!("{}\n", auth(json!(1), json!(TOKEN))).into_bytes();
        input.extend(std::iter::repeat_n(b'x', MAX_LINE + 1));
        input.extend_from_slice(format!("\n{}\n", json!({"method": "a"})).as_bytes());
        let (r, calls) = run(&input);
        assert!(calls.is_empty());
        assert_eq!(r.len(), 2);
        assert_eq!(r[1]["id"], Value::Null);
        assert!(r[1]["error"].as_str().unwrap().contains("longer than"));
    }

    /// Garbled and hostile first frames never panic and never let a later request run unless the
    /// frame still signed the connection in: every byte of an `auth` frame and of a per-line
    /// request cut off or flipped.
    #[test]
    fn mangled_first_frames_never_panic_or_admit_junk() {
        let frames = [auth(json!(1), json!(TOKEN)), json!({"id": 1, "token": TOKEN, "method": "a"}).to_string()];
        for frame in frames {
            let bytes = frame.as_bytes();
            let mut cases: Vec<Vec<u8>> = (0..bytes.len()).map(|n| bytes[..n].to_vec()).collect();
            for i in 0..bytes.len() {
                for flip in [0x01u8, 0x20, 0x80, 0xff] {
                    let mut b = bytes.to_vec();
                    b[i] ^= flip;
                    cases.push(b);
                }
            }
            for mut case in cases {
                case.extend_from_slice(format!("\n{}\n", json!({"id": 99, "method": "after"})).as_bytes());
                let (r, calls) = std::panic::catch_unwind(|| run(&case)).unwrap_or_else(|_| panic!("panicked on {}", String::from_utf8_lossy(&case)));
                let signed_in = r.first().is_some_and(|x| x["result"]["authenticated"] == true);
                assert!(calls.iter().all(|c| c != "after") || signed_in, "{}: {calls:?}", String::from_utf8_lossy(&case));
                assert!(r.iter().all(|x| x.get("ok").is_some()), "{r:?}");
            }
        }
    }

    /// End to end over a socket: `auth`, then a request without a token reaches the UI queue.
    #[test]
    fn tcp_auth_then_a_request_reaches_the_ui_queue() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = channel::<ControlRequest>();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            serve(s, &tx, &egui::Context::default(), TOKEN);
        });
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut read = BufReader::new(c.try_clone().unwrap());
        writeln!(c, "{}", auth(json!(1), json!(TOKEN))).unwrap();
        let mut line = String::new();
        read.read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), json!({"id": 1, "ok": true, "result": {"authenticated": true}}));
        writeln!(c, "{}", json!({"id": 2, "method": "ui.inspect"})).unwrap();
        let request = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(request.method, "ui.inspect");
        request.reply.send(json!({"ok": true})).unwrap();
        line.clear();
        read.read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), json!({"id": 2, "ok": true}));
        c.shutdown(std::net::Shutdown::Write).unwrap();
        server.join().unwrap();
        // a refused `auth` closes the socket before anything reaches the queue
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = channel::<ControlRequest>();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            serve(s, &tx, &egui::Context::default(), TOKEN);
        });
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // Both frames in one write: the refusal closes the socket, and a later piece of a split
        // write would meet that close as a reset.
        let frames = format!("{}\n{}\n", auth(json!(1), json!("0".repeat(64))), json!({"id": 2, "method": "ui.inspect"}));
        c.write_all(frames.as_bytes()).unwrap();
        let mut read = BufReader::new(c);
        let mut line = String::new();
        read.read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<Value>(line.trim()).unwrap(), json!({"id": 0, "ok": false, "error": AUTH_REQUIRED}));
        // then the connection ends with nothing more (a reset is an end too)
        let mut rest = String::new();
        match read.read_to_string(&mut rest) {
            Ok(_) => assert!(rest.is_empty(), "{rest}"),
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset, "{e}"),
        }
        server.join().unwrap();
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }

    /// AutoCut: a token made for the run is written for local clients once the port is the app's;
    /// a request with it is served and one without it is refused; a second app that cannot have
    /// the port leaves the first one's token alone; quitting removes it.
    #[test]
    fn a_generated_token_is_published_once_the_port_is_ours() {
        let dir = std::env::temp_dir().join(format!("fc-control-token-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let port = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        let file = dir.join(format!("{port}.token"));
        let token = control_token::generate().unwrap();
        let (rx, why) = start_listener(port, egui::Context::default(), Some(token.clone()), Some(file.clone()));
        assert_eq!(why, None, "listening");
        assert_eq!(control_token::read(&file).as_deref(), Some(token.as_str()));
        let (second, why) = start_listener(port, egui::Context::default(), Some(control_token::generate().unwrap()), Some(file.clone()));
        assert!(matches!(second.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)), "the port is taken");
        assert!(why.is_some_and(|w| w.contains("already in use")));
        assert_eq!(control_token::read(&file).as_deref(), Some(token.as_str()), "the first app's token stays");
        // the app's side: answer whatever reaches the queue
        let ui = std::thread::spawn(move || {
            let request = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let method = request.method.clone();
            request.reply.send(json!({"ok": true, "result": method})).unwrap();
        });
        let ask = |line: Value| {
            let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            writeln!(c, "{line}").unwrap();
            c.shutdown(std::net::Shutdown::Write).unwrap();
            let mut reply = String::new();
            c.read_to_string(&mut reply).unwrap();
            serde_json::from_str::<Value>(reply.trim()).unwrap()
        };
        let refused = ask(json!({"id": 1, "method": "ui.inspect"}));
        assert_eq!(refused["error"], "control authentication failed; closing the connection");
        let read = control_token::read(&file).unwrap();
        assert_eq!(ask(json!({"id": 2, "token": read, "method": "ui.inspect"})), json!({"id": 2, "ok": true, "result": "ui.inspect"}));
        ui.join().unwrap();
        withdraw_token();
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
