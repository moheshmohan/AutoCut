//! Reading back FilmCraft's uploads against a fake Google: the search's request bodies and
//! paging, caps on hostile answers, `mediaItems.get`, streamed downloads (their cap, the `.part`
//! file, links that are not Google's), whole fetches and the consent check. Offline.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

use super::*;

/// One request as the fake saw it.
#[derive(Debug, Clone)]
struct Seen {
    method: Method,
    url: String,
    auth: Option<String>,
    body: Value,
    /// A download (`get_stream`), not a JSON call.
    stream: bool,
}

/// What a download link answers.
#[derive(Clone)]
enum Body {
    /// These bytes, with this `Content-Type`.
    Bytes(&'static str, Vec<u8>),
    /// These bytes, with a `Content-Length` header claiming the number.
    Claims(u64, Vec<u8>),
    /// Bytes without end.
    Endless,
    /// These bytes, then the connection breaks.
    Breaks(Vec<u8>),
    /// An error status.
    Status(u16),
    /// No answer at all.
    Lost,
}

/// What `mediaItems:search` answers: the call's index and the request body.
type SearchAnswer = Box<dyn Fn(usize, &Value) -> Result<Response, String> + Send + Sync>;

/// A stand-in for the Library API: an album list, the search, `mediaItems.get` and the
/// download links.
struct Fake {
    s: Mutex<State>,
}

struct State {
    albums: Vec<Value>,
    search: SearchAnswer,
    /// `mediaItems.get` answers by requested id.
    items: HashMap<String, Value>,
    /// Every `mediaItems.get` gets this instead, when set.
    every_get: Option<Response>,
    /// Answers per download URL, in order (the last one repeats).
    downloads: HashMap<String, Vec<Body>>,
    searches: usize,
    seen: Vec<Seen>,
}

/// A body that breaks once its bytes are read.
struct Breaking(Cursor<Vec<u8>>);

impl Read for Breaking {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.read(buf)? {
            0 => Err(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "connection reset by peer")),
            n => Ok(n),
        }
    }
}

const NOT_FOUND: &str = r#"{"error":{"code":404,"message":"Requested entity was not found.","status":"NOT_FOUND"}}"#;
const NO_SCOPE: &str = r#"{"error":{"code":403,"message":"Request had insufficient authentication scopes.","status":"PERMISSION_DENIED","details":[{"reason":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}}"#;

fn ok(body: &str) -> Response {
    Response { status: 200, headers: Vec::new(), body: body.into() }
}

fn status(code: u16, body: &str) -> Response {
    Response { status: code, headers: Vec::new(), body: body.into() }
}

fn album_id(n: usize) -> String {
    format!("AF1QipAlbum{n:0>45}")
}

fn album(n: usize, title: &str) -> Value {
    json!({"id": album_id(n), "title": title, "isWriteable": true})
}

fn item_id(n: usize) -> String {
    format!("AF1QipItem{n:0>40}")
}

fn base(n: usize) -> String {
    format!("https://lh3.googleusercontent.com/lr/base{n}")
}

fn photo(n: usize, filename: &str) -> Value {
    json!({
        "id": item_id(n), "filename": filename, "mimeType": "image/png", "description": format!("AutoCut backup test · item {n}"),
        "productUrl": format!("https://photos.google.com/lr/photo/{}", item_id(n)), "baseUrl": base(n),
        "mediaMetadata": {"creationTime": "2026-12-06T10:00:00Z", "width": "1280", "height": "720", "photo": {}},
    })
}

fn video(n: usize, filename: &str, status: &str) -> Value {
    json!({
        "id": item_id(n), "filename": filename, "mimeType": "video/mp4", "baseUrl": base(n),
        "mediaMetadata": {"creationTime": "2026-12-06T10:00:10Z", "width": "1920", "height": "1080", "video": {"fps": 30.0, "status": status}},
    })
}

/// The item a search or a get would give for `v`.
fn item(v: Value) -> UploadedItem {
    item_from(&v).unwrap()
}

/// Pages of `per_page` items with tokens `p1`, `p2`, …
fn paged(items: Vec<Value>, per_page: usize) -> SearchAnswer {
    Box::new(move |_: usize, body: &Value| {
        let page: usize = body.get("pageToken").and_then(Value::as_str).map(|t| t.trim_start_matches('p').parse().unwrap()).unwrap_or(0);
        let from = page * per_page;
        let chunk: Vec<Value> = items.iter().skip(from).take(per_page).cloned().collect();
        let mut v = json!({});
        if !chunk.is_empty() {
            v["mediaItems"] = json!(chunk);
        }
        if from + per_page < items.len() {
            v["nextPageToken"] = json!(format!("p{}", page + 1));
        }
        Ok(ok(&v.to_string()))
    })
}

