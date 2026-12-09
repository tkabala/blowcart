# blowcart

Your whole [RomM](https://github.com/rommapp/romm) library in [ES-DE](https://es-de.org): games download when you launch them.

blowcart lists every game from your RomM server in ES-DE without copying the library to your device first. The first time you press Play, it downloads the game and then launches it.

> **Status: early development.** Built and tested first on SteamOS with EmuDeck (ASUS ROG Ally). Today it can put your RomM library into ES-DE as placeholders and download a game when you launch it. Archives, multi-file games and a cache limit are next. Expect breaking changes.

## What works now

- `blowcart login --url <RomM URL> --code <pairing code>` pairs with RomM using a pairing code from its web UI. No password is stored on the device.
- `blowcart sync` adds every RomM game to ES-DE: a placeholder file, a `gamelist.xml` entry and cover art. Your own gamelist edits are kept.
- `blowcart launch <rom> -- <emulator command>` is what ES-DE runs. A placeholder is downloaded first, with a progress window if zenity is available. Real files launch straight away.
- `blowcart fetch <rom>` downloads one placeholder without launching it.
- `blowcart doctor` checks the setup and re-adds the launch wrapper if it's missing.
- `blowcart status` shows the games blowcart manages and any RomM platforms it can't map to an ES-DE system.

### How launching works

`sync` adds a wrapper to the systems it manages in ES-DE's `custom_systems/es_systems.xml`, so each launch command starts with `blowcart launch`. Files that aren't blowcart placeholders pass straight through to the emulator. Downloads resume, are checked against RomM's size and SHA-1, and need free space for the game. If EmuDeck resets that file, `doctor` or the next `sync` puts the wrapper back. While ES-DE is running, `sync` defers its library changes but still repairs the wrapper, which takes effect after ES-DE restarts.

The wrapper points at the blowcart binary that last ran `sync` or `doctor`. If you move or delete that binary, run `blowcart doctor` from the new location. The original file is kept as `custom_systems/es_systems.xml.blowcart.bak`.

## Roadmap

1. **Library in ES-DE.** Done.
2. **Play:** download on launch through a wrapper around ES-DE's launch commands, plus `fetch` and `doctor`.
3. **Real games:** archives, multi-disc and multi-file games, and a cache with a size limit.
4. **UI:** a full-screen progress window you can use with a gamepad.
5. **Saves and play time** synced through RomM.
6. **Release:** `setup`/`uninstall`, a systemd timer, prebuilt binaries and docs.

Design: [docs/superpowers/specs/2026-12-05-blowcart-design.md](docs/superpowers/specs/2026-12-05-blowcart-design.md).

## Requirements

- RomM 5.4 or newer
- ES-DE (tested with the EmuDeck setup on SteamOS)

## Building

```sh
cargo build --release
```

The binary is `target/release/blowcart`. `DEPLOY_HOST=deck@<device-ip> dev/deploy.sh` builds it and copies it to a device over SSH.

## License

MIT. See [LICENSE](LICENSE).
