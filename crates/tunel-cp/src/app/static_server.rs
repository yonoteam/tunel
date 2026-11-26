//! `tunel-cp serve-static`: the server a static app runs as, inside its unit.
//!
//! It listens on loopback only and answers GET and HEAD, one request per
//! connection. It serves a file only after checking on the *open descriptor*
//! that it is a regular file inside the folder
//! ([`crate::preview::verify_contained_file`]), so a symlink swapped in after
//! the path was resolved is refused. Every refusal is a 404 with no detail
//! about the path. It sends no framing header, because the phone frames the
//! app.
//!
//! # Clearing a reclaimed origin
//!
//! A static app whose address tunel took from another page folder (`clear_once`)
//! answers the first page load that is not the entry probe (`X-Tunel-Probe: 1`)
//! with `CLEARING_PAGE` instead of the entry: a small same-origin page whose
//! script empties `localStorage`, `sessionStorage`, IndexedDB and Cache Storage,
//! then reloads itself, and the reload gets the entry. The answer also carries
//! `Clear-Site-Data: "storage", "cache"` and `Cache-Control: no-store`. The
//! header alone is not enough: WebKit honours it on a top-level navigation and
//! ignores it on a framed document's response, and the phone always frames an
//! app (measured in a WebKit simulator, 31 October 2026). Only a `GET`
//! of `/` or the entry that finds the entry spends the clear; a HEAD, another
//! path or a 404 never does. It happens once per server process. Cookies are
//! left alone: they are shared across ports, and tunel sets none.
//!
//! Accepted limitations: a port is reclaimed before the open is known to succeed, and
//! tunel-cp clears the `reassigned` mark when the open succeeds, before the phone's first
//! load. A failed or superseded open can therefore take a page's port, and an open the
//! phone never loads leaves that origin's old storage uncleared. The server also consumes
//! `clear_once` before writing the clearing page, so a first load the phone drops clears
//! nothing. These cases are rare and mild and stay within the dedicated-host trust
//! boundary. Closing them would require the phone to confirm every open.

use std::fs::File;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// The read and write timeout of each connection.
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest request head read, in bytes.
const MAX_HEAD_BYTES: usize = 16 * 1024;

type Hook = dyn Fn(&Path) + Send + Sync;

/// The response to a reclaimed origin's first page load, in place of the
/// entry. It loads no other resource. Without script it shows only
/// "Opening…".
const CLEARING_PAGE: &str = r#"<!doctype html>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width">
<title>Opening…</title>
<p style="font:16px system-ui;margin:16px">Opening…</p>
<script>
// tunel gave this address to a new page folder. Empty what the previous
// folder stored here, then reload: the server answers the reload with the
// page itself. Every step is best effort, so a refusal never stops the page.
(function () {
  // How long a step may take before the page reloads without it.
  const FALLBACK_MS = 3000;
  var reloaded = false;
  function reload() {
    if (reloaded) return;
    reloaded = true;
    location.replace(location.href);
  }
  function quietly(work) {
    try { return Promise.resolve(work()).catch(function () {}); } catch (e) { return Promise.resolve(); }
  }
  quietly(function () { localStorage.clear(); });
  quietly(function () { sessionStorage.clear(); });
  var steps = [
    // Every IndexedDB database, where the engine can list them.
    quietly(function () {
      return indexedDB.databases().then(function (dbs) {
        return Promise.all(dbs.map(function (db) {
          return new Promise(function (done) {
            var req = indexedDB.deleteDatabase(db.name);
            req.onsuccess = req.onerror = req.onblocked = function () { done(); };
          });
        }));
      });
    }),
    // Every Cache Storage cache.
    quietly(function () {
      return caches.keys().then(function (keys) {
        return Promise.all(keys.map(function (key) { return caches.delete(key); }));
      });
    })
  ];
  Promise.all(steps).then(reload);
  // A step that never settles must not leave the page on "Opening…".
  setTimeout(reload, FALLBACK_MS);
})();
</script>
"#;

/// Serves `root` on `127.0.0.1:<port>` until the process ends.
pub fn serve(root: &Path, entry: &str, port: u16, clear_once: bool) -> anyhow::Result<()> {
    let listener = bind(port)?;
    serve_listener(listener, root, entry, clear_once)
}

/// The listener [`serve`] uses: loopback only, never any other address.
pub fn bind(port: u16) -> std::io::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
}

/// Serves `root` on an already bound listener.
pub fn serve_listener(
    listener: TcpListener,
    root: &Path,
    entry: &str,
    clear_once: bool,
) -> anyhow::Result<()> {
    run(listener, root, entry, clear_once, Arc::new(|_: &Path| {}))
}

