//! Start with Windows via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//! **Owner: Agent D.**
//!
//! The value `VrsProfileCalibSelector` holds the quoted path of the current exe, so paths with
//! spaces work. Only the current user's hive is touched, no elevation is needed.

use std::path::Path;

use anyhow::{Context, bail};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
            REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW,
            RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
        },
    },
    core::PCWSTR,
};

pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE_NAME: &str = "VrsProfileCalibSelector";

/// The registry data for an exe path: the path in double quotes, started minimized (tray only,
/// no settings window at logon).
pub fn run_value(exe: &Path) -> String {
    format!("\"{}\" --minimized", exe.display())
}

/// NUL-terminated UTF-16.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_bytes(s: &str) -> Vec<u8> {
    wide(s).iter().flat_map(|u| u.to_le_bytes()).collect()
}

/// Closes the key on drop.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by us and is closed exactly once.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn open(subkey: &str, access: REG_SAM_FLAGS) -> Option<Key> {
    let sub = wide(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: `sub` is NUL-terminated and outlives the call, `hkey` is a valid out pointer.
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            None,
            access,
            &mut hkey,
        )
    };
    (rc == ERROR_SUCCESS).then_some(Key(hkey))
}

/// Write (`Some`) or delete (`None`) a string value under `HKCU\<subkey>`.
pub(crate) fn set_value_at(subkey: &str, name: &str, data: Option<&str>) -> anyhow::Result<()> {
    let sub = wide(subkey);
    let name_w = wide(name);
    let mut hkey = HKEY::default();
    // SAFETY: all pointers refer to live NUL-terminated buffers / valid out parameters.
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if rc != ERROR_SUCCESS {
        bail!("cannot open HKCU\\{subkey} (error {})", rc.0);
    }
    let key = Key(hkey);
    match data {
        Some(text) => {
            let bytes = wide_bytes(text);
            // SAFETY: `key.0` is open, `name_w` is NUL-terminated.
            let rc = unsafe {
                RegSetValueExW(key.0, PCWSTR(name_w.as_ptr()), None, REG_SZ, Some(&bytes))
            };
            if rc != ERROR_SUCCESS {
                bail!("cannot write {name} (error {})", rc.0);
            }
        }
        None => {
            // SAFETY: as above. A missing value is fine.
            let rc = unsafe { RegDeleteValueW(key.0, PCWSTR(name_w.as_ptr())) };
            if rc != ERROR_SUCCESS && rc != ERROR_FILE_NOT_FOUND {
                bail!("cannot delete {name} (error {})", rc.0);
            }
        }
    }
    Ok(())
}

/// Read a string value from `HKCU\<subkey>`.
pub(crate) fn get_value_at(subkey: &str, name: &str) -> Option<String> {
    let key = open(subkey, KEY_QUERY_VALUE)?;
    let name_w = wide(name);
    let mut kind = REG_VALUE_TYPE(0);
    let mut len = 0u32;
    // SAFETY: first call only asks for the size.
    let rc = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut len),
        )
    };
    if rc != ERROR_SUCCESS || kind != REG_SZ {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: `buf` has `len` bytes.
    let rc = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(name_w.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let units: Vec<u16> = buf[..len as usize]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// Add or remove the Run-key entry for the current exe.
pub fn set_enabled(enabled: bool) -> anyhow::Result<()> {
    if enabled {
        let exe = std::env::current_exe().context("cannot determine the path of this exe")?;
        set_value_at(RUN_KEY, VALUE_NAME, Some(&run_value(&exe)))
    } else {
        set_value_at(RUN_KEY, VALUE_NAME, None)
    }
}

/// An entry written by an older build points at this same exe but without `--minimized` (so
/// the settings window opened at every logon). Rewrite it. Entries for another exe path are left
/// alone, so running a development build never takes over the user's autostart.
/// Returns `true` when the entry was rewritten.
pub fn upgrade_entry() -> anyhow::Result<bool> {
    let exe = std::env::current_exe().context("cannot determine the path of this exe")?;
    let Some(current) = get_value_at(RUN_KEY, VALUE_NAME) else {
        return Ok(false);
    };
    if needs_upgrade(&current, &exe) {
        set_value_at(RUN_KEY, VALUE_NAME, Some(&run_value(&exe)))?;
        return Ok(true);
    }
    Ok(false)
}

fn needs_upgrade(current: &str, exe: &Path) -> bool {
    // Windows paths are case-insensitive.
    current
        .trim()
        .eq_ignore_ascii_case(&format!("\"{}\"", exe.display()))
}

/// Is the Run-key entry present?
pub fn is_enabled() -> bool {
    get_value_at(RUN_KEY, VALUE_NAME).is_some_and(|v| !v.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn run_value_is_quoted() {
        let p = PathBuf::from(r"C:\Program Files\Vrs Selector\VrsProfileCalibSelector.exe");
        assert_eq!(
            run_value(&p),
            r#""C:\Program Files\Vrs Selector\VrsProfileCalibSelector.exe" --minimized"#
        );
    }

    #[test]
    fn wide_is_nul_terminated_utf16() {
        assert_eq!(wide("ab"), vec![b'a' as u16, b'b' as u16, 0]);
        assert_eq!(wide_bytes("a"), vec![b'a', 0, 0, 0]);
    }

    /// Round trip against a private scratch key, never the real Run key.
    #[test]
    fn registry_round_trip_in_scratch_key() {
        let root = format!(
            r"Software\VrsProfileCalibSelectorTest{}",
            std::process::id()
        );
        let sub = format!(r"{root}\run");
        assert_eq!(get_value_at(&sub, "v"), None);
        set_value_at(&sub, "v", Some(r#""C:\a b\c.exe""#)).unwrap();
        assert_eq!(
            get_value_at(&sub, "v").as_deref(),
            Some(r#""C:\a b\c.exe""#)
        );
        set_value_at(&sub, "v", Some("\u{e4}nd \u{65e5}\u{672c}")).unwrap();
        assert_eq!(
            get_value_at(&sub, "v").as_deref(),
            Some("\u{e4}nd \u{65e5}\u{672c}")
        );
        set_value_at(&sub, "v", None).unwrap();
        assert_eq!(get_value_at(&sub, "v"), None);
        // deleting a missing value is not an error
        set_value_at(&sub, "v", None).unwrap();
        // remove the scratch keys
        let root_w = wide(&root);
        // SAFETY: valid NUL-terminated key name under HKCU.
        unsafe {
            let _ = windows::Win32::System::Registry::RegDeleteTreeW(
                HKEY_CURRENT_USER,
                PCWSTR(root_w.as_ptr()),
            );
        }
    }

    #[test]
    fn only_old_entries_for_this_exe_are_upgraded() {
        let exe = PathBuf::from(r"C:\Apps\VrsProfileCalibSelector.exe");
        assert!(needs_upgrade(
            r#""C:\Apps\VrsProfileCalibSelector.exe""#,
            &exe
        ));
        assert!(!needs_upgrade(&run_value(&exe), &exe), "already current");
        assert!(
            needs_upgrade(r#""c:\apps\vrsprofilecalibselector.exe""#, &exe),
            "case does not matter"
        );
        assert!(
            !needs_upgrade(r#""D:\dev\target\debug\VrsProfileCalibSelector.exe""#, &exe),
            "another exe's entry is left alone"
        );
    }
}
