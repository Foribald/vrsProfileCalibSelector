# VRS SDK findings (spike A1)

Source: DirectForce Config Tool 1.0.0.1 (`DirectForce.1.0.0.1.app.exe`, never executed). All results are
from static analysis of the extracted DLLs (managed metadata, the PE export table, strings, and the Config
Tool's own `Models`/`ViewModels` assemblies, which show how VRS itself uses the SDK). **Nothing here has been
run against hardware.** Items marked VERIFY need a check on the rig.

SHA-256 prefixes: Wrapper `91463c21...`, native `62ce96fa...`.

## Recommendation

1. **Direct FFI with `libloading` against `direct_force_sdk_csharp.dll`. No .NET sidecar.**
   - The native DLL is plain SWIG C exports (`CSharp_<Function>`, 1558 of them). Every call the reference
     script makes is a flat C call using only `u32`, `i32`, `bool` (u32) and `const char*`, plus returned
     object pointers (`OperationStatus*`, `VrsDevicesVector*`) that we read through getter exports.
   - The managed wrapper adds nothing but marshaling, so the sidecar would only add a runtime dependency.
   - Rust must do two SWIG chores: **register the string and exception callbacks** (section 3), and **free**
     returned `OperationStatus` / `VrsDevicesVector` objects.
2. **Calibration needs a redesign (PLAN 4.3 is partly wrong).**
   - **Rotation angle is a per-profile option, readable and writable.** Option id `3`, whole degrees,
     lock-to-lock. This matches PLAN.
   - **Steering center is NOT readable or writable as a number through the SDK API.** It lives in the
     device's own **calibration profiles**: a named list stored on the wheel base, each holding a
     `centerOffset` (float). The Config Tool never reads or writes that float. It selects a calibration
     profile (`SetCurrentCalibrationProfile`), or creates one by running a guided calibration wizard
     (`StartCalibration` -> `NextCalibrationStep`... -> `SaveCalibration`), which includes turning the
     base to both end stops.
   - So a calibration in our app should be **"select the on-device calibration profile by name, then set
     the rotation angle"**. The user creates the per-rim calibration profiles once in the Config Tool (the
     center belongs to the rim and base, so this is a one-off). There is no "set center here" command in
     the high-level SDK (see 4.4).
3. Proposed contract change (section 5) replaces `center_offset: f64` with the calibration profile name.

## 1. Files and loading

- Bundle: .NET single-file bundle, manifest entries all stored uncompressed (`compressedSize = 0`) in this
  build. 398 entries, WPF/Uno app. The five SDK files extract in about 2 s. Our extractor also handles
  deflate entries (covered by synthetic tests only; the real file had none).
- Wrapper: `SmartyCo.DirectForce.Wrapper.dll`, .NET 8, ReadyToRun, 159 types, `DirectForceSdkPINVOKE` holds
  1555 P/Invokes into module `direct_force_sdk_csharp`. Plain SWIG 4 C# output. x64 only.
- Native DLL imports: `SETUPAPI`, `KERNEL32`, `dbghelp`, **`MSVCP140`, `VCRUNTIME140`, `VCRUNTIME140_1`**, UCRT
  api-sets. It loads `hid.dll` and `cfgmgr32.dll` itself at runtime. So the three VC runtime DLLs must be
  findable: load with `LoadLibraryExW(path, LOAD_WITH_ALTERED_SEARCH_PATH)` (or `SetDllDirectoryW(sdk_dir)`
  first) so the sibling DLLs resolve. With `libloading`: `libloading::os::windows::Library::load_with_flags`.
- No window class, message pump or COM use found. It starts its own threads (`CreateThread`,
  `_beginthreadex`) for device polling, and device connect/disconnect callbacks come from those threads.
  No working-directory dependency found. `SetSdkLogPathAndEnable(path)` is optional logging.
- **Thread affinity:** none found. The Config Tool calls it from `System.Timers` thread-pool threads. We keep
  one owner thread (the worker) anyway, as planned. Do not call from a callback.
- **Bitness:** the app is x86_64 and so is the DLL. Fine.

## 2. API surface (class `DirectForceSdk`, all static)

`u4 dev` = device index (`DeviceNode.idx`). Strings come back via the string callback (section 3). `bool` =
`u32` on the native side.

