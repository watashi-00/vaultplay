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
    // DXSETUP spawns infinst.exe by bare name and aborts (-9)
    // from any other working directory.
    assert_eq!(directx.second_command_cwd, Some("/work/directx-redist"));
}

#[test]
fn xna_packages_and_dotnet_guidance() {
    for id in ["xna-4.0-refresh", "xna-3.1"] {
        assert!(package_by_id(id).is_some(), "{id}");
    }
    // XNA 4.0 Refresh is the auto-selected default; 3.1 shares
    // assembly names and is explicit-only (CLI --package).
    let missing = detect_missing_dlls("Failed to load module: Microsoft.Xna.Framework.dll");
    let ids: Vec<&str> = packages_for_missing(&missing)
        .iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(ids, vec!["xna-4.0-refresh"]);
    // Native .NET is not a catalog package: the installer
    // detects Wine Mono's registration and installs nothing.
    assert!(package_for_dll("clr.dll").is_none());
    assert!(dll_guidance("clr.dll").unwrap().contains("Wine Mono"));
    // Every prerequisite id resolves.
    for package in DLL_PACKAGES {
        for required in package.requires {
            assert!(package_by_id(required).is_some(), "{required}");
        }
    }
}

#[test]
fn gfwl_and_vb6_have_specific_guidance_not_packages() {
    assert!(package_for_dll("xlive.dll").is_none());
    assert!(dll_guidance("xlive.dll")
        .unwrap()
        .contains("Games for Windows LIVE"));
    assert!(package_for_dll("msvbvm60.dll").is_none());
    assert!(dll_guidance("msvbvm60.dll")
        .unwrap()
        .contains("Visual Basic 6.0"));
    assert!(dll_guidance("mystery.dll").is_none());
}

#[test]
fn dll_present_searches_framework_and_gac() {
    let base = std::env::temp_dir().join(format!("vaultplay-gac-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let clr =
        base.join("home/proton-compat/pfx/drive_c/windows/Microsoft.NET/Framework64/v4.0.30319");
    let gac = base.join(
        "home/proton-compat/pfx/drive_c/windows/Microsoft.NET/assembly/GAC_32/Microsoft.Xna.Framework/v4.0_4.0.0.0__8428e33f31b8b35c",
    );
    std::fs::create_dir_all(&clr).unwrap();
    std::fs::create_dir_all(&gac).unwrap();
    std::fs::write(clr.join("clr.dll"), b"MZ").unwrap();
    std::fs::write(gac.join("Microsoft.Xna.Framework.dll"), b"MZ").unwrap();
    assert!(dll_present(&base, None, "clr.dll"));
    assert!(dll_present(&base, None, "microsoft.xna.framework.dll"));
    assert!(!dll_present(&base, None, "presentationcore.dll"));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn authenticode_presence_is_structural() {
    // Unsigned PE: no certificate table.
    let mut pe = vec![0u8; 0x400];
    pe[0..2].copy_from_slice(b"MZ");
    pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    pe[0x98..0x9a].copy_from_slice(&0x10bu16.to_le_bytes());
    assert!(!authenticode_present_bytes(&pe));
    // Append a WIN_CERTIFICATE with a PKCS#7 signedData OID.
    let cert_off = 0x300usize;
    let oid: &[u8] = &[
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02,
    ];
    let cert_len = 8 + oid.len();
    pe[cert_off..cert_off + 4].copy_from_slice(&(cert_len as u32).to_le_bytes());
    pe[cert_off + 4..cert_off + 6].copy_from_slice(&0x0200u16.to_le_bytes());
    pe[cert_off + 6..cert_off + 8].copy_from_slice(&0x0002u16.to_le_bytes());
    pe[cert_off + 8..cert_off + 8 + oid.len()].copy_from_slice(oid);
    let dirs = 0x98 + 96;
    pe[dirs + 32..dirs + 36].copy_from_slice(&(cert_off as u32).to_le_bytes());
    pe[dirs + 36..dirs + 40].copy_from_slice(&(cert_len as u32).to_le_bytes());
    assert!(authenticode_present_bytes(&pe));
    // MSI without a DigitalSignature stream is refused.
    assert!(!authenticode_present_bytes(&[
        0xd0, 0xcf, 0x11, 0xe0, 0, 0, 0, 0
    ]));
}

#[test]
fn download_cancelled_before_start_never_runs_curl() {
    let base = std::env::temp_dir().join(format!("vaultplay-cancel-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let package = package_by_id("xna-4.0-refresh").unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let err = download_dll_package_progress(&base, package, &cancel, &mut |_| {})
        .unwrap_err()
        .to_string();
    assert!(err.contains("cancelled"), "{err}");
    assert!(!base.join("redist/xnafx40_redist.msi").exists());
    let _ = std::fs::remove_dir_all(&base);
}