impl Fake {
    fn new(albums: Vec<Value>, search: SearchAnswer) -> Self {
        Self { s: Mutex::new(State { albums, search, items: HashMap::new(), every_get: None, downloads: HashMap::new(), searches: 0, seen: Vec::new() }) }
    }

    /// No albums, an empty search.
    fn bare() -> Self {
        Self::new(Vec::new(), paged(Vec::new(), 1))
    }

    /// `mediaItems.get` of `v`'s own id answers `v`.
    fn item(self, v: Value) -> Self {
        let id = v["id"].as_str().unwrap().to_string();
        self.item_at(id, v)
    }

    /// `mediaItems.get` of `id` answers `v`.
    fn item_at(self, id: String, v: Value) -> Self {
        self.s.lock().unwrap().items.insert(id, v);
        self
    }

    fn download(self, url: String, answers: Vec<Body>) -> Self {
        self.s.lock().unwrap().downloads.insert(url, answers);
        self
    }

    fn seen(&self) -> Vec<Seen> {
        self.s.lock().unwrap().seen.clone()
    }

    fn streams(&self) -> Vec<Seen> {
        self.seen().into_iter().filter(|r| r.stream).collect()
    }

    fn searches(&self) -> usize {
        self.s.lock().unwrap().searches
    }
}

impl Transport for Fake {
    fn send(&self, req: &Request<'_>) -> Result<Response, String> {
        let mut s = self.s.lock().unwrap();
        let body: Value = serde_json::from_slice(req.body).unwrap_or(Value::Null);
        s.seen.push(Seen { method: req.method, url: req.url.into(), auth: req.header("Authorization").map(str::to_string), body: body.clone(), stream: false });
        if req.method == Method::Get && req.url.starts_with(albums::ALBUMS_URL) {
            let mut v = json!({});
            if !s.albums.is_empty() {
                v["albums"] = json!(s.albums);
            }
            return Ok(ok(&v.to_string()));
        }
        if req.method == Method::Post && req.url == SEARCH_URL {
            assert_eq!(req.header("Content-Type"), Some("application/json"));
            let n = s.searches;
            s.searches += 1;
            return (s.search)(n, &body);
        }
        if req.method == Method::Get
            && let Some(id) = req.url.strip_prefix(&format!("{MEDIA_ITEMS_URL}/"))
        {
            if let Some(r) = &s.every_get {
                return Ok(r.clone());
            }
            return Ok(match s.items.get(id) {
                Some(v) => ok(&v.to_string()),
                None => status(404, NOT_FOUND),
            });
        }
        panic!("unexpected {:?} {}", req.method, req.url)
    }

    fn get_stream(&self, req: &Request<'_>, timeout: Duration) -> Result<Streamed, String> {
        assert!(!timeout.is_zero());
        let mut s = self.s.lock().unwrap();
        s.seen.push(Seen { method: req.method, url: req.url.into(), auth: req.header("Authorization").map(str::to_string), body: Value::Null, stream: true });
        let queue = s.downloads.get_mut(req.url).unwrap_or_else(|| panic!("nothing to download at {}", req.url));
        let answer = if queue.len() > 1 { queue.remove(0) } else { queue[0].clone() };
        let streamed = |status: u16, headers: Vec<(String, String)>, body: Box<dyn Read>| Streamed { status, headers, body };
        Ok(match answer {
            Body::Bytes(kind, bytes) => streamed(200, vec![("Content-Type".into(), format!("{kind}; charset=binary"))], Box::new(Cursor::new(bytes))),
            Body::Claims(n, bytes) => streamed(200, vec![("Content-Length".into(), n.to_string())], Box::new(Cursor::new(bytes))),
            Body::Endless => streamed(200, Vec::new(), Box::new(std::io::repeat(7))),
            Body::Breaks(bytes) => streamed(200, Vec::new(), Box::new(Breaking(Cursor::new(bytes)))),
            Body::Status(code) => streamed(code, Vec::new(), Box::new(std::io::empty())),
            Body::Lost => return Err("connection reset".into()),
        })
    }
}

fn bearer() -> Result<String, GPhotosError> {
    Ok("ya29.test".into())
}

fn lib(g: &Fake) -> Library<'_> {
    let mut l = Library::new(g, &bearer);
    l.backoff = Duration::ZERO;
    l
}

fn temp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gphotos-library-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Every name in `dir` (hidden ones too), sorted.
fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn bytes(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}

