# Local RomM test server

A throwaway RomM 5.4.1 (+ MariaDB) used by blowcart's live tests, so real
downloads can be tested without touching a real RomM library. Binds to
`127.0.0.1:8085` only. All secrets in `docker-compose.yml` are dev-only.

## Start / seed

    dev/romm/seed.sh

Idempotent. It generates five deterministic games (fixed-seed PRNG) under
`data/library/roms/`:

| platform | file | size |
|---|---|---|
| gb | `Tiny Game (World).gb` | 64 KiB |
| snes | `Pokémon & Friends #1 (Japan).sfc` | 1 MiB |
| psx | `Big Disc (Europe).chd` | 48 MiB |
| psx | `Two Discs (USA)/` (two cue/bin pairs) | 2 x 16 KiB |
| ps2 | `Zipped (USA).zip` (one `.iso`) | 256 KiB unpacked |

then starts the containers, creates admin `blowcart-dev` / `blowcart-dev-password`,
mints a read-only client token, scans (waits for 5 games), and writes `dev/romm/.env.test`
(`BLOWCART_TEST_ROMM_URL`, `BLOWCART_TEST_ROMM_TOKEN`, and
`BLOWCART_TEST_{GB,SNES,PSX}_SHA1`). Rom ids are not recorded; list
`/api/roms` or `/api/platforms` to find them. A second run does nothing.

## Reset

    cd dev/romm && docker compose down && rm -rf data .env.test

## Live tests

    set -a; . dev/romm/.env.test; set +a; cargo test -- --ignored

## Pairing code for `blowcart login`

Open http://127.0.0.1:8085, log in as `blowcart-dev`, go to the profile's
Client API Tokens section, and create/pair a token to get a code
(API: `POST /api/client-tokens/{id}/pair`, exchanged via
`POST /api/client-tokens/exchange`).

## Where RomM 5.4.1 differs from the obvious guess

- `POST /api/users` is guarded by a CSRF double-submit check: GET any endpoint,
  take the `romm_csrftoken` cookie, and send it back as cookie plus
  `x-csrftoken` header. Without it you get 403 "CSRF token verification failed".
  `/api/token` (form-encoded) and bearer-authenticated calls need no CSRF.
  The first-user POST needs no auth while no user exists.
- The password-grant session token needs `scope=` listing what you will use
  (`me.read me.write roms.read platforms.read assets.read tasks.run`); scans need `tasks.run`.
- Client tokens come back with `raw_token` (prefix `rmm_`).
- Env var names `DB_HOST/DB_NAME/DB_USER/DB_PASSWD/ROMM_AUTH_SECRET_KEY` work as-is.
  With no metadata keys, RomM still enables the Libretro source; ROM hashes
  (sha1/md5/crc) are computed by the scan.
- The first account creation answers 403 on repeat (user exists); seed.sh tolerates that.
