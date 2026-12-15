#!/bin/sh
# transcode-h264-library.sh — рекурсивно перекодирует всю папку в самый
# совместимый формат: H.264 High @4.1 (4K-источники — 5.1, иначе стандарт
# уровня не влезает) + AAC в MP4, yuv420p, faststart.
#
# Как запускать: положи скрипт в корень медиатеки и выполни там:
#     sh transcode-h264-library.sh
# Папку можно указать аргументом:  sh transcode-h264-library.sh /mnt/flash/Anime
# Настройки: CRF=22 PRESET=slow можно переопределить из окружения.
#
# Что сохраняется:
#   * ВСЕ аудиодорожки: AAC/MP3 копируются как есть, остальные (AC3, DTS,
#     Opus, FLAC и т.д.) перекодируются в AAC — каналы (5.1 и т.п.) не режутся.
#   * Текстовые субтитры (ASS/SSA/SRT/VTT) — в mov_text внутри MP4: их видят
#     и браузер, и старые плееры.
#   * Битмапные субтитры (PGS/DVD) в MP4 текстом не убрать физически —
#     они выгружаются рядом отдельными файлами .sup/.idx+.sub.
#   * Метаданные потоков (язык, названия дорожек) и главы копируются.
# Источники НЕ удаляются и не меняются: рядом появляется <имя>.h264.mp4,
# уже готовые H.264 файлы пропускаются, повторный запуск ничего не переделывает.
# Запись идёт во временный файл и переименовывается только при успехе.
set -u

ROOT="${1:-$PWD}"
CRF="${CRF:-22}"
PRESET="${PRESET:-slow}"

command -v ffmpeg >/dev/null 2>&1 || { echo "нет ffmpeg в PATH" >&2; exit 1; }
command -v ffprobe >/dev/null 2>&1 || { echo "нет ffprobe в PATH" >&2; exit 1; }
[ -d "$ROOT" ] || { echo "нет каталога: $ROOT" >&2; exit 1; }

probe1() { # probe1 файл select-строки поле
	ffprobe -v error -select_streams "$2" -show_entries "stream=$3" -of default=noprint_wrappers=1:nokey=1 "$1" 2>/dev/null | head -1
}

extract_bitmap_subs() { # extract_bitmap_subs источник список "idx:codec ..."
	src="$1"
	for item in $2; do
		idx="${item%%:*}"
		codec="${item##*:}"
		base="${src%.*}.sub${idx}"
		case "$codec" in
		pgssub | hdmv_pgs_subtitle)
			ffmpeg -hide_banner -loglevel error -i "$src" -map "0:$idx" -c:s copy -y "${base}.sup" \
				&& echo "  сабтрек вынесен рядом: ${base}.sup" || echo "  НЕ вынесся сабтрек $idx" >&2
			;;
		dvd_subtitle | dvdsub)
			ffmpeg -hide_banner -loglevel error -i "$src" -map "0:$idx" -c:s copy -y "${base}.idx" \
				&& echo "  сабтрек вынесен рядом: ${base}.idx (+.sub)" || echo "  НЕ вынесся сабтрек $idx" >&2
			;;
		*)
			echo "  ВНИМАНИЕ: битмапный сабтрек $idx ($codec) пропущен — в MP4 он не влезет" >&2
			;;
		esac
	done
}

