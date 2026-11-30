//! Extract the VRS SDK from the DirectForce Config Tool's .NET single-file bundle
//! (PLAN §1). **Owner: Agent A.**
//!
//! Format notes (from the reference PowerShell script):
//! * Find the 32-byte bundle signature `8b 12 02 b9 6a 61 20 38 72 7b 93 02 14 d7 a0 32
//!   13 f5 b9 e6 ef ae 33 18 ee 3b 2d ce 24 b3 6a ae`.
//! * The i64 just before it is the manifest offset.
//! * Manifest: u32 major, u32 minor, i32 count, 7-bit-length string bundleId; if major >= 2 skip
//!   8*4+8 bytes. Each entry: i64 offset, i64 size, i64 compressedSize (if major >= 6), u8 type,
//!   7-bit-length string path. Compressed entries are raw deflate.
//! * Re-extract when the exe's modified time differs from `sdk/.source-stamp`.

use std::path::Path;

/// Files to pull out of the bundle.
pub const SDK_FILES: &[&str] = &[
    "SmartyCo.DirectForce.Wrapper.dll",
    "direct_force_sdk_csharp.dll",
    "msvcp140.dll",
    "VCRUNTIME140.dll",
    "VCRUNTIME140_1.dll",
];

/// Extract `SDK_FILES` from `exe` into `out_dir`; returns how many were found.
pub fn extract(_exe: &Path, _out_dir: &Path, _wanted: &[&str]) -> anyhow::Result<usize> {
    todo!("Agent A (A2)")
}

/// Extract only if missing or the Config Tool changed (stamp file).
pub fn ensure_extracted(_exe: &Path, _out_dir: &Path) -> anyhow::Result<()> {
    todo!("Agent A (A2)")
}
