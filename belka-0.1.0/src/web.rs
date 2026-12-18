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
    // Статика меняется только при сборке — даём браузеру кэшировать её.
    // Долгий immutable не ставим: в index.html версии скриптов фиксированы
    // запросом ?v=..., но не все клиенты его обновляют.
    ([
        (header::CONTENT_TYPE, mime),
        (header::CACHE_CONTROL, "public, max-age=86400"),
        (header::VARY, "Accept-Encoding"),
    ], content).into_response()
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
<meta name="theme-color" content="#161413"><title>Belka — HTTPS</title><style>
:root{{--bg:#161413;--surface:#1e1b19;--raised:#26221f;--outline:#3b3531;--ink:#f5f3f0;--muted:#c9c3bb;--accent:#e8ded2;--accent-hover:#f3ece3;--accent-ink:#0b0d0e;--radius:18px;--font-ui:"Helvetica Neue",Helvetica,-apple-system,"Segoe UI",Roboto,Arial,sans-serif}}
*{{box-sizing:border-box}}body{{margin:0;min-height:100vh;display:grid;place-items:center;padding:20px;background:radial-gradient(ellipse at top,#26221f,var(--bg) 68%);color:var(--ink);font:15px/1.6 var(--font-ui)}}
main{{width:min(100%,520px);padding:30px;background:var(--surface);border:1px solid var(--outline);border-radius:var(--radius);box-shadow:0 20px 70px #0008}}
.brand{{color:var(--accent)}}.brand svg{{width:92px;height:92px;display:block;margin:0 auto 10px;filter:drop-shadow(0 8px 24px #0006)}}h1{{font-size:24px;font-weight:500;letter-spacing:-.4px;margin:0 0 8px}}p{{color:var(--muted);margin:8px 0 18px}}
.langs{{display:flex;flex-wrap:wrap;gap:8px;margin:20px 0}}button,a{{font:inherit;border-radius:10px}}.langs button{{background:var(--raised);color:var(--ink);border:1px solid var(--outline);padding:8px 12px;cursor:pointer;transition:background .15s,border-color .15s}}
.langs button:hover{{border-color:var(--accent)}}.langs button[aria-pressed=true]{{border-color:var(--accent);color:var(--accent);background:#ffffff12}}.primary{{display:block;text-align:center;background:color-mix(in srgb,var(--accent) 78%,var(--surface));color:var(--accent-ink);text-decoration:none;font-weight:500;letter-spacing:.01em;padding:12px 16px;box-shadow:0 6px 20px #0006;transition:background .15s,transform .15s}}
.primary:hover{{background:color-mix(in srgb,var(--accent) 90%,var(--surface));transform:translateY(-1px)}}.source{{font-size:13px;margin-top:20px}}.source a{{color:var(--accent)}}
.extra{{font-size:13px;margin-top:12px;padding-top:12px;border-top:1px solid var(--outline)}}.extra a{{color:var(--accent)}}
</style></head><body><main><div class="brand"><svg viewBox="0 0 100 100" aria-label="Belka" role="img"><path d="M28 27 Q24 12 35 16 Q40 19 41 28 Z M72 27 Q76 12 65 16 Q60 19 59 28 Z" fill="currentColor"/>
<path d="M50 16 C29 16 17 31 17 50 C17 71 32 88 50 88 C68 88 83 71 83 50 C83 31 71 16 50 16 Z" fill="currentColor" opacity=".13"/>
<path d="M50 17 C30 17 18 32 18 50 C18 70 33 87 50 87 C67 87 82 70 82 50 C82 32 70 17 50 17 Z" fill="none" stroke="currentColor" stroke-width="3" stroke-linejoin="round"/>
<path d="M31 35 Q37 31 43 35 M57 35 Q63 31 69 35" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/>
<ellipse cx="37" cy="48" rx="6.4" ry="7.6" fill="currentColor"/>
<ellipse cx="63" cy="48" rx="6.4" ry="7.6" fill="currentColor"/>
<circle cx="35" cy="45" r="2.3" fill="#161413"/>
<circle cx="61" cy="45" r="2.3" fill="#161413"/>
<path d="M46.5 60 Q50 57 53.5 60 Q50 65 46.5 60 Z" fill="currentColor"/>
<path d="M43 68 Q46.5 72 50 68 Q53.5 72 57 68" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round"/>
<circle cx="28" cy="61" r="4" fill="currentColor" opacity=".16"/>
<circle cx="72" cy="61" r="4" fill="currentColor" opacity=".16"/>
<path d="M23 58 L17 56 M23 64 L16 65 M77 58 L83 56 M77 64 L84 65" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" opacity=".7"/></svg></div>
<h1 data-i18n="title">Перейдите на безопасное подключение</h1>
<p data-i18n="description">Эта страница открыта по HTTP. В браузерах WebRTC разрешён только в защищённом контексте — HTTPS нужен для звонков, камеры и микрофона. HTTPS также необходим для защищённого WebSocket (WSS), через который приходят новые сообщения, статусы и события в реальном времени. Откройте Belka по HTTPS.</p>
<p data-i18n="compatibility">Актуальные Chrome и Firefox поддерживают WebRTC и WebSocket. В LibreWolf и других браузерах с усиленной защитой эти функции или разрешения могут быть отключены настройками, расширениями или политиками приватности. Проверьте about:config: media.peerconnection.enabled и network.websocket.enabled должны быть включены. LibreWolf не является безусловно несовместимым — поведение зависит от конфигурации.</p>
<div class="langs" aria-label="Language">
<button type="button" data-lang="ru" aria-pressed="true">🇷🇺 Русский</button><button type="button" data-lang="en" aria-pressed="false">🇬🇧 English</button><button type="button" data-lang="zh" aria-pressed="false">🇨🇳 中文</button><button type="button" data-lang="hi" aria-pressed="false">🇮🇳 हिन्दी</button></div>
<a class="primary" href="https://{host}:{https_port}{path}" data-i18n="open">Открыть Belka по HTTPS</a>
<p class="extra"><span data-i18n="selfHost">Энтузиасты могут развернуть собственный Yggdrasil-инстанс — инструкции доступны в</span> <a href="https://github.com/checklist2012/belka-yggdrasil/blob/main/README.md" data-i18n="selfHostLink">README репозитория</a>.</p>
<p class="source"><span data-i18n="sourceLead">Вы также можете проверить</span> <a href="https://github.com/checklist2012/belka-yggdrasil" data-i18n="source">открытый исходный код</a>.</p>
</main><script>
const copy={{ru:['Перейдите на защищённое подключение','Эта страница открыта по HTTP. В браузерах WebRTC разрешён только в защищённом контексте — HTTPS нужен для звонков, камеры и микрофона. HTTPS также необходим для защищённого WebSocket (WSS), через который приходят новые сообщения, статусы и события в реальном времени. Откройте Belka по HTTPS.','Актуальные Chrome и Firefox поддерживают WebRTC и WebSocket. В LibreWolf и других браузерах с усиленной защитой эти функции или разрешения могут быть отключены настройками, расширениями или политиками приватности. Проверьте about:config: media.peerconnection.enabled и network.websocket.enabled должны быть включены. LibreWolf не является безусловно несовместимым — поведение зависит от конфигурации.','Открыть Belka по HTTPS','Энтузиасты могут развернуть собственный Yggdrasil-инстанс — инструкции доступны в','README репозитория','Вы также можете проверить','открытый исходный код'],en:['Switch to a secure connection','This page is using HTTP. Browsers allow WebRTC only in a secure context, so HTTPS is required for calls, camera and microphone. HTTPS is also required for the secure WebSocket (WSS) that delivers new messages, presence and real-time events. Open Belka over HTTPS.','Current Chrome and Firefox versions support WebRTC and WebSocket. In LibreWolf and other hardened browsers, these features or permissions may be disabled by preferences, extensions or privacy policies. Check about:config: media.peerconnection.enabled and network.websocket.enabled should be enabled. LibreWolf is not categorically incompatible; behavior depends on configuration.','Open Belka over HTTPS','Enthusiasts can run their own Yggdrasil instance; setup instructions are in the','repository README','You can also review the','open source code'],zh:['切换到安全连接','当前页面使用 HTTP。浏览器仅在安全上下文中允许 WebRTC，因此通话、摄像头和麦克风需要 HTTPS。HTTPS 也用于安全 WebSocket (WSS)，以接收新消息、在线状态和实时事件。请通过 HTTPS 打开 Belka。','当前版本的 Chrome 和 Firefox 支持 WebRTC 与 WebSocket。在 LibreWolf 等强化隐私保护的浏览器中，这些功能或权限可能被设置、扩展或隐私策略关闭。请检查 about:config：media.peerconnection.enabled 和 network.websocket.enabled 应处于启用状态。LibreWolf 并非绝对不兼容，实际情况取决于配置。','通过 HTTPS 打开 Belka','爱好者可以部署自己的 Yggdrasil 实例；部署说明请参阅','仓库 README','你也可以查看','开放源代码'],hi:['सुरक्षित कनेक्शन पर जाएँ','यह पृष्ठ HTTP का उपयोग कर रहा है। ब्राउज़र WebRTC को केवल सुरक्षित संदर्भ में अनुमति देते हैं, इसलिए कॉल, कैमरा और माइक्रोफ़ोन के लिए HTTPS आवश्यक है। नए संदेश, उपस्थिति और रीयल-टाइम घटनाओं वाले सुरक्षित WebSocket (WSS) के लिए भी HTTPS चाहिए। Belka को HTTPS पर खोलें।','वर्तमान Chrome और Firefox WebRTC और WebSocket समर्थित करते हैं। LibreWolf जैसे कड़े गोपनीयता वाले ब्राउज़र में सेटिंग, एक्सटेंशन या नीतियों से ये सुविधाएँ बंद हो सकती हैं। about:config में media.peerconnection.enabled और network.websocket.enabled चालू होने की जाँच करें। LibreWolf पूरी तरह असंगत नहीं है; व्यवहार कॉन्फ़िगरेशन पर निर्भर करता है।','Belka को HTTPS पर खोलें','उत्साही लोग अपना Yggdrasil इंस्टेंस चला सकते हैं; सेटअप निर्देश','रिपॉज़िटरी README','आप यह भी देख सकते हैं','ओपन सोर्स कोड']}};
const keys=['title','description','compatibility','open','selfHost','selfHostLink','sourceLead','source'];document.querySelectorAll('[data-lang]').forEach(b=>b.onclick=()=>{{const l=b.dataset.lang;document.documentElement.lang=l;document.querySelectorAll('[data-lang]').forEach(x=>x.setAttribute('aria-pressed',String(x===b)));keys.forEach((k,i)=>document.querySelector(`[data-i18n="${{k}}"]`).textContent=copy[l][i]);}});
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
