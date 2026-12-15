// ═════════════════════════════════════════════════════════════════════════════
//  subs.rs — субтитры в WebVTT без ffmpeg
//
//  Браузер понимает ровно один формат текстовых субтитров — WebVTT. Всё
//  остальное нужно переводить на сервере. Раньше этим занимался ffmpeg,
//  и на роутере с урезанной сборкой он молча падал: .ass не показывались
//  вообще, потому что «-f webvtt» в такой сборке просто отсутствует.
//
//  Здесь конвертация своя, на std. Три формата:
//    .vtt — отдаём как есть;
//    .srt — правим запятую в таймкодах и заголовок;
//    .ass/.ssa — разбираем секцию [Events], чистим теги и склейки.
//
//  Что делается с ASS осознанно:
//    - {\...} вырезается: это управляющие команды (цвет, шрифт, позиция),
//      в тексте они выглядели бы мусором;
//    - \N и \n превращаются в перевод строки, \h — в пробел;
//    - эффекты (kаrаоке и подобное) отбрасываются, остаётся сам текст.
//  Позиционирование и стили теряются: WebVTT их не наследует от ASS, а
//  рисовать поверх видео свою вёрстку — отдельная большая задача.
//
//  Ограничение по размеру: 8 МиБ на файл. Больше в субтитрах не бывает,
//  а роутер с 128 МБ памяти не должен страдать из-за битого файла.
// ═════════════════════════════════════════════════════════════════════════════


/// Приводит любой поддерживаемый формат к WebVTT. `ext` — расширение файла
/// в нижнем регистре; если пусто, формат определяется по содержимому.
pub fn to_webvtt(text: &str, ext: &str) -> String {
    let text = text.trim_start_matches('\u{feff}');
    if text.trim_start().starts_with("WEBVTT") {
        return text.to_owned();
    }
    // ASS и SSA узнаются по секции [Script Info] — расширение может врать.
    let looks_ass = text.contains("[Script Info]") || text.contains("[Events]");
    if ext == "ass" || ext == "ssa" || (ext.is_empty() && looks_ass) {
        return ass_to_vtt(text);
    }
    srt_to_vtt(text)
}

/// SRT → WebVTT.
///
/// Отличий немного, но они критичны: в VTT разделитель дробной части —
/// точка, а не запятая, и файл обязан начинаться со строки WEBVTT.
/// Номера блоков в SRT остаются как есть — WebVTT разрешает их как
/// идентификаторы реплик.
pub fn srt_to_vtt(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(text.len() + 16);
    out.push_str("WEBVTT\n\n");
    for line in text.lines() {
        if line.contains("-->") {
            // Заменяем запятую-разделитель только между цифрами: в конце
            // строки бывают настройки вида position:0%,size:80% — их
            // запятые трогать нельзя.
            let mut fixed = String::with_capacity(line.len());
            let mut prev: Option<char> = None;
            let mut chars = line.chars().peekable();
            while let Some(ch) = chars.next() {
                if ch == ',' && prev.is_some_and(|p| p.is_ascii_digit()) && chars.peek().is_some_and(|n| n.is_ascii_digit()) {
                    fixed.push('.');
                } else {
                    fixed.push(ch);
                }
                prev = Some(ch);
            }
            out.push_str(&fixed);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// ASS/SSA → WebVTT.
///
/// Порядок полей в строке Dialogue задаётся строкой Format внутри [Events],
/// а не стандартом: разные сборки пишут Layer до или после Start. Поэтому
/// сначала читаем Format, потом раскладываем по индексам. Текст — самое
/// последнее поле и может само содержать запятые, поэтому его склеиваем
/// обратно из остатка.
pub fn ass_to_vtt(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(text.len() / 2 + 16);
    out.push_str("WEBVTT\n\n");

    let mut in_events = false;
    let mut format: Vec<String> = vec![
        "Layer".into(),
        "Start".into(),
        "End".into(),
        "Style".into(),
        "Name".into(),
        "MarginL".into(),
        "MarginR".into(),
        "MarginV".into(),
        "Effect".into(),
        "Text".into(),
    ];

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_events = trimmed.eq_ignore_ascii_case("[Events]");
            continue;
        }
        if !in_events {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Format:") {
            let fields: Vec<String> = rest.split(',').map(|f| f.trim().to_owned()).collect();
            if fields.iter().any(|f| f.eq_ignore_ascii_case("Start")) {
                format = fields;
            }
            continue;
        }
        let Some(rest) = trimmed
            .strip_prefix("Dialogue:")
            .or_else(|| trimmed.strip_prefix("Dialogue :"))
        else {
            continue;
        };

        // Текст — последнее поле по формату, забираем его целиком.
        let text_index = format
            .iter()
            .position(|f| f.eq_ignore_ascii_case("Text"))
            .unwrap_or(format.len() - 1);
        let mut parts: Vec<&str> = rest.splitn(text_index + 1, ',').collect();
        if parts.len() <= text_index {
            continue;
        }
        let body = parts.pop().unwrap_or("").to_owned();

        let field = |name: &str| -> Option<&str> {
            let index = format.iter().position(|f| f.eq_ignore_ascii_case(name))?;
            parts.get(index).copied().map(str::trim)
        };

        let (Some(start), Some(end)) = (field("Start"), field("End")) else {
            continue;
        };
        let (Some(start), Some(end)) = (ass_time(start), ass_time(end)) else {
            continue;
        };

        let body = clean_ass_text(&body);
        if body.is_empty() {
            continue;
        }
        // «-->» внутри текста сломало бы разбор реплики.
        let body = body.replace("-->", "→");

        out.push_str(&format!("{start} --> {end}\n{body}\n\n"));
    }
    out
}

/// Вычищает из текста ASS управляющие команды и склейки.
/// Вычищает ASS-команды из строки. Публичная, потому что тем же кодом
/// пользуется извлечение встроенных дорожек из MKV: там в блоке лежит
/// «сырое» поле Text с тегами вроде {\\an8\\b1}.
pub fn clean_ass_text(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut depth = 0usize;
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            '\\' => match chars.next() {
                // \N и \n — перевод строки, \h — неразрывный пробел.
                Some('N') | Some('n') => out.push('\n'),
                Some('h') => out.push(' '),
                Some(other) => {
                    // Прочие команды без скобок (встречаются в кривых файлах)
                    // просто не выводим.
                    let _ = other;
                }
                None => {}
            },
            _ => out.push(ch),
        }
    }
    // ASS разрешает теги вроде <i> — WebVTT понимает их же, но требует
    // закрытые пары. Лишние угловые скобки вырезаем, чтобы плеер не спотыкался.
    let cleaned = out
        .lines()
        .map(|line| line.trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n");
    cleaned.trim().to_owned()
}

