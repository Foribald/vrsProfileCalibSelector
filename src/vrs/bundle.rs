//! Extract the VRS SDK from the DirectForce Config Tool's .NET single-file bundle
//! (PLAN §1). **Owner: Agent A.**
//!
//! Format notes (from the reference PowerShell script, verified against Config Tool 1.0.0.1):
//! * Find the 32-byte bundle signature `8b 12 02 b9 6a 61 20 38 72 7b 93 02 14 d7 a0 32
//!   13 f5 b9 e6 ef ae 33 18 ee 3b 2d ce 24 b3 6a ae`.
//! * The i64 just before it is the manifest offset.
//! * Manifest: u32 major, u32 minor, i32 count, 7-bit-length string bundleId; if major >= 2 skip
//!   8*4+8 bytes. Each entry: i64 offset, i64 size, i64 compressedSize (if major >= 6), u8 type,
//!   7-bit-length string path. Compressed entries are raw deflate.
//! * Re-extract when the exe's modified time, size or path differs from `sdk/.source-stamp`
//!   (checked each time the SDK is about to be loaded, i.e. at startup), or after [`invalidate`].
//!
//! The exe is untrusted input and ~300 MB: it is streamed (never read whole), every size and
//! count is bounds-checked, and only the wanted file names are ever written (the output name
//! comes from the caller's list, never from the archive).

use std::{
    fs::{self, File},
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result, bail};
use flate2::read::DeflateDecoder;

/// Files to pull out of the bundle.
pub const SDK_FILES: &[&str] = &[
    "SmartyCo.DirectForce.Wrapper.dll",
    "direct_force_sdk_csharp.dll",
    "msvcp140.dll",
    "VCRUNTIME140.dll",
    "VCRUNTIME140_1.dll",
];

/// Name of the stamp file inside the output directory.
pub const STAMP_FILE: &str = ".source-stamp";

const SIGNATURE: [u8; 32] = [
    0x8b, 0x12, 0x02, 0xb9, 0x6a, 0x61, 0x20, 0x38, 0x72, 0x7b, 0x93, 0x02, 0x14, 0xd7, 0xa0, 0x32,
    0x13, 0xf5, 0xb9, 0xe6, 0xef, 0xae, 0x33, 0x18, 0xee, 0x3b, 0x2d, 0xce, 0x24, 0xb3, 0x6a, 0xae,
];

/// Sanity limits for untrusted input.
const MAX_ENTRIES: i32 = 100_000;
const MAX_STRING_LEN: usize = 4096;
const MAX_ENTRY_SIZE: u64 = 512 * 1024 * 1024;

/// .NET ticks (100 ns) between 0001-01-01 and the Unix epoch.
const UNIX_EPOCH_TICKS: i128 = 621_355_968_000_000_000;

#[derive(Debug)]
struct Entry {
    offset: u64,
    size: u64,
    /// 0 = stored uncompressed.
    compressed_size: u64,
    path: String,
}

/// Scan `r` from the start for the bundle signature; returns the manifest offset stored in the
/// i64 right before it. Streams in chunks with overlap, so memory use is constant.
fn find_manifest_offset<R: Read + Seek>(r: &mut R, file_len: u64) -> Result<u64> {
    const CHUNK: usize = 1 << 20;
    r.seek(SeekFrom::Start(0))?;
    // `buf` keeps the tail of the previous chunk (offset field + signature - 1 byte) so a match
    // straddling a chunk boundary is still found.
    let keep = 8 + SIGNATURE.len() - 1;
    let mut buf: Vec<u8> = Vec::with_capacity(CHUNK + keep);
    let mut chunk = vec![0u8; CHUNK];
    loop {
        let n = read_up_to(r, &mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        let mut from = 0;
        while let Some(pos) = find_sub(&buf[from..], &SIGNATURE) {
            let at = from + pos;
            if at >= 8 {
                let off = i64::from_le_bytes(buf[at - 8..at].try_into().unwrap());
                // The apphost embeds the signature in its own code with a zero placeholder;
                // skip such decoys.
                if off > 0 && (off as u64) < file_len {
                    return Ok(off as u64);
                }
            }
            from = at + 1;
        }
        if buf.len() > keep {
            let drop = buf.len() - keep;
            buf.drain(..drop);
        }
    }
    bail!("not a .NET single-file bundle: signature not found")
}

fn read_up_to<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        let n = r.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn read_u8<R: Read>(r: &mut R) -> Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b).context("truncated bundle manifest")?;
    Ok(b[0])
}

