# M1 verification: library in ES-DE

Run on 2026-12-08 on a real device, not the dev VM. The VM was stuck at first boot.

- **Device:** ASUS ROG Ally, SteamOS 3.9.5 (build 20261023.100), glibc 2.43
- **Frontend:** EmuDeck, ES-DE AppImage, `MediaDirectory` = `~/Emulation/tools/downloaded_media`
- **Server:** RomM 5.4.1 at `http://192.168.88.10:8081`, 15 platforms, about 5700 ROMs
- **Binary:** release build from `m1-library`, copied with `DEPLOY_HOST=deck@… DEPLOY_PORT=22 dev/vm/deploy.sh`

## Results

| Plan step | Check | Result |
|---|---|---|
| 1 | SSH to the device, EmuDeck with ES-DE | PASS |
| 2 | `login` with a pairing code, then `sync` | PASS (after fixes, below) |
| 2 | First `sync` | `created: 5597, linked: 11, updated: 0, removed: 0, orphaned: 0`, `skipped (multi-file, M3): 101`, 3m01s |
| 2 | Second and third `sync` | All counters 0, no warnings |
| 3 | ES-DE shows the RomM games under their systems with covers | PASS (checked by the user in Game Mode) |
| 3 | The user's local ROMs and scraped data unchanged | PASS: every ROM file from before the sync is still present, the original gamelist entries are kept, and local games such as Dr. Mario (gb) are linked, not overwritten |
| 4 | `sync` while ES-DE is running | PASS: `deferred: ES-DE is running`, exit code 75 |

Backups made before the first sync are on the device: `~/esde-gamelists-pre-blowcart-20261208.tgz` and
`~/roms-files-pre-blowcart.txt`.

## Bugs found and fixed

1. **Platform mapping keys** (`aa1e0c2`). The built-in table used IGDB slugs (`ps`,
   `genesis-slash-megadrive`, `turbografx16--1`). RomM 5.x's `fs_slug` for a recognised
   platform is its universal slug (`UniversalPlatformSlug` in `backend/utils/platform_slugs.py`:
   `psx`, `genesis`, `tg16`). Because of this, 820 games were unmapped. `ps3` was also added.
   Ruling: `genesis` maps to the ES-DE `genesis` system, because EmuDeck users' Genesis ROMs
   live there.
2. **Empty cover path** (`4a61a19`). RomM sends `path_cover_large: ""` for a game with no
   cover. Fetching it requested `/assets/romm/resources/` and got 403, for 154 games.
3. **Re-sync count** (`4a61a19`). Every known game was counted as `updated` (5608), even
   when nothing had changed. Now only a relink or a changed state row counts. Gamelist entries
   and missing covers are still refreshed.

## Confirmed along the way

- The cover URL `<base>/assets/romm/resources/<path_cover_large>` works with the client
  token. The Task 7 ruling is now confirmed.
- ES-DE's `MediaDirectory` override (EmuDeck) is followed.

## Out of scope

- Spec §10 item 5 (reading `es_systems.xml` from the AppImage) waits until M2.
- Multi-file games (101 here, mostly PSX) are skipped until M3.
- Launching a RomM game needs the M4 launch wrapper. The Game Mode spike for it passed
  (`dev/spike/RESULTS.md`).
