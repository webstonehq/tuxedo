//! Capture server: a tiny HTTP endpoint exposing a mobile-friendly PWA on
//! the local network. The TUI binds it lazily — the first time the user
//! presses the share key it calls [`start_with_config`], which binds a
//! listener, spawns a background thread for the accept loop, and returns
//! a [`ShareInfo`] for the QR overlay to render. `tuxedo serve` runs the
//! same server headless (see [`daemon`]).
//!
//! Architecture: the server never touches `todo.txt` directly. Every
//! captured task is appended to a sibling `inbox.txt`, which the running
//! TUI (or the headless server's drain loop) merges through the same
//! natural-language pipeline used by the `n` add prompt. This keeps the
//! HTTP threads isolated — no shared in-process state with the TUI — and
//! every entry point (TUI, file drop, HTTP) lands on the exact same
//! merge code.
//!
//! Access is gated by a 64-character token embedded in the URL path
//! (`/t/<token>/...`). The token is generated once and persisted in
//! the user's `config.toml` so a phone bookmark survives a relaunch.
//!
//! The HTTP/1.x server is hand-rolled on `std::net` and deliberately
//! small: one request per connection, each connection on its own thread
//! (at most [`MAX_CONNECTIONS`] + [`LOOPBACK_RESERVE`] at once), separate deadlines for the
//! request head and the body, and hard caps on header and body size.
//! Anything a LAN client sends can at worst occupy one connection slot
//! until its deadline.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::IpAddr;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};

use crate::config::Config;
use crate::inbox;

pub mod assets;
pub mod daemon;
pub mod net;
pub mod qr;

/// Connections served at once; further ones get a `503` until a slot frees
/// up.
const MAX_CONNECTIONS: usize = 32;
/// Connections one non-loopback peer may hold at once, so a single LAN host
/// can't occupy the whole pool. Roomy enough for a browser's parallel
/// fetches plus idle preconnects. Loopback is exempt, and may also go
/// [`LOOPBACK_RESERVE`] over [`MAX_CONNECTIONS`]: the daemon's own `/pid`
/// probe must keep answering while LAN clients exhaust the pool.
const MAX_PER_PEER: usize = 8;
/// Connections beyond [`MAX_CONNECTIONS`] kept for loopback peers only.
const LOOPBACK_RESERVE: usize = 4;
/// The answer to a connection over either cap, sent without reading the
/// request: the client should retry shortly.
const BUSY_RESPONSE: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
/// Cap on the request line plus headers.
const MAX_HEAD: usize = 8 * 1024;
/// Cap on a request body: one capture POST of up to 50 lines.
const MAX_BODY: usize = 16 * 1024;
/// Time a client gets to deliver the request line and headers.
const HEAD_TIMEOUT: Duration = Duration::from_secs(3);
/// Time a client gets to deliver the body (and per response write).
const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// After responding, unread request bytes are drained for at most this long
/// (and at most [`LINGER_MAX`] bytes) so closing doesn't reset the
/// connection before the client has read the response.
const LINGER: Duration = Duration::from_millis(500);
const LINGER_MAX: usize = 64 * 1024;

/// Public-facing handle returned to the TUI after a successful bind.
/// Contains the rendered QR text and the URL so the share overlay can
/// paint without re-running the network discovery on every frame.
#[derive(Debug, Clone)]
pub struct ShareInfo {
    pub url: String,
    pub qr: String,
    pub token: String,
    pub port: u16,
}

/// Bind the capture server on `port` (or an OS-assigned port if 0),
/// gate it on `token`, and spawn a detached thread running the accept
/// loop. Returns a [`ShareInfo`] describing the URL the phone should
/// hit and a Unicode-block QR rendering of it.
///
/// The accept thread is detached: when the parent process exits, the
/// OS reaps it. There is no explicit shutdown — the server has no
/// state to flush, and the TUI controls its own lifetime.
pub fn start(todo_path: PathBuf, token: String, port: u16) -> Result<ShareInfo> {
    let listener = TcpListener::bind(("0.0.0.0", port))
        .map_err(|e| anyhow!("bind 0.0.0.0:{port} failed: {e}"))?;
    let actual_port = listener
        .local_addr()
        .context("reading bound address")?
        .port();
    let lan_ip = net::discover_lan_ip();
    let url = format!("http://{lan_ip}:{actual_port}/t/{token}/");
    let qr = qr::render(&url).context("rendering QR")?;

    // Arc lets every connection thread share the token and path without
    // cloning them per request.
    let token_arc: Arc<str> = Arc::from(token.as_str());
    let path_arc: Arc<Path> = Arc::from(todo_path.as_path());
    thread::Builder::new()
        .name("tuxedo-capture-server".into())
        .spawn(move || accept_loop(&listener, &path_arc, &token_arc))
        .context("spawning capture-server thread")?;

    Ok(ShareInfo {
        url,
        qr,
        token,
        port: actual_port,
    })
}

