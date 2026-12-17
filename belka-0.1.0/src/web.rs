//! Browser-facing details: embedded assets, trusted same-origin signaling and
//! an optional HTTP listener whose only job is getting users onto TLS.
use axum::{
    Router,
    extract::{OriginalUri, Request},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
#[cfg(feature = "watch")]
use axum::response::Redirect;

pub async fn asset(
    state: axum::extract::State<crate::AppState>,
    uri: Uri,
) -> Response {
    let audio: Option<(&str, &[u8])> = match uri.path() {
        "/notif.ogg" => Some(("audio/ogg", include_bytes!("../static/notif.ogg"))),
        "/ring.ogg" => Some(("audio/ogg", include_bytes!("../static/ring.ogg"))),
        "/notif.mp3" => Some(("audio/mpeg", include_bytes!("../static/notif.mp3"))),
        "/ring.mp3" => Some(("audio/mpeg", include_bytes!("../static/ring.mp3"))),
        _ => None,
    };
    if let Some((mime, bytes)) = audio {
        return ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "public, max-age=604800")], bytes).into_response();
    }
    // Раньше здесь был Box::leak: каждый запрос "/" утекал на весь процесс.
    // Отдаём обычную owned-строку: axum сам её корректно освобождает.
    if matches!(uri.path(), "/" | "/index.html") {
        let html = include_str!(concat!(env!("OUT_DIR"), "/index.html")).replace(
            "{{MESSAGE_LIMIT}}",
            &state.0.limits.read().await.message_limit.to_string(),
        );
        return ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response();
    }
    let (mime, content) = match uri.path() {
        "/style.css" => (
            "text/css; charset=utf-8",
            include_str!("../static/style.css"),
        ),
        "/mobile-media.css" => (
            "text/css; charset=utf-8",
            include_str!("../static/mobile-media.css"),
        ),
        "/app.js" => script(include_str!("../static/app.js")),
        "/i18n.js" => script(include_str!("../static/i18n.js")),
        "/webrtc.js" => script(include_str!("../static/webrtc.js")),
        "/accent.js" => script(include_str!("../static/accent.js")),
        "/console.js" => script(include_str!("../static/console.js")),
        "/voice-ui.js" => script(include_str!("../static/voice-ui.js")),
        "/voice-media.js" => script(include_str!("../static/voice-media.js")),
        "/sounds.js" => script(include_str!("../static/sounds.js")),
        "/fileshare.js" => script(include_str!("../static/fileshare.js")),
        // Совместный просмотр только в Clearnet-сборке; в Ygg/OpenWrt
        // (--no-default-features) файла и панели в раздаче нет вовсе.
        #[cfg(feature = "watch")]
        "/watch.js" => script(include_str!("../static/watch.js")),
        "/voice-capture.js" => script(include_str!("../static/voice-capture.js")),
        "/directory.js" => script(include_str!("../static/directory.js")),
        "/crypto.js" => script(include_str!("../static/crypto.js")),
        "/ui.js" => script(include_str!("../static/ui.js")),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, mime)], content).into_response()
}

fn script(content: &'static str) -> (&'static str, &'static str) {
    ("text/javascript; charset=utf-8", content)
}

pub fn secure_cookies() -> bool {
    std::env::var("BELKA_SECURE_COOKIE").as_deref() == Ok("1")
}

// Cookies are credentials on WS as well as HTTP. Do not let another site
// open a socket using credentials from this site, even on a different port.
pub fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let origin = origin
        .to_str()
        .ok()
        .and_then(|value| value.parse::<Uri>().ok());
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    origin.is_some_and(|origin| {
        let scheme = origin.scheme_str();
        let correct_scheme =
            scheme == Some("https") || (!secure_cookies() && scheme == Some("http"));
        correct_scheme
            && origin
                .authority()
                .is_some_and(|authority| Some(authority.as_str()) == host)
    })
}

pub async fn origin_guard(request: Request, next: axum::middleware::Next) -> Response {
    if !same_origin(request.headers()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

#[cfg(not(feature = "watch"))]
fn html_escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('"', "&quot;")
        .replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(not(feature = "watch"))]
fn https_notice(host: &str, https_port: u16, path: &str) -> String {
    let host = html_escape(host);
    let path = html_escape(path);
    format!(
        r#"<!doctype html><html lang="ru"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Belka — HTTPS</title><style>
body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#17151b;color:#f0e9dd;font:15px/1.6 system-ui,sans-serif}}
main{{max-width:560px;padding:28px;text-align:center}}h1{{font-size:22px;margin:0 0 12px}}
a{{color:#9fd0ff}}p{{margin:8px 0}}
</style><main><h1>Перейдите на HTTPS</h1>
<p>English: open Belka over HTTPS — calls and live messages need WebRTC and WebSocket.</p>
<p>中文：请通过 HTTPS 打开 Belka — 通话和实时消息需要 WebRTC 与 WebSocket。</p>
<p>हिन्दी: Belka HTTPS पर खोलें — कॉल और तुरंत संदेश WebRTC और WebSocket पर निर्भर हैं।</p>
<p><a href="https://{host}:{https_port}{path}">Открыть Belka по HTTPS</a></p>
<p>Если HTTPS вызывает сомнения — <a href="https://github.com/checklist2012/belka-yggdrasil">исходный код belka-yggdrasil</a> открыт для проверки.</p>
</main></html>"#,
        host = host, https_port = https_port, path = path,
    )
}

pub async fn redirect_listener(addr: &str, https_port: u16) -> std::io::Result<()> {
    let router = Router::new().fallback(get(
        move |headers: HeaderMap, OriginalUri(uri): OriginalUri| async move {
            let host = headers
                .get(header::HOST)
                .and_then(|header| header.to_str().ok())
                .and_then(|host| host.parse::<axum::http::uri::Authority>().ok());
            let Some(host) = host else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if host.as_str().contains('@') {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let path = uri.path_and_query().map_or("/", |path| path.as_str());

            #[cfg(not(feature = "watch"))]
            {
                axum::response::Html(https_notice(host.host(), https_port, path)).into_response()
            }
            #[cfg(feature = "watch")]
            {
                let safe_path = path.replace('"', "%22").replace('<', "%3C").replace('>', "%3E");
                Redirect::permanent(&format!("https://{}:{https_port}{safe_path}", host.host()))
                    .into_response()
            }
        },
    ));
    let addr: std::net::SocketAddr = addr
        .parse()
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
    let listener = if addr.is_ipv6() && addr.ip().is_unspecified() {
        use socket2::{Domain, Protocol, Socket, Type};
        let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
        socket.set_only_v6(false)?;
        socket.set_reuse_address(true)?;
        socket.bind(&addr.into())?;
        socket.listen(128)?;
        socket.set_nonblocking(true)?;
        tokio::net::TcpListener::from_std(socket.into())?
    } else {
        tokio::net::TcpListener::bind(addr).await?
    };
    axum::serve(listener, router).await
}
