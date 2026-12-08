//! Which paths are the server's own, so the web app's fallback never answers them, which
//! file of the web app's build a path names, and where the guide's old addresses went.
//! `vite.config.ts` keeps the server's own list, for `pnpm dev`'s proxy; keep the two the same.

/// The user guide, on Attune's site: its first page, which lists the others. `src/guide.ts`
/// names the same address for the web app.
pub const GUIDE: &str = "https://attune.inc/tidegate/docs";

/// Where Tidegate's community is: its repository's Discussions on GitHub, for questions, beside
/// the same repository's issues, for bugs. The server's `/community` answers with a redirect
/// here, so everything else (the app's Support menu, the guide, the MCP server's instructions)
/// links to that address and the community can move without a release of any of them.
pub const COMMUNITY: &str = "https://github.com/attunehq/tidegate/discussions";

/// Addresses the server keeps for itself: one path, or every path under a prefix. The server's
/// routes each claim the addresses they answer, and it claims a few namespaces beyond them, so
/// an unknown address in one is a 404 rather than the web app's page; the web app's fallback
/// answers no path any of them claims. Server routes and web app pages never share an address:
/// sessions live in the browser's storage, not a cookie, so a page reloaded at an address a route
/// also answered would get the route's `401`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerPath {
    /// This path alone, such as `/mcp`.
    Exact(String),
    /// Every path that starts with this, which ends in `/`, such as `/auth/`.
    Prefix(String),
}

impl ServerPath {
    /// What a route at `route` claims, in axum's syntax, where `{name}` is a parameter that
    /// stands for a whole segment: the path itself when it has no parameter, or else every path
    /// under the part before its first, as `/tenants/{tenant}/apps` claims `/tenants/`.
    pub fn of_route(route: &str) -> Self {
        match route.split_once('{') {
            None => Self::Exact(route.to_owned()),
            Some((before, _)) => Self::Prefix(before.to_owned()),
        }
    }

    /// Whether this claims `path`, a WHATWG-normalized, still percent-encoded pathname.
    pub fn claims(&self, path: &str) -> bool {
        match self {
            Self::Exact(exact) => path == exact,
            Self::Prefix(prefix) => path.starts_with(prefix.as_str()),
        }
    }
}

/// Whether any of `paths` claims `path`, a WHATWG-normalized, still percent-encoded pathname:
/// whether it is one of the server's own, which gets a 404 rather than the web app's page when
/// no route matches it.
pub fn is_server_path(paths: &[ServerPath], path: &str) -> bool {
    paths.iter().any(|claim| claim.claims(path))
}

/// Where a page of the guide went, by the last segment of its old address, `/guide/{page}`:
/// the same page on Attune's site, and as markdown, `{page}.md`, when that is what the old
/// address asked for. The first page, `introduction`, is the guide's own address there, whose
/// markdown is `_index.md`. `None` for a page no guide ever had a name like: a name is lowercase
/// letters, digits, and hyphens.
pub fn moved_guide_page(page: &str) -> Option<String> {
    let (name, markdown) = match page.strip_suffix(".md") {
        Some(name) => (name, true),
        None => (page, false),
    };
    let named = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if !named {
        return None;
    }
    Some(match (name, markdown) {
        ("introduction", false) => GUIDE.to_owned(),
        ("introduction", true) => format!("{GUIDE}/_index.md"),
        (name, false) => format!("{GUIDE}/{name}"),
        (name, true) => format!("{GUIDE}/{name}.md"),
    })
}

/// The file a WHATWG-normalized pathname names in the web app's build, as the `/`-separated
/// path relative to the build's directory, or `None` when it can't name one there.
///
/// The pathname is percent-decoded, then split on `/` with empty segments dropped (so
/// `/robots.txt/` names `robots.txt`). It names no file when decoding fails, when any segment is
/// `.` or `..` or holds a backslash or NUL (each could reach outside the build once decoded, as
/// `/..%2fsecret.txt` would), when nothing is left (the build's directory itself), or when it is
/// `index.html`, which is only ever served as the app's page, with its headers.
pub fn app_file(path: &str) -> Option<String> {
    let decoded = percent_decode(path)?;
    let segments: Vec<&str> = decoded.split('/').filter(|s| !s.is_empty()).collect();
    let refused =
        |segment: &&str| *segment == "." || *segment == ".." || segment.contains(['\\', '\0']);
    if segments.is_empty() || segments.iter().any(refused) {
        return None;
    }
    let file = segments.join("/");
    (file != "index.html").then_some(file)
}

/// `path` with its percent-escapes decoded, or `None` when an escape is malformed (a `%` not
/// followed by two hex digits) or the decoded bytes aren't UTF-8, as JavaScript's
/// `decodeURIComponent` refuses both.
pub fn percent_decode(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%' {
            let high = hex_digit(*bytes.get(index + 1)?)?;
            let low = hex_digit(*bytes.get(index + 2)?)?;
            decoded.push(high << 4 | low);
            index += 3;
        } else {
            decoded.push(byte);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// The value of an ASCII hex digit.
fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
