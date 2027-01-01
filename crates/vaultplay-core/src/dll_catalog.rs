//! Native DLL catalog automation without a hosted catalog yet.
//!
//! Detection scans Wine/Proton logs for missing DLL names. Provisioning
//! downloads the official Microsoft redistributable installer for the
//! matched package into VaultPlay's cache; the UI asks the user before
//! downloading and before running it inside the game's isolated
//! profile. No DLL is copied from an unofficial mirror.

use crate::{fold, has_mz_magic, Error, Result};
use std::collections::BTreeSet;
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
            "vcomp140.dll",
        ],
        url: "https://aka.ms/vs/17/release/vc_redist.x64.exe",
        file_name: "vc_redist.x64.exe",
        install_args: &["/install", "/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
    },
    DllPackage {
        id: "vcpp-2015-2022-x86",
        name: "Microsoft Visual C++ 2015-2022 Redistributable (x86)",
        dlls: &[
            "vcruntime140.dll",
            "msvcp140.dll",
            "concrt140.dll",
            "vcomp140.dll",
        ],
        url: "https://aka.ms/vs/17/release/vc_redist.x86.exe",
        file_name: "vc_redist.x86.exe",
        install_args: &["/install", "/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
    },
    DllPackage {
        id: "vcpp-2013-x64",
        name: "Microsoft Visual C++ 2013 Redistributable (x64)",
        dlls: &["msvcr120.dll", "msvcp120.dll", "vcomp120.dll"],
        url: "https://aka.ms/highdpimfc2013x64enu",
        file_name: "vcredist-2013-x64.exe",
        install_args: &["/install", "/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
    },
    DllPackage {
        id: "vcpp-2013-x86",
        name: "Microsoft Visual C++ 2013 Redistributable (x86)",
        dlls: &["msvcr120.dll", "msvcp120.dll", "vcomp120.dll"],
        url: "https://aka.ms/highdpimfc2013x86enu",
        file_name: "vcredist-2013-x86.exe",
        install_args: &["/install", "/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
    },
    DllPackage {
        id: "vcpp-2010-x64",
        name: "Microsoft Visual C++ 2010 Redistributable (x64)",
        dlls: &["msvcr100.dll", "msvcp100.dll", "vcomp100.dll"],
        url: "https://download.microsoft.com/download/1/6/5/165255E7-1014-4D0A-B094-B6A430A6BFFC/vcredist_x64.exe",
        file_name: "vcredist-2010-x64.exe",
        install_args: &["/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
    },
    DllPackage {
        id: "vcpp-2010-x86",
        name: "Microsoft Visual C++ 2010 Redistributable (x86)",
        dlls: &["msvcr100.dll", "msvcp100.dll", "vcomp100.dll"],
        url: "https://download.microsoft.com/download/1/6/5/165255E7-1014-4D0A-B094-B6A430A6BFFC/vcredist_x86.exe",
        file_name: "vcredist-2010-x86.exe",
        install_args: &["/quiet", "/norestart"],
        second_command: None,
        max_bytes: 64 * 1024 * 1024,
    },
    DllPackage {
        id: "directx-jun2010",
        name: "Microsoft DirectX End-User Runtimes (June 2010)",
        dlls: &[
            "d3dx9_43.dll",
            "d3dx10_43.dll",
            "d3dx11_43.dll",
            "xinput1_3.dll",
            "xaudio2_7.dll",
            "d3dcompiler_43.dll",
        ],
        url: "https://download.microsoft.com/download/8/4/A/84A35BF1-DAFE-4AE8-82AF-AD2AE20B6B14/directx_Jun2010_redist.exe",
        file_name: "directx_Jun2010_redist.exe",
        install_args: &["/Q", "/C", "/T:Z:\\work\\directx-redist"],
        second_command: Some(&["/work/directx-redist/DXSETUP.exe", "/silent"]),
        max_bytes: 128 * 1024 * 1024,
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
                found.insert(token.to_string());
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

fn official_url(url: &str) -> bool {
    url.starts_with("https://aka.ms/") || url.starts_with("https://download.microsoft.com/")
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
    if dest.is_file() && has_mz_magic(&dest) {
        return Ok(dest);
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
    if size == 0 || size > package.max_bytes || !has_mz_magic(&tmp) {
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
