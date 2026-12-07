//! Reading back what FilmCraft uploaded: the media items in an album FilmCraft made
//! (`mediaItems:search` by `albumId`), one media item by id (`mediaItems.get`), and its bytes
//! (`baseUrl=d` for a photo, `baseUrl=dv` for a video) streamed to a file.
//!
//! Since 2025-03-31 these calls need only `photoslibrary.readonly.appcreateddata`
//! ([`crate::auth::ALBUM_SCOPE`], granted by `photos auth --albums` together with the upload
//! scope), and they answer only for what this app created: albums FilmCraft made and items
//! FilmCraft uploaded. The user's own photos and videos, and items the user adds by hand to a
//! FilmCraft album, are never readable here (the picker is the way to those).
//!
//! Requests go through [`Transport`] ([`Transport::get_stream`] for the bytes), so the tests
//! drive the calls with a fake. Google's answers are hostile input: pages, items per page and
//! items per listing are capped, a repeated page token ends a listing, JSON bodies over
//! [`MAX_JSON_BYTES`] are refused, every string is cleaned and capped, ids must be URL-safe
//! (they go into request paths), and a download link that is not an `https://` Google media
//! host is dropped, so the bearer token never leaves Google. Downloads stream to a `.part` file
//! beside the destination, at most [`MAX_DOWNLOAD`] bytes, renamed into place only when
//! complete; a failed, cancelled or oversized download leaves nothing behind, and an existing
//! file is never overwritten.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::time::Duration;

use serde_json::{Value, json};

use crate::albums::{self, Album, Albums};
use crate::api::MediaKind;
use crate::auth::{ALBUMS_CONSENT, Grants as _, truncate};
use crate::cache::{is_google_media_url, safe_filename};
use crate::upload::{Method, Request, Response, Streamed, Transport, UreqTransport};
use crate::{GPhotosError, GooglePhotos};

/// `mediaItems:search`: the items in an album (this app's only).
pub const SEARCH_URL: &str = "https://photoslibrary.googleapis.com/v1/mediaItems:search";
/// `mediaItems.get` is `{MEDIA_ITEMS_URL}/{id}`.
pub const MEDIA_ITEMS_URL: &str = "https://photoslibrary.googleapis.com/v1/mediaItems";
/// `mediaItems:search`'s largest page (Google's limit).
pub const PAGE_SIZE: u32 = 100;
/// The most items one listing keeps: what an album holds at most.
pub const MAX_ITEMS: usize = albums::MAX_ALBUM_ITEMS;
/// The most pages a listing asks for (a server sending short pages still ends).
pub const MAX_PAGES: usize = MAX_ITEMS / PAGE_SIZE as usize + 5;
/// The most items kept from one page, whatever Google sends.
pub const MAX_PER_PAGE: usize = 500;
/// The largest JSON answer read; a longer one is refused, not parsed.
pub const MAX_JSON_BYTES: usize = 1 << 20;
/// The largest download kept (Google takes videos up to 10 GB; a re-encode may differ).
pub const MAX_DOWNLOAD: u64 = 20 << 30;
/// A long video over a slow line still finishes; a stalled one does not hang forever.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(4 * 3600);
/// Each JSON request's time limit (they are small).
pub const TIMEOUT: Duration = albums::TIMEOUT;
/// Attempts of one request (or of opening one download) before giving up.
const MAX_TRIES: u32 = 3;
/// The longest wait between attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(8);
/// Caps on what Google sends back.
const MAX_PAGE_TOKEN_CHARS: usize = 4096;
const MAX_URL_CHARS: usize = 4096;
const MAX_FILENAME_CHARS: usize = 255;
const MAX_MIME_CHARS: usize = 127;
const MAX_TIME_CHARS: usize = 64;
const MAX_STATUS_CHARS: usize = 32;
/// Google's limit on a media item's description, in characters.
const MAX_DESCRIPTION_CHARS: usize = crate::upload::MAX_DESCRIPTION_CHARS;
/// Bytes read from a download at a time (the most of it in memory at once).
const COPY_CHUNK: usize = 256 << 10;
/// Reads a download may be interrupted in a row before it is given up.
const MAX_INTERRUPTS: u32 = 100;
/// `name (2).ext` … `name (999).ext`: the names tried beside an existing file.
const MAX_NAME_TRIES: u32 = 999;

