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
| Init | `DirectForceSdk.Initialize()` may fail at logon (USB not ready). Retry with back-off (2, 5, 15, 30 s), then on controller plug-in or Refresh; wait about 800 ms for enumeration | Same, in the VRS worker thread |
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
- Event-driven, no polling and no admin rights: a ToolHelp32 process snapshot is taken when a
  window takes the foreground (`SetWinEventHook(EVENT_SYSTEM_FOREGROUND)`; a starting game shows its
  window), and the running game's process handle is waited on to see it exit. Nothing is hooked or
  scanned while auto profile is off or has no enabled rule. A game seen only through the iRacing
  shared memory (no process to wait on) is re-checked every 5 s while it runs.

### 3.5 Auto calibration (per detected wheel)

- A calibration is a named reference to an **on-device calibration profile** (it holds the steering
  center) for one rim (decision D2, revised, see §4.3). The app stores calibrations itself, in
  `settings.calibrations` (see §4.3). The rotation angle is not managed by the app.
- Rule table: `{ enabled, wheel: DeviceSignature, calibration_name }`. The master switch is
  "Auto calibration: on/off".
- When a configured wheel connects (or is already connected at startup), apply its calibration.
  If several configured wheels are present, the first rule in table order wins.
- Device presence follows the raw-input thread's plug/unplug messages (no polling); nothing is
  checked while auto calibration is off or has no enabled rule.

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

**PC keyboard keys (added 2026-11-30).** A key is a button of the built-in pseudo-device
`0000:4B42` ("Keyboard"); `button` is the Windows virtual-key code (1..=254, F9 = 120). It is
always selectable in the Buttons tab and shown by key name; "Press to bind" accepts a key press as
well as a controller button. Keys are read with `GetAsyncKeyState`, so they work while a game has
focus, and the key still reaches the game and every other program (it is not swallowed). Only the
keys that are bound are polled; all keys are polled only while the settings window waits for a
key to bind, and key codes are never logged. Mouse buttons and the generic Shift/Ctrl/Alt cannot be
bound (the left/right variants can). Limitation: nothing is seen while the foreground window runs
elevated and this app does not. Function keys and the numeric keypad are good choices.

### 3.8 Settings storage

- File: `%APPDATA%\VrsProfileCalibSelector\settings.json`. Saved atomically (write to `.tmp`,
  then rename).
- `schema_version` field, with migrations in `settings.rs`.
- **Export**: save-as dialog writes the full settings. **Import**: open dialog, validate, show a
  summary diff, confirm, replace, hot-reload with no restart.
- Logs: `%LOCALAPPDATA%\VrsProfileCalibSelector\logs\` (daily rolling).
- **Change history**: `%APPDATA%\VrsProfileCalibSelector\history.json`, the last 100 profile and
  calibration changes, newest first: `{ "changes": [ { "time", "kind", "name", "mode", "trigger",
  "error"? } ] }`. `mode` is `auto` (an auto rule) or `manual` (button, key, Status page);
  `trigger` says what caused it (`iRacing started`, `Ascher F28 connected`, `Button or key`,
  `Settings window`); `error` is only there for a change that failed. Shown on the History page
  (also tray → Change history), which exports the same JSON.
- An auto action whose entry is already active writes nothing to the wheel base, shows no
  overlay frame, says nothing and is not recorded. A button or the window still confirms it.

```json
{
  "schema_version": 3,
  "general": { "autostart": true, "selection_timeout_ms": 5000, "speak": false,
               "config_tool_exe": null },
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
  "calibrations": [ { "name": "F28 rim",     "calibration_profile": "F28 rim" },
                    { "name": "Formula rim", "calibration_profile": "Formula rim" } ]
}
```

`calibration_profile` is the name of a calibration profile stored on the wheel base (required, non-empty). The schema is version 3. Older files are migrated: `center_offset`, `rotation_deg` and `general.calibration_overrides_profile_angle` are dropped, and a calibration without a `calibration_profile` gets its own `name` as best guess (the UI warns about names that are not on the device).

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
      └─ detect thread ── on foreground change / game exit / plug-unplug / settings → DetectEvent
```

Channels: `crossbeam-channel`. Every hardware boundary is a trait, so the engine and UI run with
mocks (`--mock` CLI flag).

### 4.2 VRS backend (Rust ↔ SDK)

`trait WheelbaseBackend { connect() /* finds "Wheel Base" */, list_profiles(), apply_profile(name),
list_calibration_profiles(), apply_calibration_profile(name) }`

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

### 4.3 Calibration = a named on-device calibration profile (decided, revised twice)

Spike A1 (`docs/sdk-findings.md`) showed that the SDK cannot read or write the steering center as
a number. The center lives in named **calibration profiles stored on the wheel base**; new ones
can only be created by the Config Tool's guided wizard (turn the base to both end stops). The user
then decided that the app does **not manage the rotation angle** at all (it is a per-profile
option the user keeps setting in the Config Tool). So:

- A calibration is `{ name, calibration_profile }` stored by the app in `settings.calibrations`:
  a named reference to an on-device calibration profile.
- **Prerequisite:** the user creates one calibration profile per rim once, in the Config Tool. The
  app lists them (`WheelbaseBackend::list_calibration_profiles`) in the Calibrations tab.
