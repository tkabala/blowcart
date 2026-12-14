# M4 verification: UI

Run on 2026-12-14 on the ASUS ROG Ally in Game Mode (SteamOS, EmuDeck, ES-DE AppImage) against the RomM 5.4.1 server on the local network. Binary: release build of `m4-ui` (c8f7e42, then e2df9fb after the stage fix), deployed with `dev/deploy.sh`. The checks were run by the user. The Task 0 probe results are in the [M4 design](2026-12-14-m4-ui-design.md) §8.

| Step | Check | Result |
|---|---|---|
| 1 | A placeholder launch shows the full-screen window on top, sharp, with cover, title and system | PASS |
| 2 | Progress, speed and time left move; the game starts after the window is gone; quitting returns to ES-DE | PASS (stage label: see Findings) |
| 3 | B during a download returns to ES-DE within about 1 s; the next launch resumes | PASS |
| 4 | RomM unreachable (Wi-Fi off): error screen with A Retry; after reconnecting, A resumes and the game starts | PASS |
| 5 | B on the error screen returns to ES-DE | PASS |
| 6 | Multi-disc placeholder (Final Fantasy VIII): "verifying" and "installing" stages shown, then it starts | PASS |
| 7 | The A press that launched the game in ES-DE does not act on the window | PASS |

## Findings

- The stage line read "connecting" for the whole download: `fetch` sends no "downloading" stage, and byte updates didn't change the label. Fixed in e2df9fb: a byte update sets the stage to "downloading", including between the files of a multi-file game. Redeployed. The user did not re-run the checks against e2df9fb.
- Task 0 found the window coming up at 800×600 px with a system scale of 3 on gamescope's 1920×1080 output, which clipped text. The window now sizes itself to the monitor and sets its own scale (960×540-point canvas), and step 1 found no clipping.
- A deploy while a game launched through blowcart is still running fails with "text file busy" (`scp` onto the running binary). Uploading to a temporary name and renaming it into place works. `dev/deploy.sh` could do that.
