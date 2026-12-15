// ═════════════════════════════════════════════════════════════════════════════
//  mkv.rs — нативное чтение Matroska/WebM без ffmpeg/ffprobe
//
//  Зачем этот файл существует.
//
//  Раньше всё держалось на ffprobe и ffmpeg. На роутере они либо не стоят,
//  либо собраны без нужных частей (нет muxer webvtt, нет кодеков). Внешне
//  это выглядело так: встроенные субтитры «не работают», .ass «не работает»,
//  озвучки «не работают», и никакой ошибки — просто пустые списки в меню,
//  потому что ffprobe вернул пустоту, а ffmpeg не смог переложить поток.
//
//  Здесь MKV разбирается напрямую: EBML — это вложенные элементы
//  «идентификатор + длина + данные». Никаких внешних программ, никаких
//  крейтов. Только std.
//
//  Что даёт:
//    probe()          — длительность, кодеки, список аудио- и субдорожек;
//    subtitle_text()  — текст встроенной субдорожки (ASS/SSA/UTF8/VTT);
//    audio_stream()   — звук выбранной дорожки в формате, который понимает
//                       браузер (ADTS для AAC, сырой MP3, FLAC как есть).
//
//  Ограничение, о котором надо знать: AC3, E-AC3 и DTS браузеры не
//  декодируют вообще. Такие дорожки показываются в списке, но при выборе
//  отдают понятную ошибку, а не молчание.
// ═════════════════════════════════════════════════════════════════════════════

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

// ── идентификаторы EBML, которые нам нужны ──────────────────────────────────
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_INFO: u32 = 0x1549_A966;
const ID_TIMECODE_SCALE: u32 = 0x2AD7_B1;
const ID_DURATION: u32 = 0x4489;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_CODEC_ID: u32 = 0x86;
const ID_LANGUAGE: u32 = 0x22B5_9C;
const ID_NAME: u32 = 0x536E;
const ID_CODEC_PRIVATE: u32 = 0x63A2;
const ID_AUDIO: u32 = 0xE1;
const ID_SAMPLING_FREQUENCY: u32 = 0xB5;
const ID_CHANNELS: u32 = 0x9F;
const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_TIMECODE: u32 = 0xE7;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_BLOCK_DURATION: u32 = 0x9B;

pub const KIND_VIDEO: u64 = 1;
pub const KIND_AUDIO: u64 = 2;
pub const KIND_SUBTITLE: u64 = 17;

const TRACK_VIDEO: u64 = KIND_VIDEO;
const TRACK_AUDIO: u64 = KIND_AUDIO;
const TRACK_SUBTITLE: u64 = KIND_SUBTITLE;

/// Описание одной дорожки — то же, чем раньше занимался ffprobe.
#[derive(Clone, Debug, Default)]
pub struct Track {
    pub number: u64,      // номер дорожки внутри MKV (не индекс ffprobe)
    pub kind: u64,        // 1 видео, 2 звук, 17 субтитры
    pub codec_id: String, // как в файле: A_AAC, S_TEXT/ASS, V_MPEG4/ISO/AVC
    pub codec: String,    // имя в стиле ffprobe: aac, ass, h264
    pub language: String,
    pub name: String,
    pub private: Vec<u8>, // CodecPrivate: для AAC это AudioSpecificConfig
    pub sample_rate: u32,
    pub channels: u16,
    pub text: bool,       // субтитры, которые можно превратить в текст
}

/// Итог разбора заголовка файла.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    pub duration: f64,
    pub video_codec: String,
    pub tracks: Vec<Track>,
    timecode_scale: f64,
}

impl Probe {
    pub fn subtitle_tracks(&self) -> Vec<&Track> {
        self.tracks.iter().filter(|t| t.kind == TRACK_SUBTITLE).collect()
    }

    /// Аудиодорожки. Нужен только тестам выбора озвучки: они звали этот
    /// метод, а его не было, поэтому `cargo test` не собирался вовсе. В
    /// рабочей сборке не используется — отсюда `cfg(test)`, чтобы не тянуть
    /// dead_code в релиз.
    #[cfg(test)]
    pub fn audio_tracks(&self) -> Vec<&Track> {
        self.tracks.iter().filter(|t| t.kind == TRACK_AUDIO).collect()
    }
}

/// Один блок (кусок данных) дорожки, вытащенный из кластера.
struct BlockData {
    // Поле заполняется при разборе блока и нужно для отладки формата;
    // в логике выбора дорожки оно не участвует.
    #[allow(dead_code)]
    track: u64,
    time_ms: f64, // абсолютное время начала, уже с учётом TimecodeScale
    duration_ms: f64,
    payload: Vec<u8>,
    laced: Vec<Vec<u8>>,
}

/// Чтение элемента EBML: идентификатор, длина, позиция данных.
struct Element {
    id: u32,
    size: u64,
    data_at: u64,
}

/// Разбирает vint. `keep_marker` — для идентификаторов маркер длины входит
/// в значение, для длин — нет. Это не прихоть: так устроен сам формат.
fn read_vint(buf: &[u8], pos: usize, keep_marker: bool) -> Option<(u64, usize)> {
    let first = *buf.get(pos)?;
    if first == 0 {
        return None;
    }
    let length = first.leading_zeros() as usize + 1;
    if length > 8 || pos + length > buf.len() {
        return None;
    }
    // Для длин маркерные биты отбрасываются. Считаем в u16: сдвиг u8 на 8
    // при восьмибайтовом vint — это переполнение, а таких чисел в файле
    // полно у больших кластеров.
    let mut value = if keep_marker {
        first as u64
    } else {
        (first as u16 & (0xFFu16 >> length)) as u64
    };
    for i in 1..length {
        value = (value << 8) | buf[pos + i] as u64;
    }
    Some((value, length))
}

/// Читает следующий элемент из буфера. Возвращает None, если данных мало.
fn next_element(buf: &[u8], pos: usize) -> Option<Element> {
    let (id, id_len) = read_vint(buf, pos, true)?;
    let (size, size_len) = read_vint(buf, pos + id_len, false)?;
    // «неизвестный размер» — все единицы; встречается у Segment и Cluster.
    let unknown = size == (1u64 << (7 * size_len as u32)) - 1;
    Some(Element {
        id: id as u32,
        size: if unknown { u64::MAX } else { size },
        data_at: (pos + id_len + size_len) as u64,
    })
}

