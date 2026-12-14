# blowcart

Your whole [RomM](https://github.com/rommapp/romm) library in [ES-DE](https://es-de.org): games download when you launch them.

blowcart lists every game from your RomM server in ES-DE without copying the library to your device first. The first time you press Play, it downloads the game and then launches it.

> **Status: early development.** Built and tested first on SteamOS with EmuDeck (ASUS ROG Ally). Today it can put your RomM library into ES-DE as placeholders, download a game when you launch it, handle multi-file games and zips, and free disk space by evicting games you haven't played for a while. Expect breaking changes.

## What works now

- `blowcart login --url <RomM URL> --code <pairing code>` pairs with RomM using a pairing code from its web UI. No password is stored on the device.
- `blowcart sync` adds every RomM game to ES-DE: a placeholder file, a `gamelist.xml` entry and cover art. Your own gamelist edits are kept.
- `blowcart launch <rom> -- <emulator command>` is what ES-DE runs. A placeholder is downloaded first, with a full-screen, gamepad-driven progress window (B cancels; on an error, A retries and B goes back), or progress lines on stderr when there is no display. Real files launch straight away.
- `blowcart fetch <rom>` downloads one placeholder without launching it.
- `blowcart doctor` checks the setup and re-adds the launch wrapper if it's missing.
- `blowcart cache` lists downloaded games and manages the cache (see [Cache](#cache)).
- `blowcart status` shows the games blowcart manages and any RomM platforms it can't map to an ES-DE system.

### How launching works

`sync` adds a wrapper to the systems it manages in ES-DE's `custom_systems/es_systems.xml`, so each launch command starts with `blowcart launch`. Files that aren't blowcart placeholders pass straight through to the emulator. Downloads resume, are checked against RomM's size and SHA-1 (archives by size, since RomM hashes their contents, and zips also by their CRCs), and need free space for the game. If EmuDeck resets that file, `doctor` or the next `sync` puts the wrapper back. While ES-DE is running, `sync` defers its library changes but still repairs the wrapper, which takes effect after ES-DE restarts.

The wrapper points at the blowcart binary that last ran `sync` or `doctor`. If you move or delete that binary, run `blowcart doctor` from the new location. The original file is kept as `custom_systems/es_systems.xml.blowcart.bak`.

### Multi-file games and zips

Sync looks at each game's file list (one extra RomM request, only for new or changed games) and picks how to put it in ES-DE:

- **Multi-disc and multi-file games** become a folder named `Name.m3u/` with a `Name.m3u` playlist inside, which ES-DE launches as one game. Each file downloads by its own id, is checked against its size and SHA-1 (archives by size, zips also by their CRCs), and the folder appears only when complete. The playlist lists the discs (`.cue`, `.gdi`, `.chd`, ...) in natural order, or is RomM's own `.m3u` if the game has one.
- **Zips** the system can't read itself (its ES-DE extension list lacks `.zip`) are downloaded and unpacked; a zip that fails its CRCs is deleted, so the next launch downloads it again. A single file inside becomes the game and is checked against RomM's SHA-1 after unpacking; several files become a folder.
- **Skipped games**, with a reason in `sync` and `status`: the system doesn't list `.m3u` (so a multi-file game can't launch), the game has no recognisable launch file, a file name isn't safe to write (a path separator, `..`), a multi-file game with two files of the same name (say `Disc 1/Track 01.bin` and `Disc 2/Track 01.bin`, which one folder can't hold), a zip RomM has no file list for, or a 7z/rar archive the system doesn't accept. Nothing is guessed: a skipped game is simply not added.

An interrupted download resumes where it stopped, and `doctor`, `sync` and `launch` clean up leftovers from a crash.

## Cache

Downloaded games stay on disk until the free space on their system's folder would drop below `cache.min_free`. Then launching a game evicts the least recently played games on the same drive first (a system folder on an SD card only evicts games on the SD card), turning them back into placeholders, until the new game fits. Sync never evicts.

```toml
# ~/.config/blowcart/config.toml
[cache]
min_free = "20 GiB"   # the default; units GiB, MiB, GB, MB
```

`min_free` only sets how far eviction frees space. A launch fails only when the game doesn't fit even after evicting everything it may, or when blowcart's download folder (`<roms>/.blowcart/tmp`) is on another drive than the system folder and the download doesn't fit there.

```sh
blowcart cache              # free space, then each downloaded game: size, last played, flags
blowcart cache pin <game>   # never evict this game
blowcart cache unpin <game>
blowcart cache evict <game> # turn one game back into a placeholder now
blowcart cache trim         # on each drive, evict least recently played games until min_free is free
```

`<game>` is a RomM id or the game's path. Eviction only touches games blowcart downloaded: files and folders you put in your ROM folders yourself, including your own `Name.m3u/` folders that sync linked, are never evicted or swept. A downloaded folder game that holds a file blowcart didn't put there (a `.sbi`, a patch, a save) is never evicted either: launches pass it over, `cache trim` skips it and says so, and `cache evict` refuses, naming the file. Games that RomM no longer lists ("orphaned") are evicted only while ES-DE is not running.

## Saves and play time

**Experimental: not recommended yet.** RetroArch's own Cloud Sync can talk to RomM over WebDAV, and blowcart can switch it on. Tested with RetroArch 1.22.2 on a ROG Ally, it has three problems that can lose progress:

- It syncs only when a game starts, never when it closes. A save made on this device reaches RomM only the next time a RetroArch game starts here.
- A save it downloads arrives after the game has already started without one. When you quit, the game writes its empty save over the download, and the next start uploads that empty save to RomM.
- Deleting a save locally deletes it in RomM too, even with `cloud_sync_destructive` off.

A later version of blowcart will sync saves itself, before the emulator starts and after it exits. Until then, leave Cloud Sync off unless you accept these risks. The commands:

```sh
blowcart retroarch enable --username <your RomM username>   # asks for the password
blowcart retroarch disable
```

Add `--password-stdin` to read the password from one line of stdin instead of asking. Quit RetroArch first: both commands refuse while it runs, because RetroArch rewrites `retroarch.cfg` when it exits. `enable` backs the file up once as `retroarch.cfg.pre-blowcart`, changes only the Cloud Sync keys, and syncs saves only (not configs, system files or states). You need to have started RetroArch once so that `retroarch.cfg` exists. Running `enable` again changes nothing. `disable` turns Cloud Sync off and clears the URL and login it stored. `blowcart doctor` reports whether Cloud Sync is on and points at your RomM; it never changes it.

RomM's WebDAV only accepts a RomM username and password, not the pairing token, so **the password is stored in plain text in `retroarch.cfg`**. Use an account you are comfortable with that on.

**Standalone emulators (PCSX2, DuckStation, Dolphin, Ryujinx and so on) don't sync saves yet.**

Every game you launch through blowcart, with any emulator, is reported to RomM as a play session (start, end and length) from this device. Sessions shorter than 10 seconds are dropped; change that with:

```toml
# ~/.config/blowcart/config.toml
[play]
min_session_secs = 10   # the default
```

The send never delays ES-DE: it gives up after 5 seconds, and the session stays queued. `sync` and the next launch retry the queue, and `blowcart status` shows how many sessions are waiting (and why one was rejected).

## Roadmap

1. **Library in ES-DE.** Done.
2. **Play:** download on launch through a wrapper around ES-DE's launch commands, plus `fetch` and `doctor`.
3. **Real games:** multi-disc and multi-file games, zips and a cache with a size limit. Done.
4. **UI:** a full-screen progress window you can use with a gamepad.
5. **Play time** reported to RomM for every game, plus an experimental switch for RetroArch Cloud Sync. Save sync done by blowcart itself (RetroArch and standalone emulators) comes later.
6. **Release:** `setup`/`uninstall`, a systemd timer, prebuilt binaries and docs.

Design: [docs/superpowers/specs/2026-12-05-blowcart-design.md](docs/superpowers/specs/2026-12-05-blowcart-design.md).

## Requirements

- RomM 5.4 or newer (RetroArch Cloud Sync and play sessions need RomM 5.5 or newer; verified on 5.5.2)
- ES-DE (tested with the EmuDeck setup on SteamOS)

## Building

```sh
cargo build --release
```

The binary is `target/release/blowcart`. `DEPLOY_HOST=deck@<device-ip> dev/deploy.sh` builds it and copies it to a device over SSH.

## License

MIT. See [LICENSE](LICENSE).