// ---------------------------------------------------------------------------------------------
// what an item is
// ---------------------------------------------------------------------------------------------

/// A media item FilmCraft uploaded, as Google describes it now.
#[derive(Clone, PartialEq, Eq)]
pub struct UploadedItem {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub kind: MediaKind,
    /// The description it was uploaded with (at most 1000 characters).
    pub description: String,
    /// RFC 3339 (`mediaMetadata.creationTime`).
    pub created: String,
    pub width: Option<u64>,
    pub height: Option<u64>,
    /// A video's `mediaMetadata.video.status` (`PROCESSING` until Google has finished it,
    /// then `READY`; `FAILED`).
    pub video_status: Option<String>,
    /// The item in Google Photos (only ever an `https://photos.google.com/` link).
    pub product_url: Option<String>,
    /// The download link: lasts about 60 minutes, only ever an `https://` Google media host
    /// (empty when Google sent anything else). Never printed or reported.
    pub(crate) base_url: String,
}

impl std::fmt::Debug for UploadedItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadedItem")
            .field("id", &self.id)
            .field("filename", &self.filename)
            .field("mime_type", &self.mime_type)
            .field("kind", &self.kind)
            .field("created", &self.created)
            .field("video_status", &self.video_status)
            .field("base_url", &if self.base_url.is_empty() { "none" } else { "<kept>" })
            .finish_non_exhaustive()
    }
}

impl UploadedItem {
    /// What the CLI and the engine report per item (no download link: it is short-lived).
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "filename": self.filename, "mimeType": self.mime_type, "kind": self.kind.as_str(),
            "description": self.description, "creationTime": self.created, "width": self.width, "height": self.height,
            "videoStatus": self.video_status, "productUrl": self.product_url,
        })
    }

    /// A label for messages.
    pub fn display_name(&self) -> &str {
        if self.filename.is_empty() { &self.id } else { &self.filename }
    }

    /// Whether Google sent a usable download link.
    pub fn has_download(&self) -> bool {
        !self.base_url.is_empty()
    }
}

/// `s` without control characters (`keep_newlines`: but `\n`), at most `max` characters,
/// trimmed.
fn clean_text(s: &str, max: usize, keep_newlines: bool) -> String {
    let t: String = s.chars().filter(|c| !c.is_control() || (keep_newlines && *c == '\n')).take(max).collect();
    t.trim().to_string()
}

/// A MIME type as Google sends it (`image/png`), or empty when it is anything else.
fn clean_mime(s: &str) -> String {
    let s = s.trim();
    let ok = !s.is_empty()
        && s.chars().count() <= MAX_MIME_CHARS
        && s.contains('/')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '+' | '-' | '_'));
    if ok { s.to_ascii_lowercase() } else { String::new() }
}

/// A count Google sends as an int64 string (or a number).
fn count(v: Option<&Value>) -> Option<u64> {
    match v {
        Some(Value::String(s)) => s.trim().parse::<u64>().ok(),
        Some(n) => n.as_u64(),
        None => None,
    }
}

/// A link of a single https word, at most [`MAX_URL_CHARS`].
fn plain_link(u: &str) -> bool {
    u.len() <= MAX_URL_CHARS && !u.contains(|c: char| c.is_whitespace() || c.is_control())
}

