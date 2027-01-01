//! Native DLL catalog automation without a hosted catalog yet.
//!
//! Detection scans Wine/Proton logs for missing DLL names. Provisioning
//! downloads the official Microsoft redistributable installer for the
//! matched package into VaultPlay's cache; the UI asks the user before
//! downloading and before running it inside the game's isolated
//! profile. No DLL is copied from an unofficial mirror.

use crate::sha256::Sha256;
use crate::{fold, has_mz_magic, Error, Result};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DllPackage {
    pub id: &'static str,
    pub name: &'static str,
    pub dlls: &'static [&'static str],
    pub url: &'static str,
    pub file_name: &'static str,
    /// Silent arguments for the official installer inside Proton.
    pub install_args: &'static [&'static str],
    /// Optional second command (argv) for self-extracting packages
    /// such as DirectX June 2010, whose first run only extracts
    /// DXSETUP.exe into the isolated profile.
    pub second_command: Option<&'static [&'static str]>,
    pub max_bytes: u64,
    /// "x86", "x64" or "any" (package installs both architectures).
    pub arch: &'static str,
    /// Pinned SHA-256 of the downloaded artifact at `url`. For the
    /// OpenAL zip this pins the zip; the extracted installer is then
    /// validated as MZ before it can run.
    pub sha256: &'static str,
    /// Member to extract when the official artifact is a zip.
    pub archive_member: Option<&'static str>,
}

