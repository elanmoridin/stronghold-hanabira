//! Single-container web layer: static UI, `/audio/*`, optional Basic auth.
//!
//! - Static UI: the Next.js static export (`frontend-next/out`, route.html
//!   layout) served from `HANABIRA_STATIC_DIR` as the router *fallback*, so
//!   every API route keeps priority. Resolution mimics the legacy nginx
//!   `try_files $uri $uri.html $uri/ /404.html`: exact file, then
//!   `<path>.html`, then `<path>/index.html`, else status 404 with the body of
//!   `/404.html`. Files go through tower-http `ServeFile` (Range,
//!   Last-Modified/If-Modified-Since, content-type from mime_guess).
//! - Precompressed UI: the image build gzips text assets and deletes the
//!   originals, so `foo.html` may exist only as `foo.html.gz`. Clients that
//!   accept gzip get the `.gz` bytes as-is (`Content-Encoding: gzip`);
//!   others get it decompressed in memory. Plain files still work unchanged.
//! - Audio: `/audio/*` from `HANABIRA_AUDIO_DIR` via tower-http `ServeDir`
//!   (Range support, traversal-safe, missing file = 404).
//! - Auth: if `HANABIRA_PASSWORD` is set, every route except
//!   `GET /api/health` needs HTTP Basic auth (any username).

use std::path::{Path, PathBuf};

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Router,
};
use base64::Engine;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

/// API prefixes never fall through to the UI: an unknown API path is a plain
/// 404, not the HTML 404 page.
const API_PREFIXES: &[&str] = &["/api/", "/e-api/", "/d-api/", "/f-api/"];

// ---------- static UI ----------------------------------------------------------

#[derive(Clone)]
pub struct StaticState {
    pub dir: PathBuf,
}

/// Add the static UI fallback and `/audio/*` to `router`. A missing static
/// dir logs a warning and serves no UI (API-only); a missing audio dir is fine
/// (every `/audio/*` request is then a 404).
pub fn with_ui(router: Router, static_dir: &Path, audio_dir: &Path) -> Router {
    let router = router.nest_service(
        "/audio",
        ServeDir::new(audio_dir).append_index_html_on_directories(false),
    );
    if !static_dir.is_dir() {
        tracing::warn!(
            dir = %static_dir.display(),
            "static UI dir not found; serving API only (set HANABIRA_STATIC_DIR)"
        );
        return router;
    }
    let st = StaticState {
        dir: static_dir.to_path_buf(),
    };
    router.fallback(move |req: Request| static_fallback(st.clone(), req))
}

/// Decode a request path into safe relative segments. `None` = reject
/// (bad percent-encoding, NUL, `.`/`..` segments).
fn safe_segments(path: &str) -> Option<Vec<String>> {
    let decoded = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .ok()?;
    let mut out = Vec::new();
    for seg in decoded.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." || seg.contains('\0') || seg.contains('\\') {
            return None;
        }
        out.push(seg.to_string());
    }
    Some(out)
}

/// `p.gz` next to `p`.
fn gz_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_os_string();
    s.push(".gz");
    PathBuf::from(s)
}

/// A logical file exists if it or its precompressed `.gz` twin does.
fn exists(p: &Path) -> bool {
    p.is_file() || gz_path(p).is_file()
}

/// nginx `try_files $uri $uri.html $uri/` over `dir`. Returns the *logical*
/// path (without `.gz`); the file may exist only precompressed.
pub fn resolve(dir: &Path, path: &str) -> Option<PathBuf> {
    let segs = safe_segments(path)?;
    if segs.is_empty() {
        let index = dir.join("index.html");
        return exists(&index).then_some(index);
    }
    let mut base = dir.to_path_buf();
    for s in &segs {
        base.push(s);
    }
    if base.is_file() || (base.extension().is_none_or(|e| e != "gz") && gz_path(&base).is_file()) {
        return Some(base);
    }
    let mut html = base.clone().into_os_string();
    html.push(".html");
    let html = PathBuf::from(html);
    if exists(&html) {
        return Some(html);
    }
    let index = base.join("index.html");
    exists(&index).then_some(index)
}

