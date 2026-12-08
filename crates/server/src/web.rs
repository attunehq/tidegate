//! The guide's old addresses, the way to the community, and the web app's files: the app's build is read
//! from `CLIENT_DIR` once, at start, and served from memory with its cache, content-security, and
//! framing headers, and any other GET or HEAD at an address no route claims is the app's
//! `index.html`, for its own routing.
//!
//! Files under `assets/` are named by their content, so they are cached for good; every other
//! file, and the page, is checked on each load. No other site may frame the page, so none can lay
//! its consent page under a click it baits.
//!
//! The build holds compressed copies beside its larger files (`<file>.br` and `<file>.gz`, which
//! `vite.config.ts` writes), and a file is sent as one of them where the browser accepts it. The
//! copies are never served at their own addresses.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use axum::body::Bytes;
use axum::http::header::{
    ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE, LOCATION, VARY, X_FRAME_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use snafu::{ResultExt, Snafu};
use tidegate_domain::paths::{
    COMMUNITY, GUIDE, ServerPath, app_file, is_server_path, moved_guide_page, percent_decode,
};
use url::Url;

use crate::AppState;
use crate::http::error::not_found;

/// `content-security-policy`, which `http` names no constant for.
const CONTENT_SECURITY_POLICY: HeaderName = HeaderName::from_static("content-security-policy");

/// The cache policy of a file named by its content, under `assets/`.
const CACHED_FOR_GOOD: &str = "public, max-age=31536000, immutable";

/// The web app's build, read whole at start.
#[derive(Clone, Debug)]
pub struct WebApp {
    /// Its `index.html`, the page for every address of the app's.
    page: File,
    /// Every other file, by its `/`-separated path in the build, as [`app_file`] names it.
    files: HashMap<String, File>,
}

/// One file of the build, with whatever compressed copies the build holds of it.
#[derive(Clone)]
struct File {
    /// Its media type, by its name.
    content_type: &'static str,
    /// Its bytes.
    raw: Bytes,
    /// Its bytes compressed with Brotli, from `<file>.br`.
    brotli: Option<Bytes>,
    /// Its bytes compressed with gzip, from `<file>.gz`.
    gzip: Option<Bytes>,
}

/// Why the web app's build couldn't be read at start.
#[derive(Debug, Snafu)]
pub enum WebError {
    /// The build's `index.html` couldn't be read.
    #[snafu(display("could not read the web app's {}", path.display()))]
    ReadIndex {
        /// The file.
        path: PathBuf,
        /// The failure.
        source: std::io::Error,
    },
    /// A file or directory of the build couldn't be read.
    #[snafu(display("could not read the web app's {}", path.display()))]
    ReadBuild {
        /// The file or directory.
        path: PathBuf,
        /// The failure.
        source: std::io::Error,
    },
}

impl WebApp {
    /// The build in `client_dir`, read into memory.
    pub fn load(client_dir: &Path) -> Result<Self, WebError> {
        let index = client_dir.join("index.html");
        let page = std::fs::read(&index).context(ReadIndexSnafu { path: index })?;
        let mut found = HashMap::new();
        read_build(client_dir, "", &mut found)?;
        let copies = |name: &str| {
            (
                found.get(&format!("{name}.br")).cloned(),
                found.get(&format!("{name}.gz")).cloned(),
            )
        };
        // `<file>.br` and `<file>.gz` beside `<file>` are its copies, not files of their own.
        let is_copy = |name: &str| {
            [".br", ".gz"].iter().any(|extension| {
                name.strip_suffix(extension)
                    .is_some_and(|stem| found.contains_key(stem))
            })
        };
        let files = found
            .iter()
            .filter(|(name, _)| *name != "index.html" && !is_copy(name))
            .map(|(name, raw)| {
                let (brotli, gzip) = copies(name);
                let file = File {
                    content_type: content_type(name),
                    raw: raw.clone(),
                    brotli,
                    gzip,
                };
                (name.clone(), file)
            })
            .collect();
        let (brotli, gzip) = copies("index.html");
        let page = File {
            content_type: "text/html; charset=utf-8",
            raw: page.into(),
            brotli,
            gzip,
        };
        Ok(Self { page, files })
    }

    /// The app's page, for any of its own addresses.
    fn page(&self, request: &HeaderMap) -> Response {
        (
            [
                (CACHE_CONTROL, HeaderValue::from_static("no-cache")),
                (
                    CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static("frame-ancestors 'none'"),
                ),
                (X_FRAME_OPTIONS, HeaderValue::from_static("DENY")),
            ],
            self.page.respond(request),
        )
            .into_response()
    }
}

/// Every regular file under `dir`, read into `into` by its `/`-separated path after `prefix`.
/// A name that isn't UTF-8 is left out: no address could name it.
fn read_build(dir: &Path, prefix: &str, into: &mut HashMap<String, Bytes>) -> Result<(), WebError> {
    for entry in std::fs::read_dir(dir).context(ReadBuildSnafu { path: dir })? {
        let entry = entry.context(ReadBuildSnafu { path: dir })?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let name = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        let metadata = std::fs::metadata(&path).context(ReadBuildSnafu { path: &path })?;
        if metadata.is_dir() {
            read_build(&path, &name, into)?;
        } else if metadata.is_file() {
            let bytes = std::fs::read(&path).context(ReadBuildSnafu { path: &path })?;
            into.insert(name, bytes.into());
        }
    }
    Ok(())
}

impl File {
    /// The file, as its Brotli copy where the request accepts `br`, else as its gzip copy where it
    /// accepts `gzip`, else as it is. A file with copies says that its answer varies by
    /// `Accept-Encoding`, so a cache keeps each apart.
    fn respond(&self, request: &HeaderMap) -> Response {
        let chosen = [("br", &self.brotli), ("gzip", &self.gzip)]
            .into_iter()
            .find_map(|(coding, copy)| {
                copy.as_ref()
                    .filter(|_| accepts(request, coding))
                    .map(|bytes| (coding, bytes.clone()))
            });
        let (coding, body) = chosen.map_or((None, self.raw.clone()), |(coding, bytes)| {
            (Some(coding), bytes)
        });
        let mut response = (
            [(CONTENT_TYPE, HeaderValue::from_static(self.content_type))],
            body,
        )
            .into_response();
        let headers = response.headers_mut();
        if self.brotli.is_some() || self.gzip.is_some() {
            headers.insert(VARY, HeaderValue::from_static("accept-encoding"));
        }
        if let Some(coding) = coding {
            headers.insert(CONTENT_ENCODING, HeaderValue::from_static(coding));
        }
        response
    }
}

impl fmt::Debug for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("File")
            .field("content_type", &self.content_type)
            .field("raw", &self.raw.len())
            .field("brotli", &self.brotli.as_ref().map(Bytes::len))
            .field("gzip", &self.gzip.as_ref().map(Bytes::len))
            .finish()
    }
}