- **Capture:** "Capture current as…" stores the calibration profile that is active on the device.
- **Apply:** `SetCurrentCalibrationProfile` (no-op if already active), then `UpdateSettingsSync`
  (rig VERIFY: it may be redundant). Nothing is saved to the device.
- The "active calibration" is the last one the app applied, persisted in `state.json`, so the
  overlay can mark it with `•`.
- Out of scope: running the calibration wizard from the app, the rotation angle, a recenter
  command.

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
- The mock has 6 profiles and 3 calibration profiles (§4.3). `fail_every` replaces the failure
  *rate* (deterministic).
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

**Status: DONE 2026-11-30.** All five agents are merged into `main` (263 tests pass, clippy clean).
Agent A's real SDK path (`vrs/real.rs`) has never been run: it is verified only against a fake
native layer and a static check of the DLL's export names. The rig checklist is in
`docs/sdk-findings.md` §7. After spike A1 the calibration design changed (§4.3, D2), and the Lead
updated `core/types.rs`, the settings schema (version 2, with a v1 migration), the mock, the
backend trait and the UI Calibrations tab. `Settings::parse` now accepts a UTF-8 BOM.

### Phase 2: Integration (Lead)

**Status: DONE 2026-11-30** (291 tests, clippy clean). What was built:
- `core/engine.rs`: one event loop for button presses, selector timeouts, auto rules, VRS replies,
  UI commands and settings changes. One apply path for selectors, auto rules and the window.
  Presses are ignored while paused and while the settings
  window is waiting for a button. Entries missing on the device are skipped. Every hardware
  boundary is injected, so it has 25 unit tests.
- `app.rs`: starts the threads (input, detect, vrs worker, overlay, ticker, device discovery, a
  bridge for worker replies, the engine), runs the UI on the main thread and shuts everything down
  with a 2 s join timeout per thread. Single instance (a second launch shows the window of the
  first). `--mock` uses the fake wheel base.
- `vrs/lazy.rs`: creates the real backend on demand, so a missing Config Tool is retried (immediately when its path changes)
  (and the path in the settings is re-read on each try) instead of being fatal.
- `--minimized` flag; the autostart entry uses it, so logon starts in the tray.
- Agent B's `signature::matches` now backs the auto-calibration rules; `--detect-demo` uses real
  wheel presence; panics are written to the log (the GUI build has no console).

### Rotation angle removed (2026-11-30, user decision)

A calibration is only a reference to an on-device calibration profile (§4.3, D2). All angle code is
gone: `CalibrationValues`, `GetOption`/`SetOption`, the angle re-apply after a profile change and
the `calibration_overrides_profile_angle` setting. Settings schema version 3 migrates older files.

### Phase 3: Review & hardware QA
- **Review agent**: run `/code-review` on the merged branch. Check thread shutdown, channel
  back-pressure, panics across FFI (wrap with `catch_unwind`), and unsafe blocks.
- **User on the sim rig** (manual checklist): both buttons in iRacing and LMU, overlay visible in
  borderless, 5 s apply, wrap-around, auto profile on game launch, auto calibration on rim swap,
  replug the controller on a different USB port, reboot with autostart, import settings on a
  second PC.
- Release: `cargo build --release`, single exe plus a README. Optional `cargo-wix` / Inno Setup
  later.

**Status (2026-11-30):** code review done in three passes (high, then medium on the fixes, then low).
Fixed: auto rules lost at logon before the SDK connects (now deferred and replayed, dropped when
their game/wheel goes, auto mode is off or the app is paused); the active calibration now follows the
device's selected calibration profile; a pick still applies if something changed meanwhile; results
never close an open list; SDK calibration calls reload first; "Apply now" uses the draft; capture
Cancel stops at once; old autostart entries get `--minimized`; settings are clamped at startup and at
runtime; unbindable keys fail validation. Release exe and `README.md` done. **Remaining: the user's
run of `docs/RIG-CHECKLIST.md` on the sim rig.**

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
| The SWIG native API is hard to call from Rust | C# sidecar fallback (§4.2) |
| The overlay is hidden by exclusive fullscreen | Document borderless requirement, TTS fallback |
| The overlay steals focus and the game loses input | NOACTIVATE styles + the C4 focus test |
| The game runs elevated, so WinMM input can't be read | Detect it and offer "Run as administrator" in the tray. The autostart entry can use a scheduled task with highest privileges |
| The SDK isn't thread-safe | Single owner thread (vrs) |
| The Config Tool update changes the bundle or API | Stamp-based re-extraction, version logged, clear error in the UI |
| Identical controllers without serials | Name tie-break plus a UI warning |

## 7. Decisions (2026-11-30)

- **D1** The first button press highlights the **currently active** entry.
- **D2** Calibration = **steering center per rim**. Revised 2026-11-30 after spike A1: the center
  cannot be set numerically, so a calibration is a named reference to an **on-device calibration
  profile** (§4.3), created once per rim with the Config Tool's wizard. Revised again the same day
  by the user: the rotation angle is **not managed by the app**.
- **D3** No revert when a game exits.
- **D4** Wheel base only. Pedals are out of scope.