/// An item from Google's JSON, or `None` when it has no usable id.
fn item_from(v: &Value) -> Option<UploadedItem> {
    let id = albums::check_id(v.get("id")?.as_str()?).ok()?;
    let text = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or_default();
    let meta = v.get("mediaMetadata").filter(|m| m.is_object());
    let field = |key: &str| meta.and_then(|m| m.get(key));
    let mime_type = clean_mime(text("mimeType"));
    let video = field("video").filter(|x| x.is_object());
    let kind = if video.is_some() {
        MediaKind::Video
    } else if field("photo").is_some_and(Value::is_object) {
        MediaKind::Photo
    } else if mime_type.starts_with("video/") {
        MediaKind::Video
    } else if mime_type.starts_with("image/") {
        MediaKind::Photo
    } else {
        MediaKind::Unknown
    };
    let video_status = video
        .and_then(|x| x.get("status"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= MAX_STATUS_CHARS && s.chars().all(|c| c.is_ascii_uppercase() || c == '_'))
        .map(str::to_string);
    let created = field("creationTime").and_then(Value::as_str).map(|t| clean_text(t, MAX_TIME_CHARS, false)).unwrap_or_default();
    let product_url = Some(text("productUrl")).filter(|u| u.starts_with("https://photos.google.com/") && plain_link(u)).map(str::to_string);
    let base_url = Some(text("baseUrl")).filter(|u| plain_link(u) && is_google_media_url(u)).map(str::to_string).unwrap_or_default();
    Some(UploadedItem {
        id,
        filename: clean_text(text("filename"), MAX_FILENAME_CHARS, false),
        mime_type,
        kind,
        description: clean_text(text("description"), MAX_DESCRIPTION_CHARS, true),
        created,
        width: count(field("width")),
        height: count(field("height")),
        video_status,
        product_url,
        base_url,
    })
}

/// A JSON object from an answer at most [`MAX_JSON_BYTES`] long; `what` names it in errors.
fn json_object(text: &str, what: &str) -> Result<Value, GPhotosError> {
    if text.len() > MAX_JSON_BYTES {
        return Err(GPhotosError::Api(format!("Google sent a {what} of {} bytes; at most {MAX_JSON_BYTES} are read", text.len())));
    }
    let v: Value = serde_json::from_str(text).map_err(|e| GPhotosError::Api(format!("Google sent an unreadable {what}: {e}")))?;
    if !v.is_object() {
        return Err(GPhotosError::Api(format!("Google sent a {what} that is not a JSON object")));
    }
    Ok(v)
}

/// One page of `mediaItems:search`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemsPage {
    pub items: Vec<UploadedItem>,
    pub next: Option<String>,
    /// Items left out for an unusable id (or past [`MAX_PER_PAGE`]).
    pub skipped: usize,
}

/// A `mediaItems:search` answer. No `mediaItems` (an empty album) is an empty page.
pub fn parse_search_page(text: &str) -> Result<ItemsPage, GPhotosError> {
    let v = json_object(text, "media item list")?;
    let raw = match v.get("mediaItems") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(a)) => a.as_slice(),
        Some(_) => return Err(GPhotosError::Api("Google sent a media item list whose `mediaItems` is not a list".into())),
    };
    let mut page = ItemsPage::default();
    for m in raw.iter().take(MAX_PER_PAGE) {
        match item_from(m) {
            Some(item) => page.items.push(item),
            None => page.skipped = page.skipped.saturating_add(1),
        }
    }
    page.skipped = page.skipped.saturating_add(raw.len().saturating_sub(MAX_PER_PAGE));
    page.next = v.get("nextPageToken").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    if page.next.as_ref().is_some_and(|t| t.chars().count() > MAX_PAGE_TOKEN_CHARS || t.chars().any(char::is_control)) {
        return Err(GPhotosError::Api("Google sent an unusable media item list page token".into()));
    }
    Ok(page)
}

/// A `mediaItems.get` answer: the item.
pub fn parse_item(text: &str) -> Result<UploadedItem, GPhotosError> {
    item_from(&json_object(text, "media item")?).ok_or_else(|| GPhotosError::Api("Google answered without a usable media item id".into()))
}

/// `mediaItems:search`'s body for album `album_id`, the page after `token`.
pub fn search_body(album_id: &str, token: Option<&str>) -> Value {
    let mut body = json!({"albumId": album_id, "pageSize": PAGE_SIZE});
    if let Some(t) = token {
        body["pageToken"] = json!(t);
    }
    body
}

