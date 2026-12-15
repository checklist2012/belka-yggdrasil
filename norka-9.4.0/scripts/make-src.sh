#!/bin/sh
# Архивирует только исходники Rust и нужные веб-ресурсы — без target/ и без
# старых Go-версий. Имя архива по умолчанию — norka-9.4-src.zip.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
OUT="${1:-$ROOT/dist/norka-9.4-src.zip}"
NAME="norka-9.4"
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT INT TERM
DEST="$STAGE/$NAME"
mkdir -p "$DEST/src" "$DEST/templates" "$DEST/www" "$DEST/docs" "$DEST/scripts"

cp "$ROOT/Cargo.toml" "$ROOT/Cargo.lock" "$ROOT/README.md" "$DEST/"
cp "$ROOT"/src/*.rs "$DEST/src/"
cp "$ROOT"/templates/*.html "$DEST/templates/"
cp "$ROOT"/www/*.css "$ROOT"/www/*.js "$DEST/www/"
cp "$ROOT"/docs/*.md "$DEST/docs/" 2>/dev/null || true
cp "$ROOT/norka.config" "$ROOT/norka.init" "$ROOT/install.sh" "$DEST/"
cp "$ROOT"/scripts/*.sh "$DEST/scripts/"

# Немного порядка: в архиве сразу видно, что это за версия.
printf '%s\n' "$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml")" > "$DEST/VERSION"

mkdir -p "$(dirname "$OUT")"
python3 - "$STAGE" "$OUT" "$NAME" <<'PY'
import pathlib
import sys
import zipfile

stage = pathlib.Path(sys.argv[1])
archive = pathlib.Path(sys.argv[2])
name = sys.argv[3]
with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as output:
    for path in sorted((stage / name).rglob("*")):
        if path.is_file():
            output.write(path, path.relative_to(stage))
PY
echo "Исходники упакованы: $OUT"
