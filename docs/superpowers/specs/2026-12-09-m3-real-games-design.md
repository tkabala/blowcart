# M3: real games: design

- Date: 2026-12-09
- Status: approved 2026-12-09; Task 0 device checks passed 2026-12-09 (§8)
- Parent: [blowcart design](2026-12-05-blowcart-design.md) §11 item 3

## 1. Goal

Make every game in the RomM library playable from ES-DE, not only plain single-file games, and keep the device from filling up.

Success on the author's ROG Ally:
- A multi-disc PSX game (Final Fantasy VII) goes from placeholder to playing, and the emulator can swap discs.
- A single-disc, multi-track PSX game (Tomb Raider, 57 tracks) plays.
- A launch that needs space evicts the least-recently-played games and then downloads.
- `doctor` repairs an interrupted swap.

## 2. The author's library (surveyed 2026-12-09)

RomM 5.4.1, 6049 games.

- **Archives.** 636 GBA `.zip` files. ES-DE's `gba` system lists `.zip`, so they are plain files already. Nothing needs unpacking.
- **Multi-file games.** 101 in all:
  - 100 PSX folders of `.cue`/`.bin`: 76 single-disc (up to 61 audio-track `.bin`s), the rest multi-disc with one `.cue` per disc. None ships an `.m3u`.
  - 1 GameCube folder with two `.rvz` discs.
- **Other shapes.** No folder-with-one-file games. Every file has its own SHA-1 and size.
- **API.** The paged `/api/roms` list returns `files: []`. `GET /api/roms/{id}` returns the file list: `id`, `file_name`, `full_path`, `file_size_bytes`, `sha1_hash`, `category`, `archive_members`.
- **Per-file downloads use the file's id, not the game's.** `GET /api/roms/{file_id}/files/content/{name}` serves the file with that id; `{name}` is only the download name. Passing the game id serves whatever file has that number (checked: game 5624 returned an unrelated Genesis ROM). The endpoint honours `Range` (206 with `Content-Range`).

## 3. Decisions

| Question | Decision |
|---|---|
| Archive unpacking | zip only (`zip` crate), only when the system's extension list lacks `.zip`. Tested with synthetic fixtures. 7z/rar waits until someone asks. |
| Cache limit | A free-space floor: `cache.min_free`. |
| Eviction during launch | Automatic, shown in the progress window. Managed through the `blowcart cache` CLI. |
| Multi-file layout | A folder named like a file: `psx/Game.m3u/` holding the files and `Game.m3u` (§4). The spec's `<system>/.esrs/<id>/` is dropped, because ES-DE with `ShowHiddenFiles=true` lists hidden folders. Fallback, if Task 0 fails: a store at `<roms_dir>/.blowcart/games/<id>/`, with a real `.m3u` in the system folder pointing into it. |

## 4. Layouts and sync

Sync gives each RomM game one layout, from RomM's flags and the ES-DE system's `<extension>` list:

| Layout | When | ES-DE name (gamelist path, placeholder name) | Fetch produces |
|---|---|---|---|
| `file` | A single file, or an archive the system accepts | `fs_name` | The file (as in M2) |
| `nested` | `has_nested_single_file` | The inner file's name | That file |
| `unpack` | A single `.zip` that the system doesn't accept, with `archive_members` known | A single member: that member's name. Several members: `<zip stem>.<launch ext>`, where the launch file is chosen by the same rule as the m3u (§5.1 step 3), or by the only member whose extension the system accepts. | The member file, or a folder-as-file holding the members |
| `m3u-dir` | `has_multiple_files` and the system accepts `.m3u` | `<fs_name>.m3u` | The folder `<fs_name>.m3u/` |

Still skipped, each with its own `SkipReason` and a line in the `sync` output:
- `NoM3u`: multi-file on a system without `.m3u`.
- `UnknownArchive`: a zip RomM gives no member list for.
- `NeedsUnpack`: 7z/rar the system doesn't accept.
- `NoLaunchFile`: a multi-member zip with no clear launch file.

The existing `MultiFile` reason goes away.

**Detail calls.** A game that isn't a plain file needs its file list. Sync calls `GET /api/roms/{id}` only when the game is new, or its `sha1_hash`/`fs_size_bytes` changed since the row was written. A known game whose hash and size are unchanged keeps its layout and name. On the author's library: 101 calls on the first run, then about 0.

**Extension lists.** These come from the same `es_systems.xml` sources the wrapper reads: the custom file first, and the built-in file only for a managed system missing from it. If neither can be read, games that need the list are skipped (`UnknownSystem`). Plain single files still sync as before.

**Planning.** `plan()` uses the layout's ES-DE name wherever it used `fs_name`: collision checks, relink, rename, `safe_name`. Every member and file name in a layout must pass `safe_name` too, or the game is skipped as `BadName`.

**State, migration 2.**

```sql
ALTER TABLE games ADD COLUMN layout TEXT NOT NULL DEFAULT 'file';
ALTER TABLE games ADD COLUMN local_since INTEGER;
```