/// What a failed read was about, for its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    Album,
    Item,
}

/// A readable error for a failed `mediaItems:search` or `mediaItems.get`, with the fix for the
/// usual causes.
fn read_error(status: u16, text: &str, what: Reading) -> GPhotosError {
    let err = serde_json::from_str::<Value>(truncate(text, MAX_JSON_BYTES)).ok().and_then(|v| v.get("error").cloned()).unwrap_or(Value::Null);
    let message = err.get("message").and_then(Value::as_str).unwrap_or_else(|| truncate(text.trim(), 300));
    let message = truncate(message, 300);
    let kind = truncate(err.get("status").and_then(Value::as_str).unwrap_or_default(), 60);
    let reasons: Vec<&str> =
        err.get("details").and_then(Value::as_array).into_iter().flatten().take(16).filter_map(|d| d.get("reason").and_then(Value::as_str)).collect();
    let has = |r: &str| reasons.contains(&r);
    if has("SERVICE_DISABLED") || message.contains("has not been used") || message.contains("is disabled") {
        return GPhotosError::Setup(format!(
            "the Photos Library API is not enabled in your Google Cloud project: open APIs & Services → Library, search \"Photos Library API\", press Enable, wait a few minutes and try again (Google said: {message})"
        ));
    }
    if status == 401 || kind == "UNAUTHENTICATED" || has("ACCESS_TOKEN_SCOPE_INSUFFICIENT") || message.contains("insufficient authentication scopes") {
        return GPhotosError::Consent(ALBUMS_CONSENT.into());
    }
    let label = if kind.is_empty() { status.to_string() } else { format!("{status} {kind}") };
    let own = "FilmCraft can read back only the albums it made and the items it uploaded itself";
    GPhotosError::Api(match (status, what) {
        (404, Reading::Album) => format!("Google knows no such album ({label}: {message}); it may have been deleted in Google Photos"),
        (404, Reading::Item) => format!("Google knows no such media item ({label}: {message}); {own}, and an item deleted in Google Photos is gone"),
        (400 | 403, _) => format!("Google refused ({label}: {message}); {own}"),
        _ => format!("Google answered {label}: {message}"),
    })
}

/// A readable error for a refused download.
fn download_error(status: u16, name: &str) -> GPhotosError {
    GPhotosError::Download(match status {
        401 | 403 => format!("downloading `{name}`: Google refused ({status}); download links last 60 minutes, so read the item again and retry"),
        404 | 410 => format!("downloading `{name}`: Google no longer has it ({status})"),
        _ => format!("downloading `{name}`: Google answered {status}"),
    })
}

// ---------------------------------------------------------------------------------------------
// the calls
// ---------------------------------------------------------------------------------------------

/// The outcome of one request.
enum Attempt<T> {
    Done(T),
    /// No answer, or one worth trying again (408, 429, 5xx).
    Retry(String),
    Fail(GPhotosError),
}

/// The items FilmCraft uploaded into one of its albums.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumItems {
    pub album: Album,
    pub items: Vec<UploadedItem>,
    /// Every page was read (false: stopped at [`MAX_ITEMS`] / [`MAX_PAGES`], or at a page token
    /// Google repeated).
    pub complete: bool,
    /// Items left out for an unusable id.
    pub skipped: usize,
}

impl AlbumItems {
    pub fn to_json(&self) -> Value {
        json!({"album": self.album.to_json(), "items": self.items.iter().map(UploadedItem::to_json).collect::<Vec<_>>(), "complete": self.complete, "skipped": self.skipped})
    }
}

/// One downloaded item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub id: String,
    pub path: PathBuf,
    pub bytes: u64,
    /// The item's MIME type as Google describes it.
    pub mime_type: String,
    /// The download's own `Content-Type`, when Google sent a readable one.
    pub content_type: Option<String>,
}

impl Fetched {
    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "path": self.path.to_string_lossy(), "bytes": self.bytes, "mimeType": self.mime_type, "contentType": self.content_type})
    }
}

