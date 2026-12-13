#!/usr/bin/env bash
# Idempotent: generate test ROMs, start RomM, create admin + client token, scan, write .env.test.
set -euo pipefail
cd "$(dirname "$0")"
URL=http://127.0.0.1:8085
USER_NAME=blowcart-dev
PASS=blowcart-dev-password
ENVF=.env.test

# 1. Deterministic files (fixed-seed PRNG); only written if missing or wrong size.
python3 -I - <<'PY'
import os, random
files = [
    ("gb", "Tiny Game (World).gb", 64 * 1024, 1),
    ("snes", "Pokémon & Friends #1 (Japan).sfc", 1024 * 1024, 2),
    ("psx", "Big Disc (Europe).chd", 48 * 1024 * 1024, 3),
]
for slug, name, size, seed in files:
    d = os.path.join("data", "library", "roms", slug)
    os.makedirs(d, exist_ok=True)
    p = os.path.join(d, name)
    if os.path.exists(p) and os.path.getsize(p) == size:
        continue
    with open(p, "wb") as f:
        f.write(random.Random(seed).randbytes(size))

# A two-disc psx game (a folder of cue/bin pairs) and a zipped ps2 iso (ps2
# does not list .zip, so blowcart unpacks it). Small, deterministic.
game = os.path.join("data", "library", "roms", "psx", "Two Discs (USA)")
os.makedirs(game, exist_ok=True)
for n in (1, 2):
    base = f"Two Discs (USA) (Disc {n})"
    data = random.Random(10 + n).randbytes(16 * 1024)
    with open(os.path.join(game, base + ".bin"), "wb") as f:
        f.write(data)
    with open(os.path.join(game, base + ".cue"), "w", newline="\n") as f:
        f.write(f'FILE "{base}.bin" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n')

import zipfile
d = os.path.join("data", "library", "roms", "ps2")
os.makedirs(d, exist_ok=True)
zp = os.path.join(d, "Zipped (USA).zip")
iso = random.Random(20).randbytes(256 * 1024)
if not (os.path.exists(zp) and zipfile.is_zipfile(zp)):
    info = zipfile.ZipInfo("Zipped (USA).iso", date_time=(2020, 1, 1, 0, 0, 0))
    info.compress_type = zipfile.ZIP_DEFLATED
    with zipfile.ZipFile(zp, "w") as z:
        z.writestr(info, iso)
PY
mkdir -p data/assets data/resources data/config data/mysql
# RomM's container user must be able to read the library (and write assets etc.).
chmod -R a+rwX data 2>/dev/null || true

# 2. Start and wait.
docker compose up -d
for i in $(seq 1 120); do
  curl -fsS "$URL/api/heartbeat" >/dev/null 2>&1 && break
  [ "$i" = 120 ] && { echo "RomM did not come up" >&2; exit 1; }
  sleep 2
done

jget() { python3 -I -c "import sys,json; d=json.load(sys.stdin); print(d$1)"; }
total() { curl -fsS -H "Authorization: Bearer $1" "$URL/api/roms?limit=1" | jget "['total']"; }

# Already seeded and token still valid? Then nothing to do.
if [ -f "$ENVF" ]; then
  T=$(sed -n 's/^BLOWCART_TEST_ROMM_TOKEN=//p' "$ENVF")
  if [ -n "$T" ] && [ "$(total "$T" 2>/dev/null || echo 0)" = 5 ]; then
    echo "already seeded; nothing to change"; exit 0
  fi
fi

# 3. Admin user (POST /api/users is open only while no user exists).
# RomM guards POSTs with a double-submit CSRF cookie (romm_csrftoken) + x-csrftoken header.
JAR=$(mktemp); trap 'rm -f "$JAR"' EXIT
curl -fsS -c "$JAR" -o /dev/null "$URL/api/heartbeat"
CSRF=$(awk '$6=="romm_csrftoken"{print $7}' "$JAR")
code=$(curl -s -o /dev/null -w '%{http_code}' -b "$JAR" -H "x-csrftoken: $CSRF" -X POST "$URL/api/users" \
  -H 'Content-Type: application/json' \
  -d "{\"username\":\"$USER_NAME\",\"email\":\"dev@blowcart.invalid\",\"password\":\"$PASS\",\"role\":\"admin\"}")
echo "create user: HTTP $code (201 created; 4xx if it already exists)"

# 4. Session token, then a client token.
SESSION=$(curl -fsS -X POST "$URL/api/token" \
  --data-urlencode grant_type=password --data-urlencode "username=$USER_NAME" \
  --data-urlencode "password=$PASS" \
  --data-urlencode "scope=me.read me.write roms.read platforms.read assets.read tasks.run" \
  | jget "['access_token']")
RAW=$(curl -fsS -X POST "$URL/api/client-tokens" -H "Authorization: Bearer $SESSION" \
  -H 'Content-Type: application/json' \
  -d '{"name":"blowcart-test","scopes":["roms.read","platforms.read","assets.read"]}' \
  | jget "['raw_token']")

# 5. Scan and wait for 5 roms.
curl -fsS -X POST "$URL/api/tasks/scan" -H "Authorization: Bearer $SESSION" \
  -H 'Content-Type: application/json' -d '{"type":"quick"}' >/dev/null
for i in $(seq 1 60); do
  [ "$(total "$RAW" 2>/dev/null || echo 0)" = 5 ] && break
  [ "$i" = 60 ] && { echo "scan timed out (120s)" >&2; exit 1; }
  sleep 2
done

# 6. Env file.
sha() { sha1sum "$1" | cut -d' ' -f1; }
cat > "$ENVF" <<ENV
BLOWCART_TEST_ROMM_URL=$URL
BLOWCART_TEST_ROMM_TOKEN=$RAW
BLOWCART_TEST_GB_SHA1=$(sha "data/library/roms/gb/Tiny Game (World).gb")
BLOWCART_TEST_SNES_SHA1=$(sha "data/library/roms/snes/Pokémon & Friends #1 (Japan).sfc")
BLOWCART_TEST_PSX_SHA1=$(sha "data/library/roms/psx/Big Disc (Europe).chd")
ENV
echo "seeded; wrote $ENVF"