pub const DLL_PACKAGES: &[DllPackage] = &[
    DllPackage {
        id: "vcpp-2015-2022-x64",
        name: "Microsoft Visual C++ 2015-2022 Redistributable (x64)",
        dlls: &[
            "vcruntime140.dll",
            "vcruntime140_1.dll",
            "msvcp140.dll",
            "msvcp140_1.dll",
            "msvcp140_2.dll",
            "concrt140.dll",
            "vcomp140.dll", "mfc140.dll", "mfc140u.dll", "mfcm140.dll", "mfcm140u.dll", "msvcp140_atomic_wait.dll", "msvcp140_codecvt_ids.dll", "vccorlib140.dll",
        ],
        url: "https://download.visualstudio.microsoft.com/download/pr/73aabf2e-9532-4f68-99f7-3247081a619c/CC0FF0EB1DC3F5188AE6300FAEF32BF5BEEBA4BDD6E8E445A9184072096B713B/VC_redist.x64.exe",
        file_name: "vc_redist.x64.exe",
        install_args: &["/install", "/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x64",
        sha256: "cc0ff0eb1dc3f5188ae6300faef32bf5beeba4bdd6e8e445a9184072096b713b",
        archive_member: None,
    },
    DllPackage {
        id: "vcpp-2015-2022-x86",
        name: "Microsoft Visual C++ 2015-2022 Redistributable (x86)",
        dlls: &[
            "vcruntime140.dll", "msvcp140.dll", "msvcp140_1.dll", "msvcp140_2.dll",
            "concrt140.dll", "vcomp140.dll", "mfc140.dll", "mfc140u.dll",
            "mfcm140.dll", "mfcm140u.dll", "msvcp140_atomic_wait.dll",
            "msvcp140_codecvt_ids.dll", "vccorlib140.dll",
        ],
        url: "https://download.visualstudio.microsoft.com/download/pr/73aabf2e-9532-4f68-99f7-3247081a619c/0C09F2611660441084CE0DF425C51C11E147E6447963C3690F97E0B25C55ED64/VC_redist.x86.exe",
        file_name: "vc_redist.x86.exe",
        install_args: &["/install", "/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x86",
        sha256: "0c09f2611660441084ce0df425c51c11e147e6447963c3690f97e0b25c55ed64",
        archive_member: None,
    },
    DllPackage {
        id: "vcpp-2013-x64",
        name: "Microsoft Visual C++ 2013 Redistributable (x64)",
        dlls: &["msvcr120.dll", "msvcp120.dll", "vcomp120.dll", "mfc120.dll", "mfc120u.dll", "mfcm120.dll", "mfcm120u.dll", "atl120.dll"],
        url: "https://aka.ms/highdpimfc2013x64enu",
        file_name: "vcredist-2013-x64.exe",
        install_args: &["/install", "/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x64",
        sha256: "a4bba7701e355ae29c403431f871a537897c363e215cafe706615e270984f17c",
        archive_member: None,
    },
    DllPackage {
        id: "vcpp-2013-x86",
        name: "Microsoft Visual C++ 2013 Redistributable (x86)",
        dlls: &["msvcr120.dll", "msvcp120.dll", "vcomp120.dll", "mfc120.dll", "mfc120u.dll", "mfcm120.dll", "mfcm120u.dll", "atl120.dll"],
        url: "https://aka.ms/highdpimfc2013x86enu",
        file_name: "vcredist-2013-x86.exe",
        install_args: &["/install", "/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x86",
        sha256: "53b605d1100ab0a88b867447bbf9274b5938125024ba01f5105a9e178a3dcdbd",
        archive_member: None,
    },
    DllPackage {
        id: "vcpp-2010-x64",
        name: "Microsoft Visual C++ 2010 Redistributable (x64)",
        dlls: &["msvcr100.dll", "msvcp100.dll", "vcomp100.dll", "mfc100.dll", "mfc100u.dll", "mfcm100.dll", "mfcm100u.dll", "atl100.dll"],
        url: "https://download.microsoft.com/download/1/6/5/165255E7-1014-4D0A-B094-B6A430A6BFFC/vcredist_x64.exe",
        file_name: "vcredist-2010-x64.exe",
        install_args: &["/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x64",
        sha256: "f3b7a76d84d23f91957aa18456a14b4e90609e4ce8194c5653384ed38dada6f3",
        archive_member: None,
    },
    DllPackage {
        id: "vcpp-2010-x86",
        name: "Microsoft Visual C++ 2010 Redistributable (x86)",
        dlls: &["msvcr100.dll", "msvcp100.dll", "vcomp100.dll", "mfc100.dll", "mfc100u.dll", "mfcm100.dll", "mfcm100u.dll", "atl100.dll"],
        url: "https://download.microsoft.com/download/1/6/5/165255E7-1014-4D0A-B094-B6A430A6BFFC/vcredist_x86.exe",
        file_name: "vcredist-2010-x86.exe",
        install_args: &["/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x86",
        sha256: "99dce3c841cc6028560830f7866c9ce2928c98cf3256892ef8e6cf755147b0d8",
        archive_member: None,
    },
    DllPackage {
        id: "vcpp-2012-x64",
        name: "Microsoft Visual C++ 2012 Redistributable (x64)",
        dlls: &["msvcr110.dll", "msvcp110.dll", "vcomp110.dll", "mfc110.dll", "mfc110u.dll", "mfcm110.dll", "mfcm110u.dll", "atl110.dll"],
        url: "https://download.microsoft.com/download/1/6/B/16B06F60-3B20-4FF2-B699-5E9B7962F9AE/VSU_4/vcredist_x64.exe",
        file_name: "vcredist-2012-x64.exe",
        install_args: &["/install", "/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x64",
        sha256: "681be3e5ba9fd3da02c09d7e565adfa078640ed66a0d58583efad2c1e3cc4064",
        archive_member: None,
    },
    DllPackage {
        id: "vcpp-2012-x86",
        name: "Microsoft Visual C++ 2012 Redistributable (x86)",
        dlls: &["msvcr110.dll", "msvcp110.dll", "vcomp110.dll", "mfc110.dll", "mfc110u.dll", "mfcm110.dll", "mfcm110u.dll", "atl110.dll"],
        url: "https://download.microsoft.com/download/1/6/B/16B06F60-3B20-4FF2-B699-5E9B7962F9AE/VSU_4/vcredist_x86.exe",
        file_name: "vcredist-2012-x86.exe",
        install_args: &["/install", "/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x86",
        sha256: "b924ad8062eaf4e70437c8be50fa612162795ff0839479546ce907ffa8d6e386",
        archive_member: None,
    },
    DllPackage {
        id: "vcpp-2008-x64",
        name: "Microsoft Visual C++ 2008 Redistributable (x64)",
        dlls: &["msvcr90.dll", "msvcp90.dll", "vcomp90.dll", "mfc90.dll", "mfc90u.dll", "mfcm90.dll", "mfcm90u.dll", "atl90.dll"],
        url: "https://download.microsoft.com/download/5/D/8/5D8C65CB-C849-4025-8E95-C3966CAFD8AE/vcredist_x64.exe",
        file_name: "vcredist-2008-x64.exe",
        install_args: &["/q"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x64",
        sha256: "c5e273a4a16ab4d5471e91c7477719a2f45ddadb76c7f98a38fa5074a6838654",
        archive_member: None,
    },
    DllPackage {
        id: "vcpp-2008-x86",
        name: "Microsoft Visual C++ 2008 Redistributable (x86)",
        dlls: &["msvcr90.dll", "msvcp90.dll", "vcomp90.dll", "mfc90.dll", "mfc90u.dll", "mfcm90.dll", "mfcm90u.dll", "atl90.dll"],
        url: "https://download.microsoft.com/download/5/D/8/5D8C65CB-C849-4025-8E95-C3966CAFD8AE/vcredist_x86.exe",
        file_name: "vcredist-2008-x86.exe",
        install_args: &["/q"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x86",
        sha256: "8742bcbf24ef328a72d2a27b693cc7071e38d3bb4b9b44dec42aa3d2c8d61d92",
        archive_member: None,
    },
    DllPackage {
        id: "vcpp-2005-x64",
        name: "Microsoft Visual C++ 2005 Redistributable (x64)",
        dlls: &["msvcr80.dll", "msvcp80.dll", "vcomp.dll", "mfc80.dll", "mfc80u.dll", "mfcm80.dll", "mfcm80u.dll", "atl80.dll"],
        url: "https://download.microsoft.com/download/8/B/4/8B42259F-5D70-43F4-AC2E-4B208FD8D66A/vcredist_x64.EXE",
        file_name: "vcredist-2005-x64.exe",
        install_args: &["/q"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x64",
        sha256: "4487570bd86e2e1aac29db2a1d0a91eb63361fcaac570808eb327cd4e0e2240d",
        archive_member: None,
    },
    DllPackage {
        id: "vcpp-2005-x86",
        name: "Microsoft Visual C++ 2005 Redistributable (x86)",
        dlls: &["msvcr80.dll", "msvcp80.dll", "vcomp.dll", "mfc80.dll", "mfc80u.dll", "mfcm80.dll", "mfcm80u.dll", "atl80.dll"],
        url: "https://download.microsoft.com/download/8/B/4/8B42259F-5D70-43F4-AC2E-4B208FD8D66A/vcredist_x86.EXE",
        file_name: "vcredist-2005-x86.exe",
        install_args: &["/q"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
        arch: "x86",
        sha256: "8648c5fc29c44b9112fe52f9a33f80e7fc42d10f3b5b42b2121542a13e44adfd",
        archive_member: None,
    },
    DllPackage {
        id: "openal-1.1",
        name: "OpenAL 1.1 Windows Installer",
        dlls: &["openal32.dll", "wrap_oal.dll"],
        url: "https://www.openal.org/downloads/oalinst.zip",
        file_name: "oalinst.exe",
        install_args: &["/S"],
        second_command: None,
        max_bytes: 8 * 1024 * 1024,
        arch: "any",
        sha256: "d165bcb7628fd950d14847585468cc11943b2a1da92a59a839d397c68f9d4b06",
        archive_member: Some("oalinst.exe"),
    },
    DllPackage {
        id: "directx-jun2010",
        name: "Microsoft DirectX End-User Runtimes (June 2010)",
        dlls: &[
            "d3dx9_24.dll",
            "d3dx9_25.dll",
            "d3dx9_26.dll",
            "d3dx9_27.dll",
            "d3dx9_28.dll",
            "d3dx9_29.dll",
            "d3dx9_30.dll",
            "d3dx9_31.dll",
            "d3dx9_32.dll",
            "d3dx9_33.dll",
            "d3dx9_34.dll",
            "d3dx9_35.dll",
            "d3dx9_36.dll",
            "d3dx9_37.dll",
            "d3dx9_38.dll",
            "d3dx9_39.dll",
            "d3dx9_40.dll",
            "d3dx9_41.dll",
            "d3dx9_42.dll",
            "d3dx9_43.dll",
            "d3dx10_33.dll",
            "d3dx10_34.dll",
            "d3dx10_35.dll",
            "d3dx10_36.dll",
            "d3dx10_37.dll",
            "d3dx10_38.dll",
            "d3dx10_39.dll",
            "d3dx10_40.dll",
            "d3dx10_41.dll",
            "d3dx10_42.dll",
            "d3dx10_43.dll",
            "d3dx11_42.dll",
            "d3dx11_43.dll",
            "d3dcompiler_33.dll",
            "d3dcompiler_34.dll",
            "d3dcompiler_35.dll",
            "d3dcompiler_36.dll",
            "d3dcompiler_37.dll",
            "d3dcompiler_38.dll",
            "d3dcompiler_39.dll",
            "d3dcompiler_40.dll",
            "d3dcompiler_41.dll",
            "d3dcompiler_42.dll",
            "d3dcompiler_43.dll",
            "xinput1_1.dll",
            "xinput1_2.dll",
            "xinput1_3.dll",
            "xinput9_1_0.dll",
            "xaudio2_0.dll",
            "xaudio2_1.dll",
            "xaudio2_2.dll",
            "xaudio2_3.dll",
            "xaudio2_4.dll",
            "xaudio2_5.dll",
            "xaudio2_6.dll",
            "xaudio2_7.dll",
            "x3daudio1_0.dll",
            "x3daudio1_1.dll",
            "x3daudio1_2.dll",
            "x3daudio1_3.dll",
            "x3daudio1_4.dll",
            "x3daudio1_5.dll",
            "x3daudio1_6.dll",
            "x3daudio1_7.dll",
            "xapofx1_1.dll",
            "xapofx1_2.dll",
            "xapofx1_3.dll",
            "xapofx1_4.dll",
            "xapofx1_5.dll",
            "xactengine1_0.dll",
            "xactengine2_0.dll",
            "xactengine3_0.dll",
            "xactengine4_0.dll",
            "xactengine5_0.dll",
            "xactengine6_0.dll",
            "xactengine7_0.dll",
            "xactengine3_0.dll",
            "xactengine3_1.dll",
            "xactengine3_2.dll",
            "xactengine3_3.dll",
            "xactengine3_4.dll",
            "xactengine3_5.dll",
            "xactengine3_6.dll",
            "xactengine3_7.dll",
        ],
        url: "https://download.microsoft.com/download/8/4/A/84A35BF1-DAFE-4AE8-82AF-AD2AE20B6B14/directx_Jun2010_redist.exe",
        file_name: "directx_Jun2010_redist.exe",
        install_args: &["/Q", "/C", "/T:Z:\\work\\directx-redist"],
        second_command: Some(&["/work/directx-redist/DXSETUP.exe", "/silent"]),
        max_bytes: 128 * 1024 * 1024,
        arch: "any",
        sha256: "053f76dcbb28802e23341b6a787e3b0791c0fa5c8d4d011b1044172dbf89c73b",
        archive_member: None,
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingDll {
    pub dll: String,
    pub package: Option<&'static DllPackage>,
}

/// Extract DLL names from common Wine/Windows loader messages. Only
/// names in missing/import contexts are returned, not every DLL a log
/// happens to mention.
pub fn detect_missing_dlls(log: &str) -> Vec<MissingDll> {
    let mut found = BTreeSet::new();
    for line in log.lines() {
        let folded = fold(line);
        let relevant = folded.contains("cannot import")
            || folded.contains("failed to load")
            || folded.contains("module not found")
            || folded.contains("dll not found")
            || folded.contains("missing dll")
            || folded.contains("err:module:import_dll")
            || folded.contains("cannot find")
            || folded.contains("could not load");
        if !relevant {
            continue;
        }
        for token in
            folded.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
        {
            if token.ends_with(".dll") && token.len() > 4 {
                // Loader messages name the missing DLL first and the
                // dependent module afterwards; taking every token
                // would prompt for the dependent's package too.
                found.insert(token.to_string());
                break;
            }
        }
    }
    found
        .into_iter()
        .map(|dll| MissingDll {
            package: package_for_dll(&dll),
            dll,
        })
        .collect()
}

pub fn package_for_dll(dll: &str) -> Option<&'static DllPackage> {
    let dll = fold(dll);
    DLL_PACKAGES
        .iter()
        .find(|package| package.dlls.iter().any(|known| *known == dll))
}

/// Packages needed for a log, de-duplicated. When the same DLL exists
/// in x86/x64 packages, both are returned because the log alone does
/// not prove the game architecture; installing both official packages
/// in the isolated prefix is harmless.
pub fn packages_for_missing(missing: &[MissingDll]) -> Vec<&'static DllPackage> {
    let mut ids = BTreeSet::new();
    let mut packages = Vec::new();
    for item in missing {
        for package in DLL_PACKAGES
            .iter()
            .filter(|package| package.dlls.contains(&item.dll.as_str()))
        {
            if ids.insert(package.id) {
                packages.push(package);
            }
        }
    }
    packages
}

/// Architecture-aware variant: a known PE machine type selects only
/// the matching x86/x64 package (plus architecture-neutral ones).
pub fn packages_for_missing_arch(
    missing: &[MissingDll],
    arch: Option<&str>,
) -> Vec<&'static DllPackage> {
    packages_for_missing(missing)
        .into_iter()
        .filter(|package| match arch {
            Some(want) => package.arch == "any" || package.arch == want,
            None => true,
        })
        .collect()
}

pub fn unknown_missing_dlls(missing: &[MissingDll]) -> Vec<String> {
    missing
        .iter()
        .filter(|item| item.package.is_none())
        .map(|item| item.dll.clone())
        .collect()
}

/// Redistributable exit codes that mean success: 0 installed, 3010
/// installed but wants a reboot (the isolated prefix needs none),
/// 1638 a newer version is already installed.
pub fn redist_exit_is_success(code: Option<i32>) -> bool {
    matches!(code, Some(0) | Some(3010) | Some(1638))
}

fn dll_in_dir(dir: &Path, dll: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(dll)
            && entry
                .file_type()
                .map(|t| t.is_file() || t.is_symlink())
                .unwrap_or(false)
    })
}

/// True when `dll` is present in the profile prefix system dirs or
/// side-by-side store (VC++ 2005/2008 install into WinSxS, not
/// system32), or beside the game executable when `game_dir` is given.
pub fn dll_present(profile_dir: &Path, game_dir: Option<&Path>, dll: &str) -> bool {
    if let Some(dir) = game_dir {
        if dll_in_dir(dir, dll) {
            return true;
        }
    }
    let windows = profile_dir.join("home/proton-compat/pfx/drive_c/windows");
    for sub in ["system32", "syswow64"] {
        if dll_in_dir(&windows.join(sub), dll) {
            return true;
        }
    }
    // Bounded WinSxS walk: assembly dirs are one level deep.
    let winsxs = windows.join("winsxs");
    if let Ok(entries) = std::fs::read_dir(&winsxs) {
        for entry in entries.flatten().take(4096) {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                && dll_in_dir(&entry.path(), dll)
            {
                return true;
            }
        }
    }
    false
}

/// Requested DLLs still absent from the prefix after an install.
/// Empty means the package actually delivered what was asked for.
pub fn verify_package_dlls(
    profile_dir: &Path,
    package: &DllPackage,
    requested: &[String],
) -> Vec<String> {
    let wanted: Vec<&String> = requested
        .iter()
        .filter(|dll| package.dlls.contains(&dll.as_str()))
        .collect();
    let check: Vec<String> = if wanted.is_empty() {
        package
            .dlls
            .first()
            .map(|d| d.to_string())
            .into_iter()
            .collect()
    } else {
        wanted.into_iter().cloned().collect()
    };
    check
        .into_iter()
        .filter(|dll| !dll_present(profile_dir, None, dll))
        .collect()
}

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

fn official_url(url: &str) -> bool {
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

fn cached_installer_valid(dest: &Path, package: &DllPackage) -> bool {
    // Zip packages cache the extracted installer, whose bytes are not
    // the pinned artifact; MZ + size is the check there, and the zip
    // hash was verified at download time.
    if package.archive_member.is_some() {
        return dest.is_file() && has_mz_magic(dest);
    }
    dest.is_file()
        && has_mz_magic(dest)
        && sha256_file(dest)
            .map(|h| h == package.sha256)
            .unwrap_or(false)
}

/// Download an official redistributable into `<base>/redist/` if it is
/// not already cached. The caller must have user confirmation first.
pub fn download_dll_package(base: &Path, package: &DllPackage) -> Result<PathBuf> {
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
        return Ok(dest);
    }
    if dest.exists() {
        // Corrupt or outdated cache entry: never run it.
        let _ = std::fs::remove_file(&dest);
    }
    let tmp = dir.join(format!(".{}-{}.tmp", package.file_name, std::process::id()));
    if std::fs::symlink_metadata(&tmp).is_ok() {
        let _ = std::fs::remove_file(&tmp);
    }
    let status = Command::new("curl")
        .args([
            "-fL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "300",
            "--max-filesize",
            &package.max_bytes.to_string(),
            "-o",
        ])
        .arg(&tmp)
        .arg(package.url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .status()
        .map_err(|e| Error::msg(format!("cannot run curl for {}: {e}", package.name)))?;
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
            || extracted.stdout.len() as u64 > package.max_bytes
        {
            return Err(Error::msg(format!(
                "extracted {} installer is not a valid Windows executable",
                package.name
            )));
        }
        std::fs::write(&tmp, &extracted.stdout)?;
    } else if !has_mz_magic(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::msg(format!(
            "downloaded {} is not a valid Windows installer",
            package.name
        )));
    }
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_only_missing_dll_contexts() {
        let log = "\
0024:err:module:import_dll Library MSVCR120.dll (which is needed by L\"game.exe\") not found
wine: loaded d3d11.dll
Failed to load module: d3dx9_43.dll
some unrelated vcruntime140.dll mention
";
        let missing = detect_missing_dlls(log);
        let names: Vec<&str> = missing.iter().map(|item| item.dll.as_str()).collect();
        assert_eq!(names, vec!["d3dx9_43.dll", "msvcr120.dll"]);
        let packages = packages_for_missing(&missing);
        let ids: Vec<&str> = packages.iter().map(|package| package.id).collect();
        assert!(ids.contains(&"vcpp-2013-x64"));
        assert!(ids.contains(&"vcpp-2013-x86"));
        assert!(ids.contains(&"directx-jun2010"));
    }

    #[test]
    fn catalog_covers_legacy_runtimes_and_pins_hashes() {
        for dll in [
            "msvcr80.dll",
            "msvcr90.dll",
            "msvcr110.dll",
            "d3dx9_36.dll",
            "d3dcompiler_42.dll",
            "xinput1_2.dll",
            "x3daudio1_7.dll",
            "mfc140u.dll",
            "mfc120u.dll",
            "openal32.dll",
        ] {
            assert!(package_for_dll(dll).is_some(), "{dll}");
        }
        for package in DLL_PACKAGES {
            assert_eq!(package.sha256.len(), 64, "{}", package.id);
            assert!(package.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(matches!(package.arch, "x86" | "x64" | "any"));
        }
    }

    #[test]
    fn arch_filter_and_unknown_and_exit_codes() {
        let missing = detect_missing_dlls(
            "err:module:import_dll Library MSVCR120.dll (which is needed by L\"game.exe\") not found\nFailed to load module: mystery.dll",
        );
        let x86 = packages_for_missing_arch(&missing, Some("x86"));
        assert_eq!(x86.len(), 1);
        assert_eq!(x86[0].id, "vcpp-2013-x86");
        assert_eq!(unknown_missing_dlls(&missing), vec!["mystery.dll"]);
        assert!(redist_exit_is_success(Some(0)));
        assert!(redist_exit_is_success(Some(3010)));
        assert!(redist_exit_is_success(Some(1638)));
        assert!(!redist_exit_is_success(Some(1603)));
        assert!(!redist_exit_is_success(None));
    }

    #[test]
    fn verify_package_dlls_checks_prefix_and_winsxs() {
        let base = std::env::temp_dir().join(format!("vaultplay-dll-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let syswow = base.join("home/proton-compat/pfx/drive_c/windows/syswow64");
        let winsxs = base.join("home/proton-compat/pfx/drive_c/windows/winsxs/x86_microsoft.vc80.crt_1fc8b3b9a1e18e3b_8.0.50727.762_none_deadbeef");
        std::fs::create_dir_all(&syswow).unwrap();
        std::fs::create_dir_all(&winsxs).unwrap();
        std::fs::write(syswow.join("MSVCR120.dll"), b"MZ").unwrap();
        std::fs::write(winsxs.join("msvcr80.dll"), b"MZ").unwrap();
        let vc2013 = DLL_PACKAGES
            .iter()
            .find(|p| p.id == "vcpp-2013-x86")
            .unwrap();
        assert!(verify_package_dlls(&base, vc2013, &["msvcr120.dll".into()]).is_empty());
        assert_eq!(
            verify_package_dlls(&base, vc2013, &["msvcp120.dll".into()]),
            vec!["msvcp120.dll"]
        );
        assert!(dll_present(&base, None, "msvcr80.dll"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pe_imports_parse_arch_and_dlls() {
        // Minimal PE32: one section at RVA 0x1000 -> raw 0x200,
        // import descriptor + two names inside it.
        let mut data = vec![0u8; 0x600];
        data[0..2].copy_from_slice(b"MZ");
        data[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        data[0x80..0x84].copy_from_slice(b"PE\0\0");
        let coff = 0x84;
        data[coff..coff + 2].copy_from_slice(&0x14cu16.to_le_bytes());
        data[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
        data[coff + 16..coff + 18].copy_from_slice(&224u16.to_le_bytes());
        let opt = coff + 20;
        data[opt..opt + 2].copy_from_slice(&0x10bu16.to_le_bytes());
        let dir = opt + 96;
        data[dir + 8..dir + 12].copy_from_slice(&0x1000u32.to_le_bytes());
        let sec = opt + 224;
        data[sec + 8..sec + 12].copy_from_slice(&0x400u32.to_le_bytes());
        data[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        data[sec + 16..sec + 20].copy_from_slice(&0x400u32.to_le_bytes());
        data[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());
        // descriptor 0: name RVA 0x1040, thunk 0x1080
        data[0x200 + 12..0x200 + 16].copy_from_slice(&0x1040u32.to_le_bytes());
        data[0x200 + 16..0x200 + 20].copy_from_slice(&0x1080u32.to_le_bytes());
        data[0x240..0x240 + 13].copy_from_slice(b"MSVCR120.dll\0");
        // descriptor 1 at +20: name RVA 0x1060
        data[0x214 + 12..0x214 + 16].copy_from_slice(&0x1060u32.to_le_bytes());
        data[0x214 + 16..0x214 + 20].copy_from_slice(&0x1080u32.to_le_bytes());
        data[0x260..0x260 + 13].copy_from_slice(b"KERNEL32.dll\0");
        let imports = crate::pe_imports(&data).expect("parse");
        assert_eq!(imports.arch, Some("x86"));
        assert_eq!(imports.dlls, vec!["kernel32.dll", "msvcr120.dll"]);
    }

    #[test]
    fn catalog_urls_are_official_and_directx_is_two_step() {
        for package in DLL_PACKAGES {
            assert!(official_url(package.url), "{}", package.id);
            assert!(package.max_bytes > 0);
        }
        let directx = DLL_PACKAGES
            .iter()
            .find(|package| package.id == "directx-jun2010")
            .unwrap();
        assert_eq!(
            directx.second_command,
            Some(&["/work/directx-redist/DXSETUP.exe", "/silent"][..])
        );
    }
}