/// What [`Library::fetch`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchReport {
    pub folder: PathBuf,
    pub fetched: Vec<Fetched>,
    /// `(id, why)` for each item that could not be read or downloaded.
    pub failed: Vec<(String, String)>,
}

impl FetchReport {
    pub fn to_json(&self) -> Value {
        json!({
            "folder": self.folder.to_string_lossy(),
            "items": self.fetched.iter().map(Fetched::to_json).collect::<Vec<_>>(),
            "failed": self.failed.iter().map(|(id, e)| json!({"id": id, "error": e})).collect::<Vec<_>>(),
        })
    }

    /// The bytes of every downloaded item.
    pub fn bytes(&self) -> u64 {
        self.fetched.iter().fold(0u64, |n, f| n.saturating_add(f.bytes))
    }
}

/// Where `photos fetch` puts items when no folder is named: a new folder under
/// `<data dir>/google-photos/fetched/`.
pub fn default_fetch_dir() -> PathBuf {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    crate::data_dir().join("fetched").join(secs.to_string())
}

/// The reads over a transport, with a bearer token asked for before every request.
pub struct Library<'a> {
    http: &'a dyn Transport,
    bearer: &'a dyn Fn() -> Result<String, GPhotosError>,
    /// The first wait before another attempt, doubled each time (at most 8 s); zero in tests.
    pub backoff: Duration,
    /// The largest download kept ([`MAX_DOWNLOAD`]; tests lower it).
    pub max_download: u64,
    /// Each download's time limit ([`DOWNLOAD_TIMEOUT`]).
    pub download_timeout: Duration,
}

impl<'a> Library<'a> {
    pub fn new(http: &'a dyn Transport, bearer: &'a dyn Fn() -> Result<String, GPhotosError>) -> Self {
        Self { http, bearer, backoff: Duration::from_secs(1), max_download: MAX_DOWNLOAD, download_timeout: DOWNLOAD_TIMEOUT }
    }

    /// Wait before attempt `n + 1`.
    fn pause(&self, n: u32) {
        let wait = self.backoff.saturating_mul(1u32 << n.min(4)).min(MAX_BACKOFF);
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
    }

    fn send(&self, method: Method, url: &str, body: Option<&Value>, what: Reading) -> Attempt<Response> {
        let token = match (self.bearer)() {
            Ok(t) => t,
            Err(e) => return Attempt::Fail(e),
        };
        let text = body.map(Value::to_string).unwrap_or_default();
        let mut headers = vec![("Authorization", format!("Bearer {token}"))];
        if body.is_some() {
            headers.push(("Content-Type", "application/json".into()));
        }
        let req = Request { method, url, headers, body: text.as_bytes() };
        match self.http.send(&req) {
            Err(e) => Attempt::Retry(format!("connection: {}", truncate(&e, 200))),
            Ok(r) if (200..300).contains(&r.status) => Attempt::Done(r),
            Ok(r) if matches!(r.status, 408 | 429 | 500..=599) => Attempt::Retry(format!("Google answered {}", r.status)),
            Ok(r) => Attempt::Fail(read_error(r.status, &r.body, what)),
        }
    }

    /// A read (it may be repeated), tried up to [`MAX_TRIES`] times.
    fn send_retrying(&self, method: Method, url: &str, body: Option<&Value>, what: Reading) -> Result<Response, GPhotosError> {
        let mut why = String::new();
        for n in 0..MAX_TRIES {
            if n > 0 {
                self.pause(n - 1);
            }
            match self.send(method, url, body, what) {
                Attempt::Done(r) => return Ok(r),
                Attempt::Retry(w) => why = w,
                Attempt::Fail(e) => return Err(e),
            }
        }
        Err(GPhotosError::Api(format!("Google Photos did not answer ({why}); gave up after {MAX_TRIES} attempts")))
    }