#[test]
fn items_parse_and_keep_the_download_link_internal() {
    let page = parse_search_page(&json!({"mediaItems": [photo(1, "card.png"), video(2, "clip.mp4", "READY")], "nextPageToken": "next"}).to_string()).unwrap();
    assert_eq!((page.next.as_deref(), page.skipped), (Some("next"), 0));
    let [p, v] = page.items.as_slice() else { panic!("two items: {page:?}") };
    assert_eq!((p.kind, p.filename.as_str(), p.mime_type.as_str(), p.width, p.height), (MediaKind::Photo, "card.png", "image/png", Some(1280), Some(720)));
    assert_eq!((p.description.as_str(), p.created.as_str()), ("AutoCut backup test · item 1", "2026-12-06T10:00:00Z"));
    assert!(p.has_download() && p.video_status.is_none());
    assert_eq!(p.product_url.as_deref(), Some(format!("https://photos.google.com/lr/photo/{}", item_id(1)).as_str()));
    assert_eq!((v.kind, v.video_status.as_deref(), v.display_name()), (MediaKind::Video, Some("READY"), "clip.mp4"));
    let j = v.to_json();
    assert_eq!(
        (&j["videoStatus"], &j["creationTime"], &j["width"], &j["kind"]),
        (&json!("READY"), &json!("2026-12-06T10:00:10Z"), &json!(1920), &json!("video"))
    );
    // the link is never in a report, nor in a debug print
    let shown = format!("{} {} {page:?}", p.to_json(), j);
    assert!(!shown.contains("googleusercontent") && !shown.contains("baseUrl"), "{shown}");
    // one item, as `mediaItems.get` answers it
    assert_eq!(parse_item(&photo(1, "card.png").to_string()).unwrap(), *p);
    assert!(parse_item("{}").is_err() && parse_item("[]").is_err() && parse_item("nope").is_err());
}

#[test]
fn hostile_answers_are_errors_or_harmless() {
    assert_eq!(parse_search_page("{}").unwrap(), ItemsPage::default(), "an empty album");
    for bad in ["", "<html>502</html>", "[]", "7", r#"{"mediaItems": {}}"#, r#"{"mediaItems": "x"}"#, r#"{"mediaItems": [], "nextPageToken": "a\u0000b"}"#] {
        assert!(matches!(parse_search_page(bad), Err(GPhotosError::Api(_))), "{bad:?}");
    }
    let long_token = json!({"nextPageToken": "t".repeat(MAX_PAGE_TOKEN_CHARS + 1)}).to_string();
    assert!(parse_search_page(&long_token).is_err());
    // oversize JSON is refused before it is parsed
    let huge = json!({"mediaItems": [], "pad": "x".repeat(MAX_JSON_BYTES)}).to_string();
    let e = parse_search_page(&huge).unwrap_err().to_string();
    assert!(e.contains("at most"), "{e}");
    assert!(parse_item(&huge).is_err());
    // missing fields: an item needs only a usable id
    let page = parse_search_page(&json!({"mediaItems": [{"id": item_id(1)}, {"filename": "no id"}, {"id": "bad id/../x"}, {"id": 5}, null, "x"]}).to_string())
        .unwrap();
    assert_eq!((page.items.len(), page.skipped), (1, 5));
    let bare = &page.items[0];
    assert_eq!((bare.filename.as_str(), bare.mime_type.as_str(), bare.kind, bare.width), ("", "", MediaKind::Unknown, None));
    assert!(!bare.has_download() && bare.product_url.is_none() && bare.video_status.is_none());
    assert_eq!(bare.display_name(), item_id(1));
    // wrong types, odd values, links elsewhere
    let odd = json!({"mediaItems": [{
        "id": item_id(2), "filename": 5, "mimeType": "image/png; drop", "description": "a\u{7}b\nc",
        "baseUrl": "https://evil.example/x", "productUrl": "https://evil.example/p",
        "mediaMetadata": {"width": "lots", "height": -3, "creationTime": "2026\u{0}", "video": {"status": "<script>"}},
    }]});
    let odd_page = parse_search_page(&odd.to_string()).unwrap();
    let it = &odd_page.items[0];
    assert_eq!((it.filename.as_str(), it.mime_type.as_str(), it.description.as_str(), it.created.as_str()), ("", "", "ab\nc", "2026"));
    assert_eq!((it.width, it.height, it.kind, it.video_status.as_deref()), (None, None, MediaKind::Video, None));
    assert!(!it.has_download() && it.product_url.is_none());
    for link in [
        "http://lh3.googleusercontent.com/x",
        "https://lh3.googleusercontent.com@evil.example/x",
        "https://googleusercontent.com.evil.example/x",
        "https://lh3.googleusercontent.com/a b",
        "lh3.googleusercontent.com/x",
        "",
    ] {
        let page = parse_search_page(&json!({"mediaItems": [{"id": item_id(3), "baseUrl": link}]}).to_string()).unwrap();
        assert!(!page.items[0].has_download(), "{link}");
    }
    // a metadata block that is not an object, huge numbers
    let it = item(json!({"id": item_id(4), "mimeType": "VIDEO/MP4", "mediaMetadata": [1, 2]}));
    assert_eq!((it.kind, it.mime_type.as_str()), (MediaKind::Video, "video/mp4"));
    let it = item(json!({"id": item_id(5), "mediaMetadata": {"width": "18446744073709551615", "height": 1e300}}));
    assert_eq!((it.width, it.height), (Some(u64::MAX), None));
    // long strings are capped
    let it = item(json!({"id": item_id(6), "filename": "f".repeat(1000), "description": "d".repeat(5000), "mimeType": format!("image/{}", "x".repeat(200))}));
    assert_eq!((it.filename.chars().count(), it.description.chars().count(), it.mime_type.as_str()), (MAX_FILENAME_CHARS, MAX_DESCRIPTION_CHARS, ""));
    // a huge page keeps at most MAX_PER_PAGE items
    let many: Vec<Value> = (0..MAX_PER_PAGE + 100).map(|n| json!({"id": item_id(n)})).collect();
    let page = parse_search_page(&json!({"mediaItems": many}).to_string()).unwrap();
    assert_eq!((page.items.len(), page.skipped), (MAX_PER_PAGE, 100));
    // truncations of a real answer never panic
    let full = json!({"mediaItems": [photo(1, "card.png"), video(2, "clip.mp4", "PROCESSING")], "nextPageToken": "next"}).to_string();
    for n in 0..full.len() {
        let _ = parse_search_page(full.get(..n).unwrap_or_default());
        let _ = parse_item(full.get(..n).unwrap_or_default());
    }
}

