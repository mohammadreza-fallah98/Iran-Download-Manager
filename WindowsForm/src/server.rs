/// Lightweight HTTP server on localhost:6800.
/// Browser extensions POST JSON to /add and the app picks it up via a channel.
use serde::Deserialize;
use std::io::Read;
use std::sync::mpsc::Sender;

pub const PORT: u16 = 6800;
const MAX_BODY_BYTES: u64 = 64 * 1024;

static CONFIG_JSON: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());
static LAST_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Settings the browser extensions read with `GET /config`.
pub fn publish_config(s: &crate::model::Settings) {
    let json = serde_json::json!({
        "auto_extensions": s.auto_extensions,
        "excluded_sites": s.excluded_sites,
        "block_key": s.block_key.name(),
        "intercept": s.ext_intercept,
        "video_button": s.ext_video_button,
    });
    *CONFIG_JSON.write().unwrap() = json.to_string();
}

/// Seconds since a browser extension last talked to the app, if it ever did.
pub fn seconds_since_extension_seen() -> Option<u64> {
    let t = LAST_SEEN.load(std::sync::atomic::Ordering::Relaxed);
    if t == 0 {
        return None;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    Some(now.saturating_sub(t))
}

fn mark_seen() {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    LAST_SEEN.store(now, std::sync::atomic::Ordering::Relaxed);
}

#[derive(Deserialize, Debug, Clone)]
pub struct AddRequest {
    pub url: String,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub referrer: String,
    #[serde(default)]
    pub cookies: String,
    #[serde(default)]
    pub user_agent: String,
    /// Sent to `/grab`: search the page instead of downloading the address.
    #[serde(skip)]
    pub grab: bool,
}

/// Only the program's browser extensions (or a tool on this computer) may talk to the server.
/// A web page sends its own origin, and a page reaching it through a changed DNS name sends its host.
fn allowed(origin: &str, host: &str) -> bool {
    let local = host.eq_ignore_ascii_case(&format!("127.0.0.1:{PORT}")) || host.eq_ignore_ascii_case(&format!("localhost:{PORT}"));
    let extension = origin.is_empty() || ["chrome-extension://", "moz-extension://", "safari-web-extension://"].iter().any(|p| origin.starts_with(p));
    local && extension
}

fn header_value(req: &tiny_http::Request, name: &'static str) -> String {
    req.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.to_string()).unwrap_or_default()
}

pub fn spawn(tx: Sender<AddRequest>) {
    std::thread::spawn(move || run(tx));
}

fn run(tx: Sender<AddRequest>) {
    let addr = format!("127.0.0.1:{PORT}");
    let server = match tiny_http::Server::http(&addr) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[server] failed to bind {addr}: {e}");
            return;
        }
    };
    for mut req in server.incoming_requests() {
        let origin = header_value(&req, "Origin");
        if !allowed(&origin, &header_value(&req, "Host")) {
            let _ = req.respond(tiny_http::Response::from_string("Forbidden").with_status_code(403));
            continue;
        }

        if req.method() == &tiny_http::Method::Options {
            let _ = req.respond(cors_response(&origin, tiny_http::Response::empty(204)));
            continue;
        }

        if req.url() == "/config" && req.method() == &tiny_http::Method::Get {
            mark_seen();
            let body = CONFIG_JSON.read().unwrap().clone();
            let body = if body.is_empty() { "{}".to_string() } else { body };
            let _ = req.respond(cors_response(&origin, tiny_http::Response::from_string(body).with_header(json_header())));
            continue;
        }

        let grab = req.url() == "/grab";
        if (req.url() != "/add" && !grab) || req.method() != &tiny_http::Method::Post {
            let _ = req.respond(cors_response(&origin, tiny_http::Response::from_string("Not found").with_status_code(404)));
            continue;
        }

        // a page cannot send this content type without asking first, and that question is refused above
        let json = header_value(&req, "Content-Type").to_ascii_lowercase().starts_with("application/json");
        let mut body = String::new();
        if !json || Read::take(req.as_reader(), MAX_BODY_BYTES).read_to_string(&mut body).is_err() {
            let _ = req.respond(cors_response(&origin, tiny_http::Response::from_string("Bad request").with_status_code(400)));
            continue;
        }

        match serde_json::from_str::<AddRequest>(&body) {
            Ok(mut r) if crate::net::looks_like_url(&r.url) => {
                r.grab = grab;
                mark_seen();
                crate::net::set_extra(&r.url, crate::net::Extra { referer: r.referrer.clone(), cookies: r.cookies.clone(), user_agent: r.user_agent.clone() });
                let _ = tx.send(r);
                // update() does not run while the window is hidden in the tray, so show it from here
                crate::tray::wake();
                let _ = req.respond(cors_response(&origin, tiny_http::Response::from_string(r#"{"ok":true}"#).with_header(json_header())));
            }
            _ => {
                let _ = req.respond(cors_response(&origin, tiny_http::Response::from_string(r#"{"ok":false}"#).with_status_code(400).with_header(json_header())));
            }
        }
    }
}

fn json_header() -> tiny_http::Header {
    tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap()
}

fn cors_response<R: Read>(origin: &str, resp: tiny_http::Response<R>) -> tiny_http::Response<R> {
    let allow_origin = if origin.is_empty() { "*".to_string() } else { origin.to_string() };
    resp.with_header(tiny_http::Header::from_bytes("Access-Control-Allow-Origin", allow_origin.as_str()).unwrap())
        .with_header(tiny_http::Header::from_bytes("Access-Control-Allow-Methods", "GET, POST, OPTIONS").unwrap())
        .with_header(tiny_http::Header::from_bytes("Access-Control-Allow-Headers", "Content-Type").unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_pages_and_foreign_host_names_are_refused() {
        let host = "127.0.0.1:6800";
        assert!(allowed("", host));
        assert!(allowed("chrome-extension://abcdef", host));
        assert!(allowed("moz-extension://1234", "localhost:6800"));
        assert!(!allowed("https://evil.example", host));
        assert!(!allowed("null", host));
        assert!(!allowed("", "evil.example:6800"));
        assert!(!allowed("", ""));
    }
}