    /// The items FilmCraft uploaded into the album with id `album_id` (one FilmCraft made),
    /// page by page: the items (each id once, at most [`MAX_ITEMS`]), whether every page was
    /// read, and how many were left out for an unusable id.
    pub fn items_in(&self, album_id: &str) -> Result<(Vec<UploadedItem>, bool, usize), GPhotosError> {
        let album_id = albums::check_id(album_id)?;
        let mut items: Vec<UploadedItem> = Vec::new();
        let mut ids = std::collections::HashSet::new();
        let mut skipped = 0usize;
        let mut token: Option<String> = None;
        let mut seen_tokens = std::collections::HashSet::new();
        for _ in 0..MAX_PAGES {
            let body = search_body(&album_id, token.as_deref());
            let resp = self.send_retrying(Method::Post, SEARCH_URL, Some(&body), Reading::Album)?;
            let page = parse_search_page(&resp.body)?;
            skipped = skipped.saturating_add(page.skipped);
            for item in page.items {
                if items.len() >= MAX_ITEMS {
                    return Ok((items, false, skipped));
                }
                // an item Google sends twice is listed once
                if ids.insert(item.id.clone()) {
                    items.push(item);
                }
            }
            match page.next {
                None => return Ok((items, true, skipped)),
                // a token Google already sent: it is looping; stop with what there is
                Some(t) if !seen_tokens.insert(t.clone()) => return Ok((items, false, skipped)),
                Some(t) => token = Some(t),
            }
        }
        Ok((items, false, skipped))
    }

    /// The items FilmCraft uploaded into the album it made with title (or id) `title_or_id`.
    pub fn album_items(&self, title_or_id: &str) -> Result<AlbumItems, GPhotosError> {
        let mut calls = Albums::new(self.http, self.bearer);
        calls.backoff = self.backoff;
        let album = match calls.find(title_or_id)? {
            Some(a) => a,
            // past the albums a listing reads: an id is still asked for directly
            None if albums::looks_like_id(title_or_id) => Album::with_id(albums::check_id(title_or_id)?),
            None => {
                return Err(GPhotosError::Album(format!(
                    "FilmCraft has made no album `{}` (titles match exactly; `photos albums` lists them)",
                    truncate(&clean_text(title_or_id, 200, false), 80)
                )));
            }
        };
        let (items, complete, skipped) = self.items_in(&album.id)?;
        Ok(AlbumItems { album, items, complete, skipped })
    }

    /// One media item FilmCraft uploaded, by id, with a fresh download link.
    pub fn get(&self, id: &str) -> Result<UploadedItem, GPhotosError> {
        let id = albums::check_id(id).map_err(as_read_error)?;
        let resp = self.send_retrying(Method::Get, &format!("{MEDIA_ITEMS_URL}/{id}"), None, Reading::Item)?;
        let item = parse_item(&resp.body)?;
        if item.id != id {
            return Err(GPhotosError::Api(format!("Google answered for another media item than `{id}`")));
        }
        Ok(item)
    }

    /// Open `url` for download, retrying a lost connection or a busy Google before any byte.
    fn open_download(&self, url: &str, name: &str) -> Result<Streamed, GPhotosError> {
        let mut why = String::new();
        for n in 0..MAX_TRIES {
            if n > 0 {
                self.pause(n - 1);
            }
            let token = (self.bearer)()?;
            let req = Request { method: Method::Get, url, headers: vec![("Authorization", format!("Bearer {token}"))], body: &[] };
            let attempt = match self.http.get_stream(&req, self.download_timeout) {
                Err(e) => Attempt::Retry(format!("connection: {}", truncate(&e, 200))),
                Ok(r) if r.status == 200 => Attempt::Done(r),
                Ok(r) if matches!(r.status, 408 | 429 | 500..=599) => Attempt::Retry(format!("Google answered {}", r.status)),
                Ok(r) => Attempt::Fail(download_error(r.status, name)),
            };
            match attempt {
                Attempt::Done(r) => return Ok(r),
                Attempt::Retry(w) => why = w,
                Attempt::Fail(e) => return Err(e),
            }
        }
        Err(GPhotosError::Download(format!("downloading `{name}`: Google did not answer ({why}); gave up after {MAX_TRIES} attempts")))
    }

