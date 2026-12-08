# M2 verification: play

Run on 2026-12-09 on the ASUS ROG Ally (SteamOS 3.9.5, EmuDeck, ES-DE AppImage) against the RomM 5.4.1 server on the local network. Binary: release build of `m2-play` (215f3b7), deployed with `dev/vm/deploy.sh`.

| Step | Check | Result |
|---|---|---|
| 1 | Back up `custom_systems/es_systems.xml`, deploy | PASS |
| 2 | `sync` adds the wrapper; `doctor` all ok; EmuDeck's entries unchanged apart from the prefix | PASS: 15 systems wrapped (13 copied from ES-DE's built-in file, 2 wrapped in place), 31 s |
| 3 | `blowcart fetch` one placeholder over SSH | PASS: 128 KB GB game, SHA-1 checked, `status` shows `local: 1` |
| 4 | Desktop Mode launches | NOT RUN: ES-DE in Desktop Mode got no controller input, so no game could be picked. ES-DE was never used in Desktop Mode on this device before, and blowcart doesn't touch input, so this looks unrelated; recheck in M4 with the gamepad UI |
| 5 | Game Mode: SNES (4 MB), PSP (560 MB, standalone), PS2 (4.3 GB) download on launch and start | PASS. The SNES download finished before the window could show |
| 5 | Game Mode: cancel halfway, back in ES-DE; relaunch resumes | PASS |
| 6 | Simulated EmuDeck reset, then `doctor` | PASS: `fixed: launch wrapper re-added` for all 15 systems; a second run reports it in place |

## Findings

- The zenity window renders at a poor resolution in Game Mode (small, scaled up by gamescope). M4's full-screen egui window replaces it.
- PSX games aren't wrapped yet: they are all multi-file in this library (M3).
- Not checked: whether ES-DE shows an error popup after a cancel (blowcart exits 1). Look at it on the next M3 device run.
