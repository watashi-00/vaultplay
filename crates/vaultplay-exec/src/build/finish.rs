//! Split from the former single file; see the parent module.

use super::{err, push_bind, push_env, BuildCtx, Result};
use crate::{host_libs_state, HostLibs, GAME_BIND_DST};

#[allow(unused_variables)] // stages destructure the whole BuildCtx
pub(super) fn stage_proton(ctx: &mut BuildCtx) -> Result<()> {
    let BuildCtx {
        base,
        req,
        opts,
        host,
        probe,
        cpu,
        mem,
        contained,
        warnings,
        binds,
        extra_env,
        proton_dir,
        steam_libs,
        gui,
        audio,
        input,
        unit,
        prof,
        argv,
        bw,
    } = ctx;
    let (base, req, opts, host, probe) = (*base, *req, *opts, *host, *probe);
    let (cpu, mem, unit, prof) = (cpu.as_str(), mem.as_str(), unit.as_str(), &*prof);
    let (gui, audio, input) = (*gui, *audio, *input);
    // ---- Proton ----
    if let Some(dir) = &proton_dir {
        push_bind(bw, "--ro-bind", dir, "/proton");
        // Proton validates the game-drive library: the install path must
        // end in "steamapps", its parent must be writable and on the same
        // device. /work is the profile bind, so this layout passes; bind
        // the game at GAME_BIND_DST (or anywhere under /work).
        let game_bound = binds.iter().any(|(_, dst, _)| {
            dst == GAME_BIND_DST
                || GAME_BIND_DST.starts_with(&format!("{dst}/"))
                || dst.starts_with(&format!("{GAME_BIND_DST}/"))
        });
        if !game_bound {
            warnings.push(format!(
                "no bind at {GAME_BIND_DST}: STEAM_COMPAT_INSTALL_PATH \
                 points at the empty profile game directory; bind the game \
                 there (or install it inside the profile) or Proton may \
                 refuse to launch"
            ));
        }
        if req.network_mode == "room" {
            warnings.push(
                "network mode is room: the EasyTier room sidecar must be \
                 running (Open to world) or only LAN/localhost peers are reachable"
                    .to_string(),
            );
        }
        // Loader errors must reach the game log: Proton silences Wine
        // by default, which also blinds missing-DLL detection. Default
        // to err level unless the user set WINEDEBUG explicitly.
        if !extra_env.iter().any(|(k, _)| k == "WINEDEBUG") {
            push_env(bw, "WINEDEBUG", "+err");
        }
        for (key, value) in [
            ("STEAM_COMPAT_DATA_PATH", "/home/sandbox/proton-compat"),
            (
                "STEAM_COMPAT_CLIENT_INSTALL_PATH",
                "/home/sandbox/steam-client",
            ),
            ("STEAM_COMPAT_INSTALL_PATH", GAME_BIND_DST),
            ("STEAM_COMPAT_LIBRARY_PATHS", "/work/steamapps"),
            (
                "STEAM_COMPAT_APP_ID",
                &req.steam_bridge_app_id
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "0".to_string()),
            ),
            ("WINEPREFIX", "/home/sandbox/proton-compat/pfx"),
            // WoW64: 32-bit .exe runs on 64-bit Wine unix libs, so amd64
            // libfreetype loads; without it Wine wants i386 FreeType,
            // absent on hosts without the i386 architecture enabled.
            ("PROTON_USE_WOW64", "1"),
        ] {
            push_env(bw, key, value);
        }
        if let Some(app_id) = req.steam_bridge_app_id {
            for (src, dst) in steam_libs.iter() {
                push_bind(bw, "--ro-bind", src, dst);
            }
            push_env(bw, "SteamAppId", &app_id.to_string());
            push_env(bw, "SteamGameId", &app_id.to_string());
        }
        // 32-bit Wine (old setup.exe) dlopens libfreetype.so.6; Ubuntu
        // without the i386 arch only ships amd64. Provisioned i386 libs
        // live in <base>/host-libs/i386 (extracted .debs, nothing installed
        // system-wide) and are mounted read-only. LD_LIBRARY_PATH is set
        // only inside this sandbox, never inherited from the host. The
        // probe cross-checks the default base; the bind itself always
        // comes from the base this command actually uses, and a symlinked
        // component is refused rather than followed.
        match host_libs_state(base) {
            HostLibs::Present => {
                if !probe.host_libs_i386 {
                    warnings.push(
                        "i386 host libs present under this base but not under \
                         the probe's default base; binding this base's copy"
                            .to_string(),
                    );
                }
                push_bind(
                    bw,
                    "--ro-bind",
                    &base.join("host-libs/i386"),
                    "/sandbox-libs/i386",
                );
                push_env(bw, "LD_LIBRARY_PATH", "/sandbox-libs/i386");
                warnings.push(
                    "LD_LIBRARY_PATH set inside the sandbox to the provisioned \
                     i386 host libs (/sandbox-libs/i386)"
                        .to_string(),
                );
            }
            HostLibs::Symlinked => {
                return err(format!(
                    "i386 host libs under {} contain a symlink; refusing to \
                     put a followed link on LD_LIBRARY_PATH",
                    base.join("host-libs").display()
                ));
            }
            HostLibs::Absent => {
                if probe.host_libs_i386 {
                    warnings.push(
                        "probe reported i386 host libs under the default base, \
                         but none exist under this base; 32-bit installers \
                         rely on Proton WoW64"
                            .to_string(),
                    );
                }
            }
        }
    }
    Ok(())
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
pub(super) fn stage_finish(ctx: &mut BuildCtx) {
    let BuildCtx {
        base,
        req,
        opts,
        host,
        probe,
        cpu,
        mem,
        contained,
        warnings,
        binds,
        extra_env,
        proton_dir,
        steam_libs,
        gui,
        audio,
        input,
        unit,
        prof,
        argv,
        bw,
    } = ctx;
    let (base, req, opts, host, probe) = (*base, *req, *opts, *host, *probe);
    let (cpu, mem, unit, prof) = (cpu.as_str(), mem.as_str(), unit.as_str(), &*prof);
    let (gui, audio, input) = (*gui, *audio, *input);
    argv.extend(std::mem::take(bw));
    argv.push("--".into());
    if proton_dir.is_some() && opts.wrap_proton {
        argv.push("/proton/proton".into());
        argv.push("run".into());
    }
    argv.extend(req.command.iter().cloned());

    if let Some((gamescope, (width, height), helper)) = &contained {
        // Gamescope runs outside the sandbox (it needs the host DRM
        // primary node; the game must never see a KMS card node). Its
        // outer SDL window can lose focus or minimize without the game
        // seeing WM_ACTIVATEAPP(FALSE)/device-lost, because the game
        // stays fullscreen on gamescope's nested Xwayland display.
        // The helper substitutes the nested DISPLAY/socket into the
        // bwrap argv, then execs it inside the systemd scope.
        let mut outer: Vec<String> = vec!["/usr/bin/env".into(), "SDL_VIDEODRIVER=x11".into()];
        if let Some(lib) = &gamescope.library_path {
            outer.push(format!("LD_LIBRARY_PATH={lib}"));
        }
        if let Some(prefix) = &gamescope.path_prefix {
            let inherited = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
            outer.push(format!("PATH={prefix}:{inherited}"));
        }
        outer.extend([
            gamescope.host_path.to_string_lossy().into_owned(),
            "-W".into(),
            width.to_string(),
            "-H".into(),
            height.to_string(),
            "-w".into(),
            width.to_string(),
            "-h".into(),
            height.to_string(),
            "--backend".into(),
            "sdl".into(),
            "--force-windows-fullscreen".into(),
            "--nested-unfocused-refresh".into(),
            "30".into(),
            "--scaler".into(),
            "fit".into(),
            "--".into(),
            "/usr/bin/env".into(),
            "-u".into(),
            "SDL_VIDEODRIVER".into(),
            "-u".into(),
            "LD_LIBRARY_PATH".into(),
            helper.to_string_lossy().into_owned(),
            "contained-exec".into(),
            "--".into(),
        ]);
        outer.extend(std::mem::take(argv));
        *argv = outer;
    }
}
