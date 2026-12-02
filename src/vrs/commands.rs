//! One-shot CLI commands for the wheel base (A5): `--list`, `--select`, `--read-calibration`,
//! `--apply-calibration`. **Owner: Agent A.**
//!
//! The command logic ([`run`]) works on any [`WheelbaseBackend`] and writes to any `Write`, so it
//! is tested with the mock. [`handle_cli`] picks the backend: `--mock`, or the real SDK extracted
//! from the DirectForce Config Tool.

use std::{
    io::{self, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, bail};

use super::{WheelbaseBackend, bundle, ffi::SdkBackend, mock::MockBackend, real::RealSdk};
use crate::{
    cli::Cli,
    core::{paths, settings::Settings, types::ProfileList},
};

fn wants_vrs(cli: &Cli) -> bool {
    cli.list || cli.select.is_some() || cli.read_calibration || cli.apply_calibration.is_some()
}

/// Handles the VRS flags. Returns `Ok(true)` if one was present (and has been executed).
pub fn handle_cli(cli: &Cli) -> Result<bool> {
    if !wants_vrs(cli) {
        return Ok(false);
    }
    let mut backend: Box<dyn WheelbaseBackend> = if cli.mock {
        Box::new(MockBackend::default())
    } else {
        Box::new(real_backend(cli)?)
    };
    backend
        .connect()
        .map_err(|e| anyhow::anyhow!("cannot connect to the VRS wheel base: {e}"))?;

    let stdout = io::stdout();
    let mut out = stdout.lock();
    run(cli, backend.as_mut(), &mut out)?;
    Ok(true)
}

/// Where the Config Tool (the SDK source) is expected.
fn config_tool_exe(cli: &Cli) -> Result<PathBuf> {
    let settings_path = cli
        .settings_file
        .clone()
        .unwrap_or_else(paths::settings_path);
    let settings = Settings::load(&settings_path)
        .with_context(|| format!("reading settings {}", settings_path.display()))?;
    Ok(resolve_config_tool(
        settings.general.config_tool_exe.as_deref(),
    ))
}

/// The configured Config Tool path, or the default install location.
pub fn resolve_config_tool(configured: Option<&str>) -> PathBuf {
    match configured {
        Some(p) if !p.trim().is_empty() => PathBuf::from(p),
        _ => paths::default_config_tool_exe(),
    }
}

fn real_backend(cli: &Cli) -> Result<SdkBackend> {
    real_backend_from(&config_tool_exe(cli)?)
}

/// Extract the SDK from the Config Tool `exe` (if needed) and load it.
pub fn real_backend_from(exe: &std::path::Path) -> Result<SdkBackend> {
    if !exe.is_file() {
        bail!(
            "the DirectForce Config Tool was not found at {}.\n\
             The VRS SDK is taken from it. It does not need to be installed: download it from \
             VRS and set its path on the General tab (\"general.config_tool_exe\" in the \
             settings file). Use --mock to try the app without a wheel base.",
            paths::display(exe)
        );
    }
    let sdk_dir = paths::sdk_dir();
    tracing::info!(
        "VRS SDK: taking it from {} into {}",
        paths::display(exe),
        paths::display(&sdk_dir)
    );
    bundle::ensure_extracted(exe, &sdk_dir)
        .with_context(|| format!("extracting the VRS SDK from {}", exe.display()))?;
    let sdk = RealSdk::load(&sdk_dir).map_err(|e| anyhow::anyhow!("loading the VRS SDK: {e}"))?;
    Ok(SdkBackend::new(Box::new(sdk)))
}

/// Execute the requested commands: changes first (`--select`, `--apply-calibration`), then the
/// read-only output (`--list`, `--read-calibration`), so the output shows the result.
fn run(cli: &Cli, backend: &mut dyn WheelbaseBackend, out: &mut dyn Write) -> Result<()> {
    if let Some(name) = &cli.select {
        backend.apply_profile(name)?;
        writeln!(out, "Profile '{name}' is now active.")?;
    }
    if let Some(name) = &cli.apply_calibration {
        backend.apply_calibration_profile(name)?;
        writeln!(out, "Calibration profile '{name}' is now active.")?;
    }
    if cli.list {
        writeln!(out, "Profiles:")?;
        print_list(&backend.list_profiles()?, out)?;
        writeln!(out, "Calibration profiles:")?;
        print_list(&backend.list_calibration_profiles()?, out)?;
    }
    if cli.read_calibration {
        print_calibration(backend, out)?;
    }
    Ok(())
}

fn print_list(list: &ProfileList, out: &mut dyn Write) -> Result<()> {
    if list.names.is_empty() {
        writeln!(out, "  (none)")?;
    }
    for (i, name) in list.names.iter().enumerate() {
        let mark = if i == list.current { '*' } else { ' ' };
        writeln!(out, "{mark} {name}")?;
    }
    Ok(())
}

fn print_calibration(backend: &mut dyn WheelbaseBackend, out: &mut dyn Write) -> Result<()> {
    let cals = backend.list_calibration_profiles()?;
    writeln!(
        out,
        "Calibration profile: {}",
        cals.current_name().unwrap_or("(none selected)")
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    fn run_args(args: &[&str]) -> Result<String> {
        let mut full = vec!["app", "--mock"];
        full.extend_from_slice(args);
        let cli = Cli::parse_from(full);
        let mut backend = MockBackend::default();
        backend.connect().unwrap();
        let mut out = Vec::new();
        run(&cli, &mut backend, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn list_marks_the_active_profiles() {
        let out = run_args(&["--list"]).unwrap();
        assert!(
            out.contains("Profiles:\n* iRacing GT3\n  iRacing Formula\n"),
            "{out}"
        );
        assert!(
            out.contains("Calibration profiles:\n* F28 rim\n  Formula rim\n  GT rim\n"),
            "{out}"
        );
    }

    #[test]
    fn select_then_list_shows_the_new_active_profile() {
        let out = run_args(&["--select", "Rally", "--list"]).unwrap();
        assert!(out.contains("Profile 'Rally' is now active."), "{out}");
        assert!(out.contains("* Rally"), "{out}");
    }

    #[test]
    fn select_unknown_profile_fails() {
        let err = run_args(&["--select", "Nope"]).unwrap_err().to_string();
        assert!(err.contains("'Nope' not found"), "{err}");
    }

    #[test]
    fn read_calibration_prints_the_active_calibration_profile() {
        let out = run_args(&["--read-calibration"]).unwrap();
        assert_eq!(
            out,
            "Calibration profile: F28 rim
"
        );
    }

    #[test]
    fn apply_calibration_selects_the_profile() {
        let out = run_args(&["--apply-calibration", "GT rim", "--read-calibration"]).unwrap();
        assert!(out.contains("'GT rim' is now active."), "{out}");
        assert!(out.contains("Calibration profile: GT rim"), "{out}");
    }

    #[test]
    fn unknown_calibration_profile_fails_with_a_clear_error() {
        let err = run_args(&["--apply-calibration", "Nope"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("calibration profile 'Nope'"), "{err}");
    }

    #[test]
    fn no_vrs_flags_means_not_handled() {
        let cli = Cli::parse_from(["app", "--mock"]);
        assert!(!handle_cli(&cli).unwrap());
    }

    #[test]
    fn missing_config_tool_is_a_clear_message() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        let missing = dir.path().join("nope").join("tool.exe");
        std::fs::write(
            &settings,
            format!(
                r#"{{"general": {{"config_tool_exe": {}}}}}"#,
                serde_json::to_string(&missing.to_string_lossy()).unwrap()
            ),
        )
        .unwrap();
        let cli = Cli::parse_from([
            "app",
            "--list",
            "--settings-file",
            settings.to_str().unwrap(),
        ]);
        let err = handle_cli(&cli).unwrap_err().to_string();
        assert!(err.contains("Config Tool was not found"), "{err}");
        assert!(err.contains("tool.exe"), "{err}");
    }
}