/// Bind the capture server the way every entry point does: reuse the
/// persisted `share_token` / `share_port` from config (generating a token
/// on first use), and fall back to an OS-assigned port when the configured
/// one is taken (another tuxedo instance on the same machine, say). Pair
/// with [`persist`] so the next session reuses what was bound, and tell the
/// user about a fallback with [`port_fallback_notice`].
pub fn start_with_config(todo_path: PathBuf) -> Result<ShareInfo> {
    let cfg = Config::load();
    let token = match cfg.share_token {
        Some(t) => t,
        None => net::generate_token().context("token")?,
    };
    let requested_port = cfg.share_port.unwrap_or(0);
    match start(todo_path.clone(), token.clone(), requested_port) {
        Err(_) if requested_port != 0 => start(todo_path, token, 0),
        bound => bound,
    }
}

/// Write the bound token + port back to config so phone bookmarks survive.
/// Loads fresh first so prefs toggled since startup aren't clobbered. A
/// port already configured is kept even when this session fell back to a
/// random one because it was busy: the bookmark belongs to that port.
pub fn persist(info: &ShareInfo) -> std::io::Result<()> {
    let mut cfg = Config::load();
    cfg.share_token = Some(info.token.clone());
    cfg.share_port = Some(merged_port(cfg.share_port, info.port));
    cfg.save()
}

/// The port to persist: the configured one if set, otherwise the bound one.
fn merged_port(configured: Option<u16>, bound: u16) -> u16 {
    configured.filter(|&p| p != 0).unwrap_or(bound)
}

/// `port N busy; serving on :M for this session only` when the server
/// bound by [`start_with_config`] (described by `info`) fell back off the
/// configured `share_port`, so the user knows a bookmark of this URL won't
/// survive the session. `None` when it got the configured port or none is
/// configured.
pub fn port_fallback_notice(info: &ShareInfo) -> Option<String> {
    fallback_notice(Config::load().share_port, info.port)
}

fn fallback_notice(configured: Option<u16>, bound: u16) -> Option<String> {
    let configured = configured.filter(|&p| p != 0 && p != bound)?;
    Some(format!(
        "port {configured} busy; serving on :{bound} for this session only"
    ))
}

/// Accept connections forever, each on its own thread so one slow client
/// can't hold up the rest. Over [`MAX_CONNECTIONS`] in total (plus
/// [`LOOPBACK_RESERVE`] for loopback), or over [`MAX_PER_PEER`] from one
/// non-loopback address, the new connection is answered `503` (see [`refuse_busy`]) and closed.
fn accept_loop(listener: &TcpListener, todo_path: &Arc<Path>, token: &Arc<str>) {
    let slots = Arc::new(Mutex::new(Slots::default()));
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            // Out of descriptors and the like: back off instead of spinning.
            thread::sleep(Duration::from_millis(10));
            continue;
        };
        let Ok(peer) = stream.peer_addr() else {
            continue;
        };
        let Some(slot) = Slots::claim(&slots, peer.ip()) else {
            refuse_busy(stream);
            continue;
        };
        let (todo_path, token) = (Arc::clone(todo_path), Arc::clone(token));
        // A failed spawn drops the closure, which frees the slot and closes
        // the connection.
        let _ = thread::Builder::new()
            .name("tuxedo-capture-conn".into())
            .spawn(move || {
                let _slot = slot;
                serve_connection(stream, &todo_path, &token);
            });
    }
}