#[test]
fn search_pages_through_the_album_with_the_bearer() {
    let items: Vec<Value> = (0..5).map(|n| photo(n, &format!("card{n}.png"))).collect();
    let g = Fake::new(vec![album(1, "Other"), album(2, "AutoCut backup test")], paged(items, 2));
    let listed = lib(&g).album_items("  AutoCut   backup test ").unwrap();
    assert_eq!(listed.album.id, album_id(2));
    assert!(listed.complete && listed.skipped == 0);
    assert_eq!(listed.items.iter().map(|i| i.filename.as_str()).collect::<Vec<_>>(), ["card0.png", "card1.png", "card2.png", "card3.png", "card4.png"]);
    let seen = g.seen();
    assert!(seen.iter().all(|r| r.auth.as_deref() == Some("Bearer ya29.test")), "{seen:?}");
    let searches: Vec<&Seen> = seen.iter().filter(|r| r.url == SEARCH_URL).collect();
    assert_eq!(searches.len(), 3, "pages of 2");
    assert!(searches.iter().all(|r| r.method == Method::Post));
    assert_eq!(searches[0].body, json!({"albumId": album_id(2), "pageSize": 100}));
    assert_eq!(searches[1].body, json!({"albumId": album_id(2), "pageSize": 100, "pageToken": "p1"}));
    let j = listed.to_json();
    assert_eq!((&j["album"]["title"], &j["items"][4]["filename"], &j["complete"]), (&json!("AutoCut backup test"), &json!("card4.png"), &json!(true)));
    assert!(!j.to_string().contains("googleusercontent"), "{j}");

    // an empty album
    let g = Fake::new(vec![album(1, "Empty")], paged(Vec::new(), 2));
    let listed = lib(&g).album_items("Empty").unwrap();
    assert!(listed.items.is_empty() && listed.complete);
    // an id the listing does not show is asked for directly
    let g = Fake::new(vec![album(1, "Other")], paged(vec![photo(1, "card.png")], 2));
    let listed = lib(&g).album_items(&album_id(77)).unwrap();
    assert_eq!((listed.album.id.as_str(), listed.items.len()), (album_id(77).as_str(), 1));
    assert_eq!(g.seen().iter().find(|r| r.url == SEARCH_URL).unwrap().body["albumId"], json!(album_id(77)));
    // a title FilmCraft never made: said, and nothing searched
    let g = Fake::new(vec![album(1, "Other")], paged(Vec::new(), 2));
    let e = lib(&g).album_items("AutoCut backup test").unwrap_err().to_string();
    assert!(e.contains("no album `AutoCut backup test`") && e.contains("photos albums"), "{e}");
    assert_eq!(g.searches(), 0);
}