/// Whether the request's `Accept-Encoding` takes `coding`: named with a weight above 0, or, not
/// named, covered by `*` with a weight above 0 (RFC 9110, section 12.5.3). No header takes none.
fn accepts(request: &HeaderMap, coding: &str) -> bool {
    let mut named = None;
    let mut wildcard = None;
    let items = request
        .get_all(ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','));
    for item in items {
        let (name, parameters) = item.split_once(';').unwrap_or((item, ""));
        let weighted = parameters.split(';').all(|parameter| {
            let parameter = parameter.trim();
            match parameter.split_once('=') {
                Some((key, weight)) if key.trim().eq_ignore_ascii_case("q") => weight
                    .trim()
                    .parse::<f32>()
                    .is_ok_and(|weight| weight > 0.0),
                Some(_) | None => true,
            }
        });
        let name = name.trim();
        if name.eq_ignore_ascii_case(coding) {
            named = Some(weighted);
        } else if name == "*" {
            wildcard = Some(weighted);
        }
    }
    named.or(wildcard).unwrap_or(false)
}

/// `GET /guide`: the guide moved to Attune's site, so its old address answers 301 there.
pub async fn guide() -> Response {
    moved_to(GUIDE)
}

/// `GET /guide/{page}` and `GET /guide/{page}.md`: 301 to the same page on Attune's site, as
/// [`moved_guide_page`] finds it, or 404 `NotFound` for a name no page could have. The name is
/// read from the path as sent, so an escaped one (`%41`) is no page's.
pub async fn guide_page(uri: Uri) -> Response {
    uri.path()
        .strip_prefix("/guide/")
        .and_then(moved_guide_page)
        .map_or_else(not_found, |to| moved_to(&to))
}

/// `GET /community`: 302 to Tidegate's community, [`COMMUNITY`]. Found, not moved, so that no
/// browser or crawler remembers where it went and the community can move.
pub async fn community() -> Response {
    (
        StatusCode::FOUND,
        [(LOCATION, HeaderValue::from_static(COMMUNITY))],
    )
        .into_response()
}

/// 301 to `to`, an absolute URL. Browsers and crawlers both follow and remember a 301, and the
/// old addresses are only ever fetched with GET or HEAD.
fn moved_to(to: &str) -> Response {
    match HeaderValue::from_str(to) {
        Ok(location) => (StatusCode::MOVED_PERMANENTLY, [(LOCATION, location)]).into_response(),
        // Every address here is ASCII built from a checked name, so it is always a header value.
        Err(_) => not_found(),
    }
}

/// Any path no route answers: for GET and HEAD, the web app's file or its `index.html` when it
/// is served and none of `paths`, the server's claims, claims the path; otherwise 404
/// `NotFound`.
pub fn fallback(
    state: &AppState,
    paths: &[ServerPath],
    method: &Method,
    uri: &Uri,
    request: &HeaderMap,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return not_found();
    }
    let Some(web) = state.web.as_deref() else {
        return not_found();
    };
    // The path as a browser would resolve it: dot segments (even encoded ones) resolved, and
    // backslashes read as slashes. A path that can't be percent-decoded is no address of the
    // app's.
    let Some(path) = normalized(uri.path()) else {
        return not_found();
    };
    if is_server_path(paths, &path) || percent_decode(&path).is_none() {
        return not_found();
    }
    let assets = path.starts_with("/assets/");
    if let Some(file) = app_file(&path).and_then(|name| web.files.get(&name)) {
        let cache = if assets { CACHED_FOR_GOOD } else { "no-cache" };
        return (
            [(CACHE_CONTROL, HeaderValue::from_static(cache))],
            file.respond(request),
        )
            .into_response();
    }
    // A missing asset is missing, not a page: a stale build's script must not load HTML.
    if assets {
        return not_found();
    }
    web.page(request)
}

/// `path` as the WHATWG URL standard resolves it against the server's origin, as a browser
/// does, so a path names here the file it names in the address bar.
fn normalized(path: &str) -> Option<String> {
    Url::parse(&format!("http://server{path}"))
        .ok()
        .map(|url| url.path().to_owned())
}

/// The media type of a file, by its extension: the types a Vite build holds, else bytes.
fn content_type(path: &str) -> &'static str {
    let extension = path
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map_or_else(String::new, |(_, extension)| extension.to_ascii_lowercase());
    match extension.as_str() {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}