/// [`serve_listener`] with `hook` called between resolving a path and opening
/// it, so a test can change the filesystem in exactly that window.
#[cfg(feature = "testing")]
pub fn serve_listener_with_hook(
    listener: TcpListener,
    root: &Path,
    entry: &str,
    clear_once: bool,
    hook: Arc<Hook>,
) -> anyhow::Result<()> {
    run(listener, root, entry, clear_once, hook)
}

fn run(
    listener: TcpListener,
    root: &Path,
    entry: &str,
    clear_once: bool,
    hook: Arc<Hook>,
) -> anyhow::Result<()> {
    let root = Arc::new(root.canonicalize()?);
    let entry: Arc<str> = Arc::from(entry);
    let clear = Arc::new(AtomicBool::new(clear_once));
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "a connection to the static app could not be accepted");
                continue;
            }
        };
        let (root, entry, hook, clear) = (root.clone(), entry.clone(), hook.clone(), clear.clone());
        std::thread::spawn(move || {
            if let Err(e) = answer(stream, &root, &entry, &*hook, &clear) {
                tracing::debug!(error = %e, "a static app connection ended early");
            }
        });
    }
    Ok(())
}

fn answer(
    mut stream: TcpStream,
    root: &Path,
    entry: &str,
    hook: &Hook,
    clear: &AtomicBool,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let Some(head) = read_head(&mut stream)? else {
        return respond_empty(&mut stream, 400, "Bad Request", &[]);
    };
    let mut parts = head.lines().next().unwrap_or("").split(' ');
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return respond_empty(&mut stream, 400, "Bad Request", &[]);
    };
    let with_body = match method {
        "GET" => true,
        "HEAD" => false,
        _ => {
            return respond_empty(
                &mut stream,
                405,
                "Method Not Allowed",
                &[("Allow", "GET, HEAD")],
            )
        }
    };
    let path = target.split(['?', '#']).next().unwrap_or("");
    let Some((file, len, content_type)) = locate(root, entry, path, hook) else {
        return respond_empty(&mut stream, 404, "Not Found", &[]);
    };
    let is_entry = path == "/" || path.strip_prefix('/') == Some(entry);
    let clears = method == "GET"
        && is_entry
        && !is_probe(&head)
        && clear
            .compare_exchange(true, false, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
    if clears {
        return write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nClear-Site-Data: \"storage\", \"cache\"\r\n\
             X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{CLEARING_PAGE}",
            CLEARING_PAGE.len()
        )
        .and_then(|()| stream.flush());
    }
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {len}\r\n\
         X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n"
    )?;
    if with_body {
        std::io::copy(&mut file.take(len), &mut stream)?;
    }
    stream.flush()
}

/// Whether the request is tunel's own entry probe.
fn is_probe(head: &str) -> bool {
    head.lines().skip(1).any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("x-tunel-probe") && value.trim() == "1"
        })
    })
}

/// Reads up to the blank line ending the request head. `None` when there is
/// none within [`MAX_HEAD_BYTES`] or it is not text.
fn read_head(stream: &mut TcpStream) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        if buf.len() > MAX_HEAD_BYTES {
            return Ok(None);
        }
        match stream.read(&mut chunk)? {
            0 => return Ok(None),
            n => buf.extend_from_slice(&chunk[..n]),
        }
    }
    Ok(String::from_utf8(buf).ok())
}

/// The verified file a request path names, with its length and content type.
/// `None` for anything that may not be served.
fn locate(root: &Path, entry: &str, path: &str, hook: &Hook) -> Option<(File, u64, &'static str)> {
    let relative = if path == "/" {
        entry.to_string()
    } else {
        let decoded = percent_decode(path.strip_prefix('/')?)?;
        if decoded.is_empty() {
            return None;
        }
        decoded
    };
    let resolved: PathBuf = crate::read::resolve(root, &relative).ok()?;
    hook(&resolved);
    // Opened non-blocking, so a FIFO with no writer cannot block the thread.
    // The descriptor check then refuses it as not a regular file.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&resolved)
        .ok()?;
    let md = crate::preview::verify_contained_file(&file, root).ok()?;
    Some((file, md.len(), content_type(&resolved)))
}

/// Decodes `%XX` escapes. `None` for a malformed escape, a result that is not
/// UTF-8, or a NUL.
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let text = String::from_utf8(out).ok()?;
    (!text.contains('\0')).then_some(text)
}

fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn respond_empty(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(
        "Content-Length: 0\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
    );
    stream.write_all(head.as_bytes())?;
    stream.flush()
}