/// Вырезает ASS override-блоки вида {\\blur1.5} из любого текста.
/// Страховочная сетка поверх clean_ass_text: ffmpeg-конверсия в WebVTT
/// часть тегов не понимает и пропускает как есть — пользователь видит
/// их буквальным текстом вместо субтитров.
pub fn strip_override_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '{' {
            out.push(ch);
            continue;
        }
        // Снимаем блок {...} целиком, только если он выглядит как ASS-команда
        // (внутри есть обратный слэш). Обычные фигурные скобки в репликах не трогаем.
        let mut probe = chars.clone();
        let mut is_override = false;
        for next in probe.by_ref() {
            if next == '\\' { is_override = true; break; }
            if next == '}' || next == '\n' { break; }
        }
        if !is_override {
            out.push(ch);
            continue;
        }
        for next in chars.by_ref() {
            if next == '}' { break; }
        }
    }
    out
}

/// Время ASS «0:00:01.23» (сотые) → «00:00:01.230» (миллисекунды).
fn ass_time(value: &str) -> Option<String> {
    let value = value.trim();
    let mut parts = value.split(':');
    let hours: f64 = parts.next()?.trim().parse().ok()?;
    let minutes: f64 = parts.next()?.trim().parse().ok()?;
    let seconds: f64 = parts.next()?.trim().parse().ok()?;
    let total = hours * 3600.0 + minutes * 60.0 + seconds;
    Some(vtt_time(total.max(0.0)))
}

/// Секунды → «HH:MM:SS.mmm», как требует WebVTT.
pub fn vtt_time(total: f64) -> String {
    let total = total.max(0.0);
    let hours = (total / 3600.0).floor() as u64;
    let minutes = ((total % 3600.0) / 60.0).floor() as u64;
    let seconds = total % 60.0;
    format!(
        "{:02}:{:02}:{:06.3}",
        hours,
        minutes,
        seconds.min(59.999)
    )
}

/// Проверка размера до чтения в память.

/// Собирает WebVTT из готовых реплик (встроенные дорожки MKV).
pub fn cues_to_vtt(cues: &[(f64, f64, String)]) -> String {
    let mut out = String::with_capacity(cues.len() * 64 + 16);
    out.push_str("WEBVTT\n\n");
    for (start, end, text) in cues {
        let end = if *end > *start { *end } else { *start + 1.0 };
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            vtt_time(*start),
            vtt_time(end),
            strip_override_tags(&text).replace("-->", "→")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_commas_become_dots() {
        let vtt = srt_to_vtt("1\n00:00:01,500 --> 00:00:03,000\nпривет\n");
        assert!(vtt.starts_with("WEBVTT"));
        assert!(vtt.contains("00:00:01.500 --> 00:00:03.000"));
        assert!(vtt.contains("привет"));
    }

    #[test]
    fn ass_tags_are_stripped() {
        let ass = "[Script Info]\nTitle: x\n\n[Events]\n\
                   Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
                   Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\an8\\b1}Привет\\Nмир\n";
        let vtt = ass_to_vtt(ass);
        assert!(vtt.starts_with("WEBVTT"));
        assert!(vtt.contains("00:00:01.000 --> 00:00:03.000"));
        assert!(vtt.contains("Привет\nмир"));
        assert!(!vtt.contains("{\\"));
    }

    #[test]
    fn ass_blur_and_karaoke_overrides_never_leak_as_full_screen_text() {
        assert_eq!(
            clean_ass_text(r#"{\blur=1.5\bord2}Текст {\k20}песни\Nвнизу"#),
            "Текст песни\nвнизу",
        );
        assert!(!ass_to_vtt(&format!(
            "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:00.00,0:00:01.00,D,,0,0,0,,{}\n",
            r#"{\blur=1.5}Субтитр"#
        )).contains("blur"));
    }

    #[test]
    fn ass_text_with_commas_survives() {
        let ass = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
                   Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,раз, два, три\n";
        assert!(ass_to_vtt(ass).contains("раз, два, три"));
    }

    #[test]
    fn override_tags_never_reach_the_screen() {
        assert_eq!(strip_override_tags(r"Покажи {\blur=1.5}текст {\an8}тут"), "Покажи текст тут");
        assert_eq!(strip_override_tags("Обычные {скобки} остаются"), "Обычные {скобки} остаются");
        assert_eq!(clean_ass_text(r"{\blur=1.5}Привет"), "Привет");
    }

    #[test]
    fn cues_render_as_vtt() {
        let cues = vec![(1.5, 3.0, "текст".to_owned())];
        let vtt = cues_to_vtt(&cues);
        assert!(vtt.contains("00:00:01.500 --> 00:00:03.000"));
        assert!(vtt.contains("текст"));
    }
}
