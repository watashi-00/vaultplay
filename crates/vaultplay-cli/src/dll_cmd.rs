//! Split from the former single file; see the parent module.

use super::{
    base_dir, build_command, die, ensure_profile, expand_user, lock_profile, validate_spawn_paths,
    Bind, Command, ExecOptions, FsProbe, HostEnv, Path, PathBuf, RunRequest,
};

pub(crate) fn cmd_dlls(args: &[String]) -> i32 {
    let mut exe: Option<PathBuf> = None;
    let mut profile = "default".to_string();
    let mut install = false;
    let mut yes = false;
    let mut package_id: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" => {
                i += 1;
                profile = args
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| die("--name expects a value"));
            }
            "--install" => install = true,
            "--package" => {
                i += 1;
                package_id = Some(
                    args.get(i)
                        .cloned()
                        .unwrap_or_else(|| die("--package expects a catalog id")),
                );
            }
            "--yes" | "-y" => yes = true,
            "--help" | "-h" => {
                println!("usage: sandbox dlls <game.exe> [--name PROFILE] [--install --yes]");
                println!("       sandbox dlls --package ID [--name PROFILE] --install --yes");
                for package in vaultplay_core::DLL_PACKAGES {
                    println!("  package: {} ({})", package.id, package.name);
                }
                return 0;
            }
            other if !other.starts_with("--") && exe.is_none() => exe = Some(expand_user(other)),
            other => die(&format!("unknown dlls option {other:?}")),
        }
        i += 1;
    }
    if let Some(id) = &package_id {
        let Some(package) = vaultplay_core::package_by_id(id) else {
            die(&format!(
                "unknown dll package {id:?}; run sandbox dlls --help"
            ));
        };
        if !install || !yes {
            die("--package downloads and runs official redistributable installers in the profile; pass --install --yes to confirm");
        }
        let base = base_dir();
        let profile_dir = base.join("profiles").join(&profile);
        let missing = vec![vaultplay_core::MissingDll {
            dll: package.dlls.first().copied().unwrap_or("").to_string(),
            package: Some(package),
        }];
        let mut packages = vaultplay_core::packages_for_missing(&missing);
        if !packages.iter().any(|p| p.id == package.id) {
            packages.push(package);
        }
        // packages_for_missing also returns siblings sharing the
        // anchor DLL (dotnet 4.0/4.8 share clr.dll); keep only the
        // requested package and its prerequisites.
        let mut keep: Vec<&str> = vec![package.id];
        let mut stack: Vec<&str> = package.requires.to_vec();
        while let Some(req) = stack.pop() {
            keep.push(req);
            if let Some(req_package) = vaultplay_core::package_by_id(req) {
                stack.extend(req_package.requires.iter().copied());
            }
        }
        packages.retain(|p| keep.contains(&p.id));
        let requested: Vec<String> = package.dlls.iter().map(|d| d.to_string()).collect();
        return install_dll_packages(&base, &profile_dir, &profile, packages, &requested);
    }
    let exe = exe.unwrap_or_else(|| {
        die("usage: sandbox dlls <game.exe> [--name PROFILE] [--install --yes]")
    });
    let imports = vaultplay_core::pe_imports_file(&exe)
        .unwrap_or_else(|| die(&format!("cannot parse PE imports of {}", exe.display())));
    println!("arch: {}", imports.arch.unwrap_or("unknown"));
    let base = base_dir();
    let profile_dir = base.join("profiles").join(&profile);
    let game_dir = exe.parent().map(|d| d.to_path_buf());
    let mut missing = Vec::new();
    for dll in &imports.dlls {
        let package = vaultplay_core::package_for_dll(dll);
        let present = vaultplay_core::dll_present(&profile_dir, game_dir.as_deref(), dll);
        match package {
            Some(package) if !present => {
                println!("missing: {dll} (official package available)");
                missing.push(vaultplay_core::MissingDll {
                    dll: dll.clone(),
                    package: Some(package),
                });
            }
            Some(_) => println!("present: {dll}"),
            None => {
                if let Some(guidance) = vaultplay_core::dll_guidance(dll) {
                    println!("missing: {dll} (no automatable official package)");
                    println!("  {guidance}");
                }
            }
        }
    }
    if missing.is_empty() {
        println!("no catalog DLLs missing for profile {profile}");
        return 0;
    }
    let packages = vaultplay_core::packages_for_missing_arch(&missing, imports.arch);
    if !install {
        println!("run with --install --yes to download (SHA-256 pinned) and install into profile {profile}");
        return 1;
    }
    if !yes {
        die("--install downloads and runs official redistributable installers in the profile; pass --yes to confirm");
    }
    let requested: Vec<String> = missing.iter().map(|m| m.dll.clone()).collect();
    install_dll_packages(&base, &profile_dir, &profile, packages, &requested)
}