| Group | Members |
|---|---|
| Init/devices | `bool Initialize()`, `VrsDevicesVector GetDevicesList()`, `string GetDeviceName(dev)`, `GetDevicePath(dev)`, `i32 GetDeviceVid(dev)`, `i32 GetDevicePid(dev)`, `string GetDeviceHwSerialNumber(dev)` |
| Settings I/O | `OperationStatus LoadSettingsSync(dev)`, `SaveSettingsSync(dev)`, `UpdateSettingsSync(dev)`; `bool LoadSettingsAsync / SaveSettingsAsync / UpdateSettingsAsync / DiscardSettingsAsync(dev)` |
| Profiles | `i32 GetProfilesNumber(dev)`, `GetProfilesMaxNumber(dev)`, `i32 GetCurrentProfile(dev)`, `bool SetCurrentProfile(dev, idx)`, `string GetProfileName(dev, idx)`, `bool SetProfileName`, `i32 CreateProfile(dev)`, `i32 RemoveProfile(dev, idx)`, `OperationStatus LoadProfileSync_/UpdateProfileSync_(dev, u8)`, `SaveProfileToFile / LoadProfileFromFile(dev, idx, path)` |
| **Options (per profile)** | `string GetOption(dev, profile_idx, option_id)`, `bool SetOption(dev, profile_idx, option_id, string value)`, `SupportedOptions GetSupportedOptions(dev)` (map `u32 -> Option`, opaque values; keys enumerable) |
| Settings (device-level, generic) | `string GetSetting(dev, id)`, `bool SetSetting(dev, id, string)`, `GetSupportedSettings(dev)`. The Config Tool does not use these; ids unknown. |
| Commands | `bool ExecuteCommand(dev, id, string)`, `ExecuteCommandByteArray(dev, id, u8[], u32)`, `GetSupportedCommands(dev)`. Config Tool only uses the byte-array one (LED wheel colors). Command ids are not named anywhere in the wrapper. |
| **Calibration profiles** | `i32 GetCalibrationProfilesNumber(dev)`, `GetCalibrationProfilesMaxNumber(dev)`, `i32 GetCurrentCalibrationProfile(dev)`, `bool SetCurrentCalibrationProfile(dev, idx)`, `string GetCalibrationProfileName(dev, idx)`, `bool SetCalibrationProfileName(dev, idx, name)`, `i32 CreateCalibrationProfile(dev)`, `i32 RemoveCalibrationProfile(dev, idx)` |
| **Calibration wizard** | `OperationStatus StartCalibration / StopCalibration / SaveCalibration(dev)`, `CalibrationStepResult NextCalibrationStep / PrevCalibrationStep / SkipCalibrationStep(dev)`, `string GetCalibrationTipMessage(dev)` |
| Other | firmware/bootloader, statistics, torque-limit unlock, `FactoryReset`, logging, crash handler. Out of scope. Never call these. |
| Constants | `kRotationDegrees_Min/Max` (`i16`), `kCenterOffset_Min/Max` (`f32`), `kDirectForceVid/WheelBasePid/PedalsPid/ButtonPlatePid` (`u16`), `PROFNAMELEN`, `NUMPROFILES` |

Value types: `OperationStatus { OperationStatusCode code; string msg }`, codes `kSuccess=0, kBusy=1,
kReadError=2, kWriteError=3, kError=4, kNoDevice=5, kOutOfRange=6`.
`CalibrationStepResult`: `kUnknownError=0, kOk=1, kChannelIsAlreadyInUse=2, kActionIsNotPerformed=3,
kMinMaxError=4, kCantBeSkipped=5, kNoMoreSteps=6` (returned as an enum, i.e. an `i32`).
`DeviceNode { idx u32, vid u16, pid u16, friendly_name, device_path }`.

### Native exports used by the reference script (all `extern "C"`, x64, so calling convention is moot)

```
bool(u32)  CSharp_Initialize()                      -> u32
ptr        CSharp_GetDevicesList()                  -> VrsDevicesVector*  (new; free with CSharp_delete_VrsDevicesVector)
u32        CSharp_VrsDevicesVector_size(vec)
ptr        CSharp_VrsDevicesVector_getitem(vec, i32)-> DeviceNode* (borrowed from vec)
u32/u16    CSharp_DeviceNode_idx_get / vid_get / pid_get(node)
cstr       CSharp_DeviceNode_friendly_name_get(node)        (string callback)
cstr       CSharp_GetDeviceName(u32 dev)                    (string callback)
ptr        CSharp_LoadSettingsSync(u32 dev)         -> OperationStatus* (new; free with CSharp_delete_OperationStatus)
i32        CSharp_OperationStatus_code_get(st)
cstr       CSharp_OperationStatus_msg_get(st)               (string callback)
ptr        CSharp_UpdateSettingsSync(u32 dev)       -> OperationStatus*
i32        CSharp_GetProfilesNumber(u32 dev)
cstr       CSharp_GetProfileName(u32 dev, u32 idx)
i32        CSharp_GetCurrentProfile(u32 dev)
u32        CSharp_SetCurrentProfile(u32 dev, u32 idx)       (bool)
```

