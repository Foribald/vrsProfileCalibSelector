<img width="1204" height="890" alt="image" src="https://github.com/user-attachments/assets/49991209-ac48-4ed7-a447-298d521523fb" />

# VRS Profile & Calibration Selector

Switch **VRS DirectForce Pro** wheel base profiles and calibrations from a controller button (or a
keyboard key) while you drive, without alt-tabbing.

- Press the **profile** button: a small overlay lists your chosen profiles with the active one
  highlighted. Each press moves down (and wraps around). After 5 s without a press, the highlighted
  profile is applied. The countdown is shown on the highlighted line.
- The **calibration** button works the same way for calibrations. A calibration is a calibration
  profile stored on the wheel base (it holds the steering center of a rim); you create one per rim
  once with the DirectForce Config Tool's calibration wizard.
- **Auto profile:** applies a profile when iRacing or Le Mans Ultimate (or a game you add) starts.
- **Auto calibration:** applies a calibration when a given wheel rim / controller is connected.
  Devices are recognised by their USB ids, so changing USB port does not matter.
- **Status** page: the active profile and calibration at a glance; click one to switch.
- Runs in the tray (closing the window keeps it running there, or exits it if you untick that
  option), optionally starts with Windows, settings in JSON with import/export.
- Minimum footprint: no timer, event based. 
  The settings window's graphics are released while it is closed, so the app idles in the tray at a few MB of
  RAM.

The look follows the VRS DirectForce design system (`docs/vrs_directforce_design_system.md`):
dark carbon surfaces, racing crimson for the active item and primary actions, telemetry teal for
connected hardware. Bundled fonts: Afacad Flux, Instrument Sans, Source Code Pro (SIL Open Font
License) and a subset of Material Symbols (Apache 2.0); licences in `assets/fonts/`.

Built on what [vrs-profile-switcher](https://github.com/mariuskuzmin-ux/vrs-profile-switcher) found
out about the VRS SDK.

## Requirements

- Windows 10/11, a VRS DirectForce Pro wheel base.
- The **DirectForce Config Tool**: either the file as downloaded from VRS, not installed (for
  example `DirectForce.1.0.0.1.app.exe`), or the installed `DirectForce Config tool.exe` (default:
  `%LOCALAPPDATA%\DirectForce\`); both are the same program. Set its path on the General tab. The
  app takes VRS's own SDK out of it at runtime (no VRS files are shipped); the Config Tool does not
  need to be running, and the app never runs it. VRS ONE cannot be used instead: it does not contain
  the SDK. While the SDK cannot be loaded, the window opens on General (even when started in the
  tray) and every page asks for this path first.
- After updating the Config Tool, restart the app: it extracts the SDK again by itself when the
  Config Tool file changed. The General tab's **Re-extract SDK** button forces it.
- Games in **borderless or windowed** mode to see the overlay (exclusive fullscreen draws over it; the
  optional spoken announcement covers that case).

## Use

1. Run `VrsProfileCalibSelector.exe`. The settings window opens on the **Status** page; the tray icon
   stays when you close it (unless "Closing the window keeps the app running in the tray" is off).
2. **Devices:** tick your button box / rims. **Profiles** and **Calibrations:** tick and order what the
   buttons cycle through. **Buttons:** "Press to bind" a button (or a key) for each action.
3. Optional: **Auto Profile**, **Auto Calibration**, **Overlay** position and size, **Start with Windows**.

Settings: `%APPDATA%\VrsProfileCalibSelector\settings.json`. Logs and the extracted SDK:
`%LOCALAPPDATA%\VrsProfileCalibSelector\`.

Notes:
- A bound keyboard key still reaches the game and other programs; function keys or the numeric keypad
  are good choices.
- Buttons and keys come from the Windows Raw Input API (`WM_INPUT`): the app sleeps until a device
  actually reports a press, so it uses almost no CPU while you drive.
- If a game runs as administrator, the app may need to as well to see buttons and keys.
- For 10 seconds after the app starts and after the wheel base connects, nothing is switched: buttons
  show "wait", the window's switch controls are disabled, and Auto Profile / Auto Calibration apply
  their choice once the delay is over. Change it with "Startup delay" on the General tab (0 turns
  it off).
- The Config Tool / VRS ONE do not refresh their display after the app switches; reopen them to see it.

## Command line

| Flag | Effect |
|---|---|
| `--list` | List profiles and calibration profiles (`*` = active) |
| `--select <PROFILE>` | Switch the wheel base profile |
| `--read-calibration` | Print the active calibration profile |
| `--apply-calibration <CALIBRATION_PROFILE>` | Select a calibration profile |
| `--list-controllers` | Show controllers and live button numbers |
| `--minimized` | Start in the tray only (used by "Start with Windows") |
| `--mock` | Use a fake wheel base (no hardware needed) |
| `--settings-file <PATH>` | Use another settings file |
| `--print-settings` | Print the effective settings |
| `--console` | Show a console with the log |
| `--overlay-demo`, `--ui-demo`, `--detect-demo` | Developer demos |

## Build

Rust (stable, MSVC toolchain) on Windows:

```
cargo build --release
cargo test
```

For an exe to publish, use `scripts\build-release.ps1` (output in `target\dist\release\`): it keeps
the user-profile folder (`C:\Users\<name>`) out of the source paths Rust writes into the exe. The
`.pdb` beside it still holds some: keep it for reading crash stacks, don't publish it.

The design and the multi-agent plan are in `docs/PLAN.md`; what was learned about the VRS SDK is in
`docs/sdk-findings.md`; the hardware test list is `docs/RIG-CHECKLIST.md`.

## Disclaimer
Unofficial community tool, not affiliated with or endorsed by VRS (Virtual Racing School). Use at your own risk.