fn read_u32<R: Read>(r: &mut R) -> Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).context("truncated bundle manifest")?;
    Ok(u32::from_le_bytes(b))
}

fn read_i64<R: Read>(r: &mut R) -> Result<i64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).context("truncated bundle manifest")?;
    Ok(i64::from_le_bytes(b))
}

/// .NET `BinaryReader.ReadString`: 7-bit encoded byte length, then UTF-8.
fn read_string<R: Read>(r: &mut R) -> Result<String> {
    let mut len: usize = 0;
    for shift in (0..35).step_by(7) {
        let b = read_u8(r)?;
        len |= ((b & 0x7f) as usize) << shift;
        if b & 0x80 == 0 {
            if len > MAX_STRING_LEN {
                bail!("bundle manifest string too long ({len} bytes)");
            }
            let mut s = vec![0u8; len];
            r.read_exact(&mut s).context("truncated bundle manifest")?;
            return String::from_utf8(s).context("invalid UTF-8 in bundle manifest");
        }
    }
    bail!("malformed 7-bit length in bundle manifest")
}

fn read_manifest<R: Read + Seek>(r: &mut R, offset: u64, file_len: u64) -> Result<Vec<Entry>> {
    r.seek(SeekFrom::Start(offset))?;
    let major = read_u32(r)?;
    let _minor = read_u32(r)?;
    let count = read_u32(r)? as i32;
    if !(0..=MAX_ENTRIES).contains(&count) {
        bail!("implausible bundle file count: {count}");
    }
    if major == 0 || major > 100 {
        bail!("implausible bundle major version: {major}");
    }
    let _bundle_id = read_string(r)?;
    if major >= 2 {
        // deps.json offset/size, runtimeconfig.json offset/size (4 x i64) + flags (u64).
        let mut skip = [0u8; 8 * 4 + 8];
        r.read_exact(&mut skip)
            .context("truncated bundle manifest")?;
    }
    let mut entries = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let offset = read_i64(r)?;
        let size = read_i64(r)?;
        let compressed = if major >= 6 { read_i64(r)? } else { 0 };
        let _kind = read_u8(r)?;
        let path = read_string(r)?;
        if offset < 0 || size < 0 || compressed < 0 {
            bail!("negative offset/size in bundle entry '{path}'");
        }
        let (offset, size, compressed_size) = (offset as u64, size as u64, compressed as u64);
        let stored = if compressed_size > 0 {
            compressed_size
        } else {
            size
        };
        if size > MAX_ENTRY_SIZE || stored > MAX_ENTRY_SIZE {
            bail!("bundle entry '{path}' is implausibly large");
        }
        if offset.checked_add(stored).is_none_or(|end| end > file_len) {
            bail!("bundle entry '{path}' extends past the end of the file");
        }
        entries.push(Entry {
            offset,
            size,
            compressed_size,
            path,
        });
    }
    Ok(entries)
}

/// Write one entry's payload to `dest` (via a temp file + rename, so a crash never leaves a
/// half-written DLL under its final name).
fn write_entry<R: Read + Seek>(r: &mut R, e: &Entry, dest: &Path) -> Result<()> {
    r.seek(SeekFrom::Start(e.offset))?;
    let tmp = dest.with_extension("tmp-extract");
    let written = (|| -> Result<u64> {
        let mut out = File::create(&tmp)?;
        let n = if e.compressed_size > 0 {
            let src = r.take(e.compressed_size);
            // Read one byte more than expected so an oversized stream is detected.
            let mut dec = DeflateDecoder::new(src).take(e.size + 1);
            io::copy(&mut dec, &mut out)?
        } else {
            io::copy(&mut r.take(e.size), &mut out)?
        };
        out.flush()?;
        Ok(n)
    })();
    let written = match written {
        Ok(n) => n,
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            return Err(err).with_context(|| format!("extracting '{}'", e.path));
        }
    };
    if written != e.size {
        let _ = fs::remove_file(&tmp);
        bail!(
            "bundle entry '{}' has wrong size: expected {} bytes, got {written}",
            e.path,
            e.size
        );
    }
    fs::rename(&tmp, dest).with_context(|| format!("writing {}", dest.display()))?;
    Ok(())
}

