# M3 verification: real games

Run on 2026-12-13 on the ASUS ROG Ally (SteamOS 3.9.8, EmuDeck, ES-DE AppImage) against the RomM 5.4.1 server on the local network. Binary: release build of `m3-real-games` (ea69f03, then 94542bd after the archive-hash fix), deployed with `dev/deploy.sh`. The live tests (`cargo test --test live_romm -- --ignored`) pass against the local Docker RomM with the 5 seeded games, including a two-disc psx folder and a ps2 zip.

| Step | Check | Result |
|---|---|---|
| 1 | Deploy; `sync` runs migration 2 and adds multi-file games | PASS: 124 games added (remote 5931 → 6055), 22 s; `doctor` all ok |
| 2 | `fetch` Tomb Raider (psx, 57 tracks) | PASS: 631.8 MB in 29 s; `psx/Tomb Raider.m3u/` holds 57 bins, the cue and the inner m3u; manifest written |
| 3 | Forced eviction: `cache trim` with `min_free` above free space | PASS: 3 oldest games evicted, stopped at the floor; placeholders and gamelist entries back |
| 3 | Forced eviction at download: `fetch` with `min_free` above free space | PASS: "removing 4 games (0.6 GiB)", then the download |
| 4 | Kill `fetch` between swap renames (`kill -STOP` once `.blowcart-new` exists, then `-KILL`), then `doctor` | PASS: frozen with the game folder gone and both `.blowcart-new` and `.blowcart-old` present; `doctor`: "finished an interrupted install" and "was stuck downloading; now local"; folder complete |
| 5 | A zipped game on a zip-reading system (`arcade/pacman.zip`) | PASS after 94542bd (see Findings) |
| 6 | Game Mode (by the user): Final Fantasy VII from placeholder, start, swap to disc 2 | PASS |

## Findings

- RomM's `sha1_hash` for an archive (game- and file-level) is the hash of its contents, not of the archive file. The live tests caught it for unpacked zips; review showed it broke every zipped game in the plain file layout too (already the case in M2). Since 94542bd archives (`zip`, `7z`, `rar`, `tar`, `gz`, `tgz`, `bz2`, `xz`) are checked by size only, and a single-member zip that blowcart unpacks is checked against the SHA-1 after extraction.
- `blowcart status | head` panics on a broken pipe (`println!`). Cosmetic; deferred.
- `tmp/<id>.lock` files are never removed (8 left on the Ally since M2). Harmless; deferred.