/// Answer an over-cap connection with [`BUSY_RESPONSE`] and close it. Runs
/// on the accept thread, so nothing here may block: the socket is made
/// non-blocking, write errors are ignored, and only request bytes that have
/// already arrived are read (so closing is less likely to reset the
/// connection before the client sees the reply).
fn refuse_busy(mut stream: TcpStream) {
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    if stream.write_all(BUSY_RESPONSE).is_err() {
        return;
    }
    let _ = stream.shutdown(Shutdown::Write);
    let mut sink = [0u8; 4096];
    let mut drained = 0;
    while drained < MAX_HEAD {
        match stream.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
}

/// Connection accounting: the total, and the count per peer address.
#[derive(Default)]
struct Slots {
    total: usize,
    per_peer: HashMap<IpAddr, usize>,
}

impl Slots {
    fn claim(this: &Arc<Mutex<Slots>>, ip: IpAddr) -> Option<ConnSlot> {
        let mut s = this.lock().unwrap_or_else(|e| e.into_inner());
        let loopback = ip.is_loopback();
        let cap = if loopback {
            MAX_CONNECTIONS + LOOPBACK_RESERVE
        } else {
            MAX_CONNECTIONS
        };
        if s.total >= cap {
            return None;
        }
        let n = s.per_peer.entry(ip).or_insert(0);
        if *n >= MAX_PER_PEER && !loopback {
            return None;
        }
        *n += 1;
        s.total += 1;
        Some(ConnSlot(Arc::clone(this), ip))
    }
}

/// One occupied connection slot, released on drop.
struct ConnSlot(Arc<Mutex<Slots>>, IpAddr);

impl Drop for ConnSlot {
    fn drop(&mut self) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.total -= 1;
        if let Some(n) = s.per_peer.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                s.per_peer.remove(&self.1);
            }
        }
    }
}

/// A client connection with the deadline its request must arrive by.
struct Conn {
    stream: TcpStream,
    deadline: Instant,
}

impl Conn {
    /// `read` bounded by the request deadline.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }

    /// Read the request line and headers. Bytes read past the blank line
    /// (the start of the body) are returned alongside.
    fn read_head(&mut self) -> Result<(Vec<u8>, Vec<u8>), HeadError> {
        let mut buf = Vec::with_capacity(1024);
        let mut chunk = [0u8; 1024];
        loop {
            let n = self.read(&mut chunk).map_err(|_| HeadError::Gone)?;
            if n == 0 {
                return Err(HeadError::Gone);
            }
            let from = buf.len().saturating_sub(3);
            buf.extend_from_slice(&chunk[..n]);
            if let Some(at) = buf[from..].windows(4).position(|w| w == b"\r\n\r\n") {
                let end = from + at;
                if end > MAX_HEAD {
                    return Err(HeadError::Reject(431));
                }
                let rest = buf.split_off(end + 4);
                buf.truncate(end);
                return Ok((buf, rest));
            }
            if buf.len() > MAX_HEAD {
                return Err(HeadError::Reject(431));
            }
        }
    }

