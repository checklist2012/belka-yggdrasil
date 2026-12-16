use std::{env, fs, path::PathBuf};

fn strip_watch_blocks(source: &str) -> String {
    // Ygg/OpenWrt-сборка (--no-default-features): совместного просмотра нет
    // ни в роутах сервера, ни в веб-коде. Вырезаем блоки между маркерами
    // и подключение watch.js; app.js обращается к BelkaWatch опционально.
    let mut out = source.to_string();
    loop {
        let Some(start) = out.find("<!-- belka-watch:start -->") else {
            break;
        };
        let Some(rel_end) = out[start..].find("<!-- belka-watch:end -->") else {
            break;
        };
        let end = start + rel_end + "<!-- belka-watch:end -->".len();
        out.replace_range(start..end, "");
    }
    out.lines()
        .filter(|line| !line.contains("watch.js"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn main() {
    let path = "static/index.html";
    println!("cargo:rerun-if-changed={path}");
    let source = fs::read_to_string(path).expect("read index.html");
    let source = if env::var_os("CARGO_FEATURE_WATCH").is_some() {
        source
    } else {
        strip_watch_blocks(&source)
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    // Лимит символов сообщения подставляет web.rs в рантайме из настроек
    // экземпляра (токен {{MESSAGE_LIMIT}} остаётся в раздаваемой странице).
    fs::write(out.join("index.html"), source).expect("write index.html");
}
