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

mod data;
mod download;

pub use data::{DllPackage, DLL_PACKAGES};
#[cfg(test)]
pub(crate) use download::official_url;
pub use download::{
    authenticode_present, authenticode_present_bytes, cleanup_directx_extraction,
    download_dll_package, download_dll_package_progress, sha256_file,
};

#[cfg(test)]
mod tests;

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
pub fn package_by_id(id: &str) -> Option<&'static DllPackage> {
    DLL_PACKAGES.iter().find(|package| package.id == id)
}

fn push_with_requires(
    package: &'static DllPackage,
    ids: &mut BTreeSet<&'static str>,
    packages: &mut Vec<&'static DllPackage>,
) {
    if !ids.insert(package.id) {
        return;
    }
    // Prerequisites first: XNA's MSI checks for its .NET Framework
    // generation, and the .NET 4.8 installer needs a 4.0 CLR.
    for required in package.requires {
        if let Some(required) = package_by_id(required) {
            push_with_requires(required, ids, packages);
        }
    }
    packages.push(package);
}

pub fn packages_for_missing(missing: &[MissingDll]) -> Vec<&'static DllPackage> {
    let mut ids = BTreeSet::new();
    let mut packages = Vec::new();
    for item in missing {
        for package in DLL_PACKAGES
            .iter()
            .filter(|package| !package.explicit_only && package.dlls.contains(&item.dll.as_str()))
        {
            push_with_requires(package, &mut ids, &mut packages);
        }
    }
    packages
}

/// Specific guidance for well-known DLLs with no automatable
/// official package. Games for Windows LIVE and the VB6 runtime
/// were removed from Microsoft's download servers (verified
/// 2027-01-01: the historical download.microsoft.com URLs return
/// 404/400), so VaultPlay must not fetch them from mirrors; the
/// honest routes are the game's own bundled redistributable, an
/// updated re-release without the dependency, or a copy the user
/// already owns provisioned through host-dlls.
pub fn dll_guidance(dll: &str) -> Option<&'static str> {
    match fold(dll).as_str() {
        "xlive.dll" => Some(
            "xlive.dll is Games for Windows LIVE. Microsoft no longer hosts the GFWL redistributable, so VaultPlay cannot download it. Use the redistributable bundled with the game disc/installer if present, prefer a re-release that removed GFWL, or place a copy you already own in host-dlls/i386 (see README). Do not download xlive.dll from DLL sites.",
        ),
        "msvbvm60.dll" | "msvbvm50.dll" => Some(
            "This is the Microsoft Visual Basic 6.0 runtime. Microsoft no longer hosts the VB6 SP6 runtime pack (VB6.0-KB290887-X86.exe), so VaultPlay cannot download it. Use the runtime bundled with the game if present, or place a copy you already own in host-dlls/i386 (see README). Do not download it from DLL sites.",
        ),
        "clr.dll" | "mscoree.dll" | "mscorlib.dll" => Some(
            "This is .NET Framework. Proton prefixes already provide it through Wine Mono, which most games accept. Installing native Microsoft .NET is not automated: its installer detects Wine Mono's .NET registration and exits without installing (verified in a disposable profile), and forcing it needs Mono removal plus Windows-version changes that VaultPlay does not do to your profile. If a game truly needs native .NET, install it with protontricks/winetricks into the profile outside VaultPlay.",
        ),
        "microsoft.xna.framework.dll" => Some(
            "XNA games need the XNA version they were built against (3.1 or 4.0 Refresh); the assembly name alone does not say which. VaultPlay defaults to 4.0 Refresh; for a 3.1 game install it explicitly with: sandbox dlls --package xna-3.1 --name <profile> --install --yes",
        ),
        _ => None,
    }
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
    // .NET Framework / XNA install outside system32: the CLR lives
    // in Microsoft.NET/Framework(64)/vX.Y.Z and XNA assemblies in
    // the GAC (Microsoft.NET/assembly/GAC_32/<name>/<version>/).
    // Bounded recursive walk, no symlink following.
    for root in [
        windows.join("Microsoft.NET/Framework"),
        windows.join("Microsoft.NET/Framework64"),
        windows.join("Microsoft.NET/assembly"),
        windows.join("assembly"),
    ] {
        if dll_in_tree(&root, dll, 4) {
            return true;
        }
    }
    false
}

fn dll_in_tree(dir: &Path, dll: &str, depth: usize) -> bool {
    if dll_in_dir(dir, dll) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().take(4096).any(|entry| {
        entry
            .file_type()
            .map(|t| t.is_dir() && !t.is_symlink())
            .unwrap_or(false)
            && dll_in_tree(&entry.path(), dll, depth - 1)
    })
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