- `local_since` is the download time, in Unix seconds. Eviction uses it to order games that were downloaded but never played.
- There is no per-file table: fetch gets the file list fresh from RomM at launch, when RomM has to be reachable anyway.
- The placeholder format is unchanged. A multi-file placeholder holds `rom_id`, RomM's game-level `sha1` (used only to spot changes) and the total size.

## 5. Fetch

### 5.1 `m3u-dir`

1. `GET /api/roms/{id}` for the file list. Check free space for the total plus 64 MiB, evicting first if needed (§6). Take the per-game lock.
2. Download each file to `<roms_dir>/.blowcart/tmp/<id>/<name>.part` from `/api/roms/{file_id}/files/content/{name}` (the file's own id, §2).
   - Resume with Range requests, as in M2.
   - Check each file's size and SHA-1. A mismatch deletes that `.part` and retries the file once.
   - The progress window shows one bar over the total bytes.
   - A cancel or error keeps the finished `.part` files, so the next launch resumes.
3. Write `<fs_name>.m3u`:
   - If RomM's files include an `.m3u`, use it.
   - Otherwise list the `.cue` files. With no cues, list the `.gdi` or `.ccd` files. With none of those, list every disc file (`chd`, `iso`, `rvz`, `cso`, `pbp`, `img`).
   - Relative names, in natural order ("Disc 2" before "Disc 10"), LF line endings.
4. Swap. The slow part comes before the placeholder is touched.
   1. The staging folder becomes `<sys>/<name>.blowcart-new`. A rename on the same filesystem; across filesystems, a copy, fsync, then removal of the staging folder.
   2. Re-read the placeholder. It must still be ours, with the same `rom_id`, `sha1` and `size`.
   3. Rename the placeholder to `<sys>/<name>.blowcart-old`.
   4. Rename `<name>.blowcart-new` to `<sys>/<name>`.
   5. Delete `<name>.blowcart-old`. Write the manifest (§7). Set the row to `local`, with `local_since` = now.

   Recovery after a crash (by launch, `sync` and `doctor`, §7):
   - Only `.blowcart-old` is left: rename it back.
   - `.blowcart-new` and `.blowcart-old` both exist: finish the swap.
   - `.blowcart-new` is left with the placeholder in place: delete `.blowcart-new`.

### 5.2 `unpack`

1. Download and verify the zip with the M2 single-file path, into `tmp/`.
2. Extract it into `tmp/<id>/`. The extraction is refused, the staging folder deleted and an error shown, if an entry has an absolute path, a `..` component or a symlink, or if its name fails `safe_name` per component.
3. Single member: place it with M2's atomic file rename. Several members: use the folder swap from §5.1 step 4.
4. Delete the zip.

### 5.3 `nested`

The M2 single-file path, with the URL `/api/roms/{file_id}/files/content/{inner name}`.

## 6. Cache

```toml
[cache]
min_free = "20 GiB"   # default; accepts GiB, MiB, GB, MB
```

Free space is measured on the filesystem of the game's system folder, so an SD card holding the ROMs counts, not the internal drive.

**`cache::plan_eviction(rows, needed, free, min_free, protect) -> Result<Vec<rom_id>>`** is a pure function.
- **Candidates:** `local` rows only (and `orphaned` rows when called from the CLI, see below).
- **Never evicted:** pinned games, the `protect` id (the game being launched), `linked-local`, `downloading`, and games whose lock is held. A held lock is checked by the caller.
- **Order:** oldest `last_played` first. Games never played sort by `local_since`, among themselves and against `last_played`.
- **Stops** as soon as `free + freed - needed >= min_free`.
- **Floor out of reach:** if evicting every candidate still leaves less than `min_free`, but the download fits (`free + freed >= needed`), every candidate is evicted and the download goes ahead. The floor only drives eviction (decided 2026-12-13).
- **Not enough:** only when the download doesn't fit even after evicting every candidate (`free + freed < needed`) does it return an error with the space needed and the space free, and nothing is evicted.

**Evicting a `local` game:**
1. Take its lock.
2. Delete its file or folder.
3. Write its placeholder back.
4. Set the row to `remote`, clear `local_since`, and delete its manifest.

The gamelist entry is never touched, so favorites and play counts survive.

**Orphaned games** (gone from RomM) can't come back as placeholders. Launch-time eviction never picks them. `cache evict <game>` and `cache trim` may: they delete the files, our gamelist entry and the row, and the list marks them as orphaned.

**When eviction runs:**
- **Launch:** before a download that would cross the floor. The window text reads "Freeing space: removing N games (X GiB)".
- **`blowcart cache`:** lists downloaded games (size, last played, pinned, orphaned), and free space against `min_free`.
- **`blowcart cache pin|unpin|evict <game>`:** `<game>` is a ROM path or a RomM id.
- **`blowcart cache trim`:** evicts down to `min_free` now. It includes orphaned games, after the `local` ones. Unlike a launch, it is best effort: if the floor can't be reached, it evicts every candidate and reports the shortfall.
- **Sync** never evicts.

## 7. Launch, recovery and M2 carry-overs

**Path mapping.**
- For a folder, ES-DE passes the inner file, `<sys>/X.m3u/X.m3u` (§8). Before the download, `X.m3u` is a placeholder file, so ES-DE passes `<sys>/X.m3u`. Both map to the same row.
- On the launch that downloads a folder, every argv entry equal to `<sys>/X.m3u` is replaced by `<sys>/X.m3u/X.m3u`. Later launches get the inner path from ES-DE and need no substitution. The same applies to a multi-member `unpack`.
- The fast path for downloaded games handles folders without a window or a RomM call, and sets `last_played`.

**Manifest.** After a swap, fetch writes `~/.local/share/blowcart/manifests/<id>.json`, listing each file's relative path, size and SHA-1. It lives outside `tmp/`, so sweeps never touch it. Single-file layouts don't need one: the placeholder's SHA-1 covers them.

**Stale `downloading` (M2 must-have).** A `downloading` row whose lock isn't held:
- If the file or folder is in place and verified, the row becomes `local`. A single file is checked against the row's SHA-1; a folder, every file against its manifest, or against RomM's list when there is no manifest.
- If the placeholder is in place, the row becomes `remote`.
- Anything else is first repaired by swap recovery (§5.1), then checked again. If still neither, `doctor` reports it and leaves it alone.

This runs in `doctor` and `sync`, and for the launched game in `launch`.

**Read-only fast path (M2 must-have).** `State::open_readonly` opens with `SQLITE_OPEN_READ_ONLY`, runs no migrations and doesn't wait on a busy lock. If the schema version is older than this build's, the fast path falls back to the normal open.

**Sweep (M2 must-have).** `doctor`, `sync` and every fetch:
- delete `.blowcart-part` files and `tmp/<id>/` folders whose `<id>.lock` isn't held;
- delete stray `<sys>/.*.blowcart-part` files from the M2 cross-device path;
- run swap recovery on any `*.blowcart-new` / `*.blowcart-old` in system folders that state knows about.

**New errors.**

| Situation | Behaviour |
|---|---|
| The download doesn't fit even after evicting every candidate | Error with the space needed and free. Nothing is evicted. |
| A zip contains an unsafe entry | Refused, the staging folder deleted, error shown |
| One file fails its check twice | Error. The other finished `.part` files are kept for resuming. |
| The placeholder changed during the download | As in M2: the swap is refused and the staged files are kept |

## 8. Task 0: device checks (done 2026-12-09)

On the Ally, in Game Mode, with two multi-disc games placed by hand in the M3 layout (`psx/Chrono Cross.m3u/`, `gc/Resident Evil 4 (USA).m3u/`, files downloaded by file id and SHA-1 checked):

1. **PASS.** ES-DE lists a `Name.m3u/` folder as one game. The author already kept four PSX games this way (`Crash Bandicoot.m3u/` and others, with play history), and `Dead or Alive.m3u` matches the name M3 gives that RomM game, so sync will link it. ES-DE's log shows the command gets the inner file: `DuckStation.AppImage -batch …/psx/Chrono\ Cross.m3u/Chrono\ Cross.m3u`.
2. **PASS.** DuckStation (EmuDeck's PSX default) starts Chrono Cross from the `.m3u` and its Change Disc list offers Disc 2. RetroArch cores were not checked.
3. **PASS.** Dolphin boots Resident Evil 4 from a two-`.rvz` `.m3u`. Disc change was not checked. `gc` counts as a system with `.m3u` support. The `gc` command was already wrapped, and the wrapper passed the real folder game straight through.
4. **PASS.** `/api/roms/{file_id}/files/content/{name}` honours `Range`. It needs the file id (§2).

Also seen: the `psx` command is not wrapped yet, because M2 only wraps systems that hold blowcart games and every PSX game was skipped. M3's sync wraps it once PSX games are placed.

## 9. Testing

| Level | Coverage |
|---|---|
| Unit | Layout selection for every row of §4's table and every skip reason. m3u generation: natural sort, cue vs gdi vs bare discs, RomM's own m3u. `plan_eviction`: order, protection, stop point, not-enough. Zip extraction refusal (absolute paths, `..`, symlinks). Swap recovery for each crash point. Size parsing. Migration 1→2 on an M2 database. |
| Integration (wiremock) | Multi-file fetch with resume and a per-file hash failure. Unpack. Eviction during launch. argv substitution. Stale `downloading` for a file and for a folder. Sweep. The `cache` CLI. |
| Live (local Docker RomM, `#[ignore]`) | `dev/romm/seed.sh` gains a small multi-disc cue/bin game and a zip. |
| Device (Ally) | Final Fantasy VII from placeholder to a disc swap. Tomb Raider (57 tracks). A forced eviction with a high `min_free`. `doctor` after an interrupted swap (process killed between the swap's renames). |

## 10. Out of scope

7z and rar unpacking. Multi-file games on systems without `.m3u` support. Eviction during `sync`. Pinning from ES-DE (later, via Decky or ES-DE collections). The egui UI (M4): eviction and progress text go through the M2 zenity window.