process_file() {
	src="$1"
	out="${src%.*}.h264.mp4"
	if [ -f "$out" ]; then
		echo "пропуск (уже есть): $out"
		return 0
	fi
	vcodec="$(probe1 "$src" v:0 codec_name)"
	if [ "$vcodec" = h264 ]; then
		echo "пропуск (уже H.264): $src"
		return 0
	fi
	width="$(probe1 "$src" v:0 width)"
	height="$(probe1 "$src" v:0 height)"
	level="4.1"
	if [ -n "$width" ] && [ -n "$height" ] && [ $((width * height)) -gt 2073600 ]; then
		level="5.1"
		echo "  ВНИМАНИЕ: источник больше 1080p — уровень 5.1 вместо 4.1 (4.1 по стандарту не влезает)"
	fi

	# Собираем map'ы по всем потокам файла.
	maps=""
	maps_nosub=""
	acodec_args=""
	scodec_args=""
	bitmaps=""
	aout=0
	sout=0
	vdone=0
	tmp_streams="$(mktemp)"
	# CSV-вывод ffprobe не гарантирует порядок полей, поэтому нормализуем awk'ом
	# из построчного формата в наш "index,type,codec".
	ffprobe -v error -show_entries stream=index,codec_type,codec_name -of default=noprint_wrappers=1 "$src" 2>/dev/null |
		awk '/^index=/{if(i!="")print i","t","c; i=substr($0,7); t=""; c=""} /^codec_type=/{t=substr($0,12)} /^codec_name=/{c=substr($0,12)} END{print i","t","c}' >"$tmp_streams"
	while IFS=, read -r idx ctype codec; do
		[ -n "$idx" ] || continue
		case "$ctype" in
		video)
			if [ "$vdone" = 0 ]; then
				maps="$maps -map 0:$idx"
				maps_nosub="$maps_nosub -map 0:$idx"
				vdone=1
			fi
			;;
		audio)
			maps="$maps -map 0:$idx"
			maps_nosub="$maps_nosub -map 0:$idx"
			case "$codec" in
			aac | mp3) acodec_args="$acodec_args -c:a:$aout copy" ;;
			*) acodec_args="$acodec_args -c:a:$aout aac -b:a:$aout 160k" ;;
			esac
			aout=$((aout + 1))
			;;
		subtitle)
			case "$codec" in
			ass | ssa | subrip | srt | mov_text | webvtt | text | ttml)
				maps="$maps -map 0:$idx"
				scodec_args="$scodec_args -c:s:$sout mov_text"
				sout=$((sout + 1))
				;;
			pgssub | hdmv_pgs_subtitle | dvd_subtitle | dvdsub | xsub | dvb_subtitle | dvbsub)
				bitmaps="$bitmaps $idx:$codec"
				;;
			*)
				# Неизвестный тип: пробуем как текст, фолбэк ниже отработает.
				maps="$maps -map 0:$idx"
				scodec_args="$scodec_args -c:s:$sout mov_text"
				sout=$((sout + 1))
				;;
			esac
			;;
		esac
	done <"$tmp_streams"
	rm -f "$tmp_streams"
	[ "$vdone" = 1 ] || { echo "ОШИБКА (нет видео): $src" >&2; return 1; }

	echo "=== $src"
	tmpout="${out}.part.mp4"
	rm -f "$tmpout"
	# shellcheck disable=SC2086
	if ! ffmpeg -hide_banner -loglevel error -i "$src" $maps \
		-c:v libx264 -preset "$PRESET" -crf "$CRF" -profile:v high -level:v "$level" -pix_fmt yuv420p \
		$acodec_args $scodec_args \
		-movflags +faststart -map_chapters 0 -y "$tmpout"; then
		# Конверсия субтитров не удалась — повторяем без них и честно предупреждаем.
		if [ "$sout" -gt 0 ]; then
			echo "  ВНИМАНИЕ: субтитры не сконвертировались — повторяю без них" >&2
			rm -f "$tmpout"
			# shellcheck disable=SC2086
			ffmpeg -hide_banner -loglevel error -i "$src" $maps_nosub \
				-c:v libx264 -preset "$PRESET" -crf "$CRF" -profile:v high -level:v "$level" -pix_fmt yuv420p \
				$acodec_args -movflags +faststart -map_chapters 0 -y "$tmpout" || {
				echo "ОШИБКА перекодирования: $src" >&2
				rm -f "$tmpout"
				return 1
			}
		else
			echo "ОШИБКА перекодирования: $src" >&2
			rm -f "$tmpout"
			return 1
		fi
	fi
	mv "$tmpout" "$out"
	s_from="$(stat -c%s "$src" 2>/dev/null || echo '?')"
	s_to="$(stat -c%s "$out" 2>/dev/null || echo '?')"
	echo "готово: $out ($s_from -> $s_to)"
	[ -n "$bitmaps" ] && extract_bitmap_subs "$src" "$bitmaps"
	return 0
}

cd "$ROOT" || exit 1
find . -type f \( -iname '*.mkv' -o -iname '*.avi' -o -iname '*.mov' -o -iname '*.webm' \
	-o -iname '*.m2ts' -o -iname '*.ts' -o -iname '*.mp4' \) ! -iname '*.h264.mp4' |
	sort |
	while IFS= read -r f; do
		process_file "$f"
	done
echo "все готово."