#[test]
fn a_looping_or_endless_listing_ends() {
    // Google repeating a page token (and its items): stop, items once, incomplete
    let g = Fake::new(Vec::new(), Box::new(|_: usize, _: &Value| Ok(ok(&json!({"mediaItems": [photo(1, "card.png")], "nextPageToken": "same"}).to_string()))));
    let (items, complete, _) = lib(&g).items_in(&album_id(1)).unwrap();
    assert_eq!((items.len(), complete, g.searches()), (1, false, 2));
    // short pages without end stop at MAX_PAGES
    let g = Fake::new(
        Vec::new(),
        Box::new(|n: usize, _: &Value| Ok(ok(&json!({"mediaItems": [{"id": item_id(n)}], "nextPageToken": format!("t{n}")}).to_string()))),
    );
    let (items, complete, _) = lib(&g).items_in(&album_id(1)).unwrap();
    assert_eq!((items.len(), complete, g.searches()), (MAX_PAGES, false, MAX_PAGES));
    // full pages without end stop at MAX_ITEMS
    let g = Fake::new(
        Vec::new(),
        Box::new(|n: usize, _: &Value| {
            let page: Vec<Value> = (0..MAX_PER_PAGE).map(|i| json!({"id": item_id(n * MAX_PER_PAGE + i)})).collect();
            Ok(ok(&json!({"mediaItems": page, "nextPageToken": format!("t{n}")}).to_string()))
        }),
    );
    let (items, complete, _) = lib(&g).items_in(&album_id(1)).unwrap();
    assert_eq!((items.len(), complete, g.searches()), (MAX_ITEMS, false, MAX_ITEMS / MAX_PER_PAGE + 1));
    // a page Google cannot be read is an error, not a short list
    let g = Fake::new(Vec::new(), Box::new(|n: usize, _: &Value| if n == 0 { Ok(ok(r#"{"mediaItems":[],"nextPageToken":"p1"}"#)) } else { Ok(ok("<html>")) }));
    assert!(lib(&g).items_in(&album_id(1)).is_err());
    // a bad album id is refused before anything is sent
    let g = Fake::bare();
    for bad in ["", "a b", "../albums", "a?x=1"] {
        assert!(lib(&g).items_in(bad).is_err(), "{bad:?}");
    }
    assert!(g.seen().is_empty());
}

#[test]
fn searching_retries_blips_and_maps_errors() {
    let g = Fake::new(
        Vec::new(),
        Box::new(|n: usize, _: &Value| match n {
            0 => Err("connection reset".into()),
            1 => Ok(status(503, "busy")),
            _ => Ok(ok(&json!({"mediaItems": [photo(1, "card.png")]}).to_string())),
        }),
    );
    assert_eq!(lib(&g).items_in(&album_id(1)).unwrap().0.len(), 1);
    assert_eq!(g.searches(), 3);
    // a dead connection gives up after MAX_TRIES
    let g = Fake::new(Vec::new(), Box::new(|_: usize, _: &Value| Err("connection refused".into())));
    let e = lib(&g).items_in(&album_id(1)).unwrap_err().to_string();
    assert!(e.contains("did not answer") && e.contains("connection refused"), "{e}");
    assert_eq!(g.searches() as u32, MAX_TRIES);
    // a sign-in without the read scope: the consent error, at once
    let g = Fake::new(Vec::new(), Box::new(|_: usize, _: &Value| Ok(status(403, NO_SCOPE))));
    let e = lib(&g).items_in(&album_id(1)).unwrap_err();
    assert!(matches!(&e, GPhotosError::Consent(m) if m.as_str() == ALBUMS_CONSENT), "{e}");
    assert_eq!(g.searches(), 1);
    // the API switched off, a deleted album, another refusal: each says so
    let disabled = r#"{"error":{"code":403,"message":"Photos Library API has not been used in project 1 before or it is disabled.","status":"PERMISSION_DENIED","details":[{"reason":"SERVICE_DISABLED"}]}}"#;
    assert!(matches!(read_error(403, disabled, Reading::Album), GPhotosError::Setup(m) if m.contains("Photos Library API")));
    assert!(read_error(404, NOT_FOUND, Reading::Album).to_string().contains("no such album"));
    let denied = r#"{"error":{"code":403,"message":"The caller does not have permission","status":"PERMISSION_DENIED"}}"#;
    let e = read_error(403, denied, Reading::Item).to_string();
    assert!(e.contains("does not have permission") && e.contains("uploaded itself"), "{e}");
    // not JSON, huge: cut short, no panic
    let e = read_error(418, &"x".repeat(100_000), Reading::Item).to_string();
    assert!(e.contains("418") && e.len() < 1000, "{}", e.len());
}

#[test]
fn get_reads_one_item_and_says_what_is_missing() {
    let g = Fake::bare().item(video(3, "clip.mp4", "READY")).item_at(item_id(5), photo(6, "other.png"));
    let it = lib(&g).get(&item_id(3)).unwrap();
    assert_eq!((it.filename.as_str(), it.kind, it.has_download()), ("clip.mp4", MediaKind::Video, true));
    let seen = g.seen();
    assert_eq!((seen[0].method, seen[0].url.as_str()), (Method::Get, format!("{MEDIA_ITEMS_URL}/{}", item_id(3)).as_str()));
    assert_eq!(seen[0].auth.as_deref(), Some("Bearer ya29.test"));
    let e = lib(&g).get(&item_id(4)).unwrap_err().to_string();
    assert!(e.contains("no such media item") && e.contains("uploaded itself"), "{e}");
    // Google answering for another item than asked
    let e = lib(&g).get(&item_id(5)).unwrap_err().to_string();
    assert!(e.contains("another media item"), "{e}");
    // ids that would leave the path: refused before anything is sent
    let before = g.seen().len();
    for bad in ["", " ", "a b", "../x", "a?b=1", "a/b", "é", &"a".repeat(600)] {
        assert!(lib(&g).get(bad).is_err(), "{bad:?}");
    }
    assert_eq!(g.seen().len(), before);
}

#[test]
fn downloads_stream_to_a_part_file_then_rename() {
    let dir = temp("download");
    let png = bytes(1000);
    let mp4 = bytes(600_000);
    let g = Fake::bare()
        .download(format!("{}=d", base(1)), vec![Body::Bytes("image/png", png.clone())])
        .download(format!("{}=dv", base(2)), vec![Body::Bytes("video/mp4", mp4.clone())]);
    let (p, v) = (item(photo(1, "card.png")), item(video(2, "clip.mp4", "READY")));
    let mut calls = 0;
    let f = lib(&g)
        .download(&p, &dir, &mut |_| {
            calls += 1;
            true
        })
        .unwrap();
    assert!(calls >= 2, "{calls}");
    assert_eq!((f.path.clone(), f.bytes), (dir.join("card.png"), 1000));
    assert_eq!(std::fs::read(&f.path).unwrap(), png);
    assert_eq!(
        f.to_json(),
        json!({"id": item_id(1), "path": dir.join("card.png").to_string_lossy(), "bytes": 1000, "mimeType": "image/png", "contentType": "image/png"})
    );
    let mut last = 0;
    let fv = lib(&g)
        .download(&v, &dir, &mut |b| {
            assert!(b >= last, "bytes only grow");
            last = b;
            true
        })
        .unwrap();
    assert_eq!((fv.bytes, fv.content_type.as_deref()), (600_000, Some("video/mp4")));
    assert_eq!(std::fs::read(&fv.path).unwrap(), mp4);
    // the same item again: beside the first, never over it
    let again = lib(&g).download(&p, &dir, &mut |_| true).unwrap();
    assert_eq!(again.path, dir.join("card (2).png"));
    assert_eq!(files(&dir), ["card (2).png", "card.png", "clip.mp4"], "no .part left");
    let streams = g.streams();
    assert_eq!(streams.iter().map(|r| r.url.clone()).collect::<Vec<_>>(), [format!("{}=d", base(1)), format!("{}=dv", base(2)), format!("{}=d", base(1))]);
    assert!(streams.iter().all(|r| r.method == Method::Get && r.auth.as_deref() == Some("Bearer ya29.test")));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_link_that_is_not_googles_is_never_asked() {
    let dir = temp("not-google");
    let g = Fake::bare();
    let mut planted = item(photo(1, "card.png"));
    planted.base_url = "https://evil.example/steal".into();
    let mut plain = item(photo(2, "card.png"));
    plain.base_url = "http://lh3.googleusercontent.com/x".into();
    for (it, want) in [
        (planted, "no Google download link"),
        (plain, "no Google download link"),
        (item(json!({"id": item_id(3), "filename": "x.png", "baseUrl": "https://evil.example/x"})), "no Google download link"),
        (item(json!({"id": item_id(4), "filename": "y.png"})), "no Google download link"),
        (item(video(5, "clip.mp4", "PROCESSING")), "still processing"),
        (item(video(6, "clip.mp4", "FAILED")), "failed to process"),
    ] {
        let e = lib(&g).download(&it, &dir, &mut |_| true).unwrap_err().to_string();
        assert!(e.contains(want), "{it:?}: {e}");
    }
    assert!(g.seen().is_empty(), "nothing was asked: {:?}", g.seen());
    assert!(files(&dir).is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_download_cap_holds_and_leaves_nothing() {
    let dir = temp("cap");
    let url = format!("{}=dv", base(2));
    let v = item(video(2, "clip.mp4", "READY"));
    // a body without end: stopped at the cap
    let g = Fake::bare().download(url.clone(), vec![Body::Endless]);
    let mut l = lib(&g);
    l.max_download = 1000;
    let e = l.download(&v, &dir, &mut |_| true).unwrap_err().to_string();
    assert!(e.contains("larger than 1000"), "{e}");
    assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    // a length over the cap: refused before a byte is kept
    let g = Fake::bare().download(url.clone(), vec![Body::Claims(5000, bytes(10))]);
    let mut l = lib(&g);
    l.max_download = 1000;
    let e = l.download(&v, &dir, &mut |_| true).unwrap_err().to_string();
    assert!(e.contains("5000 bytes"), "{e}");
    assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    // exactly the cap is kept
    let g = Fake::bare().download(url, vec![Body::Bytes("video/mp4", bytes(1000))]);
    let mut l = lib(&g);
    l.max_download = 1000;
    assert_eq!(l.download(&v, &dir, &mut |_| true).unwrap().bytes, 1000);
    assert_eq!(files(&dir), ["clip.mp4"]);
    assert_eq!(Library::new(&g, &bearer).max_download, MAX_DOWNLOAD);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_broken_or_cancelled_download_leaves_nothing_behind() {
    let dir = temp("broken");
    let url = format!("{}=dv", base(2));
    let v = item(video(2, "clip.mp4", "READY"));
    // the connection breaks part-way
    let g = Fake::bare().download(url.clone(), vec![Body::Breaks(bytes(300_000))]);
    let e = lib(&g).download(&v, &dir, &mut |_| true).unwrap_err().to_string();
    assert!(e.contains("broke off after") && e.contains("connection reset"), "{e}");
    assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    // cancelled once bytes arrive
    let g = Fake::bare().download(url.clone(), vec![Body::Bytes("video/mp4", bytes(600_000))]);
    let e = lib(&g).download(&v, &dir, &mut |b| b == 0).unwrap_err();
    assert!(matches!(e, GPhotosError::Cancelled), "{e}");
    assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    // nothing at all
    let g = Fake::bare().download(url.clone(), vec![Body::Bytes("video/mp4", Vec::new())]);
    assert!(lib(&g).download(&v, &dir, &mut |_| true).unwrap_err().to_string().contains("downloaded empty"));
    assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    // a refused link: said, nothing written
    let g = Fake::bare().download(url.clone(), vec![Body::Status(403)]);
    let e = lib(&g).download(&v, &dir, &mut |_| true).unwrap_err().to_string();
    assert!(e.contains("403") && e.contains("60 minutes"), "{e}");
    assert_eq!(g.streams().len(), 1, "a refusal is not retried");
    // lost connections and a busy Google are retried before any byte; then given up
    let g = Fake::bare().download(url.clone(), vec![Body::Lost, Body::Status(503), Body::Bytes("video/mp4", bytes(10))]);
    assert_eq!(lib(&g).download(&v, &dir, &mut |_| true).unwrap().bytes, 10);
    assert_eq!(g.streams().len(), 3);
    std::fs::remove_file(dir.join("clip.mp4")).unwrap();
    let g = Fake::bare().download(url.clone(), vec![Body::Lost]);
    let e = lib(&g).download(&v, &dir, &mut |_| true).unwrap_err().to_string();
    assert!(e.contains("did not answer"), "{e}");
    assert_eq!(g.streams().len() as u32, MAX_TRIES);
    assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    // a `.part` an earlier run left is replaced, never kept as the file
    std::fs::write(dir.join(".clip.mp4.part"), b"stale").unwrap();
    let g = Fake::bare().download(url.clone(), vec![Body::Bytes("video/mp4", bytes(10))]);
    let f = lib(&g).download(&v, &dir, &mut |_| true).unwrap();
    assert_eq!(std::fs::read(&f.path).unwrap(), bytes(10));
    assert_eq!(files(&dir), ["clip.mp4"]);
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn a_planted_link_at_the_part_name_is_never_written_through() {
    let dir = temp("planted");
    let outside = temp("planted-outside").join("victim.txt");
    std::fs::write(&outside, b"keep me").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join(".clip.mp4.part")).unwrap();
    let v = item(video(2, "clip.mp4", "READY"));
    let g = Fake::bare().download(format!("{}=dv", base(2)), vec![Body::Bytes("video/mp4", bytes(10))]);
    let f = lib(&g).download(&v, &dir, &mut |_| true).unwrap();
    assert_eq!(std::fs::read(&f.path).unwrap(), bytes(10));
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep me");
    assert_eq!(files(&dir), ["clip.mp4"]);
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(outside.parent().unwrap()).ok();
}

#[test]
fn free_names_and_the_default_folder() {
    let dir = temp("names");
    assert_eq!(free_path(&dir, "a.png"), Some(dir.join("a.png")));
    std::fs::write(dir.join("a.png"), b"1").unwrap();
    std::fs::write(dir.join("a (2).png"), b"2").unwrap();
    assert_eq!(free_path(&dir, "a.png"), Some(dir.join("a (3).png")));
    std::fs::write(dir.join("notes"), b"1").unwrap();
    assert_eq!(free_path(&dir, "notes"), Some(dir.join("notes (2)")));
    std::fs::create_dir(dir.join("clip.mp4")).unwrap();
    assert_eq!(free_path(&dir, "clip.mp4"), Some(dir.join("clip (2).mp4")), "a folder is in the way too");
    let d = default_fetch_dir();
    assert!(d.parent().is_some_and(|p| p.ends_with("google-photos/fetched")), "{d:?}");
    assert!(d.file_name().unwrap().to_string_lossy().chars().all(|c| c.is_ascii_digit()), "{d:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn fetch_reads_each_item_then_downloads_it() {
    let dir = temp("fetch");
    let g = Fake::bare()
        .item(photo(1, "card.png"))
        .item(video(2, "clip.mp4", "READY"))
        .item(video(3, "late.mp4", "PROCESSING"))
        .download(format!("{}=d", base(1)), vec![Body::Bytes("image/png", bytes(100))])
        .download(format!("{}=dv", base(2)), vec![Body::Bytes("video/mp4", bytes(300_000))]);
    let ids = vec![item_id(1), item_id(9), format!(" {} ", item_id(2)), item_id(3), item_id(1)];
    let mut steps = Vec::new();
    let r = lib(&g)
        .fetch(&ids, &dir, &mut |i, n, b, name| {
            steps.push((i, n, b, name.to_string()));
            true
        })
        .unwrap();
    assert_eq!(r.fetched.iter().map(|f| f.id.clone()).collect::<Vec<_>>(), [item_id(1), item_id(2)]);
    assert_eq!(r.failed.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(), [item_id(9), item_id(3)]);
    assert!(r.failed[0].1.contains("no such media item") && r.failed[1].1.contains("still processing"), "{:?}", r.failed);
    assert_eq!(r.bytes(), 300_100);
    assert!(steps.iter().all(|(_, n, _, _)| *n == 4), "duplicates once: {steps:?}");
    assert!(steps.iter().any(|(i, _, b, name)| *i == 2 && *b > 0 && name == "clip.mp4"), "{steps:?}");
    let j = r.to_json();
    assert_eq!(j["folder"], json!(dir.to_string_lossy()));
    assert_eq!(
        j["items"][1],
        json!({"id": item_id(2), "path": dir.join("clip.mp4").to_string_lossy(), "bytes": 300_000, "mimeType": "video/mp4", "contentType": "video/mp4"})
    );
    assert_eq!(j["failed"][0]["id"], json!(item_id(9)));
    assert_eq!(files(&dir), ["card.png", "clip.mp4"]);
    // ids are checked before anything is sent; a cancel before the first item sends nothing
    let g = Fake::bare();
    for bad in [vec![], vec!["a b".to_string()], vec![item_id(1), "../x".to_string()]] {
        assert!(lib(&g).fetch(&bad, &dir, &mut |_, _, _, _| true).is_err(), "{bad:?}");
    }
    assert!(matches!(lib(&g).fetch(&[item_id(1)], &dir, &mut |_, _, _, _| false), Err(GPhotosError::Cancelled)));
    assert!(g.seen().is_empty());
    // a missing permission stops the whole fetch at once
    let g = Fake::bare();
    g.s.lock().unwrap().every_get = Some(status(403, NO_SCOPE));
    let e = lib(&g).fetch(&[item_id(1), item_id(2)], &dir, &mut |_, _, _, _| true).unwrap_err();
    assert!(matches!(e, GPhotosError::Consent(_)), "{e}");
    assert_eq!(g.seen().len(), 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn reading_back_needs_the_album_consent() {
    let signed_in = |scope: String| GooglePhotos {
        secret: crate::auth::ClientSecret { client_id: "id".into(), client_secret: "s".into() },
        tokens: Arc::new(Mutex::new(crate::auth::Tokens { access_token: "ya29".into(), refresh_token: Some("r".into()), expires_at: u64::MAX, scope })),
        vault: Arc::new(filmcraft_oauth::TokenVault::file_only(Path::new("/nonexistent/filmcraft-gphotos-test"))),
        agent: crate::api::http_agent(),
    };
    let g = Fake::new(vec![album(1, "AutoCut backup test")], paged(vec![photo(1, "card.png")], 5));
    // uploads alone: the album consent, and nothing goes out
    let uploads = signed_in(format!("{} {}", crate::auth::SCOPE, crate::auth::UPLOAD_SCOPE));
    let e = uploads.library_with(&g, |l| l.album_items("AutoCut backup test")).unwrap_err();
    assert!(matches!(&e, GPhotosError::Consent(m) if m.as_str() == ALBUMS_CONSENT), "{e}");
    assert!(e.to_string().contains("photos auth --albums"));
    assert!(g.seen().is_empty());
    // with `--albums`: the album's items, with the sign-in's token
    let albums = signed_in(format!("{} {} {}", crate::auth::SCOPE, crate::auth::UPLOAD_SCOPE, crate::auth::ALBUM_SCOPE));
    let listed = albums.library_with(&g, |l| l.album_items("AutoCut backup test")).unwrap();
    assert_eq!(listed.items.len(), 1);
    assert!(g.seen().iter().all(|r| r.auth.as_deref() == Some("Bearer ya29")));
}
