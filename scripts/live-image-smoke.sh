#!/usr/bin/env bash
# One real, low-quality Image API request. This is intentionally billable and
# never retries an ambiguous or failed generation request.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${1:-$ROOT/target/release/codex-image}"

if [[ -z "${OPENAI_API_KEY:-}" ]]; then
  echo "OPENAI_API_KEY is required for the live image smoke test; no request was sent." >&2
  exit 1
fi
if [[ ! -x "$BINARY" ]]; then
  echo "codex-image executable not found: $BINARY" >&2
  exit 1
fi

RUNS_DIR="$ROOT/target/live-image"
mkdir -p "$RUNS_DIR"
RUN_DIR="$(mktemp -d "$RUNS_DIR/run.XXXXXX")"
OUTPUT_DIR="$RUN_DIR/output"
REPORT_FILE="$RUN_DIR/report.json"
STDERR_FILE="$RUN_DIR/stderr.log"
mkdir -p "$OUTPUT_DIR"
trap 'rm -rf -- "$RUN_DIR"' EXIT INT TERM

set +e
"$BINARY" generate \
  --provider api \
  --prompt "Create a polished, colorful geometric poster with a bright sun, layered hills, and crisp shapes." \
  --output-dir "$OUTPUT_DIR" \
  --name live-smoke \
  --n 1 \
  --size 1024x1024 \
  --quality low \
  --format png \
  --timeout-seconds 180 \
  --json \
  < /dev/null \
  > "$REPORT_FILE" \
  2> "$STDERR_FILE"
status=$?
set -e
unset OPENAI_API_KEY

if [[ "$status" -ne 0 ]]; then
  echo "Live image request failed with exit code $status; it was not retried." >&2
  exit "$status"
fi

# Isolated mode ignores PYTHONOPTIMIZE so validation cannot be disabled by the environment.
python3 -I - "$REPORT_FILE" "$OUTPUT_DIR/live-smoke.png" <<'PY'
import hashlib
import json
import pathlib
import struct
import sys
import zlib

report_path, image_path = map(pathlib.Path, sys.argv[1:])
report = json.loads(report_path.read_text(encoding="utf-8"))
assert report["ok"] is True and report["status"] == "success" and report["exit_code"] == 0
request = report["request"]
assert request["attempted"] is True
assert request["image_count"] == 1
assert request["model"] == "gpt-image-2.6-flare"
assert request["provider"] == "api"
assert report["http"]["status"] == 200
assert report["outputs"] == [str(image_path)]
assert report["retained_artifacts"] == []
assert report["possibly_modified_paths"] == []
assert image_path.is_file() and not image_path.is_symlink()

with image_path.open("rb") as image:
    data = image.read(32 * 1024 * 1024 + 1)
assert 0 < len(data) <= 32 * 1024 * 1024, len(data)
assert data.startswith(b"\x89PNG\r\n\x1a\n"), "output is not a PNG"

# Independently verify the published file's chunk CRCs and complete zlib
# stream. The CLI has already decoded all pixels before reporting success.
offset = 8
width = height = None
idat = bytearray()
seen_iend = False
while offset < len(data):
    assert offset + 12 <= len(data), "truncated PNG chunk"
    length = struct.unpack(">I", data[offset : offset + 4])[0]
    kind = data[offset + 4 : offset + 8]
    end = offset + 12 + length
    assert end <= len(data), "truncated PNG chunk payload"
    payload = data[offset + 8 : offset + 8 + length]
    actual_crc = struct.unpack(">I", data[offset + 8 + length : end])[0]
    assert zlib.crc32(kind + payload) & 0xFFFFFFFF == actual_crc, "PNG CRC mismatch"
    if offset == 8:
        assert kind == b"IHDR" and length == 13, "invalid PNG header"
        width, height = struct.unpack(">II", payload[:8])
    if kind == b"IDAT":
        idat.extend(payload)
    if kind == b"IEND":
        assert length == 0, "invalid PNG end chunk"
        seen_iend = True
        offset = end
        break
    offset = end

assert seen_iend and offset == len(data), "missing PNG end chunk or trailing bytes"
assert (width, height) == (1024, 1024), (width, height)
# At most 16-bit RGBA plus filter bytes for all seven Adam7 passes.
max_bytes = width * height * 8 + 2 * height
stream = zlib.decompressobj()
pixels = stream.decompress(idat, max_bytes + 1)
assert 0 < len(pixels) <= max_bytes, "invalid PNG pixel stream size"
assert stream.eof and not stream.unused_data, "incomplete or trailing PNG stream"
print(f"LIVE IMAGE PASS: OpenAI API returned and fully decoded {width}x{height} PNG ({len(data)} bytes, sha256={hashlib.sha256(data).hexdigest()})")
PY
