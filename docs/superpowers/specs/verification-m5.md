# M5 device verification

- Date: 2026-12-14
- Device: ASUS ROG Ally, SteamOS, Game Mode, ES-DE with EmuDeck, Flatpak RetroArch 1.22.2
- Server: RomM 5.5.2
- Build: branch m5-saves

| # | Check | Result |
|---|---|---|
| 1 | `blowcart retroarch enable --username …` writes `cloud_sync_enable`, `cloud_sync_driver = "webdav"`, `webdav_url/username/password` and the toggles. The two existing keys are updated in place, the new ones appended once, and the backup is `retroarch.cfg.pre-blowcart`. `doctor` then says "RetroArch Cloud Sync to RomM is on". | PASS |
| 2 | Play session for a RetroArch game (SNES, A Link to the Past): RomM shows 2 min 32 s from the device "steamdeck" (client blowcart), registered on the first launch. The queue is empty afterwards. | PASS |
| 3 | Play session for a standalone emulator (PS1 Chrono Cross in DuckStation): sessions of 13 s and 99 s appear in RomM. There is no save sync, as designed. | PASS |
| 4 | A RetroArch save is uploaded to RomM under the right game. | PASS, but only on the **next game start**: RetroArch 1.22.2 syncs only when content loads, never when it closes |
| 5 | A save in RomM comes back to a device without it. The local save and `downloads/manifest.local` were moved aside to simulate a new device. | **FAIL** (RetroArch). It fetched the save correctly, but only after the core had already started with empty SRAM ("Skipping SRAM load"). On quit, the core wrote the empty SRAM over the download. |
| 6 | Deleting a save locally, with the manifest kept. | RetroArch **deleted the save in RomM**, even with `cloud_sync_destructive = "false"`. This was a test save, restored from a copy. |
| 7 | Wi-Fi off: ES-DE comes back immediately after quitting. The 85 s session is queued (`status`: "play sessions waiting: 1"), and `blowcart sync` with Wi-Fi back on sends it ("play sessions sent: 1, rejected: 0", and it is in RomM). Sending works while sync is deferred because ES-DE is running. | PASS |

Conclusion: play time works for every emulator. RetroArch Cloud Sync is unsafe for moving between devices (checks 4–6), so the README calls `retroarch enable` experimental and not recommended. Save sync done by blowcart itself goes to a later milestone: it downloads before the emulator starts and uploads after it exits, for RetroArch and for standalone emulators.

Also found: on the Ally, EmuDeck sets a per-system emulator in ES-DE (`<alternativeEmulator>` in each gamelist). PS1 uses DuckStation, PS2 PCSX2, PSP PPSSPP, GameCube and Wii Dolphin, DS melonDS, 3DS Azahar, Switch Ryujinx and PS3 RPCS3, all standalone. RetroArch covers only the cartridge-era systems.