fn check_wanted_name(name: &str) -> Result<()> {
    if name.is_empty() || name.contains(['/', '\\', ':']) || name == "." || name == ".." {
        bail!("invalid output file name '{name}'");
    }
    Ok(())
}

/// Extract `wanted` (file names) from `exe` into `out_dir`; returns how many were found.
///
/// Matching is case-insensitive on the bundle path. Only names from `wanted` are written.
pub fn extract(exe: &Path, out_dir: &Path, wanted: &[&str]) -> Result<usize> {
    for w in wanted {
        check_wanted_name(w)?;
    }
    let file = File::open(exe).with_context(|| format!("opening {}", exe.display()))?;
    let file_len = file.metadata()?.len();
    let mut r = BufReader::with_capacity(1 << 16, file);
    let manifest = find_manifest_offset(&mut r, file_len)?;
    let entries = read_manifest(&mut r, manifest, file_len)?;
    fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;

    let mut found = 0;
    for name in wanted {
        let entry = entries
            .iter()
            .find(|e| e.path.replace('\\', "/").eq_ignore_ascii_case(name));
        if let Some(e) = entry {
            write_entry(&mut r, e, &out_dir.join(name))?;
            found += 1;
        }
    }
    Ok(found)
}

/// Identifies the exe the SDK was taken from: its last-write time as .NET ticks (100 ns since
/// 0001-01-01 UTC), its size and its path. A Config Tool update changes the first two; pointing
/// the app at another copy changes the path.
fn source_stamp(exe: &Path) -> Result<String> {
    let meta = fs::metadata(exe).with_context(|| format!("reading {}", exe.display()))?;
    let nanos: i128 = match meta.modified()?.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    };
    Ok(format!(
        "{}|{}|{}",
        UNIX_EPOCH_TICKS + nanos / 100,
        meta.len(),
        exe.display()
    ))
}

/// Whether `out_dir` holds every SDK file, extracted from `exe` as it is now.
pub fn is_up_to_date(exe: &Path, out_dir: &Path) -> bool {
    source_stamp(exe).is_ok_and(|stamp| {
        fs::read_to_string(out_dir.join(STAMP_FILE)).is_ok_and(|s| s.trim() == stamp)
            && SDK_FILES.iter().all(|f| out_dir.join(f).is_file())
    })
}

/// Forget the extraction, so the next [`ensure_extracted`] extracts again.
pub fn invalidate(out_dir: &Path) -> Result<()> {
    match fs::remove_file(out_dir.join(STAMP_FILE)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", out_dir.join(STAMP_FILE).display()))
        }
        _ => Ok(()),
    }
}