Calibration-related exports to add: `CSharp_GetOption(dev, profile, option) -> cstr`,
`CSharp_SetOption(dev, profile, option, cstr) -> u32`, `CSharp_GetCalibrationProfilesNumber`,
`CSharp_GetCurrentCalibrationProfile`, `CSharp_SetCurrentCalibrationProfile`, `CSharp_GetCalibrationProfileName`,
`CSharp_SaveSettingsSync`, `CSharp_kRotationDegrees_Min_get/_Max_get`, `CSharp_SupportedOptions_*` (iteration),
`CSharp_delete_SupportedOptions`, `CSharp_kDirectForceWheelBasePid_get`.

Pointer args are plain `void*` (managed `HandleRef`). Strings in are NUL-terminated ANSI (`const char*`),
and ASCII is all we send.

## 3. Marshaling details Rust must replicate (SWIG chores)

> **Correction from the first rig run (2026-11-30).** Three exports return **wide** strings through a
> separate callback, `SWIGRegisterWStringCallback_DirectForceSdk` (`wchar_t*` in, pointer out):
> `CSharp_GetDeviceName`, `CSharp_DeviceNode_friendly_name_get` and `CSharp_OperationStatus_msg_get`.
> Without it, the first `friendly_name` call jumped to address 0 (access violation right after
> `GetDevicesList()`). Confirmed in the disassembly: those three load the wide slot, every other string
> getter loads the narrow one. `RealSdk` now registers the wide-string callback and the wide-string
> exception callback (`SWIGRegisterWStringExceptionCallback_DirectForceSdk`) and reads those three as UTF-16.

1. **String callback (mandatory).** Every `cstr`-returning export returns whatever the registered callback
   returns. Before the first call, call
   `SWIGRegisterStringCallback_DirectForceSdk(extern "C" fn(*const c_char) -> *const c_char)`. The callback
   receives the native string. Make it copy into a thread-local buffer and return a pointer to it (valid
   until the next call on that thread). Read the result immediately after the export returns. If it is
   not registered, the first string-returning call dereferences a NULL function pointer.
2. **Exception callbacks (mandatory).** The native code catches C++ exceptions (e.g. "Wrong option ID",
   "Current profile number is out of range") and reports them through callbacks. If they are NULL, a bad
   argument crashes the process. Register
   `SWIGRegisterExceptionCallbacks_DirectForceSdk(11 x fn(*const c_char))`
   (application, arithmetic, divide-by-zero, index-out-of-range, invalid-cast, invalid-operation, io, null-
   reference, out-of-memory, overflow, system, in that order) and
   `SWIGRegisterExceptionArgumentCallbacks_DirectForceSdk(3 x fn(*const c_char, *const c_char))`
   (argument-null, argument, argument-out-of-range). Each callback stores the message in a thread-local
   "pending error". After every call, take the pending error and return `VrsError::Sdk(msg)`.
   `SWIGRegisterWStringCallback...` / `...WStringExceptionCallback...` are only for wstring APIs; not needed.
3. **Ownership.** `LoadSettingsSync`, `UpdateSettingsSync`, `SaveSettingsSync` and the calibration-wizard
   methods return a heap `OperationStatus*`: read `code` (and `msg`) then call `CSharp_delete_OperationStatus`.
   `GetDevicesList()` returns a heap vector: copy out the nodes, then `CSharp_delete_VrsDevicesVector`.
   `GetSupportedOptions` returns a heap map: `CSharp_delete_SupportedOptions`.
4. Booleans are `u32` (0/1). Device index args are `u32`. Option values are strings (decimal ints,
   `"true"`, floats).
5. Prefer `DeviceNode.idx` over the loop counter for the `dev` argument. The reference script uses the
   counter; they match when indices are contiguous. VERIFY on the rig that `GetDeviceName(idx)` matches.
6. `Initialize()` can fail at logon (USB not ready). Retry with back-off (2, 5, 15, 30 s, then on each controller plug-in event or Refresh), then wait about 800 ms for the native
   device enumeration thread (as in the reference script). Never call it twice concurrently.
