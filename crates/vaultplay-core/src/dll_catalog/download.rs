//! Split from the former single file; see the parent module.

use super::{has_mz_magic, Command, DllPackage, Error, Path, PathBuf, Read, Result, Sha256, Stdio};

/// Remove the DirectX extraction tree from the profile work dir.
pub fn cleanup_directx_extraction(profile_dir: &Path) {
    let dir = profile_dir.join("work/directx-redist");
    if std::fs::symlink_metadata(&dir)
        .map(|m| m.is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false)
    {
        let _ = std::fs::remove_dir_all(dir);
    }
}

pub(crate) fn official_url(url: &str) -> bool {
    [
        "https://aka.ms/",
        "https://download.microsoft.com/",
        "https://download.visualstudio.microsoft.com/",
        "https://www.openal.org/",
    ]
    .iter()
    .any(|prefix| url.starts_with(prefix))
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Installer magic: PE executables start with MZ, MSI packages are
/// OLE compound files. Anything else is not an installer we run.
pub(super) fn installer_magic_ok(path: &Path, package: &DllPackage) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 8];
    if file.read_exact(&mut magic).is_err() {
        return false;
    }
    if package.file_name.ends_with(".msi") {
        magic == [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]
    } else {
        &magic[..2] == b"MZ"
    }
}

/// Structural Authenticode presence check: a PE certificate table
/// (data directory 4) holding a WIN_CERTIFICATE of type
/// PKCS_SIGNED_DATA with a PKCS#7 signedData OID, or an MSI with a
/// DigitalSignature stream containing the same OID.
///
/// This is defense in depth only. It does NOT validate the signer
/// chain, revocation, or the image hash: that needs an X.509/PKCS#7
/// verifier, which this crate deliberately does not grow. The
/// trust anchor stays the pinned SHA-256 of the exact artifact
/// from the official URL; this check only refuses an artifact that
/// is not even signed, which no catalog package is.
pub fn authenticode_present(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    authenticode_present_bytes(&bytes)
}

