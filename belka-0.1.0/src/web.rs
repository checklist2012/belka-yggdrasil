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
        r##"<!doctype html><html lang="ru"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="theme-color" content="#17151b"><title>Belka — HTTPS</title><style>
*{{box-sizing:border-box}}body{{margin:0;min-height:100vh;display:grid;place-items:center;padding:20px;background:radial-gradient(ellipse at top,#292331,#17151b 65%);color:#f0e9dd;font:15px/1.6 system-ui,sans-serif}}
main{{width:min(100%,520px);padding:30px;background:#211e26;border:1px solid #3e3945;border-radius:24px;box-shadow:0 20px 70px #0007}}
.brand{{font-weight:800;letter-spacing:.08em;color:#d9a6ff}}.icon{{font-size:42px;margin:16px 0 4px}}h1{{font-size:24px;margin:0 0 8px}}p{{color:#c8c0cd;margin:8px 0 18px}}
.langs{{display:flex;gap:8px;margin:20px 0}}button,a{{font:inherit;border-radius:12px}}.langs button{{background:#302b36;color:#eee;border:1px solid #514958;padding:8px 12px;cursor:pointer}}
.langs button[aria-pressed=true]{{border-color:#d9a6ff;color:#e6c5ff}}.primary{{display:block;text-align:center;background:#c796f2;color:#211727;text-decoration:none;font-weight:700;padding:12px 16px}}
.source{{font-size:13px;margin-top:20px}}.source a{{color:#d9a6ff}}
</style></head><body><main><div class="brand">BELKA</div><div class="icon" aria-hidden="true">🔒</div>
<h1 data-i18n="title">Перейдите на безопасное подключение</h1>
<p data-i18n="description">Эта сеть открыта по HTTP. Для звонков и обновлений сообщений Belka требуется HTTPS.</p>
<div class="langs" aria-label="Language">
<button type="button" data-lang="ru" aria-pressed="true">🇷🇺 Русский</button><button type="button" data-lang="en" aria-pressed="false">🇬🇧 English</button><button type="button" data-lang="zh" aria-pressed="false">🇨🇳 中文</button><button type="button" data-lang="hi" aria-pressed="false">🇮🇳 हिन्दी</button></div>
<a class="primary" href="https://{host}:{https_port}{path}" data-i18n="open">Открыть Belka по HTTPS</a>
<p class="source"><span data-i18n="sourceLead">Вы также можете проверить</span> <a href="https://github.com/checklist2012/belka-yggdrasil" data-i18n="source">открытый исходный код</a>.</p>
</main><script>
const copy={{ru:['Перейдите на безопасное подключение','Эта сеть открыта по HTTP. Для звонков и обновлений сообщений Belka требуется HTTPS.','Открыть Belka по HTTPS','Вы также можете проверить','открытый исходный код'],en:['Switch to a secure connection','This network is using HTTP. Belka needs HTTPS for calls and live message updates.','Open Belka over HTTPS','You can also review the','open source code'],zh:['切换到安全连接','当前网络使用 HTTP。Belka 通话和实时消息需要 HTTPS。','通过 HTTPS 打开 Belka','你也可以查看','开放源代码'],hi:['सुरक्षित कनेक्शन पर जाएँ','यह नेटवर्क HTTP पर है। Belka कॉल और लाइव संदेशों के लिए HTTPS आवश्यक है।','Belka को HTTPS पर खोलें','आप यह भी देख सकते हैं','ओपन सोर्स कोड']}};
const keys=['title','description','open','sourceLead','source'];document.querySelectorAll('[data-lang]').forEach(b=>b.onclick=()=>{{const l=b.dataset.lang;document.documentElement.lang=l;document.querySelectorAll('[data-lang]').forEach(x=>x.setAttribute('aria-pressed',String(x===b)));keys.forEach((k,i)=>document.querySelector(`[data-i18n="${{k}}"]`).textContent=copy[l][i]);}});
</script></body></html>"##,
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