/// Extract only if missing or the Config Tool changed (stamp file).
pub fn ensure_extracted(exe: &Path, out_dir: &Path) -> Result<()> {
    if is_up_to_date(exe, out_dir) {
        return Ok(());
    }
    let stamp = source_stamp(exe)?;
    let stamp_path = out_dir.join(STAMP_FILE);
    // Invalidate first, so an interrupted extraction is retried next time.
    let _ = fs::remove_file(&stamp_path);
    extract(exe, out_dir, SDK_FILES)?;
    let missing: Vec<&str> = SDK_FILES
        .iter()
        .copied()
        .filter(|f| !out_dir.join(f).is_file())
        .collect();
    if !missing.is_empty() {
        bail!(
            "{} does not contain the expected SDK files (missing: {})",
            exe.display(),
            missing.join(", ")
        );
    }
    fs::write(&stamp_path, stamp).context("writing source stamp")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::DeflateEncoder};

    const BUNDLE_ID: &str = "bundle-id-xyz";
    /// Offset of the real offset field: 64 junk + 8 zero + 32 decoy signature.
    const SLOT: usize = 64 + 8 + 32;

    fn put_string(out: &mut Vec<u8>, s: &str) {
        let mut len = s.len();
        loop {
            let mut b = (len & 0x7f) as u8;
            len >>= 7;
            if len > 0 {
                b |= 0x80;
            }
            out.push(b);
            if len == 0 {
                break;
            }
        }
        out.extend_from_slice(s.as_bytes());
    }

    fn deflate(data: &[u8]) -> Vec<u8> {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    /// Build a synthetic bundle: apphost-like prefix with offset+signature, payloads, manifest.
    /// `files`: (path, content, compress).
    fn build_bundle(major: u32, files: &[(&str, Vec<u8>, bool)], with_signature: bool) -> Vec<u8> {
        let mut out = vec![0xAAu8; 64];
        // Decoy: the apphost's own copy of the signature with a zero placeholder offset.
        out.extend_from_slice(&0i64.to_le_bytes());
        out.extend_from_slice(&SIGNATURE);
        assert_eq!(out.len(), SLOT);
        // Real slot: offset (patched below) + signature.
        out.extend_from_slice(&[0u8; 8]);
        if with_signature {
            out.extend_from_slice(&SIGNATURE);
        } else {
            out.extend_from_slice(&[0x11u8; 32]);
        }
        out.extend_from_slice(&[0xBBu8; 100]);

        let mut entries = Vec::new(); // (offset, size, compressed, path)
        for (path, content, compress) in files {
            let offset = out.len() as i64;
            if *compress && major >= 6 {
                let z = deflate(content);
                out.extend_from_slice(&z);
                entries.push((offset, content.len() as i64, z.len() as i64, *path));
            } else {
                out.extend_from_slice(content);
                entries.push((offset, content.len() as i64, 0, *path));
            }
        }
        let manifest_off = out.len() as u64;
        out.extend_from_slice(&major.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(entries.len() as i32).to_le_bytes());
        put_string(&mut out, BUNDLE_ID);
        if major >= 2 {
            out.extend_from_slice(&[0u8; 40]);
        }
        for (offset, size, compressed, path) in entries {
            out.extend_from_slice(&offset.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            if major >= 6 {
                out.extend_from_slice(&compressed.to_le_bytes());
            }
            out.push(1);
            put_string(&mut out, path);
        }
        out[SLOT..SLOT + 8].copy_from_slice(&manifest_off.to_le_bytes());
        out
    }

    fn manifest_pos(bundle: &[u8]) -> usize {
        u64::from_le_bytes(bundle[SLOT..SLOT + 8].try_into().unwrap()) as usize
    }

    /// Position of the first manifest entry (v2+ manifests).
    fn first_entry_pos(bundle: &[u8]) -> usize {
        manifest_pos(bundle) + 12 + 1 + BUNDLE_ID.len() + 40
    }

    fn sdk_payloads() -> Vec<(&'static str, Vec<u8>, bool)> {
        SDK_FILES
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let content: Vec<u8> = (0..5000u32).map(|x| (x as usize + i) as u8).collect();
                (*n, content, i % 2 == 0)
            })
            .collect()
    }

    fn write_exe(dir: &Path, bytes: &[u8]) -> std::path::PathBuf {
        let p = dir.join("tool.exe");
        fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn extracts_mixed_compressed_and_stored_v6() {
        let tmp = tempfile::tempdir().unwrap();
        let mut files = sdk_payloads();
        files.push(("Other.dll", vec![9; 10], false));
        let exe = write_exe(tmp.path(), &build_bundle(6, &files, true));
        let out = tmp.path().join("sdk");
        assert_eq!(extract(&exe, &out, SDK_FILES).unwrap(), SDK_FILES.len());
        for (n, content, _) in sdk_payloads() {
            assert_eq!(fs::read(out.join(n)).unwrap(), content, "{n}");
        }
        assert!(!out.join("Other.dll").exists(), "only wanted files written");
    }

    #[test]
    fn older_manifest_versions() {
        for major in [1u32, 2, 5] {
            let tmp = tempfile::tempdir().unwrap();
            let exe = write_exe(tmp.path(), &build_bundle(major, &sdk_payloads(), true));
            let out = tmp.path().join("sdk");
            assert_eq!(
                extract(&exe, &out, SDK_FILES).unwrap(),
                SDK_FILES.len(),
                "major {major}"
            );
            for (n, content, _) in sdk_payloads() {
                assert_eq!(fs::read(out.join(n)).unwrap(), content);
            }
        }
    }

    #[test]
    fn missing_signature_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        // Only the zero-placeholder decoy is present.
        let exe = write_exe(tmp.path(), &build_bundle(6, &sdk_payloads(), false));
        let err = extract(&exe, &tmp.path().join("o"), SDK_FILES).unwrap_err();
        assert!(err.to_string().contains("signature"), "{err}");
    }

    #[test]
    fn signature_spanning_chunk_boundary_is_found() {
        let tmp = tempfile::tempdir().unwrap();
        // Offset field + signature straddle the 1 MiB chunk boundary.
        let mut bytes = vec![0u8; (1 << 20) - 12];
        bytes.extend_from_slice(&12345i64.to_le_bytes());
        bytes.extend_from_slice(&SIGNATURE);
        bytes.resize((1 << 20) + 20_000, 0);
        let exe = write_exe(tmp.path(), &bytes);
        let f = File::open(&exe).unwrap();
        let len = f.metadata().unwrap().len();
        assert_eq!(
            find_manifest_offset(&mut BufReader::new(f), len).unwrap(),
            12345
        );
    }

    #[test]
    fn rejects_absurd_count_and_out_of_range_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let b = build_bundle(6, &sdk_payloads(), true);
        let manifest = manifest_pos(&b);

        let mut bad = b.clone();
        bad[manifest + 8..manifest + 12].copy_from_slice(&i32::MAX.to_le_bytes());
        let exe = write_exe(tmp.path(), &bad);
        assert!(extract(&exe, &tmp.path().join("o1"), SDK_FILES).is_err());

        let mut bad = b.clone();
        let first = first_entry_pos(&bad);
        bad[first..first + 8].copy_from_slice(&i64::MAX.to_le_bytes());
        let exe = write_exe(tmp.path(), &bad);
        assert!(extract(&exe, &tmp.path().join("o2"), SDK_FILES).is_err());

        let mut bad = b;
        let first = first_entry_pos(&bad);
        bad[first + 8..first + 16].copy_from_slice(&(-5i64).to_le_bytes());
        let exe = write_exe(tmp.path(), &bad);
        assert!(extract(&exe, &tmp.path().join("o3"), SDK_FILES).is_err());
    }

    #[test]
    fn rejects_unsafe_wanted_names() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = write_exe(tmp.path(), &build_bundle(6, &sdk_payloads(), true));
        for bad in ["..\\evil.dll", "../evil.dll", "a/b.dll", "C:x", ".."] {
            assert!(
                extract(&exe, &tmp.path().join("o"), &[bad]).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn archive_paths_never_escape_out_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let files = vec![("..\\..\\evil.dll", vec![1, 2, 3], false)];
        let exe = write_exe(tmp.path(), &build_bundle(6, &files, true));
        let out = tmp.path().join("sdk");
        assert_eq!(extract(&exe, &out, SDK_FILES).unwrap(), 0);
        assert!(!tmp.path().join("evil.dll").exists());
    }

    #[test]
    fn wrong_decompressed_size_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let files = [("direct_force_sdk_csharp.dll", vec![7; 1000], true)];
        let mut b = build_bundle(6, &files, true);
        let first = first_entry_pos(&b);
        // Claim a different uncompressed size than the deflate stream yields.
        b[first + 8..first + 16].copy_from_slice(&2000i64.to_le_bytes());
        let exe = write_exe(tmp.path(), &b);
        let out = tmp.path().join("sdk");
        assert!(extract(&exe, &out, SDK_FILES).is_err());
        assert!(!out.join("direct_force_sdk_csharp.dll").exists());
    }

    #[test]
    fn ensure_extracted_stamps_and_reextracts() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = write_exe(tmp.path(), &build_bundle(6, &sdk_payloads(), true));
        let out = tmp.path().join("sdk");
        ensure_extracted(&exe, &out).unwrap();
        assert!(out.join(STAMP_FILE).is_file());

        // Up to date: a tampered file is left alone.
        let dll = out.join("msvcp140.dll");
        fs::write(&dll, b"tampered").unwrap();
        ensure_extracted(&exe, &out).unwrap();
        assert_eq!(fs::read(&dll).unwrap(), b"tampered");

        // Missing file triggers re-extraction.
        fs::remove_file(&dll).unwrap();
        ensure_extracted(&exe, &out).unwrap();
        assert!(dll.is_file() && fs::read(&dll).unwrap() != b"tampered");

        // Different stamp triggers re-extraction.
        fs::write(&dll, b"tampered").unwrap();
        fs::write(out.join(STAMP_FILE), "1").unwrap();
        assert!(!is_up_to_date(&exe, &out));
        ensure_extracted(&exe, &out).unwrap();
        assert_ne!(fs::read(&dll).unwrap(), b"tampered");
        assert!(is_up_to_date(&exe, &out));

        // Invalidating (the Re-extract button) forces the next call to extract again.
        fs::write(&dll, b"tampered").unwrap();
        invalidate(&out).unwrap();
        invalidate(&out).unwrap(); // already gone: fine
        assert!(!is_up_to_date(&exe, &out));
        ensure_extracted(&exe, &out).unwrap();
        assert_ne!(fs::read(&dll).unwrap(), b"tampered");
    }

    #[test]
    fn another_copy_of_the_config_tool_triggers_reextraction() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = write_exe(tmp.path(), &build_bundle(6, &sdk_payloads(), true));
        let out = tmp.path().join("sdk");
        ensure_extracted(&exe, &out).unwrap();
        let copy_dir = tmp.path().join("copy");
        fs::create_dir(&copy_dir).unwrap();
        let copy = copy_dir.join(exe.file_name().unwrap());
        fs::copy(&exe, &copy).unwrap();
        assert!(
            !is_up_to_date(&copy, &out),
            "a different path is a different source"
        );
    }

    #[test]
    fn ensure_extracted_fails_when_sdk_files_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let files = vec![("msvcp140.dll", vec![1u8; 10], false)];
        let exe = write_exe(tmp.path(), &build_bundle(6, &files, true));
        let err = ensure_extracted(&exe, &tmp.path().join("sdk")).unwrap_err();
        assert!(err.to_string().contains("missing"), "{err}");
        assert!(!tmp.path().join("sdk").join(STAMP_FILE).exists());
    }

    /// Lists every manifest entry of the real Config Tool (read-only). With `VRS_EXTRACT_DIR` and
    /// `VRS_EXTRACT_NAMES` (comma-separated) it also extracts those files, for analysis.
    /// `VRS_CONFIG_TOOL_EXE=<exe> cargo test real_exe_listing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_exe_listing() {
        let exe = std::env::var("VRS_CONFIG_TOOL_EXE").expect("VRS_CONFIG_TOOL_EXE");
        let file = File::open(&exe).unwrap();
        let len = file.metadata().unwrap().len();
        let mut r = BufReader::new(file);
        let manifest = find_manifest_offset(&mut r, len).unwrap();
        let entries = read_manifest(&mut r, manifest, len).unwrap();
        println!("manifest at {manifest}, {} entries", entries.len());
        for e in &entries {
            println!("{:>10} {:>10} {}", e.size, e.compressed_size, e.path);
        }
        if let (Ok(dir), Ok(names)) = (
            std::env::var("VRS_EXTRACT_DIR"),
            std::env::var("VRS_EXTRACT_NAMES"),
        ) {
            let names: Vec<&str> = names.split(',').collect();
            let n = extract(Path::new(&exe), Path::new(&dir), &names).unwrap();
            println!("extracted {n} of {} requested", names.len());
        }
    }

    /// Real Config Tool (never executed, only read):
    /// `VRS_CONFIG_TOOL_EXE=<exe> VRS_EXTRACT_DIR=<empty dir> cargo test real_exe -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore]
    fn real_exe() {
        let exe = std::env::var("VRS_CONFIG_TOOL_EXE").expect("VRS_CONFIG_TOOL_EXE");
        let out = std::env::var("VRS_EXTRACT_DIR").expect("VRS_EXTRACT_DIR");
        ensure_extracted(Path::new(&exe), Path::new(&out)).unwrap();
        for f in SDK_FILES {
            let len = fs::metadata(Path::new(&out).join(f)).unwrap().len();
            println!("{f}: {len} bytes");
            assert!(len > 0);
        }
    }
}