pub(crate) fn install_dll_packages(
    base: &Path,
    profile_dir: &Path,
    profile: &str,
    packages: Vec<&'static vaultplay_core::DllPackage>,
    requested: &[String],
) -> i32 {
    for package in packages {
        println!("downloading {} ...", package.name);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut last_mb = u64::MAX;
        let mut progress = |downloaded: u64| {
            let mb = downloaded / (1024 * 1024);
            if mb != last_mb {
                last_mb = mb;
                println!("  {} MB downloaded", mb);
            }
        };
        if let Err(e) =
            vaultplay_core::download_dll_package_progress(base, package, &cancel, &mut progress)
        {
            die(&e.to_string());
        }
        let steps: Vec<(Vec<String>, Option<String>)> = {
            let mut first = if package.file_name.ends_with(".msi") {
                vec![
                    "msiexec.exe".to_string(),
                    "/i".to_string(),
                    format!("/work/redist/{}", package.file_name),
                ]
            } else {
                vec![format!("/work/redist/{}", package.file_name)]
            };
            first.extend(package.install_args.iter().map(|a| a.to_string()));
            let mut steps = vec![(first, None)];
            if let Some(second) = package.second_command {
                steps.push((
                    second.iter().map(|a| a.to_string()).collect(),
                    package.second_command_cwd.map(|cwd| cwd.to_string()),
                ));
            }
            steps
        };
        for (command, cwd) in steps {
            let _ = std::fs::create_dir_all(profile_dir.join("work/redist"));
            let req = RunRequest {
                profile: profile.to_string(),
                cpu: "400%".into(),
                mem: "8G".into(),
                pids: 1024,
                net: false,
                network_mode: "off".into(),
                proton: true,
                binds: vec![Bind {
                    src: base.join("redist").join(package.file_name),
                    dst: format!("/work/redist/{}", package.file_name),
                    writable: false,
                }],
                command,
                cwd,
                input_devices: Vec::new(),
                input_devices_explicit: true,
                extra_env: Vec::new(),
                window_mode: "default".into(),
                window_resolution: "1280x720".into(),
                steam_bridge_app_id: None,
            };
            let exec_opts = ExecOptions {
                gui: true,
                audio: false,
                input: false,
                proton_dir: None,
                extra_env: Vec::new(),
                wrap_proton: true,
            };
            let host = HostEnv::from_env();
            let probe = FsProbe::real();
            let _lock = lock_profile(base, profile, false).unwrap_or_else(|e| die(&e.to_string()));
            ensure_profile(base, profile).unwrap_or_else(|e| die(&e.to_string()));
            let built = build_command(base, &req, &exec_opts, &host, &probe)
                .unwrap_or_else(|e| die(&e.to_string()));
            validate_spawn_paths(base, &req).unwrap_or_else(|e| die(&e.to_string()));
            let (program, rest) = built
                .argv
                .split_first()
                .unwrap_or_else(|| die("empty command"));
            let status = Command::new(program)
                .args(rest)
                .status()
                .unwrap_or_else(|e| die(&format!("cannot run installer: {e}")));
            if !vaultplay_core::redist_exit_is_success(status.code()) {
                die(&format!(
                    "{} installer exited with {}",
                    package.name, status
                ));
            }
        }
        if package.id == "directx-jun2010" {
            vaultplay_core::cleanup_directx_extraction(profile_dir);
        }
        let absent = vaultplay_core::verify_package_dlls(profile_dir, package, requested);
        if !absent.is_empty() {
            die(&format!(
                "{} installed but {} still missing from profile",
                package.name,
                absent.join(", ")
            ));
        }
        println!("installed and verified: {}", package.name);
    }
    0
}
