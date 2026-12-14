# blowcart: design

- Date: 2026-12-05
- Status: draft, awaiting review
- Name: `blowcart` (chosen 2026-12-06; working name was `es-romm-sync`). It is kept in one constant and the Cargo package name. Tagline: "Your whole RomM library in ES-DE: games download when you launch them."

## 1. Goal

Play any game in a self-hosted RomM library from ES-DE without copying the library to the device first. Every RomM game is listed in ES-DE. The first time you press Play, the game downloads (with a progress screen) and then launches. Saves sync through RomM.

**Audience.** A polished, open-source tool for SteamOS and EmuDeck users. Setup, docs and releases matter as much as features. It is built against the author's own setup first: ASUS ROG Ally, SteamOS, EmuDeck, ES-DE, Decky, a library of 1000+ games, and a RomM 5.4.1 server. Other ES-DE platforms (Windows, Android, macOS) are a later goal, added if people ask for them. The core stays platform-agnostic so that remains possible.

**Why not the alternatives.**
- Adding every game as a non-Steam shortcut clutters the Steam library. That's the Tender approach.
- Decky download plugins mean leaving ES-DE to download first.
- [RomM-ES](https://github.com/WirlyWirly/RomM-ES) uses the same placeholder idea, but runs through a `game-start` hook. That means: no progress UI (ES-DE looks frozen), it can't cancel a launch or change which file is launched, it needs pip on SteamOS, it breaks when a RomM ID changes, and it has no multi-disc support, no cache management and no save sync.
- [es-de-romm](https://github.com/BlizzHacker/es-de-romm) forks ES-DE itself.

## 2. Scope of v1

In scope:
1. Sync the RomM library into ES-DE: placeholder files, `gamelist.xml` entries, cover art.
2. Download on launch through a wrapper around each launch command.
3. A full-screen progress window you can use with a gamepad, with cancel.
4. Archives (zip/7z) and multi-disc/multi-file games (`.m3u`).
5. Storage management: a size limit, removing least-recently-played games first, pinned games, manual delete.
6. Save sync through RomM's device sync API. RetroArch saves go through RomM's RetroArch Cloud Sync (WebDAV) endpoint.
7. Reporting play sessions to RomM.
8. `setup`, `doctor` and `uninstall` commands, plus a systemd user timer for periodic sync.

Out of scope for v1 (possible later): Decky plugin UI, AUR, Flathub, Windows/Android/macOS, uploading ROMs to RomM, patches and hacks, PC/Windows games, any ES-DE fork.

## 3. Key decisions and evidence

### 3.1 Launch interception: wrapper in ES-DE `custom_systems` (approach B)

Each system's launch command in `~/ES-DE/custom_systems/es_systems.xml` gets a prefix:

```
<command label="Gambatte">/home/deck/.local/bin/blowcart launch %ROM% -- %EMULATOR_RETROARCH% -L %CORE_RETROARCH%/gambatte_libretro.so %ROM%</command>
```

Evidence from ES-DE's source (`es-app/src/FileData.cpp`):
- `findEmulator()` finds `%EMULATOR_…%` with `command.find()` and replaces it in place, so the variable doesn't need to be the first token. ES-DE expands every variable before running the command, so the wrapper receives the final, expanded emulator command line.
- On Linux, ES-DE waits for the launched process to exit unless RunInBackground is set, so the wrapper sees the session end.
- A custom `<system>` entry **replaces the whole built-in entry with the same name**. To wrap a system we copy its full built-in definition, including every alternative-emulator command, and add the prefix to each. On the AppImage the built-in `resources/systems/linux/es_systems.xml` is inside the AppImage; `ES-DE.AppImage --appimage-extract usr/share/es-de/resources/systems/linux/es_systems.xml` extracts just that file (about 14 ms). A native install's `/usr/share/es-de/...` copy is used too, and `esde.appimage` in `config.toml` overrides the location. The built-in file is read only when a managed system isn't already in `custom_systems/es_systems.xml`.
- ES-DE runs the command through `sh -c` (popen) and finds its directives anywhere in the command, so the prefix works for every built-in command. Systems copied from the built-in file carry a marker comment, so `uninstall` can remove them exactly.

Approaches considered and rejected:
- `game-start` hook: it can't cancel a launch or change which file is launched. It is kept in mind only as a possible safety net.
- Forking ES-DE: too much upkeep, and users would have to give up the official ES-DE.

**Risk: EmuDeck owns that file.** From EmuDeck's `functions/ToolScripts/emuDeckESDE.sh`: `ESDE_init`, `ESDE_resetConfig` and `ESDE_refreshCustomEmus` overwrite `custom_systems/es_systems.xml` (keeping a `.bak`), and `ESDE_update` patches entries into it (BigPEmu, Cemu, Model2, Xenia, Yuzu, Citron and others). Mitigations:
- Adding the wrapper is **safe to repeat** and **preserves EmuDeck's own entries**, which get wrapped too.
- Every `sync` run and `doctor` checks the wrapper and re-adds it if it's missing.
- Unmanaged files are never removed.
- `uninstall` strips only our prefix.

### 3.2 RomM 5.5.2 features we rely on

From the source at tag `5.4.1` (`backend/endpoints/`), and tested against RomM 5.5.2 from M5 on:

| Need | Endpoint(s) |
|---|---|
| Auth without a password on the device | `POST /api/client-tokens/{id}/pair` creates a pairing code in the web UI. `POST /api/client-tokens/exchange` swaps that code for a token on the device. |
| Device identity | `POST /api/devices` registers the device. Saves and tokens can be linked to a device. |
| Library | `/api/platforms`, `/api/roms` (paged), `/api/roms/{id}`, `GET`/`HEAD /api/roms/{id}/content/{file_name}` to download the whole game (`HEAD` gives the size before downloading), `GET /api/roms/{id}` (its `files` list) and `/api/roms/{file_id}/files/content/{file_name}` (the file's id, not the game's) to list and download the files of a multi-file game, and `GET /api/roms/by-hash` to re-link a game whose RomM ID changed. |
| Media | Cover URLs from the ROM details. |
| Save sync | `POST /api/sync/negotiate`: the client sends its saves (rom_id, slot, content_hash) and the server returns operations (upload / download / conflict / delete / no_op). Then `POST /api/saves` (upload, with `device_id`, `slot`, `content_hash`), `GET /api/saves/{id}/content`, `POST /api/saves/{id}/downloaded`, and `POST /api/sync/sessions/{id}/complete`. Saves we want kept in sync use the stable slot `autosave`; saves with no slot are treated as archive copies. |
| RetroArch saves | `/api/sync/retroarch/` is a WebDAV server for RetroArch's built-in Cloud Sync. It needs a RomM username and password (Basic auth); a client token only works as a Bearer token, which RetroArch can't send. |
| Play time | `POST /api/play-sessions`, sent for every launch (queued when RomM can't be reached). |

The exact request and response shapes are confirmed against the live 5.4.1 OpenAPI schema (`/api/openapi.json`) in the first implementation task, and saved as test data.

### 3.3 Stack
Rust, a single binary. egui (eframe) plus gilrs for the window. SQLite (rusqlite, bundled) for state. reqwest (rustls) for HTTP. quick-xml for ES-DE files. `cargo zigbuild` targets x86_64-unknown-linux-gnu with an old glibc baseline. It isn't static musl, because eframe has to load the system's graphics libraries at runtime.

## 4. Architecture

A single binary, `blowcart`, with the subcommands `setup`, `sync`, `launch`, `doctor`, `cache`, `uninstall` and `status`. Modules:

| Module | Job | Depends on |
|---|---|---|
| `config` | Loads and validates `~/.config/blowcart/config.toml`: RomM URL, token reference, storage limit, platform allow-list, platform-mapping overrides. | none |
| `romm` | Typed RomM API client: auth/pairing, devices, platforms, ROMs (paged), file list, downloads with HTTP Range resume, saves, sync negotiation, play sessions. Has no ES-DE knowledge. | `config` |
| `esde` | Path discovery (EmuDeck layout first, then the ES-DE default `~/ES-DE` and `~/ROMs`). Platform slug → ES-DE system mapping table. Reads the built-in `es_systems.xml`. Adds and removes the wrapper. Merges `gamelist.xml`. Places media in `downloaded_media/<system>/covers/`. Detects whether ES-DE is running. | none |
| `state` | The SQLite database at `~/.local/share/blowcart/state.db`. Per game: RomM ID, platform, file names, hashes, placeholder path, status (`remote` / `downloading` / `local` / `linked-local`), size, last played, pinned, pending uploads. The single source of truth for the link between a file and a RomM entry. | none |
| `placeholder` | Writes, reads and detects placeholder files. | none |
| `sync` | Compares RomM and `state`, then creates, updates or removes placeholders, gamelist entries and media. Only changes are applied. Re-adds the wrapper. | `romm`, `esde`, `state`, `placeholder` |
| `fetch` | Downloads a game into place: resume, hash check, unpacking, `.m3u` creation, atomic rename. | `romm`, `state`, `cache` |
| `cache` | Space accounting and removal of least-recently-played games. Pinned games and the game being launched are never removed. A removed game turns back into a placeholder. | `state`, `placeholder` |
| `saves` | Builds the local list of saves for a game and its emulator, runs sync negotiation, and carries out the operations. Has a per-emulator save-location table. RetroArch is handled through Cloud Sync config (see §6). | `romm`, `state` |
| `launch` | The wrapper: pass-through check, fetch, saves before play, start the emulator and wait, saves after play, play session report. | `fetch`, `saves`, `ui`, `state` |
| `ui` | The full-screen progress, error and conflict window (egui and gilrs). Falls back to terminal output when there's no display. | none |
| `doctor` / `setup` / `uninstall` | Installation and repair. | all |

### 4.1 Placeholder format
A small UTF-8 file with the game's real launch extension, for example `Chrono Trigger (USA).sfc`:

```
ES-ROMM-SYNC-PLACEHOLDER v1
rom_id=1234
sha1=…
size=4194304
```

Detection reads the first 64 bytes and checks the magic line, so it's cheap. Multi-disc and multi-file games get a placeholder `.m3u` (with the same header) when the system supports `.m3u`. Otherwise they are skipped for now (M3 design §4).

**Launch-file selection at sync time.** If RomM's file is an archive and the system's `<extension>` list includes `.zip` or `.7z`, the archive is kept as is. Otherwise the placeholder uses the extension of the extracted launch file, and the archive is unpacked when the game is fetched.

### 4.2 Platform mapping
A built-in table from RomM platform slug (`fs_slug`) to ES-DE system name (for example `psx` → `psx`, `ngc` → `gc`, `3ds` → `n3ds`; keys are RomM's universal slugs from `backend/utils/platform_slugs.py`, not IGDB slugs), with overrides in `config.toml`. Unmapped platforms are skipped and listed in `sync` output and in `status`.

## 5. Data flow

### 5.1 `sync`
1. If ES-DE is running, exit with "deferred" status. The timer retries later. `--force` is not offered, because writing `gamelist.xml` while ES-DE runs can corrupt it.
2. Fetch platforms and map them. Fetch ROMs page by page for the platforms in the allow-list.
3. Compare each ROM with `state`, keyed by RomM ID, with (platform, file name, hash) as a fallback so a changed RomM ID re-links to the same entry:
   - **New** and no local file with that name: write the placeholder, add a `gamelist.xml` entry, download the cover if missing.
   - **New** and a real local file with that name already exists: mark it `linked-local` and leave the file and its entry untouched.
   - **Changed** (name, files or hash): update the placeholder or entry. A downloaded game whose hash changed is marked as having an update available; it isn't re-downloaded automatically.
   - **Gone from RomM**: remove the placeholder and our entry. Downloaded files are kept and the game is marked `orphaned`.
   - **Moved to another ES-DE system** (a mapping change): the placeholder and our entry move to the new system. A downloaded game stays where its file is.
   - A path we already manage is never given to a different game. A game whose file name isn't a plain name (`/`, `..`, NUL) is skipped with a warning, as is the second of two games with the same name.
   - **Guard:** if more than half of all known games, or every game of a system (20 or more), would be removed, nothing is changed and `sync` exits non-zero. A broken or partial RomM answer must not wipe the library, along with its ES-DE favorites and play counts. `sync --allow-mass-removal` goes ahead when the removals are real (for example, after narrowing `sync.platforms`).
4. `gamelist.xml` merge: only touch `<game>` entries whose path is in `state`. Keep every field ES-DE manages itself (`playcount`, `lastplayed`, `favorite`, `hidden`, `kidgame`, `rating` once set). Write to a temporary file, then rename it into place.
5. Run the `doctor` wrapper check and re-add it if needed.

### 5.2 `launch <rom-path> -- <cmd…>`
1. If `rom-path` isn't a placeholder: if the file is unknown to `state` (the user's own ROM), `exec` `cmd` immediately, with no window and no noticeable delay. If it's a game we downloaded earlier, skip steps 2 and 3 and go on to step 4.
2. Open the UI. If free space minus the game's size is below the limit, the `cache` module removes least-recently-played games first.
3. `fetch`:
   - Download into `<roms_dir>/.blowcart/tmp/<id>.part` (with `<id>.lock` beside it), resuming with Range requests. The temp dir is outside every system dir on purpose: ES-DE can be set to show hidden files (`ShowHiddenFiles=true`), and a hidden folder inside a system dir would then be listed as games.
   - Before starting, check free space (size + 64 MiB) and take the per-game lock. A stalled read times out after 60 s.
   - Check size and SHA-1; on a mismatch, retry once from scratch. Then unpack if needed.
   - Multi-file games become a folder named like a file, `<system>/<name>.m3u/`, holding the files and the `.m3u` (M3; see [the M3 design](2026-12-09-m3-real-games-design.md)).
   - Re-check that the target is still our placeholder, then rename atomically over it. Update `state` to `local`.
4. Saves before play: RetroArch games are synced by RetroArch Cloud Sync itself, so the wrapper does nothing here. Standalone emulators wait for the deferred save sync (§6).
5. Close the UI, replace the placeholder path in `cmd` with the final launch path (needed only when the path changed), run `cmd`, and wait. Record `last_played`.
6. Saves after play: RetroArch Cloud Sync uploads on content close; the wrapper does nothing. Standalone emulators wait for the deferred save sync (§6).
7. Record the play session (start, end, duration) in the `state` queue and try to send it to RomM (5 s timeout). On failure it stays queued and is retried on the next `launch` or `sync`. It never blocks the return to ES-DE. See [the M5 design](2026-12-14-m5-saves-design.md).
8. Exit with the emulator's exit code.

### 5.3 Errors
| Situation | Behaviour |
|---|---|
| RomM unreachable and the game isn't downloaded | The UI shows the error; B returns to ES-DE (non-zero exit). The placeholder is left unchanged. |
| User cancels the download | The `.part` file is kept for resuming. Return to ES-DE. |
| Hash mismatch | Delete the `.part` file, retry once, then show the error. |
| Disk full after clearing old games | The UI shows how much space is needed and how much is free. |
| Save conflict | RetroArch handles conflicts itself. The blowcart conflict screen is deferred along with the standalone save sync (§6). Planned: the UI shows both versions (device and timestamp) and asks which to keep. The losing version is backed up to `~/.local/share/blowcart/save-backups/`. |
| Save upload or play-session report fails | Queued and retried later, without showing anything. Shown in `status`. |
| Wrapper missing (EmuDeck reset) | Placeholders would reach the emulator unchanged. Prevented by the `doctor` check on every sync. |
| ES-DE running during `sync` | Deferred (see §5.1). |

## 6. Save sync detail
- **RetroArch:** `blowcart retroarch enable` turns on RetroArch Cloud Sync (`cloud_sync_enable`, `cloud_sync_driver = "webdav"`, `webdav_url = <romm>/api/sync/retroarch/`, `webdav_username` and `webdav_password`) in the EmuDeck RetroArch config, for saves only. `setup` (M6) will call it. RetroArch then syncs saves itself on content load and close. The wrapper skips its own save steps for RetroArch commands. The RomM username and password are stored in plain text in `retroarch.cfg`. Details and the device findings: [the M5 design](2026-12-14-m5-saves-design.md).
- **Standalone emulators (deferred, see [the M5 design](2026-12-14-m5-saves-design.md)):** not built in M5. On the Ally every blowcart system except Switch and PS3 launches a RetroArch core by default, so the table would be code nothing uses; it waits until someone asks for it. Planned: a per-emulator table of save-file locations for the given game. v1 covers the emulators EmuDeck installs by default, in priority order: PCSX2, DuckStation, PPSSPP, Dolphin, then others as time allows. Slot `autosave`, `device_id` = this device.
- Emulators not in the table: no save sync, and `status` says so.

## 7. UI
egui running full screen through eframe, with gilrs for gamepad input and the keyboard as a fallback.
- **Progress screen:** cover, title, system, progress bar, speed, time remaining, and stage (downloading, verifying, unpacking, syncing saves). **B** cancels.
- **Error screen:** a short message and the action to take. **A** retries where that makes sense, **B** goes back.
- **Conflict screen (deferred with the standalone save sync, §6):** two cards (this device / other device, with time and size). **A** picks the highlighted card.
- M4: the egui window above replaced the interim zenity progress window of M2 (see docs/superpowers/specs/2026-12-14-m4-ui-design.md).
- With no display, or when `BLOWCART_HEADLESS=1` is set, progress is printed as lines on stderr.
- Verified on 2026-12-08 (ROG Ally, SteamOS 3.9.5, ES-DE AppImage started from Steam in Game Mode, Flatpak RetroArch 1.22.2): a zenity window started by the wrapper is shown on top in Game Mode, the game then starts from the swapped file, and the wrapper gets the emulator's exit code after the game. What the wrapper sees there:
  - ES-DE expands `%EMULATOR_RETROARCH%`, `%CORE_RETROARCH%` and `%ROM%` inside the wrapper's arguments, so the wrapper gets absolute paths, one per argv entry. A ROM path with spaces and parentheses arrives intact.
  - `DISPLAY=:1` (gamescope Xwayland), `WAYLAND_DISPLAY` empty, `SteamGameId` set. The progress UI must be X11; a GTK or Qt window on `:1` works.
  - Flatpak RetroArch can read ROMs under `$HOME` with EmuDeck's Flatpak permissions. Paths outside home are unchecked.
  - A harmless `ld.so: … gameoverlayrenderer.so … wrong ELF class: ELFCLASS32` line appears on stderr (Steam's 32-bit overlay preload).
  - A system's `<theme>` decides its carousel art; a system reusing `gb` looks like a second Game Boy tile, and its `<fullname>` doesn't show.

## 8. Installation and distribution
- Release artifact: `blowcart-<ver>-x86_64-linux.tar.gz` containing the binary and the docs.
- Install: extract to `~/.local/bin`. Nothing is written to the read-only SteamOS system.
- `setup`:
  1. Ask for the RomM URL, then a pairing code (preferred) or username/password.
  2. Register the device.
  3. Detect the paths.
  4. Choose platforms (all mapped platforms by default) and the storage limit.
  5. Add the wrapper.
  6. Configure RetroArch Cloud Sync.
  7. Install the systemd user units `blowcart.service` and `blowcart.timer` (every 6 hours, plus once at login).
- `uninstall`: remove the wrapper prefix, the systemd units and the RetroArch Cloud Sync config. Optionally remove placeholders and our `gamelist.xml` entries. Downloaded ROMs are never deleted.
- CI: GitHub Actions running fmt, clippy and tests on every push. On a version tag, it builds with zigbuild and attaches the tarball to the release.

## 9. Testing
| Level | Coverage |
|---|---|
| Unit | Placeholder writing and reading. Platform mapping. `gamelist.xml` merge, using real ES-DE files as test data and checking that ES-DE's own fields survive. Adding the `es_systems.xml` wrapper is safe to repeat and removing it restores the original, tested against the ES-DE built-in file and EmuDeck's file. Selecting the launch file. The order in which old games are removed. Matching sync-negotiation results to the right operations. |
| Integration | The `romm` client against `wiremock`, using responses recorded from 5.4.1. `sync` and `launch` end-to-end against a temporary ES-DE folder layout. Optional: a real RomM 5.4.1 in Docker (`dev/romm/`: generated files, with the live tests marked `#[ignore]`). |
| Device | A manual checklist on the Ally in Game Mode: window shown on top, gamepad works, cancel works, return to ES-DE, saves synced. |

## 10. Verifications still open (do these before the parts that depend on them)
1. **Resolved (2026-12-08).** The progress window is shown on top in Game Mode (see §7).
2. **Resolved (M2).** Whether ES-DE ignores games inside hidden folders: avoided. The author's ES-DE has `ShowHiddenFiles=true`, so the download temp dir lives at `<roms_dir>/.blowcart/tmp/`, outside every system dir. (M3 avoids hidden folders too: multi-file games use a folder named like a file; see the M3 design §8.)
3. **Resolved (M5, Task 0).** RomM's RetroArch WebDAV endpoint accepts a RomM username and password only, and the RetroArch keys are `webdav_url`, `webdav_username` and `webdav_password`. See [the M5 design](2026-12-14-m5-saves-design.md) §5.1.
4. Against 5.4.1: exact request and response schemas (record `openapi.json`).
5. **Resolved (M2).** `--appimage-extract usr/share/es-de/resources/systems/linux/es_systems.xml` extracts only that file in about 14 ms; no mount or squashfs reading needed.

## 11. Delivery order (milestones)
1. **M1: library in ES-DE.** `config`, `romm` (auth, platforms, ROMs), `state`, `placeholder`, `esde` (paths, mapping, gamelist merge, media), and `sync`.
2. **M2: play.** The wrapper in `custom_systems`, `launch` with an interim zenity progress window (stderr when there is no display or zenity; egui replaces it in M4), `fetch` for single files, and `doctor`.
3. **M3: real games.** Archives (zip), multi-disc and multi-file games, and the `cache` module. Design: [2026-12-09-m3-real-games-design.md](2026-12-09-m3-real-games-design.md).
4. **M4: UI.** The egui progress and error screens with gamepad support. Design: [2026-12-14-m4-ui-design.md](2026-12-14-m4-ui-design.md).
5. **M5: saves and play time.** RetroArch Cloud Sync setup (`retroarch enable`/`disable`) and play sessions. Standalone emulator saves and the conflict screen are deferred. Design: [2026-12-14-m5-saves-design.md](2026-12-14-m5-saves-design.md).
6. **M6: release.** `setup` and `uninstall`, systemd units, CI and releases, README and docs.

Each milestone produces a usable, testable state on the author's Ally.
