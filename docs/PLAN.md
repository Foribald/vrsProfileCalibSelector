# VRS Profile & Calibration Selector — Multi-Agent Implementation Plan

Target: a single Windows background app (Rust, x86_64-pc-windows-msvc) that lets a controller
button cycle through **VRS DirectForce Pro profiles** and a second button cycle through
**wheel calibrations**. A click-through overlay shows the choices, and the highlighted one is
applied after 5 s with no press. It can also switch profiles automatically per game and
calibrations automatically per detected steering wheel. Settings are stored as JSON, with
import/export.

---

## 1. What we learned from `mariuskuzmin-ux/vrs-profile-switcher`

That project is a PowerShell 7 script. It proves the hardware path works. These facts carry over
directly:

| Topic | Finding | How we use it |
|---|---|---|
| SDK location | VRS's SDK ships **inside** the DirectForce Config Tool, a .NET single-file bundle at `%LOCALAPPDATA%\DirectForce\DirectForce Config tool.exe` | We never ship VRS files. We extract them at runtime, like the script does |
| SDK files | `SmartyCo.DirectForce.Wrapper.dll` (managed C# wrapper, class `DirectForceSdk`), `direct_force_sdk_csharp.dll` (native, SWIG-style), plus `msvcp140.dll`, `VCRUNTIME140.dll`, `VCRUNTIME140_1.dll` | Extract into `%LOCALAPPDATA%\VrsProfileCalibSelector\sdk\` |
| Bundle format | Find the 32-byte bundle signature `8b 12 02 b9 6a 61 20 38 72 7b 93 02 14 d7 a0 32 13 f5 b9 e6 ef ae 33 18 ee 3b 2d ce 24 b3 6a ae`. The i64 just before it is the manifest offset. Manifest: u32 major, u32 minor, i32 count, 7-bit-length string bundleId, then (if major ≥ 2) skip 8*4+8 bytes. Each entry: i64 offset, i64 size, i64 compressedSize (if major ≥ 6), u8 type, string path. Compressed entries are raw **deflate** | Port to Rust (`vrs/bundle.rs`, `flate2`) |
| Re-extraction | Keep the exe's `LastWriteTimeUtc` in `sdk\.source-stamp` and re-extract when it changes (Config Tool update) | Same |
| Init | `DirectForceSdk.Initialize()` may fail at logon (USB not ready). Retry every 10 s, then wait about 800 ms for enumeration | Same, in the VRS worker thread |
| Devices | `GetDevicesList().Count`, `GetDeviceName(i)` returns "Wheel Base", "Pedals", … | Always target the device whose name contains "Wheel Base". Pedals are out of scope (decided) |
| Read profiles | `LoadSettingsSync(dev)` (returns status `.code == kSuccess`), `GetProfilesNumber(dev)`, `GetProfileName(dev, p)`, `GetCurrentProfile(dev)` | `list_profiles()` |
| Switch profile | `SetCurrentProfile(dev, idx)`. **Retry once after 200 ms** if rejected (the Config Tool does this), then `UpdateSettingsSync(dev)` | `apply_profile()` |
| Coexistence | Works while Config Tool / VRS ONE are running. They don't refresh their UI after an external switch | Show this in the UI as a note |
| Buttons | WinMM `joyGetDevCapsW` / `joyGetPosEx(JOY_RETURNBUTTONS=0x80)` across slots 0..15, polled every 20 ms, **rising edges only**. Works **without window focus**, so it works while the game has focus | `input/winmm.rs` |
| Device names | WinMM only gives a generic driver name. The real name is under `HKCU\System\CurrentControlSet\Control\MediaProperties\PrivateProperties\Joystick\OEM\VID_xxxx&PID_xxxx` → `OEMName` | Also our **"existing signatures in Windows"** source (lists devices seen before, even when unplugged) |
| Misc | Single-instance mutex `Local\VrsProfileSwitcher`. If a game runs elevated, the listener may need to as well. SAPI voice announcement | Single-instance mutex, elevation note, optional TTS |

**Not covered by the reference: calibration.** The script only touches profiles. Calibration
needs a reverse-engineering spike on the wrapper's API surface (see Agent A, task A1).

---

## 2. Dev environment (verified 2026-11-30)

| Item | Status |
|---|---|
| Rust | `stable-x86_64-pc-windows-msvc`, cargo 1.100.1, with clippy, rustfmt and rust-src. Installed at `%USERPROFILE%\.cargo\bin` and on the user PATH. **Restart VS Code** so its terminals pick it up |
| MSVC linker / Windows SDK | VS Build Tools 2022 + 2026, Windows SDK 10.0.26100. `cargo build` of the skeleton verified |
| .NET | Runtime 8.0.8 only (no SDK). Needed only if the fallback C# sidecar (§4.2) is chosen. Then: `winget install Microsoft.DotNet.SDK.8` |
| **DirectForce Config Tool** | Not installed, but the app bundle is at `C:\Users\rvpar\Downloads\DirectForce.1.0.0.1.app.exe` (312 MB, v1.0.0.1). Verified read-only: it is a .NET single-file bundle (signature found) containing all five SDK files. Agent A passes it as `config_tool_exe` for the spike, so nothing needs installing. Treat it as untrusted input: extract into a fresh directory, never run it |
| VRS hardware | Not on the dev box. Everything except Agent A's final verification runs against the **mock backend** |

---

## 3. Product behaviour spec

### 3.1 Button-driven selection (same logic for profiles and calibrations)

State machine `Selector` (pure logic, no I/O, fully unit-tested):

```
Idle --press--> Open{items, highlight = index_of(active) or 0, deadline = now+T}
Open --press--> highlight = (highlight+1) % len ; deadline = now+T     (wraps to first)
Open --tick, now >= deadline--> emit Apply(items[highlight]) ; -> Idle
Open --other selector's button--> cancel (no apply) ; other selector opens
Open --list becomes empty / device lost--> cancel ; -> Idle
```

- `T` = `selection_timeout_ms`, default 5000.
- The first press opens the list with the **currently active** entry highlighted (decided). Each
  further press moves down one entry. If the active entry isn't in the list, start at index 0.
- Pressing once and waiting therefore re-selects the active entry. Applying the entry that is
  already active does nothing and closes the overlay.
- Only rising edges count. A button held down at startup or reconnect must not fire.

### 3.2 Overlay

- One overlay window, used by both selectors. Title line "Profile" or "Calibration", then one line
  per selectable entry. The highlighted line shows the countdown **on the same line**:
  `▶ GT3 Sprint                4s`. The active entry gets a `•` marker.
- Countdown text updates every 100 ms (shows whole seconds, ceil).
- After Apply: show `✓ GT3 Sprint` for about 1 s, then hide. On error: `✗ failed: <reason>` for 2 s.
- Window style: `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE |
  WS_EX_TOOLWINDOW`, `WS_POPUP`. It must **never take focus** from the game and must not appear in
  the taskbar or Alt-Tab. Show it with `SW_SHOWNOACTIVATE`.
- Settings: monitor, anchor (corner) + offset, font size, opacity.
- Limitation: games in *exclusive* fullscreen draw over all windows. Borderless/windowed is
  required to see the overlay. Optional SAPI voice announcement (off by default) covers that case.
  There is no DLL injection, so no anti-cheat concerns.

### 3.3 Selectable lists

- The UI lists **all** profiles read from the device and **all** calibrations. The user ticks the
  ones they want and orders them. The ordered subsets are what the buttons cycle through.
- Store entries **by name** (device indices can move). At runtime, resolve name → index. Entries
  that no longer exist on the device are skipped and shown with a warning in the UI.

### 3.4 Auto profile (per game)

- Built-in game definitions:
  - **iRacing**: process `iRacingSim64DX11.exe` (also accept `iRacingSim64DX12.exe`). Optional
    stronger signal: the shared-memory map `Local\IRSDKMemMapFileName` exists.
  - **Le Mans Ultimate**: process `Le Mans Ultimate.exe`.
  - The definitions are data (`exe_names: [...]`), so the user can add custom games in Settings
    with no code change.
- Rule table: `{ enabled, game_id, profile_name }`. The master switch is "Auto profile: on/off".
- When a game starts, apply its profile once. While the game runs, a manual button selection wins
  and auto does not re-apply. When the game exits, nothing changes: no revert (decided).
- Poll every 2 s with a ToolHelp32 process snapshot. A game must be seen twice in a row
  (debounce) before it counts as started.

### 3.5 Auto calibration (per detected wheel)

- A calibration is a named **on-device calibration profile (steering center) + rotation angle**
  for one rim (decision D2, revised, see §4.3). The app
  stores calibrations itself, in `settings.calibrations` (see §4.3).
- Rule table: `{ enabled, wheel: DeviceSignature, calibration_name }`. The master switch is
  "Auto calibration: on/off".
- When a configured wheel connects (or is already connected at startup), apply its calibration.
  If several configured wheels are present, the first rule in table order wins.
- Device presence is polled every 2 s, with debounce like games.

### 3.6 Device signatures & discovery

USB ports change, so a signature **never** uses the port or instance path as identity:

```json
{ "vid": "1FC9", "pid": "8253", "name": "Ascher F28-SC", "serial": null }
```

Matching: VID and PID must match. If both sides have a serial, it must match too. If several
connected devices share VID/PID and have no serial, compare the product name. If still ambiguous,
take the first one and show a UI warning.

Discovery sources, merged and de-duplicated in the **Devices** tab:
1. **Connected HID game controllers**, via `hidapi`: usage page 0x01, usage 0x04/0x05/0x08.
   Gives VID, PID, product string and serial.
2. **Known to Windows**: the registry OEM key (§1). Lists previously-connected devices even when
   unplugged.
3. **"Press a button to identify"**: a capture mode that watches every WinMM slot and selects the
   device whose button changed. This is also how button bindings are captured.

The user ticks "show this device". Only ticked devices appear in the binding and wheel pickers.
The VRS wheelbase itself also shows up as a HID joystick. Label it "VRS" when its name matches an
SDK device name.

### 3.7 Bindings

`{ action: "profile" | "calibration", device: DeviceSignature, button: u8 (1-based) }`.
Several bindings per action are allowed. Example: one button on each wheel rim, because swapping
rims swaps the controller.

### 3.8 Settings storage

- File: `%APPDATA%\VrsProfileCalibSelector\settings.json`. Saved atomically (write to `.tmp`,
  then rename).
- `schema_version` field, with migrations in `settings.rs`.
- **Export**: save-as dialog writes the full settings. **Import**: open dialog, validate, show a
  summary diff, confirm, replace, hot-reload with no restart.
- Logs: `%LOCALAPPDATA%\VrsProfileCalibSelector\logs\` (daily rolling).

```json
{
  "schema_version": 1,
  "general": { "autostart": true, "selection_timeout_ms": 5000, "speak": false,
               "config_tool_exe": null, "calibration_overrides_profile_angle": true },
  "overlay": { "monitor": 0, "anchor": "top_left", "offset": [40, 40],
               "font_px": 28, "opacity": 0.85 },
  "devices": [ { "vid": "1FC9", "pid": "8253", "name": "Ascher F28-SC", "serial": null, "visible": true } ],
  "bindings": [ { "action": "profile",     "device": { "vid": "1FC9", "pid": "8253" }, "button": 7 },
                { "action": "calibration", "device": { "vid": "1FC9", "pid": "8253" }, "button": 8 } ],
  "profile_list":     [ "iRacing GT3", "iRacing Formula", "LMU Hypercar" ],
  "calibration_list": [ "F28 rim", "Formula rim" ],
  "auto_profile": { "enabled": true,
                    "games": [ { "id": "iracing", "name": "iRacing",
                                 "exe_names": ["iRacingSim64DX11.exe", "iRacingSim64DX12.exe"], "builtin": true },
                               { "id": "lmu", "name": "Le Mans Ultimate",
                                 "exe_names": ["Le Mans Ultimate.exe"], "builtin": true } ],
                    "rules": [ { "enabled": true, "game_id": "iracing", "profile": "iRacing GT3" } ] },
  "auto_calibration": { "enabled": true,
                        "rules": [ { "enabled": true, "wheel": { "vid": "1FC9", "pid": "8253" }, "calibration": "F28 rim" } ] },
  "calibrations": [ { "name": "F28 rim",     "calibration_profile": "F28 rim",     "rotation_deg": 540 },
                    { "name": "Formula rim", "calibration_profile": "Formula rim", "rotation_deg": 360 } ]
}
```

`calibration_profile` is the name of a calibration profile stored on the wheel base; `rotation_deg` is whole degrees lock to lock (180..=2160). Either may be omitted, meaning "leave unchanged". The schema is version 2 (version 1 files are migrated).

---

## 4. Architecture

### 4.1 Process & threads (one exe, runs from the tray)

```
 main thread ─ eframe/egui settings window + tray-icon (hidden when closed; app keeps running)
      │
      ├─ engine thread ── owns 2× Selector, AutoRules; 100 ms tick
      │     ▲ InputEvent / DetectEvent / SettingsChanged / VrsReply
      │     ▼ VrsCmd / OverlayCmd
      ├─ input thread ─── WinMM polling 20 ms → InputEvent::ButtonDown{device_sig, button}
      ├─ vrs thread ───── sole owner of the SDK (assume not thread-safe); init/retry; caches lists
      ├─ overlay thread ─ raw Win32 layered window + message loop; OverlayCmd via channel + PostMessage wake
      └─ detect thread ── process snapshot + HID presence every 2 s → DetectEvent
```

Channels: `crossbeam-channel`. Every hardware boundary is a trait, so the engine and UI run with
mocks (`--mock` CLI flag).

### 4.2 VRS backend (Rust ↔ SDK)

`trait WheelbaseBackend { connect() /* finds "Wheel Base" */, list_profiles(), apply_profile(name),
list_calibration_profiles(), read_calibration() -> CalibrationValues,
write_calibration(&CalibrationValues) }`

- **Preferred: direct FFI.** Load the native `direct_force_sdk_csharp.dll` with `libloading`.
  Call the same exported functions the managed wrapper P/Invokes (SWIG exports, e.g.
  `CSharp_*`). Get their names and signatures from the wrapper's `[DllImport]` metadata, read with
  the REA MCP `inspect_managed_members` / `analyze_function`, or with ILSpy. Result: one exe, no
  .NET.
- **Fallback: .NET sidecar.** A ~150-line C# console helper that loads
  `SmartyCo.DirectForce.Wrapper.dll` and serves JSON over stdio. Rust spawns it hidden. Use this if
  the native exports need marshaling (callbacks, SWIG director classes) that's too painful to
  replicate. Needs the .NET 8 runtime (present) and SDK (to build).
- Task A1 decides between the two. Everything else codes against the trait.

### 4.3 Calibration = on-device calibration profile + rotation angle (decided, revised)

Spike A1 (`docs/sdk-findings.md`) showed that the SDK cannot read or write the steering center as
a number. The center lives in named **calibration profiles stored on the wheel base**; new ones
can only be created by the Config Tool's guided wizard (turn the base to both end stops). The
rotation angle, in contrast, is a per-profile option that can be set freely. So:

- A calibration is `{ name, calibration_profile?, rotation_deg? }` stored by the app in
  `settings.calibrations`. `None` means "leave unchanged".
- **Prerequisite:** the user creates one calibration profile per rim once, in the Config Tool. The
  app lists them (`WheelbaseBackend::list_calibration_profiles`) in the Calibrations tab.
- **Capture:** "Capture current as…" reads the active calibration profile and the current angle.
- **Apply:** select the calibration profile (`SetCurrentCalibrationProfile`), set the angle with
  `SetOption(dev, profile, 3, "<deg>")`, then `UpdateSettingsSync`. The angle is **not** saved to
  the device (no `SaveSettingsSync`), so it stays transient.
- **Angle per profile:** switching a profile restores that profile's own angle (confirmed by the
  SDK analysis). With `calibration_overrides_profile_angle` on (default) the engine re-applies the
  active calibration's angle right after every profile change. The calibration profile (center) is
  device-level and is not affected by profile switches.
- The "active calibration" is the last one the app applied, persisted in `state.json`, so the
  overlay can mark it with `•`.
- Out of scope: running the calibration wizard from the app. There is no recenter command.

### 4.4 Crates (pin exact versions in Phase 0)

`windows` (features: Win32_Media_Multimedia, Win32_UI_WindowsAndMessaging, Win32_Graphics_Gdi,
Win32_System_Diagnostics_ToolHelp, Win32_System_Registry, Win32_System_Threading,
Win32_Foundation), `eframe`/`egui`, `tray-icon`, `rfd` (file dialogs), `serde`/`serde_json`,
`hidapi`, `libloading`, `flate2`, `crossbeam-channel`, `tracing`/`tracing-subscriber`/`tracing-appender`,
`directories`, `anyhow`/`thiserror`, `clap`. Dev-dependencies: `tempfile`, `insta` (optional).

### 4.5 Source layout & ownership (one owner per directory, so parallel agents don't conflict)

```
src/main.rs, src/app.rs        Lead       CLI, single-instance, thread wiring
src/core/types.rs              Lead (P0)  DeviceSignature, events, commands: the CONTRACT
src/core/settings.rs           Lead (P0)  schema, load/save, atomic write, migrate, import/export
src/core/selector.rs           Agent C    pure state machine + tests
src/core/engine.rs             Lead (P2)  event loop combining selectors + auto rules
src/vrs/{mod,bundle,ffi,mock}.rs     Agent A
src/input/{mod,winmm,discovery,signature}.rs   Agent B
src/overlay/{mod,win32}.rs     Agent C
src/auto/{mod,games,wheels,rules}.rs Agent E
src/ui/{mod,tabs/*,tray}.rs    Agent D
src/platform/{autostart,single_instance,tts}.rs  Agent D
tools/sidecar/ (only if fallback)    Agent A
```

---

## 5. Agent roster & phases

Each agent works in its **own git worktree / branch** (`feat/<agent>`). Agents only edit the
directories they own. They change shared contracts (`core/types.rs`, `Cargo.toml`) only by asking
the Lead. Every branch must pass `cargo fmt --check && cargo clippy --all-targets -- -D warnings
&& cargo test` before merge.

### Phase 0: Lead / Integrator (sequential, blocks everyone, about 1 session)

**Status: DONE 2026-11-30.** `fmt`, `clippy -D warnings` and 22 tests pass. Deviations from the
list below:
- Package is `vrs_profile_calib_selector`, binary `VrsProfileCalibSelector`. Branch renamed to `main`.
- CLI flags are all declared in `cli.rs`. Each agent implements its own flags in its module's
  `handle_cli`, so nobody edits `cli.rs` or `app.rs`. `--settings-file <path>` and
  `--print-settings` were added.
- The mock has no calibrations list: calibrations live in settings (§4.3). Instead each mock
  profile has its own angle, so a profile switch overwrites the angle like the real device is
  expected to. `fail_every` replaces the failure *rate* (deterministic).
- `--mock` is parsed but the mock is only wired into the app in Phase 2.
- `#![allow(dead_code)]` in `main.rs` and `unused_dependencies = "allow"` in `Cargo.toml` are
  temporary. Phase 2 removes them.
- `core/types.rs` also defines the engine plumbing (`EngineEvent`, `UiCommand`, `SharedState`)
  that the UI and engine will use.
1. `git checkout -b main`. Rename the package to `vrs_profile_calib_selector` (the current
   camelCase name triggers the non-snake-case crate warning), with
   `[[bin]] name = "VrsProfileCalibSelector"`. Add `#![windows_subsystem = "windows"]` (with a
   `--console` debug flag that calls `AllocConsole`).
2. Add **all** dependencies from §4.4 now, so agents don't fight over `Cargo.toml`.
3. Write `core/types.rs` (contracts) and the trait stubs in each module's `mod.rs`, with `todo!()`
   bodies and doc comments copied from this plan.
4. Write `core/settings.rs` in full, with tests for round-trip, unknown fields, migration from a
   missing `schema_version`, and atomic save.
5. Add `vrs/mock.rs`: a fake device with 6 profiles and 3 calibrations and a configurable failure
   rate. Add `--mock`.
6. Commit the skeleton to `main`. All agents branch from it.

### Phase 1: parallel agents

**Status (2026-11-30):** B, C, D, E and A1/A2 are done and merged into `main` (209 tests pass).
A3-A5 (the real SDK calls, the worker thread, the VRS CLI) are the remaining Phase 1 work. After
spike A1 the calibration design changed (§4.3, D2), and the Lead updated `core/types.rs`, the
settings schema (now version 2, with a v1 migration), the mock, the backend trait and the UI
Calibrations tab to match. Also fixed: `Settings::parse` now accepts a UTF-8 BOM.

**Agent A: VRS SDK backend** *(critical path, needs the Config Tool exe; final test on the rig)*
- A1 **Spike (do first, report back before coding the rest):** extract the SDK with a quick
  port of the bundle extractor. Dump the `DirectForceSdk` public API and its `DllImport`
  entry points (REA MCP on `SmartyCo.DirectForce.Wrapper.dll`). Answer: (1) can every call used in
  §1 be made directly against the native DLL? (2) which members get and set **steering center**
  and **rotation angle**, with units, and is there a "set center here" command? (3) is the angle
  stored per profile and the center per device (§4.3)? (4) is the SDK thread-affine? Write the
  findings to `docs/sdk-findings.md`. Choose §4.2 FFI or sidecar, and confirm or adjust §4.3.
- A2 `bundle.rs`: extractor, stamp file, tests on a synthetic bundle built in the test.
- A3 `ffi.rs` (or sidecar): Initialize with retry, find the wheel base, profiles, apply with the
  200 ms retry, list and select calibration profiles, read and write the rotation angle.
- A4 VRS worker thread wrapper. Reconnect when a device disappears. Cache the lists and refresh on
  request.
- A5 CLI parity with the reference: `--list`, `--select <name>`, `--read-calibration`,
  `--apply-calibration <center> <angle>`.
- DoD: unit tests for the bundle parser. Manual checklist on the rig: list, switch profile while
  VRS ONE is open, capture and apply calibration profile + angle, check that the angle survives a profile switch
  (with the override on), unplug and replug.

**Agent B: Input & device discovery**
- B1 `winmm.rs`: slot scan, caps (VID/PID/name/numButtons), 20 ms poll, rising-edge detection,
  disconnect/reconnect, no fire for buttons already held.
- B2 `discovery.rs`: hidapi enumeration of game controllers, registry OEM key enumeration, merge
  and de-duplicate into `DiscoveredDevice { signature, connected, sources }`.
- B3 `signature.rs`: matching rules from §3.6, with exhaustive unit tests (same VID/PID twins,
  serial vs no serial).
- B4 Capture API: `capture_next_button(timeout) -> (DeviceSignature, button)` for the UI.
- B5 Presence query `connected_signatures()` for Agent E.
- DoD: tests for matching and edge logic (driven by a fake slot reader). `--list-controllers` CLI
  prints devices and live button numbers, like `Find-Controller-Buttons.cmd`.

**Agent C: Selector state machine + overlay**
- C1 `core/selector.rs`: exactly §3.1, with an injectable clock. Tests: first press highlights
  the active entry, wrap-around, timeout reset on each press, active-not-in-list → index 0,
  single-item list, empty list, cancel by other selector, a single press then timeout is a no-op.
- C2 `overlay/win32.rs`: layered topmost click-through no-activate window, GDI or Direct2D text,
  DPI-aware (per-monitor v2). Renders `OverlayModel { title, items, highlight, active,
  countdown_s, status }`.
- C3 Monitor/anchor/offset/font/opacity from settings, applied live.
- C4 `--overlay-demo` CLI that cycles a fake list, for visual checks over a borderless game.
- DoD: selector tests pass. Demo checked: game focus is never lost (verify with
  `GetForegroundWindow` before and after show).

**Agent D: Settings UI, tray, platform**
- D1 eframe app with tabs:
  - **General**: autostart, timeout, Config Tool path, voice, "calibration angle overrides
    profile angle". Shows wheel base connection status.
  - **Devices**: discovered list with sources and connected state, "show" ticks, identify-by-press.
  - **Buttons**: bindings with "Press to bind" (uses B4).
  - **Profiles**: all device profiles, tick + reorder → `profile_list`.
  - **Calibrations**: table of named calibrations (name, center, angle). "Capture current as…",
    edit, delete, "Apply now" to test. Tick + reorder → `calibration_list`.
  - **Auto Profile**: master switch, games table (built-ins read-only + custom add), rules table
    with game and profile dropdowns.
  - **Auto Calibration**: master switch, rules table with wheel (visible devices only) and
    calibration dropdowns.
  - **Overlay**: position, font, opacity, "Preview" button.
- D2 Export / Import buttons (rfd dialogs; validate, show a diff summary, confirm, hot-reload).
- D3 Tray icon: Open settings, Pause/resume buttons, Exit. Closing the window hides it.
- D4 `platform/`: autostart via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`,
  single-instance named mutex (a second launch tells the first one to open settings), SAPI TTS.
- D5 Works fully in `--mock` mode with fake devices.
- DoD: every settings field can be edited and saved. Import/export round-trips. Screenshot each
  tab in mock mode.

**Agent E: Auto detection & rules**
- E1 `games.rs`: ToolHelp32 snapshot, case-insensitive exe match, 2-sample debounce, emits
  `GameStarted/GameStopped{game_id}`. Optional iRacing shared-memory probe.
- E2 `wheels.rs`: polls B5 presence, emits `WheelConnected/WheelDisconnected{signature}`, with
  startup emission for wheels already connected.
- E3 `rules.rs`: pure functions `on_event(state, event, settings) -> Vec<Action>`. Covers manual
  override until the game changes, no action on game exit, first-matching-wheel priority, both
  master switches, and re-applying the calibration angle after a profile change (§4.3).
- DoD: rule tests with scripted event sequences. Manual test: launch iRacing/LMU (or a renamed
  dummy exe) and see the profile apply in `--mock` logs.

### Phase 2: Integration (Lead)
- `core/engine.rs` + `app.rs`: wire the threads and channels. Feed the selectors from the input
  thread, and the rules from the detect thread. Auto actions and selector Apply both go through
  one `apply` path. Settings hot-reload rebuilds the bindings and rules.
- Error surfacing: overlay status line, tray tooltip, log.
- Merge order: A-mock-compatible → B → C → E → D (the UI last, because it reads everything).

### Phase 3: Review & hardware QA
- **Review agent**: run `/code-review` on the merged branch. Check thread shutdown, channel
  back-pressure, panics across FFI (wrap with `catch_unwind`), and unsafe blocks.
- **User on the sim rig** (manual checklist): both buttons in iRacing and LMU, overlay visible in
  borderless, 5 s apply, wrap-around, auto profile on game launch, auto calibration on rim swap,
  replug the controller on a different USB port, reboot with autostart, import settings on a
  second PC.
- Release: `cargo build --release`, single exe plus a README. Optional `cargo-wix` / Inno Setup
  later.

### Dependency graph

```
P0 ──► A1 spike ──► A2..A5 ─────────────┐
   ├─► B ───────────────────┬──► E ─────┤
   ├─► C ───────────────────┤           ├──► P2 integration ──► P3 review + rig QA
   └─► D (mock data) ───────┴───────────┘
```

B, C and D start right after P0. E starts after B5 lands (or against a fake presence source).
Only A's final step and P3 need real hardware.

---

## 6. Risks

| Risk | Mitigation |
|---|---|
| Calibration profiles must be created in the Config Tool (the app cannot run the wizard) | Documented prerequisite (§4.3); the UI says so next to the dropdown |
| A profile switch overwrites the rim's angle | Re-apply the calibration angle after each profile change (setting, on by default) |
| The SWIG native API is hard to call from Rust | C# sidecar fallback (§4.2) |
| The overlay is hidden by exclusive fullscreen | Document borderless requirement, TTS fallback |
| The overlay steals focus and the game loses input | NOACTIVATE styles + the C4 focus test |
| The game runs elevated, so WinMM input can't be read | Detect it and offer "Run as administrator" in the tray. The autostart entry can use a scheduled task with highest privileges |
| The SDK isn't thread-safe | Single owner thread (vrs) |
| The Config Tool update changes the bundle or API | Stamp-based re-extraction, version logged, clear error in the UI |
| Identical controllers without serials | Name tie-break plus a UI warning |

## 7. Decisions (2026-11-30)

- **D1** The first button press highlights the **currently active** entry.
- **D2** Calibration = **steering center + rotation angle per rim**. Revised 2026-11-30 after spike
  A1: the center cannot be set numerically, so a calibration is an **on-device calibration profile
  + rotation angle** (§4.3). Chosen by the user over "angle only" and "run the wizard in-app".
- **D3** No revert when a game exits.
- **D4** Wheel base only. Pedals are out of scope.