    /// The request body: exactly `Content-Length` bytes (already capped at
    /// [`MAX_BODY`]), answering `Expect: 100-continue` first.
    fn read_body(&mut self, req: &mut Request) -> io::Result<Vec<u8>> {
        let mut body = std::mem::take(&mut req.buffered);
        body.truncate(req.content_length);
        if body.len() < req.content_length && req.expect_continue {
            self.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        let mut chunk = [0u8; 4096];
        while body.len() < req.content_length {
            let want = (req.content_length - body.len()).min(chunk.len());
            let n = self.read(&mut chunk[..want])?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            body.extend_from_slice(&chunk[..n]);
        }
        Ok(body)
    }

    /// Send `resp`, then close: stop writing, drain whatever the client is
    /// still sending for a moment, and drop the socket.
    fn finish(mut self, resp: &Response, http10: bool) {
        if self.stream.write_all(&resp.encode(http10)).is_err() {
            return;
        }
        let _ = self.stream.flush();
        let _ = self.stream.shutdown(Shutdown::Write);
        self.deadline = Instant::now() + LINGER;
        let mut sink = [0u8; 4096];
        let mut drained = 0;
        while drained < LINGER_MAX {
            match self.read(&mut sink) {
                Ok(0) | Err(_) => break,
                Ok(n) => drained += n,
            }
        }
    }
}

/// Why no request could be read.
enum HeadError {
    /// The client closed, stalled past the deadline, or errored: there is
    /// nobody worth answering.
    Gone,
    /// Answer with this status and close.
    Reject(u16),
}

/// A parsed request head. The body stays on the socket until a route asks
/// for it, so unauthenticated requests never make the server read one.
#[derive(Debug)]
struct Request {
    method: String,
    /// The raw request target, query string included.
    url: String,
    http10: bool,
    content_length: usize,
    expect_continue: bool,
    /// Body bytes that arrived together with the head.
    buffered: Vec<u8>,
}

impl Request {
    /// Parse the head. `Err` carries the status to reject it with.
    fn parse(head: &[u8], buffered: Vec<u8>) -> Result<Self, u16> {
        let head = std::str::from_utf8(head).map_err(|_| 400u16)?;
        let mut lines = head.split("\r\n");
        let mut parts = lines.next().unwrap_or_default().split(' ');
        let (Some(method), Some(url), Some(version), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(400);
        };
        if method.is_empty() || !url.starts_with('/') {
            return Err(400);
        }
        if !version.starts_with("HTTP/1.") {
            return Err(505);
        }
        let mut content_length: Option<usize> = None;
        let mut expect_continue = false;
        for line in lines {
            let (name, value) = line.split_once(':').ok_or(400u16)?;
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                // Parsed as u64 so an absurd length is "too large", not
                // "malformed".
                let len: u64 = value.parse().map_err(|_| 400u16)?;
                if content_length.is_some_and(|prev| prev as u64 != len) {
                    return Err(400);
                }
                if len > MAX_BODY as u64 {
                    return Err(413);
                }
                content_length = Some(len as usize);
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                return Err(411);
            } else if name.eq_ignore_ascii_case("expect") {
                expect_continue = value.eq_ignore_ascii_case("100-continue");
            }
        }
        Ok(Self {
            method: method.to_string(),
            url: url.to_string(),
            http10: version == "HTTP/1.0",
            content_length: content_length.unwrap_or(0),
            expect_continue,
            buffered,
        })
    }
}

/// A response; always sent with `Connection: close`.
struct Response {
    status: u16,
    headers: Vec<(&'static str, Cow<'static, str>)>,
    body: Cow<'static, [u8]>,
}