pub fn authenticode_present_bytes(bytes: &[u8]) -> bool {
    // PKCS#7 signedData OID 1.2.840.113549.1.7.2, DER encoded.
    const PKCS7_SIGNED_DATA_OID: &[u8] = &[
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02,
    ];
    let contains_oid = |haystack: &[u8]| {
        haystack
            .windows(PKCS7_SIGNED_DATA_OID.len())
            .any(|w| w == PKCS7_SIGNED_DATA_OID)
    };
    if bytes.starts_with(&[0xd0, 0xcf, 0x11, 0xe0]) {
        // MSI: the signature lives in the \x05DigitalSignature
        // stream; its directory entry name is UTF-16LE in the file.
        let name: Vec<u8> = "DigitalSignature"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        return bytes.windows(name.len()).any(|w| w == name.as_slice()) && contains_oid(bytes);
    }
    if !bytes.starts_with(b"MZ") || bytes.len() < 0x40 {
        return false;
    }
    let u16le = |off: usize| -> Option<u16> {
        bytes
            .get(off..off + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32le = |off: usize| -> Option<u32> {
        bytes
            .get(off..off + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let Some(pe) = u32le(0x3c).map(|v| v as usize) else {
        return false;
    };
    if bytes.get(pe..pe + 4) != Some(b"PE\0\0".as_slice()) {
        return false;
    }
    let opt = pe + 24;
    let Some(magic) = u16le(opt) else {
        return false;
    };
    // Data directories start after the standard+windows fields:
    // 96 bytes for PE32, 112 for PE32+. Certificate table is #4
    // and its address is a file offset, not an RVA.
    let dirs = opt + if magic == 0x20b { 112 } else { 96 };
    let (Some(addr), Some(size)) = (u32le(dirs + 32), u32le(dirs + 36)) else {
        return false;
    };
    let (addr, size) = (addr as usize, size as usize);
    if addr == 0 || size < 8 || addr.checked_add(size).is_none_or(|end| end > bytes.len()) {
        return false;
    }
    let cert = &bytes[addr..addr + size];
    let (Some(length), Some(revision), Some(cert_type)) =
        (u32le(addr), u16le(addr + 4), u16le(addr + 6))
    else {
        return false;
    };
    // WIN_CERTIFICATE: length covers header+blob, revision 0x0200,
    // type 0x0002 = WIN_CERT_TYPE_PKCS_SIGNED_DATA.
    length as usize >= 8
        && length as usize <= size
        && revision == 0x0200
        && cert_type == 0x0002
        && contains_oid(cert)
}

pub(super) fn cached_installer_valid(dest: &Path, package: &DllPackage) -> bool {
    // Zip packages cache the extracted installer, whose bytes are not
    // the pinned artifact; MZ + size is the check there, and the zip
    // hash was verified at download time.
    if package.archive_member.is_some() {
        return dest.is_file() && has_mz_magic(dest) && authenticode_present(dest);
    }
    dest.is_file()
        && installer_magic_ok(dest, package)
        && authenticode_present(dest)
        && sha256_file(dest)
            .map(|h| h == package.sha256)
            .unwrap_or(false)
}

/// Download an official redistributable into `<base>/redist/` if it is
/// not already cached. The caller must have user confirmation first.
pub fn download_dll_package(base: &Path, package: &DllPackage) -> Result<PathBuf> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    download_dll_package_progress(base, package, &cancel, &mut |_| {})
}

/// Progress/cancel variant: `progress(downloaded, total)` is called
/// as bytes land (total is the package size cap, since the exact
/// size is only known at the end; callers should show downloaded
/// bytes, not a percentage of the cap). Setting `cancel` kills
/// curl, removes the partial file and returns an error whose
/// message contains "cancelled".
pub fn download_dll_package_progress(
    base: &Path,
    package: &DllPackage,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<PathBuf> {
    if !official_url(package.url) {
        return Err(Error::msg(format!(
            "refusing non-official redistributable URL for {}",
            package.name
        )));
    }
    let dir = base.join("redist");
    if std::fs::symlink_metadata(&dir)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(Error::msg("redist cache directory is a symlink; refusing"));
    }
    std::fs::create_dir_all(&dir)?;
    if std::fs::symlink_metadata(&dir)
        .map(|m| m.file_type().is_symlink() || !m.is_dir())
        .unwrap_or(true)
    {
        return Err(Error::msg(
            "redist cache directory is not a real directory; refusing",
        ));
    }
    let dest = dir.join(package.file_name);
    if std::fs::symlink_metadata(&dest)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(Error::msg("cached redistributable is a symlink; refusing"));
    }
    if cached_installer_valid(&dest, package) {
        progress(std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0));
        return Ok(dest);
    }
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(Error::msg(format!(
            "download of {} cancelled",
            package.name
        )));
    }
    if dest.exists() {
        // Corrupt or outdated cache entry: never run it.
        let _ = std::fs::remove_file(&dest);
    }
    let tmp = dir.join(format!(".{}-{}.tmp", package.file_name, std::process::id()));
    if std::fs::symlink_metadata(&tmp).is_ok() {
        let _ = std::fs::remove_file(&tmp);
    }
    let mut child = Command::new("curl")
        .args([
            "-fL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "900",
            "--max-filesize",
            &package.max_bytes.to_string(),
            "-o",
        ])
        .arg(&tmp)
        .arg(package.url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Error::msg(format!("cannot run curl for {}: {e}", package.name)))?;
    let status = loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::msg(format!(
                "download of {} cancelled",
                package.name
            )));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                progress(std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0));
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = std::fs::remove_file(&tmp);
                return Err(Error::msg(format!(
                    "download of {} failed: {e}",
                    package.name
                )));
            }
        }
    };
    progress(std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0));
    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::msg(format!(
            "download of {} failed: curl exited with {status}",
            package.name
        )));
    }
    let size = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    let hash_ok = sha256_file(&tmp)
        .map(|h| h == package.sha256)
        .unwrap_or(false);
    if size == 0 || size > package.max_bytes || !hash_ok {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::msg(format!(
            "downloaded {} failed SHA-256 verification; refusing",
            package.name
        )));
    }
    if let Some(member) = package.archive_member {
        // Official zip (OpenAL): extract exactly the named member to
        // stdout so archive paths never touch the filesystem.
        let extracted = Command::new("unzip")
            .args(["-p"])
            .arg(&tmp)
            .arg(member)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| Error::msg(format!("cannot run unzip for {}: {e}", package.name)))?;
        let _ = std::fs::remove_file(&tmp);
        if !extracted.status.success()
            || extracted.stdout.len() < 2
            || &extracted.stdout[..2] != b"MZ"
            || !authenticode_present_bytes(&extracted.stdout)
            || extracted.stdout.len() as u64 > package.max_bytes
        {
            return Err(Error::msg(format!(
                "extracted {} installer is not a valid Windows executable",
                package.name
            )));
        }
        std::fs::write(&tmp, &extracted.stdout)?;
    } else if !installer_magic_ok(&tmp, package) || !authenticode_present(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::msg(format!(
            "downloaded {} is not a signed Windows installer; refusing",
            package.name
        )));
    }
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
}