fn plain_404() -> Response {
    (StatusCode::NOT_FOUND, "Not Found").into_response()
}

/// Ensure text-ish content types carry `charset=utf-8` (mime_guess omits it;
/// markdown/JSON fetched by the UI is UTF-8 Japanese text).
fn add_charset(resp: &mut Response) {
    let Some(ct) = resp.headers().get(header::CONTENT_TYPE) else {
        return;
    };
    let Ok(ct) = ct.to_str() else { return };
    let texty = ct.starts_with("text/")
        || ct == "application/javascript"
        || ct == "application/json"
        || ct == "application/xml"
        || ct == "image/svg+xml";
    if texty && !ct.contains("charset") {
        if let Ok(v) = HeaderValue::from_str(&format!("{ct}; charset=utf-8")) {
            resp.headers_mut().insert(header::CONTENT_TYPE, v);
        }
    }
}

/// Does the request's `Accept-Encoding` allow gzip (q > 0)?
fn accepts_gzip(req: &Request) -> bool {
    let Some(v) = req
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    v.split(',').any(|item| {
        let mut parts = item.split(';');
        let name = parts.next().unwrap_or("").trim();
        if !name.eq_ignore_ascii_case("gzip") && name != "*" {
            return false;
        }
        !parts.any(|p| {
            let p = p.trim().replace(' ', "");
            p == "q=0" || p.starts_with("q=0.") && p[4..].chars().all(|c| c == '0')
        })
    })
}

fn mime_for(path: &Path) -> mime_guess::Mime {
    mime_guess::from_path(path).first_or_octet_stream()
}

/// Read a logical file, decompressing its `.gz` twin if that's all there is.
async fn read_logical(path: &Path) -> std::io::Result<Vec<u8>> {
    match tokio::fs::read(path).await {
        Ok(b) => Ok(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let gz = tokio::fs::read(gz_path(path)).await?;
            tokio::task::spawn_blocking(move || {
                use std::io::Read;
                let mut out = Vec::new();
                flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut out)?;
                Ok(out)
            })
            .await
            .map_err(std::io::Error::other)?
        }
        Err(e) => Err(e),
    }
}

async fn serve_file(path: PathBuf, req: Request) -> Response {
    let has_gz = gz_path(&path).is_file();
    let mut r = if path.is_file() || accepts_gzip(&req) {
        // ServeFile picks `path.gz` when negotiated, else the plain file.
        let svc = ServeFile::new_with_mime(&path, &mime_for(&path)).precompressed_gzip();
        match svc.oneshot(req).await {
            Ok(r) => r.map(Body::new),
            Err(never) => match never {},
        }
    } else {
        // Only `.gz` exists and the client can't take gzip: inflate it.
        let is_head = req.method() == Method::HEAD;
        match read_logical(&path).await {
            Ok(body) => {
                let len = body.len();
                let body = if is_head { Vec::new() } else { body };
                let mut r = (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, mime_for(&path).to_string())],
                    body,
                )
                    .into_response();
                r.headers_mut()
                    .insert(header::CONTENT_LENGTH, HeaderValue::from(len));
                r
            }
            Err(_) => plain_404(),
        }
    };
    if has_gz {
        r.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
    add_charset(&mut r);
    r
}

async fn static_fallback(st: StaticState, req: Request) -> Response {
    let path = req.uri().path().to_string();
    if API_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return plain_404();
    }
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
        )
            .into_response();
    }
    if let Some(file) = resolve(&st.dir, &path) {
        return serve_file(file, req).await;
    }
    // try_files' last resort: /404.html body with a 404 status.
    let is_head = req.method() == Method::HEAD;
    match read_logical(&st.dir.join("404.html")).await {
        Ok(body) => {
            let body = if is_head { Vec::new() } else { body };
            (
                StatusCode::NOT_FOUND,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                body,
            )
                .into_response()
        }
        Err(_) => plain_404(),
    }
}

// ---------- optional HTTP Basic auth -------------------------------------------