    /// Download `item` into `dir` under its file name (`name (2).ext` and on beside an existing
    /// file, which is never overwritten): a photo as Google keeps it (`=d`), a video as Google
    /// serves it (`=dv`). It streams to a `.part` file renamed into place only when complete.
    /// `progress(bytes so far)` returning `false` cancels; a failed, cancelled or oversized
    /// download leaves nothing behind.
    pub fn download(&self, item: &UploadedItem, dir: &Path, progress: &mut dyn FnMut(u64) -> bool) -> Result<Fetched, GPhotosError> {
        let name = item.display_name().to_string();
        if item.kind == MediaKind::Video {
            match item.video_status.as_deref() {
                Some("FAILED") => return Err(GPhotosError::Download(format!("`{name}`: Google Photos failed to process this video"))),
                Some("PROCESSING") => return Err(GPhotosError::Download(format!("`{name}` is still processing in Google Photos; try again later"))),
                _ => {}
            }
        }
        // the bearer token goes with the download: only ever to Google's own media hosts
        if item.base_url.is_empty() || !is_google_media_url(&item.base_url) {
            return Err(GPhotosError::Download(format!("`{name}` has no Google download link; not downloading it")));
        }
        let url = format!("{}={}", item.base_url, if item.kind == MediaKind::Video { "dv" } else { "d" });
        std::fs::create_dir_all(dir).map_err(|e| GPhotosError::Download(format!("{}: {e}", dir.display())))?;
        let file_name = safe_filename(&item.filename, item.kind);
        let dest = free_path(dir, &file_name).ok_or_else(|| GPhotosError::Download(format!("{}: no free name for `{file_name}`", dir.display())))?;
        let dest_name = dest.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| file_name.clone());
        let part = dir.join(format!(".{dest_name}.part"));
        let mut resp = self.open_download(&url, &name)?;
        if let Some(n) = resp.header("Content-Length").and_then(|v| v.parse::<u64>().ok())
            && n > self.max_download
        {
            return Err(GPhotosError::Download(format!("`{name}` is {n} bytes; at most {} are downloaded", self.max_download)));
        }
        let content_type = resp.header("Content-Type").map(|t| clean_mime(t.split(';').next().unwrap_or_default())).filter(|t| !t.is_empty());
        let written = write_part(&mut *resp.body, &part, self.max_download, &name, progress);
        // a failed, cancelled or oversized download leaves nothing behind
        let fail = |e: GPhotosError| {
            let _ = std::fs::remove_file(&part);
            e
        };
        let bytes = match written {
            Err(e) => return Err(fail(e)),
            Ok(0) => return Err(fail(GPhotosError::Download(format!("`{name}` downloaded empty")))),
            Ok(n) => n,
        };
        std::fs::rename(&part, &dest).map_err(|e| fail(GPhotosError::Download(format!("saving `{name}`: {e}"))))?;
        Ok(Fetched { id: item.id.clone(), path: dest, bytes, mime_type: item.mime_type.clone(), content_type })
    }

    /// Read each of `ids` ([`Self::get`], for a fresh link) and download it into `dir`
    /// ([`Self::download`]). Ids are checked first (URL-safe, duplicates once, at most
    /// [`MAX_ITEMS`]); an item that cannot be read or downloaded is listed in
    /// [`FetchReport::failed`] and the rest go on, but a missing permission or setup stops it.
    /// `progress(item index, items, bytes of this item, its name)` returning `false` cancels.
    pub fn fetch(&self, ids: &[String], dir: &Path, progress: &mut dyn FnMut(usize, usize, u64, &str) -> bool) -> Result<FetchReport, GPhotosError> {
        let ids = albums::check_item_ids(ids).map_err(as_read_error)?;
        let mut report = FetchReport { folder: dir.to_path_buf(), ..Default::default() };
        let total = ids.len();
        for (i, id) in ids.iter().enumerate() {
            if !progress(i, total, 0, id) {
                return Err(GPhotosError::Cancelled);
            }
            let item = match self.get(id) {
                Ok(item) => item,
                Err(e) if stops_a_fetch(&e) => return Err(e),
                Err(e) => {
                    report.failed.push((id.clone(), e.to_string()));
                    continue;
                }
            };
            let name = item.display_name().to_string();
            match self.download(&item, dir, &mut |bytes| progress(i, total, bytes, &name)) {
                Ok(f) => report.fetched.push(f),
                Err(e) if stops_a_fetch(&e) => return Err(e),
                Err(e) => report.failed.push((id.clone(), e.to_string())),
            }
        }
        Ok(report)
    }
}