7. Initialisation safety check without hardware: `Initialize()` + `GetDevicesList()` with no wheel connected
   only enumerates HID, but it is vendor code, so it was NOT run here.

## 4. Calibration findings

> **Update (2026-11-30, user decision):** the rotation angle part (4.1) was dropped from the app. A
> calibration in the app is only "select an on-device calibration profile" (4.2). The angle facts
> (option id 3, `GetOption`/`SetOption`, per-profile behaviour) are kept below as background only; no
> code uses them any more, and the exports `CSharp_GetOption`, `CSharp_SetOption` and
> `CSharp_kRotationDegrees_*` are no longer resolved.

### 4.1 Rotation angle: per profile, option id 3, degrees

- Config Tool `WheelBase.RotationDegrees` is read as `GetIntOption(device, CurrentProfile.Index, 3)` and
  written as `SetIntOption(device, CurrentProfile.Index, 3, value)` (`DeviceConstants.WheelBaseRotationDegreesIndex = 3`),
  which wrap `DirectForceSdk.GetOption/SetOption(dev, profile, option, string)`.
  VERIFY the exact argument order (dev, profile, option) with a read-back on the rig.
- Unit: whole degrees, total lock-to-lock (UI text: "total range of wheel rotation from lock-to-lock").
  The Config Tool clamps to **180..2160**; the SDK's own range is `kRotationDegrees_Min/Max` (`i16`). Read both
  at runtime via `CSharp_kRotationDegrees_Min_get/Max_get` and clamp to them.
- So angle is **per profile**. `SetCurrentProfile` followed by `LoadSettingsSync` reads that profile's
  angle. This confirms PLAN 4.3: a profile switch changes the effective angle.
- Write path: `SetOption(dev, current_profile, 3, "<deg>")`, then `UpdateSettingsSync(dev)` (applies to the
  device). `SaveSettingsSync` persists to the profile; **do not call it**, so the stored profile angle is
  untouched and our override is transient (re-applied after each profile change, as PLAN 4.3 says).
  VERIFY: that `UpdateSettingsSync` alone applies the angle live and that the value is gone after a
  profile switch or power cycle.