#[derive(Clone)]
pub struct AuthState {
    /// SHA-256 of the configured password; compared in constant time against
    /// the SHA-256 of the supplied one (equal-length digests: no length leak).
    pub password_sha256: [u8; 32],
}

impl AuthState {
    pub fn new(password: &str) -> Self {
        Self {
            password_sha256: Sha256::digest(password.as_bytes()).into(),
        }
    }

    fn check(&self, authorization: Option<&HeaderValue>) -> bool {
        let Some(v) = authorization.and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let Some((scheme, b64)) = v.trim().split_once(' ') else {
            return false;
        };
        if !scheme.eq_ignore_ascii_case("basic") {
            return false;
        }
        let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
            return false;
        };
        // user:pass — any username; the password may itself contain ':'.
        let Some(colon) = raw.iter().position(|&b| b == b':') else {
            return false;
        };
        let supplied: [u8; 32] = Sha256::digest(&raw[colon + 1..]).into();
        supplied.ct_eq(&self.password_sha256).into()
    }
}

fn is_auth_exempt(req: &Request) -> bool {
    req.uri().path() == "/api/health" && matches!(*req.method(), Method::GET | Method::HEAD)
}

pub async fn basic_auth(State(auth): State<AuthState>, req: Request, next: Next) -> Response {
    if is_auth_exempt(&req) || auth.check(req.headers().get(header::AUTHORIZATION)) {
        return next.run(req).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, r#"Basic realm="hanabira""#)],
        "Unauthorized",
    )
        .into_response()
}

/// Wrap the whole router (routes, `/audio`, static fallback) in Basic auth
/// when a password is configured; otherwise return it unchanged.
pub fn with_auth(router: Router, password: Option<&str>) -> Router {
    match password {
        Some(p) if !p.is_empty() => router.layer(axum::middleware::from_fn_with_state(
            AuthState::new(p),
            basic_auth,
        )),
        _ => router,
    }
}

// ---------- `hanabira-server healthcheck` --------------------------------------

