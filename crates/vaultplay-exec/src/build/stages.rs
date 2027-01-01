//! Split from the former single file; see the parent module.

use super::{
    err, expand_input_token, fs, is_joystick_name, is_joystick_node, is_nvidia_node,
    is_render_node, parse_display, push_bind, push_env, BuildCtx, Path, PathBuf, Result,
    CONTAINED_DISPLAY_TOKEN, CONTAINED_SOCKET_TOKEN,
};
use crate::{path_within, wayland_socket_path, SessionKind};

#[allow(unused_variables)] // stages destructure the whole BuildCtx
pub(super) fn stage_display(ctx: &mut BuildCtx) {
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
    // ---- GUI: exactly one display transport ----
    if gui {
        let x11 = host
            .display
            .as_deref()
            .and_then(parse_display)
            .and_then(|n| {
                let socket = PathBuf::from(format!("/tmp/.X11-unix/X{n}"));
                if probe.x11_sockets.contains(&socket) {
                    Some((n, socket))
                } else {
                    None
                }
            });
        let wayland = if probe.wayland_socket_exists {
            wayland_socket_path(host)
        } else {
            None
        };
        if contained.is_some() {
            // Only gamescope's nested Xwayland socket enters; the host
            // display socket does not. The display number is chosen by
            // gamescope at runtime, hence the placeholders the helper
            // substitutes before exec'ing systemd-run/bwrap.
            push_bind(
                bw,
                "--bind",
                Path::new(CONTAINED_SOCKET_TOKEN),
                CONTAINED_SOCKET_TOKEN,
            );
            push_env(bw, "DISPLAY", CONTAINED_DISPLAY_TOKEN);
            if let (Some(cookie), true) = (&host.xauthority, probe.xauthority_exists) {
                let canonical = fs::canonicalize(cookie).unwrap_or_else(|_| cookie.clone());
                if path_within(&canonical, &host.home) || path_within(&canonical, &host.runtime_dir)
                {
                    push_bind(bw, "--ro-bind", cookie, "/home/sandbox/.Xauthority");
                    push_env(bw, "XAUTHORITY", "/home/sandbox/.Xauthority");
                }
            }
        } else {
            // Proton/Wine runs on XWayland, so Proton keeps X11 first (an
            // explicit, documented choice). Native programs follow the
            // session; unknown sessions prefer the safer Wayland socket.
            let prefer_x11 = req.proton || host.session == SessionKind::X11;
            let use_x11 = match (&x11, &wayland) {
                (Some(_), Some(_)) => prefer_x11,
                (Some(_), None) => true,
                _ => false,
            };
            if use_x11 {
                let (n, socket) = x11.expect("use_x11 implies x11 present");
                // Single socket only, never the whole /tmp/.X11-unix directory,
                // and no Wayland socket alongside it.
                push_bind(bw, "--bind", &socket, &format!("/tmp/.X11-unix/X{n}"));
                push_env(bw, "DISPLAY", &format!(":{n}"));
                warnings.push(
                    "X11 transport exposed: X11 clients can observe and inject input \
                 into other X11 windows"
                        .to_string(),
                );
                let cookie = match (&host.xauthority, probe.xauthority_exists) {
                    (Some(cookie), true) => {
                        // The cookie must be a plain file under the real home
                        // or the runtime dir; anything else (e.g. an
                        // XAUTHORITY pointing at a system file) is refused.
                        let canonical = fs::canonicalize(cookie).unwrap_or_else(|_| cookie.clone());
                        if path_within(&canonical, &host.home)
                            || path_within(&canonical, &host.runtime_dir)
                        {
                            Some(cookie.clone())
                        } else {
                            warnings.push(format!(
                                "Xauthority cookie {} is outside the home and \
                             runtime directories; not binding it",
                                cookie.display()
                            ));
                            None
                        }
                    }
                    _ => None,
                };
                match cookie {
                    Some(cookie) => {
                        // Only this cookie file, read-only; nothing else from
                        // the real home. A symlinked destination was already
                        // refused by validate_spawn_paths.
                        push_bind(bw, "--ro-bind", &cookie, "/home/sandbox/.Xauthority");
                        push_env(bw, "XAUTHORITY", "/home/sandbox/.Xauthority");
                    }
                    None => warnings.push(
                        "X11 transport without an Xauthority cookie: the X server \
                     may reject the connection"
                            .to_string(),
                    ),
                }
            } else if let Some((socket, name)) = wayland {
                let dst = format!("/run/sandbox-runtime/{name}");
                push_bind(bw, "--bind", &socket, &dst);
                push_env(bw, "WAYLAND_DISPLAY", &name);
            } else {
                warnings.push(
                    "GUI requested but no display transport found (no local X11 socket, \
                 no Wayland socket); the program will run without a display"
                        .to_string(),
                );
            }
        }

        // GPU: render nodes only. KMS card* nodes can modeset and capture
        // the framebuffer under seat ACLs, so they never enter.
        let mut render_nodes: Vec<&PathBuf> = probe
            .dri_render_nodes
            .iter()
            .filter(|p| is_render_node(p))
            .collect();
        render_nodes.sort();
        render_nodes.dedup();
        if !render_nodes.is_empty() {
            bw.push("--dir".into());
            bw.push("/dev/dri".into());
            for node in &render_nodes {
                let dst = node.to_string_lossy().into_owned();
                push_bind(bw, "--dev-bind", node, &dst);
            }
        }
        // Enumerated NVIDIA nodes only (see is_nvidia_node).
        let mut nvidia_nodes: Vec<&PathBuf> = probe
            .nvidia_nodes
            .iter()
            .filter(|p| is_nvidia_node(p))
            .collect();
        nvidia_nodes.sort();
        nvidia_nodes.dedup();
        for node in &nvidia_nodes {
            let dst = node.to_string_lossy().into_owned();
            push_bind(bw, "--dev-bind", node, &dst);
        }
        if render_nodes.is_empty() && nvidia_nodes.is_empty() {
            warnings.push(
                "GUI requested but no GPU render node found (/dev/dri/renderD* \
                 or NVIDIA); rendering will fall back to software"
                    .to_string(),
            );
        }
        // Mesa/NVIDIA/Vulkan enumerate devices via sysfs. Only the device
        // trees, read-only: all of /sys would also expose /sys/fs/cgroup,
        // whose submounts may not inherit read-only and could let a game
        // loosen its own limits. /sys/devices still leaks hardware
        // serials/identifiers; that is warned, not hidden.
        if probe.sys_dev {
            push_bind(bw, "--ro-bind", Path::new("/sys/dev"), "/sys/dev");
        }
        if probe.sys_devices {
            push_bind(bw, "--ro-bind", Path::new("/sys/devices"), "/sys/devices");
            warnings.push(
                "/sys/devices is exposed read-only for GPU enumeration; it \
                 leaks hardware identifiers (serials, topology)"
                    .to_string(),
            );
        }
        if probe.proc_driver_nvidia && !nvidia_nodes.is_empty() {
            push_bind(
                bw,
                "--ro-bind",
                Path::new("/proc/driver/nvidia"),
                "/proc/driver/nvidia",
            );
        }
    }
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
pub(super) fn stage_audio(ctx: &mut BuildCtx) {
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
    // ---- audio: one sound-server socket, capture included ----
    // Prefer the Pulse socket (Wine and most games speak Pulse; on
    // PipeWire systems pulse/native is pipewire-pulse). Binding both
    // PipeWire and Pulse doubles the capture surface for no gain.
    if audio {
        let chosen = ["pulse/native", "pipewire-0"]
            .into_iter()
            .find(|name| probe.audio_sockets.iter().any(|s| s == name));
        match chosen {
            Some(name) => {
                let socket = host.runtime_dir.join(name);
                let dst = format!("/run/sandbox-runtime/{name}");
                if let Some(parent) = Path::new(&dst).parent() {
                    bw.push("--dir".into());
                    bw.push(parent.to_string_lossy().into_owned());
                }
                push_bind(bw, "--bind", &socket, &dst);
                warnings.push(format!(
                    "audio socket exposed ({name}): the program can capture \
                     the microphone and monitor other audio sources, not \
                     just play sound"
                ));
            }
            None => warnings.push("audio requested but no PipeWire/Pulse socket found".to_string()),
        }
    }
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
pub(super) fn stage_input(ctx: &mut BuildCtx) -> Result<()> {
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
    // ---- input devices ----
    // Default (non-explicit): every joystick node, plus any evdev
    // node explicitly assigned to this instance (single-instance
    // split-screen keeps every controller and adds its assigned
    // keyboard/mouse). Explicit per-instance assignment binds
    // exactly the detected nodes the user dragged onto that instance
    // in Multiplayer, including evdev-only Bluetooth pads and, only
    // by that explicit choice, a keyboard/mouse node.
    if input {
        if req.input_devices.is_empty() && req.input_devices_explicit {
            warnings.push(
                "no input device assigned to this instance in the Multiplayer popup; \
                 keyboard and mouse still follow window focus if that seat is assigned"
                    .to_string(),
            );
        } else if !req.input_devices_explicit {
            let mut joysticks: Vec<PathBuf> = probe
                .joysticks
                .iter()
                .filter(|p| is_joystick_node(p))
                .cloned()
                .collect();
            for device in &req
                .input_devices
                .iter()
                .flat_map(|token| expand_input_token(token))
                .collect::<Vec<_>>()
            {
                let name = device.strip_prefix("/dev/input/").unwrap_or("");
                let valid = (is_joystick_name(name)
                    || (name.starts_with("event")
                        && name[5..].bytes().all(|b| b.is_ascii_digit())
                        && name.len() > 5))
                    && !name.contains('/');
                if !valid {
                    return err(format!(
                        "invalid input device {device:?}: expected /dev/input/js<N> or /dev/input/event<N>"
                    ));
                }
                if name.starts_with("event") {
                    warnings.push(format!(
                        "evdev node {device} exposed by explicit assignment; \
                         if it is a keyboard, the game can read keys typed outside its window"
                    ));
                }
                joysticks.push(PathBuf::from(device));
            }
            joysticks.sort();
            joysticks.dedup();
            if joysticks.is_empty() {
                warnings.push(
                    "input requested but no joystick node (/dev/input/js*) found; \
                     controllers will not work (assign one per instance in the \
                     game's Multiplayer popup, including Bluetooth gamepads)"
                        .to_string(),
                );
            } else {
                bw.push("--dir".into());
                bw.push("/dev/input".into());
                for dev in &joysticks {
                    let dst = dev.to_string_lossy().into_owned();
                    push_bind(bw, "--dev-bind", dev, &dst);
                }
            }
        } else {
            // Per-instance assignment: exactly the nodes the user
            // picked for this instance enter the sandbox, so two
            // instances never fight over the same controller. An
            // evdev node is allowed only by this explicit choice.
            bw.push("--dir".into());
            bw.push("/dev/input".into());
            for device in &req
                .input_devices
                .iter()
                .flat_map(|token| expand_input_token(token))
                .collect::<Vec<_>>()
            {
                let name = device.strip_prefix("/dev/input/").unwrap_or("");
                let valid = (is_joystick_name(name)
                    || (name.starts_with("event")
                        && name[5..].bytes().all(|b| b.is_ascii_digit())
                        && name.len() > 5))
                    && !name.contains('/');
                if !valid {
                    return err(format!(
                        "invalid input device {device:?}: expected /dev/input/js<N> or /dev/input/event<N>"
                    ));
                }
                if name.starts_with("event") {
                    warnings.push(format!(
                        "evdev node {device} exposed by explicit per-instance assignment; \
                         if it is a keyboard, the game can read keys typed outside its window"
                    ));
                }
                push_bind(bw, "--dev-bind", Path::new(device), device);
            }
        }
    }
    Ok(())
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
pub(super) fn stage_user_binds(ctx: &mut BuildCtx) {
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
    // ---- user binds, after the internal ones ----
    for (src, dst, writable) in binds.iter() {
        push_bind(bw, if *writable { "--bind" } else { "--ro-bind" }, src, dst);
    }

    if contained.is_some() {
        warnings.push(
            "contained window: gamescope owns the game's display, so host focus loss/minimize does not deactivate the game device"
                .to_string(),
        );
    }
}

#[allow(unused_variables)] // stages destructure the whole BuildCtx
pub(super) fn stage_extra_env(ctx: &mut BuildCtx) {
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
    // ---- extra env first; protected Proton env overwrites after ----
    // validate_env_key already rejects protected keys; applying extra env
    // before the executor's own values is defense in depth.
    for (key, value) in extra_env.iter() {
        push_env(bw, key, value);
    }
}