/// Ищет дочерние элементы внутри диапазона файла.
///
/// Тонкость, на которой легко обжечься: смещения в буфере локальные, а
/// позиции данных в файле — абсолютные. Раньше они путались, и вложенный
/// разбор (Segment → Info/Tracks) молча не находил ничего: файл читался,
/// а список дорожек оставался пустым.
fn children(file: &mut File, start: u64, end: u64) -> std::io::Result<Vec<Element>> {
    let mut out = Vec::new();
    if end <= start {
        return Ok(out);
    }
    // Больше 8 МиБ заголовка не бывает; ограничение защищает память.
    let span = (end - start).min(8 * 1024 * 1024);
    let mut buf = vec![0u8; span as usize];
    file.seek(SeekFrom::Start(start))?;
    let mut read = 0usize;
    while read < buf.len() {
        let n = file.read(&mut buf[read..])?;
        if n == 0 {
            break;
        }
        read += n;
    }
    buf.truncate(read);

    let mut local = 0usize;
    while local < buf.len() {
        let Some(parsed) = next_element(&buf, local) else {
            break;
        };
        let data_at = start + parsed.data_at;
        let size = if parsed.size == u64::MAX {
            end.saturating_sub(data_at)
        } else {
            parsed.size
        };
        out.push(Element {
            id: parsed.id,
            size,
            data_at,
        });
        let next = data_at.saturating_add(size);
        if next <= start + local as u64 || next > end {
            break;
        }
        local = (next - start) as usize;
    }
    Ok(out)
}

fn read_bytes(file: &mut File, at: u64, len: u64) -> std::io::Result<Vec<u8>> {
    let len = len.min(4 * 1024 * 1024) as usize;
    let mut buf = vec![0u8; len];
    file.seek(SeekFrom::Start(at))?;
    let mut read = 0;
    while read < len {
        let n = file.read(&mut buf[read..])?;
        if n == 0 {
            break;
        }
        read += n;
    }
    buf.truncate(read);
    Ok(buf)
}

fn read_u64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |acc, byte| (acc << 8) | *byte as u64)
}

fn read_f64(bytes: &[u8]) -> f64 {
    match bytes.len() {
        4 => f32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64,
        8 => f64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]),
        _ => 0.0,
    }
}

/// Имя кодека в стиле ffprobe: на него завязан весь остальной код
/// (определение HEVC, список «текстовых» субтитров, подписи в меню).
fn codec_name(codec_id: &str) -> String {
    let name = match codec_id {
        "V_MPEG4/ISO/AVC" => "h264",
        "V_MPEGH/ISO/HEVC" => "hevc",
        "V_AV1" => "av1",
        "V_VP9" => "vp9",
        "V_VP8" => "vp8",
        "V_MPEG4/ISO/ASP" => "mpeg4",
        "V_MPEG2" => "mpeg2video",
        "A_AAC" => "aac",
        "A_AAC/MPEG4/LC" => "aac",
        "A_MPEG/L3" => "mp3",
        "A_MPEG/L2" => "mp2",
        "A_FLAC" => "flac",
        "A_OPUS" => "opus",
        "A_VORBIS" => "vorbis",
        "A_AC3" => "ac3",
        "A_EAC3" => "eac3",
        "A_DTS" => "dts",
        "A_PCM/INT/LIT" => "pcm_s16le",
        "S_TEXT/UTF8" => "subrip",
        "S_TEXT/ASS" => "ass",
        "S_TEXT/SSA" => "ssa",
        "S_TEXT/WEBVTT" | "D_WEBVTT/SUBTITLES" | "D_WEBVTT/CAPTIONS" => "webvtt",
        "S_HDMV/PGS" => "hdmv_pgs_subtitle",
        "S_VOBSUB" => "dvd_subtitle",
        _ => return codec_id.to_ascii_lowercase(),
    };
    name.to_owned()
}

/// Текстовые субдорожки — те, которые можно отдать браузеру как WebVTT.
fn is_text_subtitle(codec: &str) -> bool {
    matches!(codec, "subrip" | "ass" | "ssa" | "webvtt" | "text" | "mov_text")
}

// ── разбор заголовка ────────────────────────────────────────────────────────

