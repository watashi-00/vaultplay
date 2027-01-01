//! Real host input-device discovery and per-instance assignment rules.
//!
//! Discovery reads the kernel's own `/proc/bus/input/devices` table:
//! names, physical paths and handlers come from the host, never from
//! user-typed text. A controller is exposed through its joystick node
//! when one exists; keyboards, mice and evdev-only pads use their
//! event node. Virtual assignments cover the two cases that are not a
//! single physical node: the focused keyboard/mouse seat and the
//! legacy "every controller" default for a single instance.

use std::collections::HashSet;
use std::path::Path;

pub const INPUT_SEAT: &str = "seat:keyboard-mouse";
pub const INPUT_AUTO_CONTROLLERS: &str = "auto:controllers";
pub const MAX_INSTANCES: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    Controller,
    Keyboard,
    Mouse,
    Touchpad,
    KeyboardMouse,
}

impl InputKind {
    pub fn as_str(self) -> &'static str {
        match self {
            InputKind::Controller => "Controller",
            InputKind::Keyboard => "Keyboard",
            InputKind::Mouse => "Mouse",
            InputKind::Touchpad => "Touchpad",
            InputKind::KeyboardMouse => "Mouse + keyboard",
        }
    }

    fn rank(self) -> u8 {
        match self {
            InputKind::Controller => 0,
            InputKind::Keyboard => 1,
            InputKind::Mouse => 2,
            InputKind::Touchpad => 3,
            InputKind::KeyboardMouse => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputDevice {
    /// Assignment token persisted on the entry: a `/dev/input/...`
    /// node, [`INPUT_SEAT`] or [`INPUT_AUTO_CONTROLLERS`].
    pub id: String,
    pub name: String,
    pub kind: InputKind,
    /// Connection/node detail shown under the name.
    pub detail: String,
    pub connected: bool,
}

pub fn valid_input_token(token: &str) -> bool {
    if token == INPUT_SEAT || token == INPUT_AUTO_CONTROLLERS {
        return true;
    }
    // One physical device can expose several evdev interfaces
    // (gaming mouse + its keyboard interface, touchpad mouse +
    // touchpad). The grouped token joins the nodes:
    // `/dev/input/event7+event5`.
    let mut parts = token.split('+');
    let Some(first) = parts.next() else {
        return false;
    };
    let first_ok = ["/dev/input/js", "/dev/input/event"].iter().any(|prefix| {
        first
            .strip_prefix(prefix)
            .map(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            .unwrap_or(false)
    });
    if !first_ok {
        return false;
    }
    parts.all(|part| {
        ["js", "event"].iter().any(|prefix| {
            part.strip_prefix(prefix)
                .map(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
                .unwrap_or(false)
        })
    })
}

/// Expand a (possibly grouped) assignment token into device nodes.
pub fn input_token_nodes(token: &str) -> Vec<String> {
    let mut parts = token.split('+');
    let Some(first) = parts.next() else {
        return Vec::new();
    };
    let mut nodes = vec![first.to_string()];
    for part in parts {
        nodes.push(format!("/dev/input/{part}"));
    }
    nodes
}

pub fn is_physical_input_token(token: &str) -> bool {
    token.starts_with("/dev/input/")
}

/// Normalize the persisted multiplayer configuration in place.
///
/// Returns `false` when a value had to be repaired (the caller turns
/// that into a load notice). Rules: 1..=16 instances; exactly one
/// assignment list per instance; with multiple instances a
/// physical/virtual device belongs to at most one instance (first
/// assignment wins). A single instance is in-game split-screen: it
/// accepts multiple inputs and player 1 is never limited to one
/// device, so assignments merge instead of competing. The layout grid
/// must hold every instance. A legacy single `input_device` migrates
/// to instance 1, and a brand-new single-instance game keeps the
/// historical default (focused seat + every controller).
pub fn normalize_multiplayer(
    instances: &mut u32,
    instance_inputs: &mut Vec<Vec<String>>,
    instance_layout: &mut String,
    legacy_input_device: &mut Option<String>,
) -> bool {
    let mut clean = true;
    if *instances == 0 || *instances > MAX_INSTANCES {
        *instances = (*instances).clamp(1, MAX_INSTANCES);
        clean = false;
    }
    if instance_inputs.is_empty() {
        let mut first = vec![INPUT_SEAT.to_string()];
        match legacy_input_device.as_deref() {
            Some(device) if valid_input_token(device) && is_physical_input_token(device) => {
                first.insert(0, device.to_string());
            }
            Some(_) => {
                clean = false;
                first.insert(0, INPUT_AUTO_CONTROLLERS.to_string());
            }
            None => first.insert(0, INPUT_AUTO_CONTROLLERS.to_string()),
        }
        instance_inputs.push(first);
    }
    if *instances == 1 && instance_inputs.len() > 1 {
        // Collapsing back to one instance merges every assignment
        // into player 1 instead of dropping split-screen inputs.
        let mut merged: Vec<String> = Vec::new();
        for assigned in instance_inputs.drain(..) {
            for token in assigned {
                if !merged.contains(&token) {
                    merged.push(token);
                }
            }
        }
        instance_inputs.push(merged);
        clean = false;
    }
    if instance_inputs.len() != *instances as usize {
        instance_inputs.resize_with(*instances as usize, Vec::new);
        clean = false;
    }
    let mut seen: HashSet<String> = HashSet::new();
    for assigned in instance_inputs.iter_mut() {
        let before = assigned.clone();
        assigned.retain(|token| valid_input_token(token) && seen.insert(token.clone()));
        assigned.truncate(8);
        if *assigned != before {
            clean = false;
        }
        // With multiple instances, an explicit controller assignment
        // replaces the auto pool; keeping both would expose every
        // pad to that instance. A single instance keeps both: its
        // split-screen players share the one process.
        if *instances > 1
            && assigned.iter().any(|t| t == INPUT_AUTO_CONTROLLERS)
            && assigned.iter().any(|t| is_physical_input_token(t))
        {
            assigned.retain(|t| t != INPUT_AUTO_CONTROLLERS);
            clean = false;
        }
    }
    let layout = parse_instance_layout(instance_layout);
    match layout {
        Some((cols, rows)) if cols * rows >= *instances => {
            let canonical = format!("{cols}x{rows}");
            if *instance_layout != canonical {
                *instance_layout = canonical;
            }
        }
        _ => {
            if !instance_layout.is_empty() && instance_layout != "auto" {
                clean = false;
            }
            *instance_layout = "auto".to_string();
        }
    }
    // Keep the legacy mirror in sync for older builds reading the
    // same library: first physical device of instance 1.
    *legacy_input_device = instance_inputs.first().and_then(|assigned| {
        assigned
            .iter()
            .find(|t| is_physical_input_token(t))
            .cloned()
    });
    clean
}

pub fn parse_instance_layout(layout: &str) -> Option<(u32, u32)> {
    let (cols, rows) = layout.trim().split_once('x')?;
    let cols: u32 = cols.parse().ok()?;
    let rows: u32 = rows.parse().ok()?;
    if (1..=4).contains(&cols) && (1..=4).contains(&rows) {
        Some((cols, rows))
    } else {
        None
    }
}

/// Effective grid for an instance count: the stored preset when it
/// fits, otherwise the Nucleus-style default (side by side up to
/// three, then as square as possible).
pub fn effective_instance_layout(layout: &str, instances: u32) -> (u32, u32) {
    let instances = instances.clamp(1, MAX_INSTANCES);
    if let Some((cols, rows)) = parse_instance_layout(layout) {
        if cols * rows >= instances {
            return (cols, rows);
        }
    }
    match instances {
        1 => (1, 1),
        2 => (2, 1),
        3 => (3, 1),
        4 => (2, 2),
        5 | 6 => (3, 2),
        7 | 8 => (4, 2),
        9 => (3, 3),
        10..=12 => (4, 3),
        _ => (4, 4),
    }
}

/// Layout presets offered for a count, widest first.
pub fn instance_layout_presets(instances: u32) -> Vec<(u32, u32)> {
    let instances = instances.clamp(1, MAX_INSTANCES);
    let mut presets = Vec::new();
    for cols in (1..=4).rev() {
        for rows in 1..=4 {
            if cols * rows >= instances
                && cols * rows < instances + cols
                && cols * rows < instances + rows
            {
                presets.push((cols, rows));
            }
        }
    }
    presets.sort_by_key(|(cols, rows)| (std::cmp::Reverse(*cols), *rows));
    presets.dedup();
    presets
}

/// Assign `token` to one instance. With multiple instances it is
/// removed from every other instance first so two processes never
/// share one device. With a single instance nothing is removed:
/// in-game split-screen accepts multiple inputs and player 1 is
/// never limited to one device. Returns false for an unknown
/// instance or invalid token.
pub fn assign_input(instance_inputs: &mut [Vec<String>], instance: usize, token: &str) -> bool {
    if instance >= instance_inputs.len() || !valid_input_token(token) {
        return false;
    }
    let single_instance = instance_inputs.len() == 1;
    if !single_instance {
        for assigned in instance_inputs.iter_mut() {
            assigned.retain(|t| t != token);
        }
    }
    let target = &mut instance_inputs[instance];
    if !single_instance && is_physical_input_token(token) {
        target.retain(|t| t != INPUT_AUTO_CONTROLLERS);
    }
    if !single_instance && token == INPUT_AUTO_CONTROLLERS {
        target.retain(|t| !is_physical_input_token(t));
    }
    if !target.iter().any(|t| t == token) && target.len() < 8 {
        target.push(token.to_string());
    }
    true
}

/// Assign only when the target instance is local. A slot ceded to a
/// remote player takes input from that guest's session, never from
/// a local device on the host, so local assignment is refused.
pub fn assign_input_guarded(
    instance_inputs: &mut [Vec<String>],
    instance_remote: &[String],
    instance: usize,
    token: &str,
) -> bool {
    if instance_remote
        .get(instance)
        .map(|person| !person.trim().is_empty())
        .unwrap_or(false)
    {
        return false;
    }
    assign_input(instance_inputs, instance, token)
}

/// Clear local assignments from remote slots; returns true if clean.
pub fn normalize_remote_instances(
    instance_inputs: &mut [Vec<String>],
    instance_remote: &mut Vec<String>,
    instances: u32,
) -> bool {
    let mut clean = true;
    if instance_remote.len() != instances as usize {
        instance_remote.resize(instances as usize, String::new());
        clean = false;
    }
    for (index, person) in instance_remote.iter().enumerate() {
        if !person.trim().is_empty() {
            if let Some(assigned) = instance_inputs.get_mut(index) {
                if !assigned.is_empty() {
                    assigned.clear();
                    clean = false;
                }
            }
        }
    }
    clean
}

pub fn detect_input_devices() -> Vec<InputDevice> {
    let table = std::fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
    parse_input_devices(&table, |path| Path::new(path).exists())
}

/// Parse `/proc/bus/input/devices`. `exists` is injected so the
/// classification is unit-testable without host devices.
pub fn parse_input_devices(table: &str, exists: impl Fn(&str) -> bool) -> Vec<InputDevice> {
    // Raw interfaces first; composite hardware registers several
    // (mouse + keyboard interface, touchpad + mouse interface) and
    // the user must see one physical device, not its interfaces.
    struct Raw {
        name: String,
        phys: String,
        kind: InputKind,
        path: String,
        connection: String,
    }
    let mut raw: Vec<Raw> = Vec::new();
    for block in table.split("\n\n") {
        let mut name = String::new();
        let mut phys = String::new();
        let mut handlers: Vec<String> = Vec::new();
        let mut key_bits = 0usize;
        let mut rel_bits = 0u64;
        for line in block.lines() {
            if let Some(rest) = line.strip_prefix("N: Name=") {
                name = rest.trim().trim_matches('"').to_string();
            } else if let Some(rest) = line.strip_prefix("P: Phys=") {
                phys = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("H: Handlers=") {
                handlers = rest.split_whitespace().map(str::to_string).collect();
            } else if let Some(rest) = line.strip_prefix("B: KEY=") {
                key_bits = rest
                    .split_whitespace()
                    .filter_map(|w| u64::from_str_radix(w, 16).ok())
                    .map(|w| w.count_ones() as usize)
                    .sum();
            } else if let Some(rest) = line.strip_prefix("B: REL=") {
                rel_bits = u64::from_str_radix(rest.trim(), 16).unwrap_or(0);
            }
        }
        if name.is_empty() || handlers.is_empty() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if handlers.iter().any(|h| h == "rfkill")
            || [
                "power button",
                "sleep button",
                "lid switch",
                "video bus",
                "pc speaker",
                "headset",
                "headphone",
                "hotkeys",
                "wireless radio",
                "avrcp",
                "hdmi",
                "displayport",
                "audio",
            ]
            .iter()
            .any(|needle| lower.contains(needle))
        {
            continue;
        }
        let event = handlers
            .iter()
            .find(|h| h.starts_with("event"))
            .map(|h| format!("/dev/input/{h}"));
        let joystick = handlers
            .iter()
            .find(|h| h.starts_with("js"))
            .map(|h| format!("/dev/input/{h}"));
        let controller_name = [
            "gamepad",
            "controller",
            "dualshock",
            "dualsense",
            "xbox",
            "joystick",
            "wireless pad",
            "pro controller",
        ]
        .iter()
        .any(|needle| lower.contains(needle));
        // Capability checks, not just names: a keyboard interface
        // with a handful of macro keys is not a keyboard, and a
        // pointer needs relative axes.
        let real_keyboard = handlers.iter().any(|h| h == "kbd") && key_bits >= 40;
        let real_pointer = rel_bits & 0b11 == 0b11;
        let (kind, path) = if joystick.is_some() || controller_name {
            (InputKind::Controller, joystick.or(event))
        } else if lower.contains("touchpad") || lower.contains("trackpad") {
            (InputKind::Touchpad, event)
        } else if real_pointer || handlers.iter().any(|h| h.starts_with("mouse")) {
            if lower.contains("keyboard") && real_keyboard {
                (InputKind::Keyboard, event)
            } else {
                (InputKind::Mouse, event)
            }
        } else if real_keyboard
            || (handlers.iter().any(|h| h == "kbd") && lower.contains("keyboard"))
        {
            (InputKind::Keyboard, event)
        } else {
            continue;
        };
        let Some(path) = path else { continue };
        if !exists(&path) {
            continue;
        }
        let connection =
            if phys.to_ascii_lowercase().contains("bluetooth") || lower.contains("bluetooth") {
                "Bluetooth"
            } else if phys.to_ascii_lowercase().contains("usb") {
                "USB"
            } else if phys.is_empty() {
                "Built-in"
            } else {
                "Connected"
            };
        raw.push(Raw {
            name: name.trim().to_string(),
            phys,
            kind,
            path,
            connection: connection.to_string(),
        });
    }

    // Group interfaces of one physical device: same phys parent
    // (`usb-...-3/input0` + `input1`, or identical i2c phys).
    fn phys_parent(phys: &str) -> String {
        match phys.rsplit_once("/input") {
            Some((parent, suffix)) if suffix.bytes().all(|b| b.is_ascii_digit()) => {
                parent.to_string()
            }
            _ => phys.to_string(),
        }
    }
    let mut groups: Vec<Vec<Raw>> = Vec::new();
    for item in raw {
        let parent = phys_parent(&item.phys);
        if let Some(group) = groups
            .iter_mut()
            .find(|g| !parent.is_empty() && phys_parent(&g[0].phys) == parent)
        {
            group.push(item);
        } else {
            groups.push(vec![item]);
        }
    }

    let mut devices: Vec<InputDevice> = Vec::new();
    for mut group in groups {
        // Primary interface first: controller > mouse/touchpad >
        // keyboard, so the token starts with the pointer/pad node.
        group.sort_by_key(|item| match item.kind {
            InputKind::Controller => 0,
            InputKind::Mouse => 1,
            InputKind::Touchpad => 2,
            InputKind::Keyboard => 3,
            InputKind::KeyboardMouse => 1,
        });
        let kinds: Vec<InputKind> = group.iter().map(|i| i.kind).collect();
        let has = |kind: InputKind| kinds.contains(&kind);
        let kind = if has(InputKind::Controller) {
            InputKind::Controller
        } else if has(InputKind::Touchpad) {
            InputKind::Touchpad
        } else if has(InputKind::Mouse) && has(InputKind::Keyboard) {
            InputKind::KeyboardMouse
        } else {
            group[0].kind
        };
        // Name from the primary interface, minus interface suffixes.
        let mut name = group[0].name.clone();
        for suffix in [" Mouse", " Touchpad", " Trackpad"] {
            if kind == InputKind::Touchpad {
                if let Some(stripped) = name.strip_suffix(suffix) {
                    name = stripped.trim().to_string();
                }
            }
        }
        if kind == InputKind::KeyboardMouse {
            name = name
                .strip_suffix(" Keyboard")
                .unwrap_or(&name)
                .trim()
                .to_string();
        }
        let mut nodes: Vec<String> = group.iter().map(|i| i.path.clone()).collect();
        nodes.dedup();
        let id = if nodes.len() == 1 {
            nodes[0].clone()
        } else {
            let suffixes: Vec<&str> = nodes[1..]
                .iter()
                .map(|n| n.strip_prefix("/dev/input/").unwrap_or(n))
                .collect();
            format!("{}+{}", nodes[0], suffixes.join("+"))
        };
        let detail = format!("{} · {}", group[0].connection, nodes.join(" + "));
        if !devices.iter().any(|d| d.id == id) {
            devices.push(InputDevice {
                id,
                name,
                kind,
                detail,
                connected: true,
            });
        }
    }
    devices.sort_by(|a, b| {
        a.kind
            .rank()
            .cmp(&b.kind.rank())
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    devices
}

/// Display card for a persisted token, including disconnected ones so
/// an assignment never becomes invisible when a pad is unplugged.
pub fn input_device_card(token: &str, detected: &[InputDevice]) -> InputDevice {
    if let Some(device) = detected.iter().find(|d| d.id == token) {
        return device.clone();
    }
    match token {
        INPUT_SEAT => InputDevice {
            id: token.to_string(),
            name: "Keyboard + mouse".to_string(),
            kind: InputKind::Keyboard,
            detail: "Focused window seat".to_string(),
            connected: true,
        },
        INPUT_AUTO_CONTROLLERS => InputDevice {
            id: token.to_string(),
            name: "All controllers".to_string(),
            kind: InputKind::Controller,
            detail: "Every connected gamepad".to_string(),
            connected: true,
        },
        _ => InputDevice {
            id: token.to_string(),
            name: format!(
                "Disconnected device {}",
                token.rsplit('/').next().unwrap_or(token)
            ),
            kind: InputKind::Controller,
            detail: format!("Not connected · {token}"),
            connected: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "\
I: Bus=0005 Vendor=054c Product=09cc Version=0100
N: Name=\"Wireless Controller\"
P: Phys=aa:bb:cc:dd:ee:ff
H: Handlers=event12 js0

I: Bus=0003 Vendor=046d Product=c52b Version=0111
N: Name=\"Logitech USB Keyboard\"
P: Phys=usb-0000:00:14.0-1/input0
H: Handlers=sysrq kbd event3 leds

I: Bus=0003 Vendor=046d Product=c52b Version=0111
N: Name=\"Logitech USB Mouse\"
P: Phys=usb-0000:00:14.0-1/input1
H: Handlers=mouse0 event4

I: Bus=0019 Vendor=0000 Product=0001 Version=0000
N: Name=\"Power Button\"
P: Phys=PNP0C0C/button/input0
H: Handlers=kbd event0
";

    #[test]
    fn detects_real_devices_by_handler_and_name() {
        let devices = parse_input_devices(TABLE, |_| true);
        // Keyboard + mouse on one receiver group into a single set.
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].kind, InputKind::Controller);
        assert_eq!(devices[0].id, "/dev/input/js0");
        assert_eq!(devices[1].kind, InputKind::KeyboardMouse);
        assert_eq!(devices[1].id, "/dev/input/event4+event3");
        assert!(devices[1].detail.starts_with("USB"));
        assert!(valid_input_token(&devices[1].id));
        assert_eq!(
            input_token_nodes(&devices[1].id),
            vec!["/dev/input/event4", "/dev/input/event3"]
        );
    }

    #[test]
    fn composite_interfaces_group_into_one_device() {
        // Shape from a real hybrid laptop: gaming mouse with a
        // keyboard interface, touchpad with a mouse interface,
        // built-in keyboard. Three physical devices, not five.
        let table = "N: Name=\"AT Translated Set 2 keyboard\"
P: Phys=isa0060/serio0/input0
H: Handlers=sysrq kbd event3 leds
B: KEY=180000 10000 c000000000000 0 0 100700f02000007 ff802078f870f401 febfffdfffcfffff fffffffffffffffe

N: Name=\"INSTANT USB GAMING MOUSE \"
P: Phys=usb-0000:00:14.0-3/input0
H: Handlers=mouse2 event7
B: KEY=1f0000 0 0 0 0
B: REL=903

N: Name=\"INSTANT USB GAMING MOUSE  Keyboard\"
P: Phys=usb-0000:00:14.0-3/input1
H: Handlers=sysrq kbd event5
B: KEY=733eff 0 0 483ffff17aff32d bfd4444600000000 1 130ff38b17c007 ffff7bfad941dfff febeffdfffefffff fffffffffffffffe
B: REL=1040

N: Name=\"PIXA3848:00 093A:3848 Mouse\"
P: Phys=i2c-PIXA3848:00
H: Handlers=mouse0 event6
B: KEY=30000 0 0 0 0
B: REL=903

N: Name=\"PIXA3848:00 093A:3848 Touchpad\"
P: Phys=i2c-PIXA3848:00
H: Handlers=mouse1 event8
B: KEY=e520 30000 0 0 0 0
B: ABS=2e0800000000003
";
        let devices = parse_input_devices(table, |_| true);
        assert_eq!(devices.len(), 3, "{devices:?}");
        assert!(devices.iter().any(|d| d.kind == InputKind::Keyboard));
        let mouse = devices
            .iter()
            .find(|d| d.kind == InputKind::KeyboardMouse)
            .expect("grouped mouse");
        assert_eq!(mouse.id, "/dev/input/event7+event5");
        assert_eq!(mouse.name, "INSTANT USB GAMING MOUSE");
        let touchpad = devices
            .iter()
            .find(|d| d.kind == InputKind::Touchpad)
            .expect("grouped touchpad");
        assert_eq!(touchpad.id, "/dev/input/event6+event8");
    }

    #[test]
    fn remote_slot_refuses_local_input() {
        let mut inputs = vec![Vec::new(), vec!["/dev/input/js0".to_string()]];
        let mut remote = vec![String::new(), "Guest".to_string()];
        assert!(!assign_input_guarded(
            &mut inputs,
            &remote,
            1,
            "/dev/input/js1"
        ));
        assert!(assign_input_guarded(
            &mut inputs,
            &remote,
            0,
            "/dev/input/js1"
        ));
        assert!(!normalize_remote_instances(&mut inputs, &mut remote, 2));
        assert!(inputs[1].is_empty());
    }

    #[test]
    fn assignment_moves_between_instances() {
        let mut inputs = vec![
            vec![INPUT_AUTO_CONTROLLERS.into(), INPUT_SEAT.into()],
            Vec::new(),
        ];
        assert!(assign_input(&mut inputs, 1, "/dev/input/js0"));
        assert_eq!(inputs[1], vec!["/dev/input/js0"]);
        assert!(assign_input(&mut inputs, 0, "/dev/input/js0"));
        assert!(inputs[1].is_empty());
        assert!(!inputs[0].iter().any(|t| t == INPUT_AUTO_CONTROLLERS));
        assert!(!assign_input(&mut inputs, 9, "/dev/input/js0"));
        assert!(!assign_input(&mut inputs, 0, "/etc/passwd"));
    }

    #[test]
    fn single_instance_accepts_multiple_inputs() {
        let mut inputs = vec![vec![INPUT_AUTO_CONTROLLERS.into(), INPUT_SEAT.into()]];
        assert!(assign_input(&mut inputs, 0, "/dev/input/js0"));
        assert!(assign_input(&mut inputs, 0, "/dev/input/js1"));
        assert!(assign_input(&mut inputs, 0, "/dev/input/event3"));
        // Player 1 keeps the auto pool, the seat and every pad.
        assert_eq!(inputs[0].len(), 5);
        assert!(inputs[0].iter().any(|t| t == INPUT_AUTO_CONTROLLERS));
        // Collapsing multi-instance assignments merges, never drops.
        let mut instances = 1;
        let mut multi = vec![
            vec!["/dev/input/js0".to_string()],
            vec!["/dev/input/js1".to_string(), INPUT_SEAT.to_string()],
        ];
        let mut layout = "auto".to_string();
        let mut legacy = None;
        normalize_multiplayer(&mut instances, &mut multi, &mut layout, &mut legacy);
        assert_eq!(multi.len(), 1);
        assert_eq!(multi[0].len(), 3);
    }

    #[test]
    fn normalize_migrates_legacy_and_repairs_layout() {
        let mut instances = 2;
        let mut inputs = Vec::new();
        let mut layout = "9x9".to_string();
        let mut legacy = Some("/dev/input/event12".to_string());
        assert!(!normalize_multiplayer(
            &mut instances,
            &mut inputs,
            &mut layout,
            &mut legacy
        ));
        assert_eq!(inputs.len(), 2);
        assert_eq!(inputs[0][0], "/dev/input/event12");
        assert_eq!(layout, "auto");
        assert_eq!(effective_instance_layout(&layout, instances), (2, 1));
        assert_eq!(legacy.as_deref(), Some("/dev/input/event12"));
    }
}