/// GET http://127.0.0.1:<port>/api/health over a plain TcpStream (the
/// distroless image has no curl). true = HTTP 200.
pub fn healthcheck(port: u16, timeout: std::time::Duration) -> bool {
    use std::io::{Read, Write};
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    if s.set_read_timeout(Some(timeout)).is_err() || s.set_write_timeout(Some(timeout)).is_err() {
        return false;
    }
    let req = format!(
        "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nUser-Agent: hanabira-healthcheck\r\n\r\n"
    );
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    // Only the status line matters: "HTTP/1.1 200 OK".
    let mut buf = [0u8; 64];
    let mut n = 0;
    while n < buf.len() {
        match s.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => {
                n += k;
                if buf[..n].contains(&b'\n') {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let line = String::from_utf8_lossy(&buf[..n]);
    let mut parts = line.split_whitespace();
    matches!(
        (parts.next(), parts.next()),
        (Some(v), Some("200")) if v.starts_with("HTTP/1.")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::Request as HttpRequest, routing::get};
    use std::time::Duration;

    async fn body_string(resp: Response) -> String {
        let b = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(b.to_vec()).unwrap()
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "hanabira-web-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Mini export tree mirroring frontend-next/out's layout.
    fn fixture() -> (PathBuf, PathBuf) {
        let root = tmpdir("site");
        let st = root.join("static");
        let gp = st.join("japanese/grammarpoint");
        std::fs::create_dir_all(&gp).unwrap();
        std::fs::create_dir_all(st.join("_next/static")).unwrap();
        std::fs::create_dir_all(st.join("docs")).unwrap();
        std::fs::write(st.join("index.html"), "<html>home</html>").unwrap();
        std::fs::write(st.join("404.html"), "<html>custom 404</html>").unwrap();
        std::fs::write(st.join("about.html"), "<html>about</html>").unwrap();
        std::fs::write(st.join("docs/index.html"), "<html>docs index</html>").unwrap();
        std::fs::write(st.join("_next/static/app.js"), "console.log(1)").unwrap();
        std::fs::write(st.join("example.md"), "# 日本語").unwrap();
        // Real grammarpoint slug shape: raw unicode title + spaces + parens.
        std::fs::write(
            gp.join("Noun + ぐるみ (〜gurumi).html"),
            "<html>gurumi</html>",
        )
        .unwrap();
        std::fs::write(root.join("secret.txt"), "outside").unwrap();
        let audio = root.join("audio");
        std::fs::create_dir_all(audio.join("japanese/kana")).unwrap();
        let mp3: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
        std::fs::write(audio.join("japanese/kana/a.mp3"), mp3).unwrap();
        (st, audio)
    }

    fn gz(bytes: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(bytes).unwrap();
        e.finish().unwrap()
    }

    /// Image layout: text assets exist only as `.gz`.
    fn gz_fixture() -> PathBuf {
        let st = tmpdir("gzsite").join("static");
        let gp = st.join("japanese/grammarpoint");
        std::fs::create_dir_all(&gp).unwrap();
        std::fs::create_dir_all(st.join("docs")).unwrap();
        std::fs::write(st.join("index.html.gz"), gz(b"<html>home</html>")).unwrap();
        std::fs::write(st.join("404.html.gz"), gz(b"<html>custom 404</html>")).unwrap();
        std::fs::write(st.join("about.html.gz"), gz(b"<html>about</html>")).unwrap();
        std::fs::write(st.join("docs/index.html.gz"), gz(b"<html>docs</html>")).unwrap();
        std::fs::write(st.join("app.js.gz"), gz(b"console.log(1)")).unwrap();
        std::fs::write(
            gp.join("Noun + ぐるみ (〜gurumi).html.gz"),
            gz("<html>ぐるみ</html>".as_bytes()),
        )
        .unwrap();
        std::fs::write(st.join("logo.png"), [137u8, 80, 78, 71]).unwrap();
        st
    }

    fn req_enc(uri: &str, enc: Option<&str>) -> HttpRequest<Body> {
        let mut b = HttpRequest::builder().uri(uri);
        if let Some(e) = enc {
            b = b.header(header::ACCEPT_ENCODING, e);
        }
        b.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn precompressed_gzip_negotiation() {
        let st = gz_fixture();
        let app = with_ui(api(), &st, Path::new("/nonexistent"));
        for (uri, body, ct) in [
            ("/", "<html>home</html>", "text/html"),
            ("/about", "<html>about</html>", "text/html"),
            ("/about.html", "<html>about</html>", "text/html"),
            ("/docs", "<html>docs</html>", "text/html"),
            ("/app.js", "console.log(1)", "text/javascript"),
            (
                "/japanese/grammarpoint/Noun%20+%20%E3%81%90%E3%82%8B%E3%81%BF%20(%E3%80%9Cgurumi)",
                "<html>ぐるみ</html>",
                "text/html",
            ),
        ] {
            // gzip-capable client: raw .gz bytes + Content-Encoding.
            let r = app
                .clone()
                .oneshot(req_enc(uri, Some("gzip, deflate, br")))
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK, "{uri}");
            assert_eq!(r.headers()[header::CONTENT_ENCODING], "gzip", "{uri}");
            assert_eq!(r.headers()[header::VARY], "accept-encoding", "{uri}");
            let ctv = r.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .to_string();
            assert!(
                ctv.starts_with(ct) && ctv.contains("charset=utf-8"),
                "{uri}: {ctv}"
            );
            let raw = axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap();
            let mut out = String::new();
            use std::io::Read;
            flate2::read::GzDecoder::new(&raw[..])
                .read_to_string(&mut out)
                .unwrap();
            assert_eq!(out, body, "{uri}");

            // No Accept-Encoding / gzip refused: inflated server-side.
            for enc in [None, Some("identity"), Some("gzip;q=0, br")] {
                let r = app.clone().oneshot(req_enc(uri, enc)).await.unwrap();
                assert_eq!(r.status(), StatusCode::OK, "{uri} {enc:?}");
                assert!(r.headers().get(header::CONTENT_ENCODING).is_none());
                assert!(r.headers()[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .starts_with(ct));
                assert_eq!(body_string(r).await, body, "{uri} {enc:?}");
            }
        }
        // Binary asset without a .gz twin is served plain either way.
        let r = app
            .clone()
            .oneshot(req_enc("/logo.png", Some("gzip")))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(r.headers().get(header::CONTENT_ENCODING).is_none());
        // 404 page body comes from 404.html.gz.
        let r = app.clone().oneshot(req_enc("/nope", None)).await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        assert_eq!(body_string(r).await, "<html>custom 404</html>");
        // HEAD on an inflated file: correct length, empty body.
        let r = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method(Method::HEAD)
                    .uri("/about")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_LENGTH], "18");
        assert_eq!(body_string(r).await, "");
    }

    #[test]
    fn accept_encoding_parsing() {
        let mk = |v: &str| {
            let mut r = Request::new(Body::empty());
            r.headers_mut()
                .insert(header::ACCEPT_ENCODING, HeaderValue::from_str(v).unwrap());
            accepts_gzip(&r)
        };
        assert!(mk("gzip"));
        assert!(mk("br, GZIP;q=0.5"));
        assert!(mk("*"));
        assert!(!mk("br"));
        assert!(!mk("gzip;q=0"));
        assert!(!mk("gzip; q=0.000"));
        assert!(!accepts_gzip(&Request::new(Body::empty())));
    }

    fn api() -> Router {
        Router::new().route("/api/health", get(|| async { "ok" }))
    }

    fn get_req(uri: &str) -> HttpRequest<Body> {
        HttpRequest::builder().uri(uri).body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn static_try_files_order() {
        let (st, audio) = fixture();
        let app = with_ui(api(), &st, &audio);

        let r = app.clone().oneshot(get_req("/")).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(r.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html"));
        assert_eq!(body_string(r).await, "<html>home</html>");

        // $uri.html
        let r = app.clone().oneshot(get_req("/about")).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(body_string(r).await, "<html>about</html>");

        // exact $uri
        let r = app.clone().oneshot(get_req("/about.html")).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let r = app
            .clone()
            .oneshot(get_req("/_next/static/app.js"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(r.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .contains("javascript"));

        // $uri/ -> index.html
        let r = app.clone().oneshot(get_req("/docs")).await.unwrap();
        assert_eq!(body_string(r).await, "<html>docs index</html>");

        // markdown served with a utf-8 charset
        let r = app.clone().oneshot(get_req("/example.md")).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let ct = r.headers()[header::CONTENT_TYPE].to_str().unwrap();
        assert!(
            ct.contains("markdown") && ct.contains("charset=utf-8"),
            "{ct}"
        );
    }

    #[tokio::test]
    async fn static_unicode_percent_encoded() {
        let (st, audio) = fixture();
        let app = with_ui(api(), &st, &audio);
        let enc: String = percent_encoding::utf8_percent_encode(
            "Noun + ぐるみ (〜gurumi)",
            percent_encoding::NON_ALPHANUMERIC,
        )
        .to_string();
        let r = app
            .oneshot(get_req(&format!("/japanese/grammarpoint/{enc}")))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(body_string(r).await, "<html>gurumi</html>");
    }

    #[tokio::test]
    async fn static_404_body_and_traversal() {
        let (st, audio) = fixture();
        let app = with_ui(api(), &st, &audio);

        let r = app.clone().oneshot(get_req("/nope/missing")).await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        assert_eq!(body_string(r).await, "<html>custom 404</html>");

        for evil in [
            "/../secret.txt",
            "/%2e%2e/secret.txt",
            "/docs/%2E%2E/%2E%2E/secret.txt",
            "/..%2fsecret.txt",
            "/%2e%2e%2fsecret",
        ] {
            let r = app.clone().oneshot(get_req(evil)).await.unwrap();
            assert_eq!(r.status(), StatusCode::NOT_FOUND, "{evil}");
            assert_ne!(body_string(r).await, "outside", "{evil}");
        }
        assert!(resolve(&st, "/%2e%2e/secret.txt").is_none());

        // API prefixes never get the HTML page
        let r = app
            .clone()
            .oneshot(get_req("/e-api/v1/does-not-exist"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        assert_eq!(body_string(r).await, "Not Found");

        // API routes keep priority
        let r = app.clone().oneshot(get_req("/api/health")).await.unwrap();
        assert_eq!(body_string(r).await, "ok");
    }

    #[tokio::test]
    async fn missing_static_dir_serves_api_only() {
        let root = tmpdir("nostatic");
        let app = with_ui(api(), &root.join("absent"), &root.join("absent-audio"));
        let r = app.clone().oneshot(get_req("/")).await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        let r = app.clone().oneshot(get_req("/audio/x.mp3")).await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        let r = app.oneshot(get_req("/api/health")).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn audio_range_and_missing() {
        let (st, audio) = fixture();
        let app = with_ui(api(), &st, &audio);

        let r = app
            .clone()
            .oneshot(get_req("/audio/japanese/kana/a.mp3"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "audio/mpeg");
        assert_eq!(r.headers()[header::ACCEPT_RANGES], "bytes");

        let r = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/audio/japanese/kana/a.mp3")
                    .header(header::RANGE, "bytes=0-99")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers()[header::CONTENT_RANGE], "bytes 0-99/4096");
        let b = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(b.len(), 100);

        let r = app
            .clone()
            .oneshot(get_req("/audio/japanese/kana/missing.mp3"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        let r = app
            .clone()
            .oneshot(get_req("/audio/../static/index.html"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        let r = app
            .oneshot(get_req("/audio/%2e%2e/static/index.html"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
    }

    fn basic(user: &str, pass: &str) -> String {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
        )
    }

    #[tokio::test]
    async fn password_gate() {
        let (st, audio) = fixture();
        let app = with_auth(with_ui(api(), &st, &audio), Some("s3cret:with-colon"));

        let r = app.clone().oneshot(get_req("/")).await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            r.headers()[header::WWW_AUTHENTICATE],
            r#"Basic realm="hanabira""#
        );
        // also guards the 404 fallback and audio
        let r = app.clone().oneshot(get_req("/nope")).await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        let r = app
            .clone()
            .oneshot(get_req("/audio/japanese/kana/a.mp3"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

        let with = |auth: String| {
            HttpRequest::builder()
                .uri("/")
                .header(header::AUTHORIZATION, auth)
                .body(Body::empty())
                .unwrap()
        };
        for bad in [
            basic("x", "wrong"),
            basic("x", "s3cret"),
            basic("x", ""),
            "Bearer s3cret:with-colon".into(),
            "Basic !!!notbase64".into(),
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode("nocolon")
            ),
        ] {
            let r = app.clone().oneshot(with(bad.clone())).await.unwrap();
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{bad}");
        }
        // any username, password may contain ':', scheme case-insensitive
        for good in [
            basic("x", "s3cret:with-colon"),
            basic("", "s3cret:with-colon"),
            basic("anyone", "s3cret:with-colon").replacen("Basic", "basic", 1),
        ] {
            let r = app.clone().oneshot(with(good.clone())).await.unwrap();
            assert_eq!(r.status(), StatusCode::OK, "{good}");
        }

        // health stays open for the container healthcheck
        let r = app.clone().oneshot(get_req("/api/health")).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        // ...but only GET/HEAD
        let r = app
            .oneshot(
                HttpRequest::builder()
                    .method(Method::POST)
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn no_password_means_open() {
        let (st, audio) = fixture();
        for pw in [None, Some("")] {
            let app = with_auth(with_ui(api(), &st, &audio), pw);
            let r = app.oneshot(get_req("/")).await.unwrap();
            assert_eq!(r.status(), StatusCode::OK);
        }
    }

    fn one_shot_server(status_line: &'static str) -> u16 {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = l.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(status_line.as_bytes());
            }
        });
        port
    }

    #[test]
    fn healthcheck_exit_codes() {
        let t = Duration::from_secs(2);
        let ok = one_shot_server("HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok");
        assert!(healthcheck(ok, t));
        let bad = one_shot_server("HTTP/1.1 503 Service Unavailable\r\n\r\n");
        assert!(!healthcheck(bad, t));
        // dead port: bind then drop to get a port nobody listens on
        let dead = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        assert!(!healthcheck(dead, t));
    }
}