/// An id check's error said as a read's, not an album's.
fn as_read_error(e: GPhotosError) -> GPhotosError {
    match e {
        GPhotosError::Album(m) => GPhotosError::Api(m),
        other => other,
    }
}

/// Errors every later item would hit too.
fn stops_a_fetch(e: &GPhotosError) -> bool {
    matches!(e, GPhotosError::Consent(_) | GPhotosError::Setup(_) | GPhotosError::Auth(_) | GPhotosError::Cancelled)
}

/// Whether anything (a file, a folder, a link) is at `p`.
fn taken(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// `dir/name`, or `dir/name (2).ext` … when that is taken; `None` when every try is.
pub fn free_path(dir: &Path, name: &str) -> Option<PathBuf> {
    let first = dir.join(name);
    if !taken(&first) {
        return Some(first);
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() && e.chars().count() <= 10 => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (2..=MAX_NAME_TRIES).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|p| !taken(p))
}

/// Stream `body` into a new file `part`, at most `max` bytes; the byte count. A `.part` left
/// by an earlier run (or anything else at that name) is removed first, never written through.
fn write_part(body: &mut dyn Read, part: &Path, max: u64, name: &str, progress: &mut dyn FnMut(u64) -> bool) -> Result<u64, GPhotosError> {
    let _ = std::fs::remove_file(part);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(part)
        .map_err(|e| GPhotosError::Download(format!("saving `{name}`: {}: {e}", part.display())))?;
    let mut buf = vec![0u8; COPY_CHUNK];
    let mut total = 0u64;
    let mut interrupts = 0u32;
    loop {
        if !progress(total) {
            return Err(GPhotosError::Cancelled);
        }
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted && interrupts < MAX_INTERRUPTS => {
                interrupts += 1;
                continue;
            }
            Err(e) => return Err(GPhotosError::Download(format!("downloading `{name}` broke off after {total} bytes: {e}"))),
        };
        interrupts = 0;
        let chunk = buf.get(..n).ok_or_else(|| GPhotosError::Download(format!("downloading `{name}`: the connection reported more than it read")))?;
        total = total.saturating_add(chunk.len() as u64);
        if total > max {
            return Err(GPhotosError::Download(format!("`{name}` is larger than {max} bytes; not keeping it")));
        }
        file.write_all(chunk).map_err(|e| GPhotosError::Download(format!("saving `{name}`: {e}")))?;
    }
    file.sync_all().map_err(|e| GPhotosError::Download(format!("saving `{name}`: {e}")))?;
    Ok(total)
}

impl GooglePhotos {
    /// Run `f` with the reads over `http`, once the sign-in is known to have the album
    /// permissions ([`GPhotosError::Consent`] naming `photos auth --albums` otherwise; nothing
    /// is sent).
    pub fn library_with<T>(&self, http: &dyn Transport, f: impl FnOnce(&Library<'_>) -> Result<T, GPhotosError>) -> Result<T, GPhotosError> {
        self.tokens.lock().unwrap_or_else(PoisonError::into_inner).check_albums()?;
        let bearer = || self.access_token();
        f(&Library::new(http, &bearer))
    }

    /// [`Self::library_with`] over the real transport (downloads get [`DOWNLOAD_TIMEOUT`] each).
    pub fn library<T>(&self, f: impl FnOnce(&Library<'_>) -> Result<T, GPhotosError>) -> Result<T, GPhotosError> {
        self.library_with(&UreqTransport::with_timeout(TIMEOUT), f)
    }
}

#[cfg(test)]
mod tests;
