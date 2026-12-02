# Sim rig checklist (Phase 3)

Nothing in this app has talked to a real VRS wheel base yet. Everything below was only tested
against a fake wheel base. Run these on the rig, in order, and tick them off. Stop at the first
failure in part B and send the log (see the end).

## A. Setup

1. Have the **DirectForce Config Tool** on the rig. It does not need to be installed: the file as
   downloaded from VRS (e.g. `DirectForce.1.0.0.1.app.exe`) works too. The default is the install
   location `%LOCALAPPDATA%\DirectForce\DirectForce Config tool.exe`; for any other location put its
   path in the General tab later, or in `settings.json` as `general.config_tool_exe`.
2. Copy `target\release\VrsProfileCalibSelector.exe` to a permanent folder on the rig (for example
   `C:\Tools\VrsSelector\`).
3. **Close the Config Tool and VRS ONE** for part B. The first run loads VRS's own driver library for
   the first time.

## B. Talking to the wheel base (command line)

Run these in a terminal in the exe's folder. Every command prints its result and exits. The full
technical list, with what each failure means, is in `docs/sdk-findings.md` §7.

| # | Command | Expected |
|---|---|---|
| B1 | `VrsProfileCalibSelector --list` | No crash. Lists the profiles and the calibration profiles, `*` = active, same as the Config Tool shows. |
| B2 | `VrsProfileCalibSelector --read-calibration` | Prints the active calibration profile. |
| B3 | `VrsProfileCalibSelector --select "<another profile>" --list` | The `*` moves. The Config Tool, when restarted, shows the same active profile. |
| B4 | `VrsProfileCalibSelector --apply-calibration "<another calibration profile>" --read-calibration` | Prints the new one. **The wheel's center really changes** to the one stored in it. |
| B5 | Run B4 again with the same name | Nothing changes (no-op). |
| B6 | `--apply-calibration "Nope"` | Error, nothing written, exit code 1. |
| B7 | After B4, run B3 with another profile, then B2 | The calibration profile did **not** change with the profile switch. |
| B8 | Run `--list` twice, then B2 | `--list` did not change the active calibration profile. |
| B9 | Power-cycle the wheel base, then B2 | The calibration profile chosen in B4 is still selected (it was not only temporary). If it reverted, tell me: the app may need to save it. |

## C. The app itself

Start it normally (double-click). The settings window opens and a tray icon appears. The
window, taskbar, tray and exe all show the new wheel icon.

1. **Status tab** (opens first): "Wheel base connected" within a few seconds, the active profile and
   calibration shown in large type. Clicking another profile or calibration switches to it.
1a. **Reconnect without polling:** wait about a minute with the wheel base **off** (the log says
   "waiting until a controller is plugged in"), then switch it on: "Wheel base connected" within a
   few seconds, and the log shows "VRS wheel base connected". If it stays "Not connected", click
   Refresh on the General tab and tell me whether that connects.
1b'. **Offline without clicking:** with the Status tab open, switch the wheel base off (or unplug its
   USB). Within about a second the badge shows "Wheel Base Offline" without clicking Refresh. If it
   stays "Connected", tell me: the wheel base may stay on USB when switched off.
1c. **Click a profile card:** the card shows "Applying" with a spinner and the other cards cannot be
   clicked; then it becomes Active without moving the mouse.
1b. **General tab:** "Closing the window keeps the app running in the tray" is ticked. Close the
   window with X: the app stays in the tray (left-click the tray icon to reopen; right-click shows the menu). Untick it, close
   again: the app exits. Tick it again afterwards.
2. **Devices tab:** your button box / rims are listed. Tick the ones you use. Use "Identify by pressing a
   button" if one is missing.
3. **Profiles tab:** tick and order the profiles the button should cycle through.
4. **Calibrations tab:** the wheel base's calibration profiles are listed. Tick and order the ones the
   calibration button should cycle through. "Apply now" selects one on the wheel base.
5. **Buttons tab:** bind one controller button to "Next profile" and one to "Next calibration" with
   "Press to bind". Also bind a **keyboard key** (for example F9). Cancel a "Press to bind" once and check
   that the wheel button works again immediately.
6. **Overlay, in game:** start iRacing in **borderless/windowed** mode. Press the profile button: the list
   appears with the active profile highlighted and a 5 s countdown on the same line. Each press moves down
   and wraps around. After 5 s without a press the highlighted profile is applied and a ✓ line shows.
   **The game keeps focus** (no stutter, inputs still work). Repeat with the calibration button and the
   keyboard key. Repeat in **Le Mans Ultimate**.
7. **Exclusive fullscreen:** expected that the overlay is hidden behind the game. If you need it there,
   turn on "Speak the applied entry" in the General tab.
8. **Auto profile:** in the Auto Profile tab, switch it on and add rules for iRacing and LMU. Start each
   game: its profile is applied as soon as the game window appears (event-driven, no polling).
   Quitting the game changes nothing; the log shows the game stopped right when it exits. Switch
   auto profile off: the log says "not watching for games".
9. **Auto calibration:** switch it on and add a rule per rim. Swap rims: the matching calibration is
   applied within about 4 s.
9a. **Silent when nothing changes:** with auto calibration on and the rim's calibration already
   active, restart the app (or switch the wheel base off and on): no "✓ Calibration" frame appears
   and the log says "already active ... nothing to change". Select another calibration with the
   button, restart: now the frame appears and the calibration is switched back.
9c. **History:** the History page (and tray → Change history) lists each change with Auto or
   Manual and its trigger ("iRacing started", the rim's name, "Button or key", "Settings
   window"). Export JSON writes a file with the same entries. After a restart the list is still
   there.
9b. **Raw input (event-driven buttons):** every bound wheel/button-box button and keyboard key opens
   the overlay as before, also while the game has focus. Existing bindings keep working (same
   button numbers). Note: a button held down while the app starts fires once on its first report.
10. **Plugging a controller while the app runs:** with the app running, plug in a wheel / button box
    that was not connected at start. Within about 1 s "Press to bind" detects its buttons, and its
    existing bindings work. The log shows "controllers changed; reloading the joystick list"
    (Windows reports the plug-in; nothing is polled).
11. **USB port change:** plug the button box / a rim into a different USB port. Bindings and auto
    calibration still work (devices are matched by their ids, not by port).
12. **Start with Windows:** tick it in the General tab, reboot with a rim connected. The app starts in the
    tray only (no window), and the rim's calibration is applied once the wheel base is up.
13. **Second launch:** start the exe again while it runs: the existing window comes to the front, no
    second copy.
14. **Pause:** tray menu → Pause: buttons and auto rules do nothing. Resume restores them.
14b. **Tray tooltip:** hover the tray icon: three lines, a green (online) or red (offline) dot
   with "Wheel base online/offline", then "Profile: …" and "Calibration: …". Switch the wheel base
   off with the window closed: the tooltip turns red without opening the window. If the dot shows
   without colour, tell me.
15. **Config Tool open at the same time:** with the Config Tool or VRS ONE open, button switching still
    works (they do not refresh their display until reopened; that is expected).
16. **Game as administrator:** if a game runs elevated, check the buttons still work. If not, run the app
    as administrator too.
17. **Export / Import:** export the settings, import them on another PC (or after deleting
    `%APPDATA%\VrsProfileCalibSelector\settings.json`): everything is back.

## If something fails

Send me:
- the step number and what you saw;
- the log: `%LOCALAPPDATA%\VrsProfileCalibSelector\logs\` (newest file);
- for part B, the full terminal output.

For more detail in the log, open a Command Prompt (cmd) in the exe's folder and run
`set RUST_LOG=debug` then `VrsProfileCalibSelector --console` (in PowerShell:
`$env:RUST_LOG="debug"; .\VrsProfileCalibSelector --console`).
