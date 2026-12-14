# M5: saves and play time: design

- Date: 2026-12-14
- Status: approved 2026-12-14
- Parent: [blowcart design](2026-12-05-blowcart-design.md) §6 and §11 item 5

## 1. Goal

Progress made on the Ally carries over to other devices through RomM, and RomM shows how long each game was played.

Success on the author's ROG Ally, in Game Mode:
- A save made in a RetroArch game launched through blowcart shows up in RomM under that game, and a save already in RomM is there when the game starts.
- Every game launched through blowcart, from any emulator, appears in RomM's play sessions with the right duration.
- Returning to ES-DE is never slowed by RomM being slow or down.

## 2. Scope

In:
- Device checks first (§5, Task 0).
- `blowcart retroarch enable` and `blowcart retroarch disable`, which turn RetroArch Cloud Sync to RomM on and off, plus a `doctor` check.
- Play sessions recorded by `launch`, sent to RomM, and queued when sending fails.
- The parent spec updated (§6).

Out:
- **The standalone-emulator save table** (PCSX2, DuckStation, PPSSPP, Dolphin). On the Ally every blowcart system except Switch and PS3 launches a RetroArch core by default, so the table would be code nothing uses. It waits until someone asks for it. PCSX2's shared memory cards would need their own design anyway.
- **The conflict screen.** With RetroArch syncing its own saves, nothing in blowcart produces a conflict. It comes back with the standalone table. What RetroArch does on a conflict is recorded in Task 0.
- `setup` and `uninstall` (M6). They will call the `retroarch` commands.

## 3. Approaches

| Approach | Trade-off | Verdict |
|---|---|---|
| RetroArch Cloud Sync to RomM's WebDAV endpoint, and blowcart only reports play time | RetroArch syncs on content load and close by itself, for every game. blowcart only writes config. Its conflict handling is RetroArch's. | **Chosen** (the parent spec's choice for RetroArch) |
| blowcart syncs every emulator's saves through `/api/sync/negotiate`, with a per-emulator table | One model and our own conflict screen. Most of the work, and it duplicates what RetroArch already does. | Deferred until someone needs a standalone emulator |
| Play sessions inside the sync `complete` call | It saves a request, but only when there is a negotiate session, which RetroArch games don't have. | Rejected: `POST /api/play-sessions` works for every launch |

## 4. Behaviour

### 4.1 RomM facts (5.5.2)
The Ally's RomM is now **5.5.2**. That's the version we test against, and `openapi.json` gets recorded again.
- The RetroArch WebDAV endpoint is **`/api/sync/retroarch/`** (it has `roms/` and `saves/` folders). It isn't `/retroarch/`.
- It accepts a Bearer token. It also asks for Basic auth (`401` with bad credentials). RetroArch's WebDAV client can only send a username and password.
- `POST /api/play-sessions` takes `{device_id?, sessions: [{rom_id, save_slot?, start_time, end_time, duration_ms}]}`. It returns a result per entry: `created`, `duplicate` or `error`. A duplicate counts as sent, which makes retries safe.

### 4.2 `blowcart retroarch enable | disable`
- Edits EmuDeck's RetroArch config. On SteamOS that's the Flatpak one: `~/.var/app/org.libretro.RetroArch/config/retroarch/retroarch.cfg`.
- `enable` sets `cloud_sync_enable = "true"`, `cloud_sync_driver = "webdav"`, `cloud_sync_url = "<romm>/api/sync/retroarch/"`, and the credentials Task 0 found to work. Saves only: `cloud_sync_sync_saves` on, configs and system off (a device's config must not overwrite another's). States are my call, off: RomM keeps states separately, and they can be added later.
- `cloud_sync_destructive` stays `false`.
- Before the first change it backs up the file (`retroarch.cfg.pre-blowcart`). It changes only these keys and keeps every other line, comment and ordering. Running it twice changes nothing.
- RetroArch rewrites its config when it exits. So if RetroArch is running, the command refuses with a message instead of writing a change RetroArch would overwrite.
- `disable` sets `cloud_sync_enable = "false"` and clears the URL and credentials it wrote.
- `doctor` reports one of: Cloud Sync is on and points at this RomM, off, or pointing elsewhere. It isn't an error (the user may not want it), and it doesn't change anything.
- If Task 0 shows that only a username and password work, `enable` asks for them interactively (`--username`, with the password read from the terminal), and the docs say the password is stored in plain text in `retroarch.cfg`. This is decided in Task 0, before the command is built.

### 4.3 Play sessions
- `launch` records the start time just before it starts the emulator and the end time when it exits, for every path where it runs the game and waits: a downloaded game, a freshly downloaded game, and a folder game. A plain `exec` of a user's own ROM isn't ours and isn't recorded.
- Sessions shorter than 10 s aren't sent (crashes and misfires). My call: RomM's UI is better without them.
- After the emulator exits, `launch` writes the session to a `play_sessions` queue table in `state` (a new schema migration), then tries to send everything queued in one request, with a short timeout (5 s). Rows that come back `created` or `duplicate` are deleted. Rows that come back `error` keep their error text and are retried. A network failure leaves the queue as it is.
- `sync` also sends the queue. `status` shows how many sessions are waiting.
- The emulator's exit code is returned whatever happens to the send. Nothing is shown in the window.
- `device_id`: RomM uses it to show which device played. If the pairing token is device-bound, RomM infers it (Task 0 checks). Otherwise blowcart registers the device once (`POST /api/devices`) and stores the id in its config. My call: that's cheap now, and M6's `setup` needs it anyway.

## 5. Task 0: device checks (before the parts that depend on them)
On the Ally, with the user in Game Mode where needed:
1. Which credentials RetroArch's WebDAV client can use against `/api/sync/retroarch/`: the blowcart token as the password (any username), a RomM username and password, or neither.
2. The exact Cloud Sync keys in the installed RetroArch (Flatpak 1.22.2), including the per-type sync toggles.
3. A save made in a RetroArch game shows up in RomM under the right game: a single-file game, and a multi-disc folder game (`psx/Chrono Cross.m3u/`).
4. A save already in RomM arrives on the Ally when the game loads.
5. What RetroArch does when both sides changed. Record it in the verification notes.
6. Whether the pairing token is device-bound (whether RomM infers `device_id` for play sessions).

Findings go into this spec before the tasks that use them are built.

## 6. Parent spec changes
- §3.2: RomM 5.5.2. The WebDAV endpoint is `/api/sync/retroarch/`. Play sessions are sent through `POST /api/play-sessions`.
- §5.2 steps 4, 6 and 7: saves are handled by RetroArch Cloud Sync for RetroArch games. The wrapper only records and sends play sessions.
- §5.3: the conflict row points to the deferred standalone sync.
- §6: the standalone table is deferred until someone needs it.
- §7: the conflict screen is deferred with it.
- §10 item 3: resolved by Task 0.
- §11 item 5: M5 links here.

## 7. Testing
- Unit: editing `retroarch.cfg` (keys set, everything else kept byte for byte, running twice changes nothing, disable, a missing file, the backup written once). The play-session queue (insert, send, delete on `created` or `duplicate`, keep on `error`, short sessions skipped). The `doctor` states.
- Integration: sending play sessions against `wiremock` with responses recorded from 5.5.2, including a timeout and a down server. `launch` end-to-end records a session.
- Live (`#[ignore]`): `POST /api/play-sessions` against the dev RomM.
- Device: the Task 0 checks, then a game played through blowcart shows its save and play session in RomM.