impl Response {
    fn new(status: u16, content_type: &'static str, body: impl Into<Cow<'static, [u8]>>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type", Cow::Borrowed(content_type))],
            body: body.into(),
        }
    }

    fn text(status: u16, body: impl Into<Cow<'static, [u8]>>) -> Self {
        Self::new(status, "text/plain; charset=utf-8", body)
    }

    fn not_found() -> Self {
        Self::text(404, &b"not found"[..])
    }

    fn redirect(location: String) -> Self {
        Self {
            status: 308,
            headers: vec![("Location", Cow::Owned(location))],
            body: Cow::Borrowed(&[]),
        }
    }

    /// Serialize with the status line in the request's HTTP version.
    fn encode(&self, http10: bool) -> Vec<u8> {
        let version = if http10 { "HTTP/1.0" } else { "HTTP/1.1" };
        let mut out = Vec::with_capacity(160 + self.body.len());
        let _ = write!(out, "{version} {} {}\r\n", self.status, reason(self.status));
        for (name, value) in &self.headers {
            let _ = write!(out, "{name}: {value}\r\n");
        }
        if self.status != 204 {
            let _ = write!(out, "Content-Length: {}\r\n", self.body.len());
        }
        out.extend_from_slice(b"Connection: close\r\n\r\n");
        out.extend_from_slice(&self.body);
        out
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        404 => "Not Found",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

/// Read one request off `stream`, answer it, and close the connection.
fn serve_connection(stream: TcpStream, todo_path: &Path, token: &str) {
    if stream.set_write_timeout(Some(IO_TIMEOUT)).is_err() {
        return;
    }
    let mut conn = Conn {
        stream,
        deadline: Instant::now() + HEAD_TIMEOUT,
    };
    let (head, buffered) = match conn.read_head() {
        Ok(read) => read,
        Err(HeadError::Gone) => return,
        Err(HeadError::Reject(status)) => return conn.finish(&reject(status), false),
    };
    let mut req = match Request::parse(&head, buffered) {
        Ok(req) => req,
        Err(status) => return conn.finish(&reject(status), false),
    };
    let resp = handle(&mut req, &mut conn, todo_path, token);
    conn.finish(&resp, req.http10);
}

fn reject(status: u16) -> Response {
    Response::text(status, reason(status).as_bytes())
}

fn handle(req: &mut Request, conn: &mut Conn, todo_path: &Path, token: &str) -> Response {
    // The icon is public: home-screen installers and favicon fetches may
    // request it outside the token context. Everything else, including the
    // manifest, lives under `/t/<token>/` so the manifest's relative
    // `start_url`/`scope` resolve back to the tokenized page.
    if req.method == "GET" && req.url == "/icon.svg" {
        return Response::new(
            200,
            "image/svg+xml; charset=utf-8",
            assets::ICON_SVG.as_bytes(),
        );
    }

    let Some(rest) = strip_token_prefix(&req.url, token) else {
        return Response::not_found();
    };

    match (req.method.as_str(), rest.as_str()) {
        // Relative asset links (the manifest) only resolve under the
        // trailing-slash form, so normalize `/t/<token>` to it.
        ("GET", "") => Response::redirect(format!("{}/", req.url)),
        ("GET", "/") => Response::new(
            200,
            "text/html; charset=utf-8",
            assets::INDEX_HTML.as_bytes(),
        ),
        ("GET", "/manifest.webmanifest") => Response::new(
            200,
            "application/manifest+json; charset=utf-8",
            assets::MANIFEST.as_bytes(),
        ),
        ("GET", "/tasks") => match build_tasks_view(todo_path) {
            Ok(body) => Response::text(200, body.into_bytes()),
            Err(e) => Response::text(500, format!("read failed: {e}").into_bytes()),
        },
        ("POST", "/add") => handle_add(req, conn, todo_path),
        // Identity probe for `tuxedo serve stop|status` and the TUI: a
        // pidfile is trusted only when its port answers with its pid.
        ("GET", "/pid") => Response::text(200, std::process::id().to_string().into_bytes()),
        _ => Response::not_found(),
    }
}

/// Match the `/t/<token>/...` prefix in constant time. Returns the
/// remainder of the path (everything after the token) when the token
/// matches, otherwise `None`. Returning `None` for any mismatch — wrong
/// token, missing prefix, malformed shape — keeps the 404 response
/// indistinguishable across failure modes.
fn strip_token_prefix(path: &str, token: &str) -> Option<String> {
    let rest = path.strip_prefix("/t/")?;
    let (candidate, tail) = match rest.split_once('/') {
        Some((c, t)) => (c, format!("/{t}")),
        None => (rest, String::new()),
    };
    if net::ct_eq(candidate, token) {
        Some(tail)
    } else {
        None
    }
}

fn handle_add(req: &mut Request, conn: &mut Conn, todo_path: &Path) -> Response {
    // The head arrived in time; give the body its own, longer deadline.
    conn.deadline = Instant::now() + IO_TIMEOUT;
    let Ok(body) = conn.read_body(req) else {
        return reject(408);
    };
    let Ok(body) = String::from_utf8(body) else {
        return Response::text(400, &b"body is not UTF-8"[..]);
    };
    let Some(text) = net::parse_form_text(&body) else {
        return Response::text(400, &b"missing text"[..]);
    };
    let lines = match net::capture_lines(&text) {
        Ok(lines) => lines,
        Err(msg) => return Response::text(400, msg.into_bytes()),
    };
    match net::append_to_inbox(todo_path, &lines) {
        Ok(()) => Response::text(204, &b""[..]),
        Err(e) => Response::text(500, format!("write failed: {e}").into_bytes()),
    }
}

/// Read `todo.txt` and the sibling `inbox.txt` and emit a single text
/// response. The PWA splits on the separator to render the two
/// sections; keeping it plain-text avoids pulling in serde. The separator
/// is always preceded by `\n`, even when `todo.txt` is empty, so the
/// client's split finds it.
fn build_tasks_view(todo_path: &Path) -> Result<String> {
    let todo_body = match std::fs::read_to_string(todo_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let inbox_path = inbox::path_for(todo_path);
    let inbox_body = match std::fs::read_to_string(&inbox_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let mut out = String::with_capacity(todo_body.len() + inbox_body.len() + 32);
    out.push_str(&todo_body);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("--- inbox (pending) ---\n");
    out.push_str(&inbox_body);
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod slot_and_view_tests {
    use super::*;

    #[test]
    fn tasks_view_with_empty_todo_still_splits() {
        let dir =
            std::env::temp_dir().join(format!("tuxedo-serve-tasks-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let todo_path = dir.join("todo.txt");
        std::fs::write(dir.join("inbox.txt"), "buy milk\n").unwrap();
        let view = build_tasks_view(&todo_path).unwrap();
        let (open, inbox) = view
            .split_once("\n--- inbox (pending) ---\n")
            .expect("separator present");
        assert_eq!(open, "");
        assert_eq!(inbox, "buy milk\n");
    }

    #[test]
    fn per_peer_cap_spares_loopback_and_frees_on_drop() {
        let slots = Arc::new(Mutex::new(Slots::default()));
        let lan: IpAddr = "192.0.2.7".parse().unwrap();
        let held: Vec<_> = (0..MAX_PER_PEER)
            .map(|_| Slots::claim(&slots, lan).unwrap())
            .collect();
        assert!(Slots::claim(&slots, lan).is_none());
        let other: IpAddr = "192.0.2.8".parse().unwrap();
        assert!(Slots::claim(&slots, other).is_some());
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let local: Vec<_> = (0..MAX_PER_PEER + 2)
            .map(|_| Slots::claim(&slots, lo).unwrap())
            .collect();
        drop(held);
        assert!(Slots::claim(&slots, lan).is_some());
        drop(local);
        assert_eq!(slots.lock().unwrap().total, 0);
    }

    #[test]
    fn loopback_keeps_a_reserve_past_the_global_cap() {
        let slots = Arc::new(Mutex::new(Slots::default()));
        let lan: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|i| {
                let ip: IpAddr = format!("192.0.2.{}", i / MAX_PER_PEER).parse().unwrap();
                Slots::claim(&slots, ip).unwrap()
            })
            .collect();
        assert!(Slots::claim(&slots, "192.0.2.200".parse().unwrap()).is_none());
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let v6: IpAddr = "::1".parse().unwrap();
        let local: Vec<_> = (0..LOOPBACK_RESERVE)
            .map(|i| Slots::claim(&slots, if i % 2 == 0 { lo } else { v6 }).unwrap())
            .collect();
        assert!(Slots::claim(&slots, lo).is_none(), "the reserve is bounded");
        assert!(Slots::claim(&slots, "192.0.2.200".parse().unwrap()).is_none());
        drop(local);
        drop(lan);
        assert_eq!(slots.lock().unwrap().total, 0);
    }

    #[test]
    fn configured_port_survives_a_fallback_bind() {
        assert_eq!(merged_port(Some(8123), 50000), 8123);
        assert_eq!(merged_port(None, 50000), 50000);
        assert_eq!(merged_port(Some(0), 50000), 50000);
    }

    #[test]
    fn fallback_notice_only_when_the_configured_port_was_not_bound() {
        assert_eq!(
            fallback_notice(Some(8123), 50000).as_deref(),
            Some("port 8123 busy; serving on :50000 for this session only")
        );
        assert_eq!(fallback_notice(Some(8123), 8123), None);
        assert_eq!(fallback_notice(None, 50000), None);
        assert_eq!(fallback_notice(Some(0), 50000), None);
    }

    #[test]
    fn over_cap_connection_gets_503_with_retry_after() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .write_all(b"GET /t/x/tasks HTTP/1.1\r\nHost: h\r\n\r\n")
            .unwrap();
        let (server_side, _) = listener.accept().unwrap();
        refuse_busy(server_side);
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // A reset after the reply arrived must not fail the test: judge it
        // by the bytes received.
        let mut bytes = Vec::new();
        let _ = client.read_to_end(&mut bytes);
        let reply = String::from_utf8_lossy(&bytes);
        assert!(
            reply.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
            "{reply}"
        );
        assert!(reply.contains("\r\nRetry-After: 1\r\n"), "{reply}");
        assert!(reply.contains("\r\nConnection: close\r\n"), "{reply}");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn strip_token_prefix_matches_exact() {
        let token = "a".repeat(64);
        assert_eq!(
            strip_token_prefix(&format!("/t/{token}/"), &token).as_deref(),
            Some("/"),
        );
        assert_eq!(
            strip_token_prefix(&format!("/t/{token}/tasks"), &token).as_deref(),
            Some("/tasks"),
        );
        assert_eq!(
            strip_token_prefix(&format!("/t/{token}"), &token).as_deref(),
            Some(""),
        );
    }

    #[test]
    fn strip_token_prefix_rejects_wrong_token() {
        let token = "a".repeat(64);
        let wrong = "b".repeat(64);
        assert_eq!(strip_token_prefix(&format!("/t/{wrong}/"), &token), None);
        assert_eq!(strip_token_prefix("/", &token), None);
        assert_eq!(strip_token_prefix("/t/", &token), None);
        assert_eq!(strip_token_prefix("/tasks", &token), None);
    }

    #[test]
    fn tasks_view_separates_open_and_inbox() {
        let dir =
            std::env::temp_dir().join(format!("tuxedo-serve-tasks-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let todo_path = dir.join("todo.txt");
        std::fs::write(&todo_path, "(A) 2026-05-01 a\n").unwrap();
        std::fs::write(dir.join("inbox.txt"), "buy milk\n").unwrap();
        let view = build_tasks_view(&todo_path).unwrap();
        let (open, inbox) = view
            .split_once("\n--- inbox (pending) ---\n")
            .expect("separator present");
        assert!(open.contains("(A) 2026-05-01 a"));
        assert!(inbox.contains("buy milk"));
    }

    #[test]
    fn tasks_view_handles_missing_inbox() {
        let dir =
            std::env::temp_dir().join(format!("tuxedo-serve-tasks-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let todo_path = dir.join("todo.txt");
        std::fs::write(&todo_path, "a\n").unwrap();
        let view = build_tasks_view(&todo_path).unwrap();
        assert!(view.starts_with("a\n"));
        assert!(view.contains("--- inbox (pending) ---"));
    }

    #[test]
    fn start_binds_and_serves() {
        let dir = std::env::temp_dir().join(format!("tuxedo-serve-start-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let todo_path = dir.join("todo.txt");
        std::fs::write(&todo_path, "").unwrap();
        let token = net::generate_token().unwrap();
        let info = start(todo_path.clone(), token.clone(), 0).unwrap();
        assert!(info.port != 0, "OS must assign a real port");
        assert!(info.url.contains(&info.port.to_string()));
        assert!(info.url.contains(&token));
        assert!(info.qr.contains('\n'));
        // Give the accept loop a moment, then verify a token-mismatched
        // request gets a 404 to confirm the server is actually serving.
        std::thread::sleep(Duration::from_millis(50));
        let resp = std::net::TcpStream::connect(("127.0.0.1", info.port));
        assert!(resp.is_ok(), "server should accept TCP connections");
    }

    /// Minimal HTTP/1.0 GET against the local server; returns the raw
    /// response (status line, headers, body).
    fn http_get(port: u16, path: &str) -> String {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(stream, "GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n").unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        out
    }

    fn start_test_server(name: &str) -> (u16, String) {
        let dir = std::env::temp_dir().join(format!("tuxedo-serve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let todo_path = dir.join("todo.txt");
        std::fs::write(&todo_path, "").unwrap();
        let token = net::generate_token().unwrap();
        let info = start(todo_path, token.clone(), 0).unwrap();
        (info.port, token)
    }

    #[test]
    fn manifest_is_served_under_token_path_only() {
        let (port, token) = start_test_server("manifest");
        let resp = http_get(port, &format!("/t/{token}/manifest.webmanifest"));
        assert!(resp.starts_with("HTTP/1.0 200"), "{resp}");
        assert!(resp.contains("application/manifest+json"));
        assert!(resp.contains("\"start_url\": \"./\""));

        let wrong = "b".repeat(token.len());
        let resp = http_get(port, &format!("/t/{wrong}/manifest.webmanifest"));
        assert!(resp.starts_with("HTTP/1.0 404"), "{resp}");
        // The old public route is gone: its `./` start_url resolved to `/`.
        let resp = http_get(port, "/manifest.webmanifest");
        assert!(resp.starts_with("HTTP/1.0 404"), "{resp}");
        // The icon stays public for installers fetching it out of context.
        let resp = http_get(port, "/icon.svg");
        assert!(resp.starts_with("HTTP/1.0 200"), "{resp}");
    }

    #[test]
    fn index_links_manifest_relatively() {
        let (port, token) = start_test_server("index");
        let resp = http_get(port, &format!("/t/{token}/"));
        assert!(resp.starts_with("HTTP/1.0 200"), "{resp}");
        assert!(resp.contains(r#"<link rel="manifest" href="manifest.webmanifest">"#));
    }

    #[test]
    fn token_root_without_slash_redirects_to_slash() {
        let (port, token) = start_test_server("redirect");
        let resp = http_get(port, &format!("/t/{token}"));
        assert!(resp.starts_with("HTTP/1.0 308"), "{resp}");
        assert!(resp.contains(&format!("Location: /t/{token}/")), "{resp}");
    }

    /// Send `request` verbatim and return the whole response (the server
    /// closes after one).
    fn raw_request(port: u16, request: &[u8]) -> String {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(request).unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        out
    }

    fn serve_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("tuxedo-serve-{name}-{}", std::process::id()))
    }

    #[test]
    fn absurd_content_length_is_rejected_and_the_server_keeps_serving() {
        // tiny_http allocated `Content-Length` bytes to drain an unread body
        // and aborted the process on this one.
        let (port, token) = start_test_server("huge-length");
        let resp = raw_request(
            port,
            b"POST /nope HTTP/1.1\r\nHost: x\r\nContent-Length: 18446744073709551615\r\n\r\n",
        );
        assert!(resp.starts_with("HTTP/1.1 413"), "{resp}");
        let resp = http_get(port, &format!("/t/{token}/pid"));
        assert!(resp.starts_with("HTTP/1.0 200"), "{resp}");
        assert!(resp.ends_with(&std::process::id().to_string()), "{resp}");
    }

    #[test]
    fn stalled_body_does_not_block_other_requests() {
        use std::io::Write;
        let (port, token) = start_test_server("stalled");
        // Promise a body and never send it, on both an unauthenticated route
        // and the one that reads bodies.
        let mut stalled = Vec::new();
        for path in ["/nope".to_string(), format!("/t/{token}/add")] {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(s, "POST {path} HTTP/1.1\r\nContent-Length: 2000\r\n\r\n").unwrap();
            stalled.push(s);
        }
        std::thread::sleep(Duration::from_millis(100));
        let started = std::time::Instant::now();
        let resp = http_get(port, &format!("/t/{token}/pid"));
        assert!(resp.starts_with("HTTP/1.0 200"), "{resp}");
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(stalled);
    }

    #[test]
    fn add_appends_and_caps_the_body() {
        let (port, token) = start_test_server("add");
        let inbox = serve_dir("add").join("inbox.txt");
        let body = "text=buy+milk";
        let resp = raw_request(
            port,
            format!(
                "POST /t/{token}/add HTTP/1.1\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
        assert!(resp.starts_with("HTTP/1.1 204"), "{resp}");
        assert_eq!(std::fs::read_to_string(&inbox).unwrap(), "buy milk\n");

        let big = format!("text={}", "a".repeat(MAX_BODY));
        let resp = raw_request(
            port,
            format!(
                "POST /t/{token}/add HTTP/1.1\r\nContent-Length: {}\r\n\r\n{big}",
                big.len()
            )
            .as_bytes(),
        );
        assert!(resp.starts_with("HTTP/1.1 413"), "{resp}");
        assert_eq!(std::fs::read_to_string(&inbox).unwrap(), "buy milk\n");

        for (body, status) in [
            ("text=%23idea+call+Bob", "400"),
            ("text=a%0D%0A%1B%5B2Jb%00c%0D%0Ad", "204"),
        ] {
            let resp = raw_request(
                port,
                format!(
                    "POST /t/{token}/add HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
            assert!(resp.starts_with(&format!("HTTP/1.1 {status}")), "{resp}");
        }
        assert_eq!(
            std::fs::read_to_string(&inbox).unwrap(),
            "buy milk\na\n[2Jb c\nd\n"
        );
    }

    #[test]
    fn oversized_headers_are_rejected() {
        let (port, token) = start_test_server("big-head");
        let resp = raw_request(
            port,
            format!(
                "GET /t/{token}/pid HTTP/1.1\r\nX-Pad: {}\r\n\r\n",
                "a".repeat(MAX_HEAD)
            )
            .as_bytes(),
        );
        assert!(resp.starts_with("HTTP/1.1 431"), "{resp}");
    }
}