/// Читает Segment → Info и Tracks. Кластеры не трогает: для списка дорожек
/// и длительности они не нужны, а чтение кластеров на флешке — это уже
/// мегабайты.
pub fn probe(path: &Path) -> std::io::Result<Probe> {
    let mut file = File::open(path)?;
    let total = file.metadata()?.len();
    let root = children(&mut file, 0, total)?;

    let mut probe = Probe::default();
    let mut timecode_scale = 1_000_000u64; // наносекунды на тик, по умолчанию 1 мс

    for element in &root {
        if element.id != ID_SEGMENT {
            continue;
        }
        let end = if element.size == u64::MAX {
            total
        } else {
            element.data_at + element.size
        };
        let segment = children(&mut file, element.data_at, end)?;

        for child in &segment {
            match child.id {
                ID_INFO => {
                    let info = children(&mut file, child.data_at, child.data_at + child.size)?;
                    for field in &info {
                        let bytes = read_bytes(&mut file, field.data_at, field.size)?;
                        match field.id {
                            ID_TIMECODE_SCALE => timecode_scale = read_u64(&bytes).max(1),
                            ID_DURATION => {
                                probe.duration = read_f64(&bytes) * timecode_scale as f64
                                    / 1_000_000_000.0;
                            }
                            _ => {}
                        }
                    }
                }
                ID_TRACKS => {
                    let tracks = children(&mut file, child.data_at, child.data_at + child.size)?;
                    for entry in tracks.iter().filter(|t| t.id == ID_TRACK_ENTRY) {
                        let fields =
                            children(&mut file, entry.data_at, entry.data_at + entry.size)?;
                        let mut track = Track::default();
                        for field in fields {
                            let bytes = read_bytes(&mut file, field.data_at, field.size)?;
                            match field.id {
                                ID_TRACK_NUMBER => track.number = read_u64(&bytes),
                                ID_TRACK_TYPE => track.kind = read_u64(&bytes),
                                ID_CODEC_ID => {
                                    track.codec_id =
                                        String::from_utf8_lossy(&bytes).trim_end_matches('\0')
                                            .to_owned();
                                }
                                ID_LANGUAGE => {
                                    track.language =
                                        String::from_utf8_lossy(&bytes).trim_end_matches('\0')
                                            .to_owned();
                                }
                                ID_NAME => {
                                    track.name = String::from_utf8_lossy(&bytes)
                                        .trim_end_matches('\0')
                                        .to_owned();
                                }
                                ID_CODEC_PRIVATE => track.private = bytes,
                                ID_AUDIO => {
                                    for audio in children(&mut file, field.data_at, field.data_at + field.size)? {
                                        let value = read_bytes(&mut file, audio.data_at, audio.size)?;
                                        match audio.id {
                                            ID_SAMPLING_FREQUENCY => track.sample_rate = read_f64(&value).round() as u32,
                                            ID_CHANNELS => track.channels = read_u64(&value) as u16,
                                            _ => {}
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        if track.number == 0 {
                            continue;
                        }
                        track.codec = codec_name(&track.codec_id);
                        track.text = track.kind == TRACK_SUBTITLE && is_text_subtitle(&track.codec);
                        if track.kind == TRACK_VIDEO && probe.video_codec.is_empty() {
                            probe.video_codec = track.codec.clone();
                        }
                        probe.tracks.push(track);
                    }
                }
                _ => {}
            }
        }
        break; // один Segment — остальное не нужно
    }

    if probe.duration == 0.0 {
        probe.duration = estimate_duration(path).unwrap_or(0.0);
    }
    probe.timecode_scale = timecode_scale as f64;
    Ok(probe)
}

/// Грубая оценка длительности, если в заголовке её нет: по последнему
/// кластеру. Нужна редко, но лучше, чем ноль.
fn estimate_duration(path: &Path) -> Option<f64> {
    let size = std::fs::metadata(path).ok()?.len();
    let mut file = File::open(path).ok()?;
    let tail_at = size.saturating_sub(1024 * 1024);
    let tail = read_bytes(&mut file, tail_at, size - tail_at).ok()?;
    let mut last = None;
    let mut pos = 0usize;
    while pos < tail.len() {
        let Some(element) = next_element(&tail, pos) else {
            break;
        };
        if element.id == ID_TIMECODE && element.size <= 8 {
            let at = element.data_at as usize;
            let end = at + element.size as usize;
            if end <= tail.len() {
                last = Some(read_u64(&tail[at..end]) as f64);
            }
        }
        if element.size == u64::MAX {
            break;
        }
        pos = (element.data_at + element.size) as usize;
        if pos as u64 <= element.data_at {
            break;
        }
    }
    last.map(|ms| ms / 1000.0)
}

// ── блоки ───────────────────────────────────────────────────────────────────

/// Раскладывает lacing: в одном SimpleBlock может лежать несколько кадров.
///
/// Формат допускает три способа упаковки нескольких кадров в один блок:
///   нет lacing  — весь блок это один кадр;
///   Xiph        — длины идут подряд, каждая как набор байт, пока не
///                 встретится значение меньше 255;
///   фиксированная — все кадры одного размера, остаток делится поровну;
///   EBML        — длины кодируются vint, начиная со второй — как разница
///                 с предыдущей. Для наших задач (звук и субтитры) разница
///                 почти всегда нулевая, поэтому читаем как обычные длины.
fn split_lacing(payload: &[u8], flags: u8) -> Vec<Vec<u8>> {
    let lacing = (flags >> 1) & 0x03;
    if lacing == 0 {
        return vec![payload.to_vec()];
    }
    let Some(&count_byte) = payload.first() else {
        return Vec::new();
    };
    let count = count_byte as usize + 1;
    let mut pos = 1;

    // Фиксированный размер: кадры равные, делим остаток.
    if lacing == 2 {
        let rest = payload.len().saturating_sub(pos);
        if rest % count != 0 { return Vec::new(); }
        let each = rest / count;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let start = pos + i * each;
            let end = if i + 1 == count {
                payload.len()
            } else {
                start + each
            };
            out.push(payload[start..end].to_vec());
        }
        return out;
    }

    let mut sizes = Vec::with_capacity(count.saturating_sub(1));
    for index in 0..count.saturating_sub(1) {
        if lacing == 1 {
            // Xiph: сумма байт 255, пока не встретится байт меньше 255.
            let mut size = 0usize;
            loop {
                let Some(&byte) = payload.get(pos) else {
                    return Vec::new();
                };
                pos += 1;
                size += byte as usize;
                if byte != 255 {
                    break;
                }
            }
            sizes.push(size);
        } else {
            let Some((size, len)) = read_vint(payload, pos, false) else {
                return Vec::new();
            };
            pos += len;
            let size = if index == 0 { size as i64 } else {
                let bias = (1_i64 << (len * 7 - 1)) - 1;
                sizes[index - 1] as i64 + size as i64 - bias
            };
            if size < 0 || size as u64 > payload.len() as u64 { return Vec::new(); }
            sizes.push(size as usize);
        }
    }

    let mut out = Vec::with_capacity(count);
    for size in sizes {
        let Some(end) = pos.checked_add(size).filter(|end| *end <= payload.len()) else { return Vec::new() };
        out.push(payload[pos..end].to_vec());
        pos = end;
        if pos >= payload.len() {
            break;
        }
    }
    if pos < payload.len() {
        out.push(payload[pos..].to_vec());
    }
    if out.len() != count { return Vec::new(); }
    if out.is_empty() {
        out.push(payload.to_vec());
    }
    out
}

/// Обходит кластеры и собирает блоки указанной дорожки.
/// `limit` — сколько блоков максимум брать (защита от чтения гигабайтов).
fn collect_blocks(
    path: &Path,
    track_number: u64,
    limit: usize,
    timecode_scale: f64,
) -> std::io::Result<Vec<BlockData>> {
    let mut out = Vec::new();
    iterate_blocks(path, track_number, limit, timecode_scale, &mut |block| {
        out.push(block);
        Ok(())
    })?;
    Ok(out)
}

/// То же, но блоки отдаются по одному в колбэк и не копятся в памяти.
/// Извлечение звука на роутере с 512 МБ RAM обязано идти потоком: весь
/// трек в Vec — это сотни мегабайт и гарантированный OOM-killer.
fn iterate_blocks<F>(
    path: &Path,
    track_number: u64,
    limit: usize,
    timecode_scale: f64,
    on_block: &mut F,
) -> std::io::Result<()>
where
    F: FnMut(BlockData) -> std::io::Result<()>,
{
    let mut file = File::open(path)?;
    let total = file.metadata()?.len();
    let root = children(&mut file, 0, total)?;
    let mut count = 0usize;

    for element in &root {
        if element.id != ID_SEGMENT {
            continue;
        }
        let end = if element.size == u64::MAX {
            total
        } else {
            element.data_at + element.size
        };
        // Кластеры идём по одному: так не читаем весь файл в память.
        let mut pos = element.data_at;
        let mut cluster_time = 0f64;
        while pos < end {
            // 12 байт, а не 4: идентификатор кластера занимает 4, и ещё до
            // восьми уходит на его длину. С четырьмя разбор спотыкался на
            // первом же кластере и возвращал ноль блоков.
            let chunk = read_bytes(&mut file, pos, 12)?;
            let Some(header) = next_element(&chunk, 0) else {
                break;
            };
            // next_element считает от начала буфера, поэтому позиция данных
            // в файле — это pos + смещение внутри chunk.
            let data_at = pos + header.data_at;
            let size = if header.size == u64::MAX {
                end.saturating_sub(data_at)
            } else {
                header.size
            };
            if header.id == ID_CLUSTER {
                let cluster_end = (data_at + size).min(end);
                let mut inner = data_at;
                while inner < cluster_end {
                    let header_bytes = read_bytes(&mut file, inner, (cluster_end - inner).min(12))?;
                    let Some(child) = next_element(&header_bytes, 0) else {
                        break;
                    };
                    let data_start = inner + child.data_at;
                    let Some(data_end) = data_start.checked_add(child.size).filter(|end| *end <= cluster_end) else { break };
                    match child.id {
                        ID_TIMECODE if child.size <= 8 => {
                            cluster_time = read_u64(&read_bytes(&mut file, data_start, child.size)?) as f64;
                        }
                        ID_SIMPLE_BLOCK | ID_BLOCK if child.size <= 2 * 1024 * 1024 => {
                            // Read the track number before loading any frame; otherwise
                            // extracting audio would also read the entire video.
                            let prefix = read_bytes(&mut file, data_start, child.size.min(8))?;
                            if read_vint(&prefix, 0, false).is_none_or(|(track, _)| track != track_number) {
                                inner = data_end;
                                continue;
                            }
                            let raw = read_bytes(&mut file, data_start, child.size)?;
                            if let Some(block) =
                                parse_block(&raw, 0.0, cluster_time, timecode_scale, track_number)
                            {
                                count += 1;
                                on_block(block)?;
                                if count >= limit {
                                    return Ok(());
                                }
                            }
                        }
                        ID_BLOCK_GROUP if child.size <= 2 * 1024 * 1024 => {
                            // В группе Block + BlockDuration.
                            let group = read_bytes(&mut file, data_start, child.size)?;
                            let mut gpos = 0usize;
                            let mut duration = 0f64;
                            let mut block_bytes: Option<Vec<u8>> = None;
                            while gpos < group.len() {
                                let Some(field) = next_element(&group, gpos) else {
                                    break;
                                };
                                let fstart = field.data_at as usize;
                                let fend = (fstart as u64 + field.size) as usize;
                                if fend > group.len() {
                                    break;
                                }
                                match field.id {
                                    ID_BLOCK_DURATION => {
                                        duration = read_u64(&group[fstart..fend]) as f64;
                                    }
                                    ID_BLOCK => {
                                        block_bytes = Some(group[fstart..fend].to_vec());
                                    }
                                    _ => {}
                                }
                                gpos = fend;
                            }
                            if let Some(raw) = block_bytes
                                && let Some(block) = parse_block(
                                    &raw,
                                    duration,
                                    cluster_time,
                                    timecode_scale,
                                    track_number,
                                )
                            {
                                count += 1;
                                on_block(block)?;
                                if count >= limit {
                                    return Ok(());
                                }
                            }
                        }
                        _ => {}
                    }
                    inner = data_end;
                }
            }
            if size == 0 {
                break;
            }
            pos = data_at + size;
        }
    }
    Ok(())
}

/// Разбирает тело блока: номер дорожки, относительное время, флаги, данные.
fn parse_block(
    raw: &[u8],
    duration: f64,
    cluster_time: f64,
    timecode_scale: f64,
    want: u64,
) -> Option<BlockData> {
    let (track, len) = read_vint(raw, 0, false)?;
    if track != want {
        return None;
    }
    if raw.len() < len + 3 {
        return None;
    }
    let relative = i16::from_be_bytes([raw[len], raw[len + 1]]);
    let flags = raw[len + 2];
    let payload = &raw[len + 3..];
    let mut frames = split_lacing(payload, flags).into_iter();
    let payload = frames.next().unwrap_or_default();
    if payload.is_empty() { return None; }
    let millis = timecode_scale / 1_000_000.0; // тик → миллисекунды
    Some(BlockData {
        track,
        time_ms: (cluster_time + relative as f64) * millis,
        duration_ms: duration * millis,
        payload,
        laced: frames.collect(),
    })
}

// ── субтитры ────────────────────────────────────────────────────────────────

/// Достаёт текст встроенной субдорожки и отдаёт список «время + текст».
/// Стили и позиционирование ASS теряются осознанно: браузеру нужен WebVTT,
/// а не картинка. Форматирование внутри строки ({\an8} и подобное)
/// вычищает subs::ass_to_vtt.
/// Разбирает один кадр ASS/SSA из Matroska.
///
/// Формат кадра в MKV — НЕ полная строка Dialogue: это
/// `Order,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text` (9 полей,
/// времён внутри нет — они в заголовке блока и BlockDuration). Раньше код
/// резал кадр по Format из CodecPrivate (10 полей со Start/End): обычные
/// реплики терялись молча, а запятые в тексте (например в {\pos(480,300)})
/// уезжали в Text обрезанными — «300)}…» на экране.
/// Часть muxer-ов пишет кадры полным форматом Dialogue — его узнаём по
/// временам во 2-м и 3-м полях и разбираем по Format из заголовка.
struct AssFrame {
    duration_hint_ms: Option<f64>,
    layer: String,
    style: String,
    name: String,
    margin_l: String,
    margin_r: String,
    margin_v: String,
    effect: String,
    text: String,
}

fn looks_like_time(token: &str) -> bool {
    let parts: Vec<&str> = token.trim().split(':').collect();
    parts.len() == 3
        && parts.iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

fn parse_ass_frame(frame: &str, private: &[u8]) -> Option<AssFrame> {
    let body = frame.strip_prefix("Dialogue:").unwrap_or(frame).trim_start_matches(' ');
    let head: Vec<&str> = body.splitn(3, ',').collect();
    let is_full = head.len() == 3 && looks_like_time(head[1]) && looks_like_time(head[2]);
    if is_full {
        // Полный Dialogue: поля по Format из CodecPrivate.
        let header = String::from_utf8_lossy(private);
        let mut format: Vec<String> = ["Layer", "Start", "End", "Style", "Name", "MarginL", "MarginR", "MarginV", "Effect", "Text"]
            .iter().map(|field| field.to_string()).collect();
        for line in header.lines() {
            if let Some(rest) = line.trim().strip_prefix("Format:") {
                let fields: Vec<String> = rest.split(',').map(|field| field.trim().to_owned()).collect();
                if fields.iter().any(|field| field.eq_ignore_ascii_case("Text"))
                    && fields.iter().any(|field| field.eq_ignore_ascii_case("Start")) {
                    format = fields;
                }
            }
        }
        let fields: Vec<&str> = body.splitn(format.len(), ',').collect();
        if fields.len() < format.len() { return None; }
        let get = |name: &str| -> String {
            format.iter().position(|field| field.eq_ignore_ascii_case(name))
                .map(|index| fields[index].trim().to_owned())
                .unwrap_or_default()
        };
        let hint = (|| {
            let parse = |value: &str| -> Option<f64> {
                let parts: Vec<&str> = value.trim().split(':').collect();
                if parts.len() != 3 { return None; }
                Some(parts[0].parse::<f64>().ok()? * 3600.0 + parts[1].parse::<f64>().ok()? * 60.0 + parts[2].parse::<f64>().ok()?)
            };
            let start = parse(&get("Start"))?;
            let end = parse(&get("End"))?;
            (end > start).then_some((end - start) * 1000.0)
        })();
        return Some(AssFrame {
            duration_hint_ms: hint,
            layer: get("Layer"),
            style: get("Style"),
            name: get("Name"),
            margin_l: get("MarginL"),
            margin_r: get("MarginR"),
            margin_v: get("MarginV"),
            effect: get("Effect"),
            text: get("Text"),
        });
    }
    // Укороченный Matroska-формат: Order,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text
    let fields: Vec<&str> = body.splitn(9, ',').collect();
    if fields.len() < 9 { return None; }
    Some(AssFrame {
        duration_hint_ms: None,
        layer: fields[1].trim().to_owned(),
        style: fields[2].trim().to_owned(),
        name: fields[3].trim().to_owned(),
        margin_l: fields[4].trim().to_owned(),
        margin_r: fields[5].trim().to_owned(),
        margin_v: fields[6].trim().to_owned(),
        effect: fields[7].trim().to_owned(),
        text: fields[8].to_owned(),
    })
}

pub fn subtitle_cues(path: &Path, track_number: u64) -> std::io::Result<Vec<(f64, f64, String)>> {
    let probe = probe(path)?;
    let track = probe
        .tracks
        .iter()
        .find(|t| t.number == track_number && t.kind == TRACK_SUBTITLE)
        .ok_or_else(|| std::io::Error::other("дорожка субтитров не найдена"))?;
    let blocks = collect_blocks(path, track_number, 20000, probe.timecode_scale)?;
    let codec = track.codec.clone();
    // Порядок полей ASS задаёт Format в CodecPrivate: у части файлов Text
    // не девятое поле, и splitn(9) молча брал чужой кусок строки.
    let ass_text_index = ass_format_text_index(&track.private);
    let mut cues = Vec::with_capacity(blocks.len());

    // Laced-блоки несут несколько реплик в одном Block: раньше бралась
    // только первая часть (payload), остальные терялись молча.
    let frames: Vec<(f64, f64, Vec<u8>)> = blocks.iter().flat_map(|block| {
        std::iter::once(block.payload.clone())
            .chain(block.laced.iter().cloned())
            .map(move |payload| (block.time_ms, block.duration_ms, payload))
    }).collect();

    for (index, (time_ms, block_duration_ms, payload)) in frames.iter().enumerate() {
        let text = String::from_utf8_lossy(payload).to_string();
        let text = match codec.as_str() {
            // В ASS внутри MKV лежит только «диалоговая» часть строки,
            // без слэшей времени — оно уже в блоке.
            // В ASS внутри MKV лежит только «диалоговая» часть строки, и в
            // ней ещё остаются команды вида {\\an8\\b1}. Их вычищает тот же код,
            // что и для внешних .ass.
            "ass" | "ssa" => {
                let _ = ass_text_index;
                parse_ass_frame(&text, &track.private)
                    .map(|frame| crate::subs::clean_ass_text(&frame.text))
                    .unwrap_or_default()
            }
            // Блоки WebVTT в MKV — готовые реплики со своей строкой времени:
            // берём только текст после неё, служебные заголовки выбрасываем.
            "webvtt" => {
                let after_timing = text
                    .lines()
                    .skip_while(|line| !line.contains("-->"))
                    .skip(1)
                    .collect::<Vec<_>>()
                    .join("\n");
                (if after_timing.trim().is_empty() { text.clone() } else { after_timing })
                    .replace("\\N", "\n")
            }
            _ => text.replace("\\N", "\n"),
        };
        let text = text.trim().to_owned();
        if text.is_empty() {
            continue;
        }
        // Длительность: BlockDuration -> подсказка из полного формата кадра ->
        // до следующей реплики, но не дольше 8 секунд: раньше знак без
        // длительности висел до следующей реплики минутами.
        let hint_ms = if matches!(codec.as_str(), "ass" | "ssa") {
            parse_ass_frame(&text, &track.private).and_then(|frame| frame.duration_hint_ms)
        } else {
            None
        };
        let duration_ms = if *block_duration_ms > 0.0 {
            *block_duration_ms
        } else if let Some(hint) = hint_ms {
            hint.max(400.0)
        } else if let Some(next) = frames.get(index + 1) {
            (next.0 - time_ms).clamp(400.0, 8000.0)
        } else {
            3000.0
        };
        cues.push((
            time_ms / 1000.0,
            (time_ms + duration_ms) / 1000.0,
            text,
        ));
    }
    Ok(cues)
}

/// Позиция поля Text в строке Format из заголовка ASS (CodecPrivate).
/// Нет заголовка — стандартный порядок ASS, где Text девятый.
fn ass_format_text_index(private: &[u8]) -> usize {
    let header = String::from_utf8_lossy(private);
    for line in header.lines() {
        let Some(rest) = line.trim().strip_prefix("Format:") else {
            continue;
        };
        let fields: Vec<&str> = rest.split(',').map(|field| field.trim()).collect();
        if let Some(index) = fields.iter().position(|field| field.eq_ignore_ascii_case("Text")) {
            return index;
        }
    }
    8
}

pub fn styled_subtitles(path: &Path, track_number: u64) -> std::io::Result<String> {
    use std::fmt::Write;
    let media = probe(path)?;
    let track = media.tracks.iter().find(|track| track.number == track_number
        && track.kind == TRACK_SUBTITLE && matches!(track.codec.as_str(), "ass" | "ssa"))
        .ok_or_else(|| std::io::Error::other("Не найдена дорожка ASS/SSA"))?;
    let header = String::from_utf8_lossy(&track.private);
    if header.trim().is_empty() {
        return Err(std::io::Error::other("Не найден заголовок ASS/SSA"));
    }
    let mut result = header.trim_end().to_owned();
    if !header.contains("[Events]") {
        result.push_str("\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text");
    }
    result.push('\n');
    let blocks = collect_blocks(path, track_number, 20_000, media.timecode_scale)?;
    fn timestamp(ms: f64) -> String {
        let cs = (ms.max(0.0) / 10.0).round() as u64;
        format!("{}:{:02}:{:02}.{:02}", cs / 360000, cs / 6000 % 60, cs / 100 % 60, cs % 100)
    }
    // Порядок полей задаёт Format в заголовке. Раньше строка собиралась из
    // четырёх полей при одиннадцатипольном формате: libass читал время как
    // Layer, а в Text попадал Effect — отсюда мусор и сырые теги на экране.
    let mut format: Vec<String> = ["Layer", "Start", "End", "Style", "Name", "MarginL", "MarginR", "MarginV", "Effect", "Text"]
        .iter().map(|field| field.to_string()).collect();
    for line in header.lines() {
        if let Some(rest) = line.trim().strip_prefix("Format:") {
            let fields: Vec<String> = rest.split(',').map(|field| field.trim().to_owned()).collect();
            if fields.iter().any(|field| field.eq_ignore_ascii_case("Start")) {
                format = fields;
            }
        }
    }
    for (index, block) in blocks.iter().enumerate() {
        let frames: Vec<&[u8]> = std::iter::once(block.payload.as_slice())
            .chain(block.laced.iter().map(Vec::as_slice))
            .collect();
        let duration = block.duration_ms; // уточнится по кадру ниже
        for frame in frames {
            let text = String::from_utf8_lossy(frame);
            // Кадр — укороченный Matroska-формат (без времён) или полный
            // Dialogue: в выходную строку поля ставим по Format заголовка,
            // времена всегда из блока.
            let Some(parsed) = parse_ass_frame(&text, &track.private) else { continue };
            let duration = if duration > 0.0 {
                duration
            } else if let Some(hint) = parsed.duration_hint_ms {
                hint.max(400.0)
            } else {
                blocks.get(index + 1).map_or(3000.0, |next| (next.time_ms - block.time_ms).clamp(400.0, 8000.0))
            };
            let values: Vec<(&str, String)> = vec![
                ("Layer", parsed.layer.clone()),
                ("Start", timestamp(block.time_ms)),
                ("End", timestamp(block.time_ms + duration)),
                ("Style", parsed.style.clone()),
                ("Name", parsed.name.clone()),
                ("MarginL", parsed.margin_l.clone()),
                ("MarginR", parsed.margin_r.clone()),
                ("MarginV", parsed.margin_v.clone()),
                ("Effect", parsed.effect.clone()),
                ("Text", parsed.text.clone()),
            ];
            let fields: Vec<String> = format.iter().map(|field| {
                let mut value = values.iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(field))
                    .map(|(_, value)| value.clone())
                    .unwrap_or_default();
                if track.codec == "ssa" && field.eq_ignore_ascii_case("Layer") && !value.starts_with("Marked=") {
                    value = format!("Marked={value}");
                }
                value
            }).collect();
            writeln!(result, "Dialogue: {}", fields.join(",").trim_end()).unwrap();
            if result.len() > 8 * 1024 * 1024 {
                return Err(std::io::Error::other("субтитры слишком большие"));
            }
        }
    }
    Ok(result)
}

// ── звук ────────────────────────────────────────────────────────────────────

/// Извлекает выбранную аудиодорожку потоком в `out`: ни блоки дорожки,
/// ни готовый файл в памяти не копятся. На роутере с 512 МБ RAM прежний
/// вариант («весь трек в Vec, потом ещё одна копия готового файла»)
/// регулярно умирал от OOM-killer — norka убивали с RSS ~250 МБ.
///
/// Возвращает (расширение, mime). AC3/E-AC3 и DTS Core при отсутствии
/// FFmpeg декодируются в stereo PCM WAV прямо в файл; браузер может
/// перематывать WAV по Range.
pub fn audio_stream_to_writer<W: Write + Seek>(
    path: &Path,
    track_number: u64,
    out: &mut W,
) -> std::io::Result<(&'static str, &'static str)> {
    use oxideav_core::{Packet, TimeBase};

    let probe = probe(path)?;
    let track = probe
        .tracks
        .iter()
        .find(|t| t.number == track_number && t.kind == TRACK_AUDIO)
        .ok_or_else(|| std::io::Error::other("аудиодорожка не найдена"))?;
    let codec = track.codec.clone();
    let private = track.private.clone();
    let sample_rate = track.sample_rate;
    let source_channels = track.channels;

    let is_compressed = matches!(codec.as_str(), "ac3" | "eac3" | "dts");
    if !is_compressed && !matches!(codec.as_str(), "aac" | "mp3" | "flac" | "opus") {
        return Err(std::io::Error::other(format!(
            "кодек {codec} без перекодирования браузеру не отдать"
        )));
    }
    // AAC в MKV лежит без ADTS-заголовков, а браузер понимает только
    // ADTS (audio/aac). Параметры кадра берём из CodecPrivate.
    let aac_params = if codec == "aac" {
        Some(aac_config(&private).ok_or_else(|| {
            std::io::Error::other("не удалось прочитать AudioSpecificConfig у AAC")
        })?)
    } else {
        None
    };
    if codec == "opus" && (private.len() < 19 || !private.starts_with(b"OpusHead")) {
        return Err(std::io::Error::other("Некорректный заголовок Opus"));
    }

    let (mut decoder, pcm_channels) = if is_compressed {
        let (decoder, channels) = make_audio_decoder(&codec, sample_rate, source_channels)?;
        (Some(decoder), channels)
    } else {
        (None, 2usize)
    };
    // WAV-заголовок пишется плейсхолдером в начале файла и правится в
    // конце, когда станет известна реальная длина PCM.
    let mut wav_header_at = 0u64;
    let mut wav_data_len: u64 = 0;
    if is_compressed {
        wav_header_at = out.stream_position()?;
        out.write_all(&[0u8; 44])?;
    }
    if codec == "flac" {
        // CodecPrivate у FLAC — это уже готовый заголовок fLaC.
        if private.starts_with(b"fLaC") {
            out.write_all(&private)?;
        } else {
            out.write_all(b"fLaC")?;
        }
    }
    if codec == "opus" {
        ogg_page(out, &private, 0, 0, 2)?;
        ogg_page(out, b"OpusTags\x05\0\0\0Norka\0\0\0\0", 1, 0, 0)?;
    }

    let mut frames_seen = 0usize;
    let mut granule = 0u64;
    // Последний пакет Opus задерживаем на одну итерацию: EOS-бит ставится
    // только на самом последнем пакете, а следующего мы не знаем заранее.
    let mut opus_pending: Option<(Vec<u8>, u32, u64)> = None;

    iterate_blocks(
        path,
        track_number,
        400000,
        probe.timecode_scale,
        &mut |block| {
            for packet in std::iter::once(block.payload.as_slice())
                .chain(block.laced.iter().map(Vec::as_slice))
            {
                if packet.is_empty() {
                    continue;
                }
                frames_seen += 1;
                match codec.as_str() {
                    "aac" => {
                        let (profile, freq_index, channels) = aac_params.expect("aac params");
                        let mut header = Vec::with_capacity(7);
                        write_adts(&mut header, profile, freq_index, channels, packet.len());
                        out.write_all(&header)?;
                        out.write_all(packet)?;
                    }
                    "mp3" | "flac" => out.write_all(packet)?,
                    "opus" => {
                        granule += opus_samples(packet)
                            .ok_or_else(|| std::io::Error::other("Повреждённый пакет Opus"))?;
                        let previous = std::mem::replace(
                            &mut opus_pending,
                            Some((packet.to_vec(), frames_seen as u32 + 1, granule)),
                        );
                        if let Some((prev_packet, sequence, prev_granule)) = previous {
                            ogg_page(out, &prev_packet, sequence, prev_granule, 0)?;
                        }
                    }
                    "ac3" | "eac3" | "dts" => {
                        if packet.len() > 2 * 1024 * 1024 {
                            return Err(std::io::Error::other("AC3-пакет слишком большой"));
                        }
                        let dec = decoder.as_mut().expect("decoder for compressed audio");
                        let audio_packet = Packet::new(
                            0,
                            TimeBase::from_rate(sample_rate),
                            packet.to_vec(),
                        );
                        dec.send_packet(&audio_packet)
                            .map_err(|error| std::io::Error::other(error.to_string()))?;
                        drain_wav(dec, codec == "dts", pcm_channels, out, &mut wav_data_len)?;
                    }
                    _ => unreachable!("кодек проверен выше"),
                }
            }
            Ok(())
        },
    )?;

    if frames_seen == 0 {
        return Err(std::io::Error::other("в дорожке нет данных"));
    }
    if codec == "opus" {
        if let Some((prev_packet, sequence, prev_granule)) = opus_pending.take() {
            ogg_page(out, &prev_packet, sequence, prev_granule, 4)?;
        }
    }
    if is_compressed {
        if wav_data_len == 0 {
            return Err(std::io::Error::other("AC3-дорожка пуста или повреждена"));
        }
        let dec = decoder.as_mut().expect("decoder for compressed audio");
        dec.flush()
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        drain_wav(dec, codec == "dts", pcm_channels, out, &mut wav_data_len)?;
        finish_wav(out, wav_header_at, wav_data_len, sample_rate)?;
    }

    Ok(match codec.as_str() {
        "aac" => ("aac", "audio/aac"),
        "mp3" => ("mp3", "audio/mpeg"),
        "flac" => ("flac", "audio/flac"),
        "opus" => ("opus", "audio/ogg"),
        _ => ("wav", "audio/wav"),
    })
}

/// Обёртка «в память» только для тестов; продакшен-выдача озвучки идёт
/// через `audio_stream_to_writer` сразу в файл кэша.
#[cfg(test)]
pub fn audio_stream(path: &Path, track_number: u64) -> std::io::Result<(&'static str, &'static str, Vec<u8>)> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    let (ext, mime) = audio_stream_to_writer(path, track_number, &mut buffer)?;
    Ok((ext, mime, buffer.into_inner()))
}

fn make_audio_decoder(
    codec: &str,
    sample_rate: u32,
    source_channels: u16,
) -> std::io::Result<(Box<dyn oxideav_core::Decoder>, usize)> {
    use oxideav_core::{CodecId, CodecParameters, SampleFormat};

    if !(8000..=192000).contains(&sample_rate) {
        return Err(std::io::Error::other("Не удалось определить частоту AC3-дорожки"));
    }
    let codec_id = CodecId::new(codec);
    let mut params = CodecParameters::audio(codec_id);
    params.channels = Some(if source_channels == 1 { 1 } else { 2 });
    params.sample_rate = Some(sample_rate);
    params.sample_format = Some(SampleFormat::S16);
    let pcm_channels = params.channels.unwrap_or(2) as usize;
    let decoder = match codec {
        "ac3" => oxideav_ac3::decoder::make_decoder(&params),
        "eac3" => oxideav_ac3::decoder::make_eac3_decoder(&params),
        "dts" => oxideav_dts::make_decoder(&params),
        _ => return Err(std::io::Error::other("Неподдерживаемая аудиодорожка")),
    }
    .map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok((decoder, pcm_channels))
}

/// Сливает готовые кадры декодера в WAV-поток. В памяти живёт только один
/// декодированный кадр (десятки КБ), а не вся дорожка.
fn drain_wav<W: Write>(
    decoder: &mut Box<dyn oxideav_core::Decoder>,
    is_dts: bool,
    pcm_channels: usize,
    out: &mut W,
    data_len: &mut u64,
) -> std::io::Result<()> {
    use oxideav_core::{Error as DecodeError, Frame};

    const MAX_AUDIO: u64 = 1024 * 1024 * 1024;
    loop {
        match decoder.receive_frame() {
            Ok(Frame::Audio(audio)) => {
                let Some(data) = audio.data.first() else { continue };
                let samples = audio.samples as usize;
                let channels = audio.data.len();
                let expected_plane = samples * 4;
                let invalid = if is_dts {
                    channels < 2 || audio.data.iter().any(|plane| plane.len() < expected_plane)
                } else {
                    data.len() < samples * pcm_channels * 2
                };
                if invalid || *data_len + (samples * 4) as u64 > MAX_AUDIO {
                    return Err(std::io::Error::other(
                        "Аудиодорожка повреждена или превышает лимит 1 ГБ",
                    ));
                }
                let mut staging: Vec<u8> = Vec::with_capacity(samples * 4);
                for index in 0..samples {
                    let (left, right) = if is_dts {
                        let mut left = i32::from_le_bytes(
                            audio.data[0][index * 4..index * 4 + 4].try_into().unwrap(),
                        ) >> 16;
                        let mut right = i32::from_le_bytes(
                            audio.data[1][index * 4..index * 4 + 4].try_into().unwrap(),
                        ) >> 16;
                        for channel in 2..channels {
                            let sample = i32::from_le_bytes(
                                audio.data[channel][index * 4..index * 4 + 4].try_into().unwrap(),
                            ) >> 18;
                            left += sample;
                            right += sample;
                        }
                        (
                            left.clamp(-32768, 32767) as i16,
                            right.clamp(-32768, 32767) as i16,
                        )
                    } else {
                        let at = index * pcm_channels * 2;
                        let left = i16::from_le_bytes(data[at..at + 2].try_into().unwrap());
                        let right = if pcm_channels == 1 {
                            left
                        } else {
                            i16::from_le_bytes(data[at + 2..at + 4].try_into().unwrap())
                        };
                        (left, right)
                    };
                    staging.extend_from_slice(&left.to_le_bytes());
                    staging.extend_from_slice(&right.to_le_bytes());
                }
                out.write_all(&staging)?;
                *data_len += staging.len() as u64;
            }
            Ok(_) => {}
            Err(DecodeError::NeedMore | DecodeError::Eof) => return Ok(()),
            Err(error) => return Err(std::io::Error::other(error.to_string())),
        }
    }
}

/// Заполняет плейсхолдер WAV-заголовка реальными размерами.
/// Позиция записи возвращается в конец файла.
fn finish_wav<W: Write + Seek>(
    out: &mut W,
    header_at: u64,
    data_len: u64,
    sample_rate: u32,
) -> std::io::Result<()> {
    out.flush()?;
    let data_len32 =
        u32::try_from(data_len).map_err(|_| std::io::Error::other("WAV больше 4 ГБ"))?;
    let mut header = [0u8; 44];
    header[..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&36u32.saturating_add(data_len32).to_le_bytes());
    header[8..16].copy_from_slice(b"WAVEfmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes());
    header[22..24].copy_from_slice(&2u16.to_le_bytes());
    header[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    header[28..32].copy_from_slice(&sample_rate.saturating_mul(4).to_le_bytes());
    header[32..34].copy_from_slice(&4u16.to_le_bytes());
    header[34..36].copy_from_slice(&16u16.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data_len32.to_le_bytes());
    out.seek(SeekFrom::Start(header_at))?;
    out.write_all(&header)?;
    out.seek(SeekFrom::Start(header_at + 44 + data_len))?;
    Ok(())
}

fn opus_samples(packet: &[u8]) -> Option<u64> {
    let toc = *packet.first()?;
    let config = (toc >> 3) as usize;
    let duration = match config {
        0..=11 => [480, 960, 1920, 2880][config % 4],
        12..=15 => [480, 960][config % 2],
        _ => [120, 240, 480, 960][config % 4],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => (*packet.get(1)? & 63) as u64,
    };
    let samples = frames * duration;
    (1..=5760).contains(&samples).then_some(samples)
}

fn ogg_page<W: Write>(
    out: &mut W,
    packet: &[u8],
    sequence: u32,
    granule: u64,
    flags: u8,
) -> std::io::Result<()> {
    let segments = packet.len() / 255 + 1;
    if segments > 255 {
        return Err(std::io::Error::other("Пакет Opus слишком большой"));
    }
    // Страница собирается в локальном буфере (пакет — единицы КБ): CRC
    // считается по всей странице, поэтому писать «по кусочкам» нельзя.
    let mut page: Vec<u8> = Vec::with_capacity(27 + packet.len());
    page.extend_from_slice(b"OggS");
    page.extend_from_slice(&[0, flags]);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&1u32.to_le_bytes());
    page.extend_from_slice(&sequence.to_le_bytes());
    page.extend_from_slice(&[0; 4]);
    page.push(segments as u8);
    page.extend(std::iter::repeat_n(255, segments - 1));
    page.push((packet.len() % 255) as u8);
    page.extend_from_slice(packet);
    let mut crc = 0u32;
    for &byte in &page {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x80000000 != 0 { 0x04c11db7 } else { 0 };
        }
    }
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    out.write_all(&page)
}

/// AudioSpecificConfig → (профиль, индекс частоты, каналы).
fn aac_config(private: &[u8]) -> Option<(u8, u8, u8)> {
    if private.len() < 2 {
        return None;
    }
    let object_type = (private[0] >> 3) & 0x1F;
    let freq_index = ((private[0] & 0x07) << 1) | ((private[1] >> 7) & 0x01);
    let channels = (private[1] >> 3) & 0x0F;
    // AOT 5 (SBR) пишет базовый профиль отдельно; для ADTS хватает LC.
    let profile = if object_type >= 1 { object_type - 1 } else { 1 };
    Some((profile, freq_index, channels))
}

/// Заголовок ADTS на 7 байт: без него AAC-кадр браузер не примет.
fn write_adts(out: &mut Vec<u8>, profile: u8, freq_index: u8, channels: u8, frame_len: usize) {
    let len = frame_len + 7;
    out.push(0xFF);
    out.push(0xF1); // MPEG-4, layer 0, без CRC
    out.push(((profile & 0x03) << 6) | ((freq_index & 0x0F) << 2) | ((channels >> 2) & 0x01));
    out.push(((channels & 0x03) << 6) | (((len >> 11) & 0x03) as u8));
    out.push(((len >> 3) & 0xFF) as u8);
    out.push((((len & 0x07) << 5) as u8) | 0x1F);
    out.push(0xFC);
}

// ── определение контейнера ──────────────────────────────────────────────────

/// Является ли файл Matroska/WebM. По первым байтам, а не по расширению:
/// в медиатеках расширения врут.
pub fn is_matroska(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut head = [0u8; 4];
    if file.read_exact(&mut head).is_err() {
        return false;
    }
    head == [0x1A, 0x45, 0xDF, 0xA3]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xiph_lacing_keeps_every_frame() {
        assert_eq!(split_lacing(&[1, 2, b'a', b'b', b'c', b'd', b'e'], 2),
            vec![b"ab".to_vec(), b"cde".to_vec()]);
    }

    #[test]
    fn ebml_lacing_applies_signed_delta_bias() {
        assert_eq!(split_lacing(&[2, 0x83, 0xbf, b'a', b'b', b'c', b'd', b'e', b'f',
            b'g', b'h', b'i'], 6),
            vec![b"abc".to_vec(), b"def".to_vec(), b"ghi".to_vec()]);
    }

    #[test]
    fn malformed_ebml_lacing_drops_packet_instead_of_emitting_container() {
        assert!(split_lacing(&[1, 0x83, b'a', b'b', b'c'], 6).is_empty());
    }

    /// Тест на настоящем файле: запускается только когда задан путь к MKV.
    /// Так в репозитории не лежит бинарь, но парсер проверяется на живом
    /// контейнере с двумя озвучками и ASS-дорожкой внутри.
    ///
    ///   MKV_FIXTURE=/tmp/test.mkv cargo test mkv_fixture -- --nocapture
    #[test]
    fn mkv_fixture() {
        let Ok(path) = std::env::var("MKV_FIXTURE") else {
            return;
        };
        let probe = probe(Path::new(&path)).expect("probe");
        println!("длительность: {:.2} с", probe.duration);
        println!("видеокодек: {}", probe.video_codec);
        for track in &probe.tracks {
            println!(
                "  дорожка {} · kind={} · {} · lang={} · «{}» · приватных байт {}",
                track.number,
                track.kind,
                track.codec,
                track.language,
                track.name,
                track.private.len()
            );
        }
        assert!(!probe.video_codec.is_empty(), "видеокодек не найден");
        assert_eq!(probe.audio_tracks().len(), 2, "должно быть две озвучки");
        assert_eq!(probe.subtitle_tracks().len(), 1, "должна быть одна субдорожка");
        assert!(probe.duration > 1.5 && probe.duration < 2.7);

        let subtitle = probe.subtitle_tracks()[0];
        assert!(subtitle.text, "ASS-дорожка должна считаться текстовой");
        let cues = subtitle_cues(Path::new(&path), subtitle.number).expect("cues");
        println!("реплик: {}", cues.len());
        for (start, end, text) in &cues {
            println!("  {start:.2}–{end:.2}: {text}");
        }
        assert_eq!(cues.len(), 2, "в файле две реплики");
        assert!(cues[0].2.contains("Первая"));
        assert!(cues.iter().any(|(_, _, t)| t.contains("Вторая, с запятой")));

        let audio = probe.audio_tracks()[0];
        let (ext, mime, data) = audio_stream(Path::new(&path), audio.number).expect("audio");
        println!("озвучка: {ext} / {mime} / {} байт", data.len());
        assert_eq!(mime, "audio/aac", "AAC должен отдаваться как ADTS");
        assert!(data.len() > 1000);
        assert_eq!(&data[0..2], &[0xFF, 0xF1], "первый кадр с ADTS-заголовком");
    }
}