- Other wheel base option ids (same `DeviceConstants`): FFB force 6, smoothing 7, damping 8, friction 9,
  inertia 10, spring 11, overrides 12-15, smoothing type 16, static force reduction 17, non-linearity 18,
  slew rate 19, end-stop max force 20, end-stop stiffness 21, soft end-stop degrees 22, soft end-stop
  enabled 23, torque upper bound 24, filter mode 30, motor slew 31, software slew 32, prediction 33-34,
  step band 35-36, low-pass cutoff 37. Ids 0-2, 4, 5 are unnamed. None is a center option.
  `GetSupportedOptions` returns the device's real id set (enumerable via `CSharp_SupportedOptions_create_iterator_begin /
  get_next_key / destroy_iterator`): log it once in A3 for confirmation.

### 4.2 Steering center: device-level calibration profile, not a number

- `VrsUsbWheelbaseCalibrationProfileV1 { profileNumber, profileName, float centerOffset }` is the on-device
  record, with `kCenterOffset_Min/Max` (`f32`) as limits. The exports for it are only struct field
  getters/setters on an object we would have to construct. **No export returns a calibration profile's
  `centerOffset` from the device.** The high-level API only exposes name, count, current index and select.
  The legacy `VrsUsbWheelBaseProfileV6.centerOffset` etc. are raw feature-report layouts and are not
  reachable through the high-level calls either.
- Config Tool behaviour (from `DirectForcePro.SelectCalibration` -> `DirectForceSdk.SetCurrentCalibrationProfile`):
  the calibration list is read with `GetCalibrationProfilesNumber` + `GetCalibrationProfileName`; the current one
  with `GetCurrentCalibrationProfile`; if there are none it creates one. This is a **device-level** list (not
  per profile): the Config Tool tracks one current calibration per device.
- Capturing a center: the wizard `StartCalibration` -> `GetCalibrationTipMessage` -> `NextCalibrationStep`
  / `SkipCalibrationStep` / `PrevCalibrationStep` -> `SaveCalibration` (or `StopCalibration` to abort). The
  UI text says the user must turn the base to both end stops. The wizard stores into the *current*
  calibration profile, so "capture a new calibration" = `CreateCalibrationProfile` + `SetCalibrationProfileName`
  + select it + run the wizard. Note `StopCalibration` failing needs a power cycle per the app's own error
  text, so do not automate the wizard in v1; point the user to the Config Tool.
- **There is no "recenter now" command** in the high-level API. `ExecuteCommand` ids are not named in the
  SDK; the Config Tool never uses them for centering. `TestCommand.TEST_MOTOR_REALIGN` is a factory test.
- Does selecting a calibration profile need `UpdateSettingsSync`? The Config Tool calls it only through its
  generic update timer. VERIFY: `SetCurrentCalibrationProfile` then `UpdateSettingsSync`, then read back
  `GetCurrentCalibrationProfile`.

### 4.3 Everything that looks relevant

| Item | Kind | Level |
|---|---|---|
| Option id 3 (`RotationDegrees`), i16 range via `kRotationDegrees_*` | get/set via `GetOption`/`SetOption` | per profile |
| Option id 22/23 soft end-stop degrees / enabled | get/set | per profile |
| Calibration profile index + name | get/set via `Get/SetCurrentCalibrationProfile`, `GetCalibrationProfileName` | device |
| `centerOffset` (f32) | not accessible | per calibration profile (device) |
| Calibration wizard | `Start/Next/Prev/Skip/Save/StopCalibration` | device |

## 5. Contract changes requested (`core/types.rs`, Lead decides; historical, the angle part was dropped later)

PLAN 3.5/4.3 have calibration = `{ name, center_offset: f64, rotation_deg: f64 }`. With the real SDK:

```rust
/// What the app can actually set. Both fields optional: None = leave unchanged.
pub struct CalibrationValues {
    /// Name of an on-device calibration profile (holds the steering center). Created in the Config Tool.
    pub calibration_profile: Option<String>,
    /// Lock-to-lock rotation, whole degrees (i16 range from the SDK, UI limits 180..=2160).
    pub rotation_deg: Option<u16>,
}
```

(or make `rotation_deg: u16` mandatory and `calibration_profile: Option<String>`). Settings JSON becomes
`{ "name": "F28 rim", "calibration_profile": "F28 centered", "rotation_deg": 540 }`. Consequences:

- `WheelbaseBackend` additions: `list_calibration_profiles() -> ProfileList` (names + current index, same shape
  as profiles) and `apply_calibration_profile(name)`. `read_calibration()` returns the current calibration
  profile name and the current profile's angle. `write_calibration()` selects the calibration profile (if
  `Some`) and writes the angle (if `Some`), then `UpdateSettingsSync`. `recenter()` has no SDK backing; remove
  it or make it return `Err("not supported")`. `MockBackend` needs a calibration-profile list to match.
- UI (Agent D): the Calibrations tab "Capture current as..." becomes "pick the calibration profile on the
  device (dropdown) + angle (spin box, prefilled from the device)". Show a note "Create or recalibrate
  centers in the Config Tool". The center number disappears from the UI.
- Auto-calibration (E) and the selector (C) only deal with names and need no logic change.
- `calibration_overrides_profile_angle` stays: the angle is per profile, so re-apply after a profile switch.
- If you want a numeric center later: the only route would be raw HID feature reports
  (`ExecuteCommandByteArray` / `VrsFeatureReport*` structs). Not recommended.

## 6. Open risks / VERIFY on the rig

1. (Dropped: the angle option is not used by the app.)
2. `SetCurrentCalibrationProfile` takes effect immediately (maybe needs `UpdateSettingsSync`), and the
   current calibration index is still correct after a profile switch (calibrations are device-level here).
3. The string-callback return pointer lifetime: the plan is a thread-local buffer; if the native layer frees
   the returned pointer (the CLR path would have used `CoTaskMemAlloc`), switch to `CoTaskMemAlloc`'d copies.
   Cheap to detect: the first `GetDeviceName` call would crash.
4. Native threads call back into our registered callbacks (connect/disconnect callbacks are unneeded, so we
   do not register them). The string/exception callbacks run on the calling thread.
5. The Config Tool version (1.0.0.1) pins these export names; the stamp-based re-extraction handles updates,
   but a new SDK version may rename exports. Resolve all symbols at load and fail with a clear message.
6. `VrsDevicesVector_getitem` returns a pointer into the vector, so copy node fields before deleting the vector.

## 7. Implementation (stage 2) and rig checklist

Code map (`src/vrs/`): `ffi.rs` = `NativeSdk` trait (raw calls, no `SaveSettingsSync` on purpose) + `SdkBackend`
(all logic, tested with a fake `NativeSdk`); `real.rs` = `RealSdk` (`libloading`, `LoadLibraryExW` with
`LOAD_WITH_ALTERED_SEARCH_PATH`, all 25 exports resolved at load with an error naming the missing one,
string and exception callbacks registered, status/vector objects freed, callbacks wrapped in `catch_unwind`,
the module is never unloaded); `worker.rs` = worker thread; `commands.rs` = CLI.
Static check done (export table of the extracted DLL, never loaded): all 25 export names used by `RealSdk`
exist. The argument/return *types* in `real.rs` come from the findings above and are unverified.

Design decisions in `SdkBackend`:
- `connect()`: `Initialize()` once (never repeated after success), wait 800 ms, enumerate, pick the first device
  whose `GetDeviceName(idx)` (fallback: node friendly name) contains "Wheel Base" (case-insensitive), then
  `LoadSettingsSync`. If `Initialize()` fails or no wheel base is listed, the worker retries (back-off, then on plug-in events).
- `list_profiles` = `LoadSettingsSync` + names + current. `list_calibration_profiles` and
  `apply_calibration_profile` also call `LoadSettingsSync` first, so a change made in the Config Tool or
  VRS ONE is seen and `UpdateSettingsSync` never writes back stale settings (code review, 2026-11-30).
  Rig item: confirm that `LoadSettingsSync` itself does not change the active calibration profile. When
  the device reports no valid current calibration profile, `ProfileList::current` is `names.len()` so
  `current_name()` is `None`. A `NoDevice` status marks the backend disconnected.
- `apply_profile`: no-op if active; `SetCurrentProfile` (one retry after 200 ms) then `UpdateSettingsSync`.
- `apply_calibration_profile`: validates the name first (`CalibrationProfileNotFound`), no-op if already active,
  else `SetCurrentCalibrationProfile` then `UpdateSettingsSync` (rig item 6 decides if the update is needed). Never
  saves. The CLI `--read-calibration` and the worker's `ReadCalibration` answer with the active calibration profile
  name from `list_calibration_profiles().current_name()`.

### Rig checklist (run on the sim rig, with the wheel base connected; start with `--read-calibration` and `--list`)

Note the first real run loads vendor code for the first time. Do it with the Config Tool closed.

1. **DLL loads.** `VrsProfileCalibSelector --list` extracts the SDK to `%LOCALAPPDATA%\VrsProfileCalibSelector\sdk`
   and loads it. A failure names the file or the missing export. If it complains about `VCRUNTIME140*.dll`, the
   altered search path did not pick up the extracted files.
2. **Process survives `Initialize()` and the callbacks.** A crash on the first string-returning call means the
   string callback return-pointer contract is wrong (expected: native side does not free it; fallback is to
   return a `CoTaskMemAlloc`'d copy).
3. **Device identity.** `GetDeviceName(idx)` of the wheel base contains "Wheel Base"; the log line
   "VRS wheel base found" shows `dev`. Check that `DeviceNode.idx` is the right `dev` argument (the reference
   script uses the loop counter).
4. **Profiles.** `--list` shows the same profile names and active one as the Config Tool.
5. **Calibration profiles.** `--list` shows the same calibration profile names and active one as the Config Tool.
   `--read-calibration` prints the active one.
6. **Calibration profile selection.** `--apply-calibration "<name>"`, then `--read-calibration` shows that
   name, and the steering center is actually the one stored in it (center the wheel to the rim and compare
   with the Config Tool). Check whether the selection sticks and takes effect with only the
   `SetCurrentCalibrationProfile` + `UpdateSettingsSync` we do. If it does not stick, check whether
   `SaveSettingsSync` is needed (we never call it). If it works without the `UpdateSettingsSync`, drop that call.
7. **Selecting the same one twice** is a no-op and leaves everything as is; an unknown name is rejected before
   anything is written.
8. **Calibration profile after a profile switch.** The current calibration profile stays the same after
   `--select <other profile>` (they are device-level). If it changes, the app must re-select it.
9. **Does a `LoadSettingsSync` (`--list`, the worker's Refresh) change the active calibration profile?** It
   should not.
10. **Unplug test.** Run the GUI/worker, unplug USB: the next command reports "wheel base not connected" and the
    worker retries a few times then waits; replug and it reconnects on the plug-in event (check that a second `Initialize()` is NOT needed; if
    the device list stays empty after replug, `Initialize()` may have to be repeated, change `connect()`).
