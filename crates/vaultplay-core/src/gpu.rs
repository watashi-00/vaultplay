//! Real GPU discovery for the compatibility dropdown: names come
//! from sysfs + pci.ids, never from generic "Discrete GPU" labels.

use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuInfo {
    pub name: String,
    /// PCI vendor id, e.g. 0x10de for NVIDIA.
    pub vendor: u16,
    pub discrete: bool,
    pub render_node: String,
}

impl GpuInfo {
    pub fn is_nvidia(&self) -> bool {
        self.vendor == 0x10de
    }
}

pub fn detect_gpus() -> Vec<GpuInfo> {
    let pci_ids = ["/usr/share/misc/pci.ids", "/usr/share/hwdata/pci.ids"]
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    let mut gpus = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return gpus;
    };
    let mut nodes: Vec<_> = entries.flatten().collect();
    nodes.sort_by_key(|entry| entry.file_name());
    for entry in nodes {
        let node = entry.file_name().to_string_lossy().into_owned();
        if !node.starts_with("renderD") {
            continue;
        }
        let device = entry.path().join("device");
        let read_hex = |name: &str| -> Option<u16> {
            let text = std::fs::read_to_string(device.join(name)).ok()?;
            u16::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
        };
        let (Some(vendor), Some(device_id)) = (read_hex("vendor"), read_hex("device")) else {
            continue;
        };
        let boot_vga = std::fs::read_to_string(device.join("boot_vga"))
            .map(|text| text.trim() == "1")
            .unwrap_or(false);
        gpus.push(GpuInfo {
            name: pci_name(&pci_ids, vendor, device_id),
            vendor,
            // NVIDIA/AMD add-in GPUs are discrete; the boot VGA on
            // hybrid laptops is the integrated Intel/AMD APU.
            discrete: vendor == 0x10de || !boot_vga,
            render_node: format!("/dev/dri/{node}"),
        });
    }
    gpus
}

/// Labels for the GPU dropdown: Auto, then the real discrete and
/// integrated names when detected.
pub fn gpu_dropdown_labels(gpus: &[GpuInfo]) -> Vec<String> {
    let discrete = gpus.iter().find(|gpu| gpu.discrete);
    let integrated = gpus.iter().find(|gpu| !gpu.discrete);
    vec![
        "Auto".to_string(),
        discrete
            .map(|gpu| gpu.name.clone())
            .unwrap_or_else(|| "Discrete GPU".to_string()),
        integrated
            .map(|gpu| gpu.name.clone())
            .unwrap_or_else(|| "Integrated GPU".to_string()),
    ]
}

/// Look up `vendor device` in pci.ids text and produce a short
/// human name: "AD107M [GeForce RTX 4050 Max-Q / Mobile]" becomes
/// "NVIDIA GeForce RTX 4050 Max-Q / Mobile".
pub fn pci_name(pci_ids: &str, vendor: u16, device: u16) -> String {
    let vendor_hex = format!("{vendor:04x}");
    let device_hex = format!("{device:04x}");
    let mut vendor_name = String::new();
    let mut in_vendor = false;
    for line in pci_ids.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        if !line.starts_with('\t') {
            // Vendor line: "10de  NVIDIA Corporation"
            let mut parts = line.splitn(2, "  ");
            let id = parts.next().unwrap_or("");
            in_vendor = id == vendor_hex;
            if in_vendor {
                vendor_name = parts.next().unwrap_or("").trim().to_string();
            }
            continue;
        }
        if in_vendor && line.starts_with('\t') && !line.starts_with("\t\t") {
            let trimmed = line.trim_start_matches('\t');
            let mut parts = trimmed.splitn(2, "  ");
            if parts.next() == Some(device_hex.as_str()) {
                let raw = parts.next().unwrap_or("").trim();
                return pretty_gpu_name(&vendor_name, raw);
            }
        }
    }
    let vendor_label = match vendor {
        0x10de => "NVIDIA GPU",
        0x8086 => "Intel GPU",
        0x1002 => "AMD GPU",
        _ => "GPU",
    };
    format!("{vendor_label} ({vendor_hex}:{device_hex})")
}

fn pretty_gpu_name(vendor_name: &str, raw: &str) -> String {
    let brand = if vendor_name.contains("NVIDIA") {
        "NVIDIA"
    } else if vendor_name.contains("Intel") {
        "Intel"
    } else if vendor_name.contains("Advanced Micro Devices") || vendor_name.contains("AMD") {
        "AMD"
    } else {
        vendor_name
    };
    // Prefer the bracketed marketing name when present.
    if let (Some(open), Some(close)) = (raw.find('['), raw.rfind(']')) {
        if close > open + 1 {
            let marketing = &raw[open + 1..close];
            if marketing
                .to_ascii_lowercase()
                .contains(&brand.to_ascii_lowercase())
            {
                return marketing.to_string();
            }
            return format!("{brand} {marketing}");
        }
    }
    if raw
        .to_ascii_lowercase()
        .contains(&brand.to_ascii_lowercase())
    {
        raw.to_string()
    } else {
        format!("{brand} {raw}")
    }
}

pub fn sysfs_gpu_present() -> bool {
    Path::new("/sys/class/drm").is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PCI_IDS: &str = "\
8086  Intel Corporation
\ta7a8  Raptor Lake-P [UHD Graphics]
10de  NVIDIA Corporation
\t28a1  AD107M [GeForce RTX 4050 Max-Q / Mobile]
1002  Advanced Micro Devices, Inc. [AMD/ATI]
\t73bf  Navi 21 [Radeon RX 6900 XT]
";

    #[test]
    fn pci_names_are_real_gpu_names() {
        assert_eq!(
            pci_name(PCI_IDS, 0x10de, 0x28a1),
            "NVIDIA GeForce RTX 4050 Max-Q / Mobile"
        );
        assert_eq!(pci_name(PCI_IDS, 0x8086, 0xa7a8), "Intel UHD Graphics");
        assert_eq!(pci_name(PCI_IDS, 0x1002, 0x73bf), "AMD Radeon RX 6900 XT");
        assert_eq!(pci_name("", 0x10de, 0x28a1), "NVIDIA GPU (10de:28a1)");
    }

    #[test]
    fn dropdown_labels_use_detected_names() {
        let gpus = vec![
            GpuInfo {
                name: "Intel UHD Graphics".into(),
                vendor: 0x8086,
                discrete: false,
                render_node: "/dev/dri/renderD128".into(),
            },
            GpuInfo {
                name: "NVIDIA GeForce RTX 4050 Max-Q / Mobile".into(),
                vendor: 0x10de,
                discrete: true,
                render_node: "/dev/dri/renderD129".into(),
            },
        ];
        assert_eq!(
            gpu_dropdown_labels(&gpus),
            vec![
                "Auto",
                "NVIDIA GeForce RTX 4050 Max-Q / Mobile",
                "Intel UHD Graphics"
            ]
        );
    }
}
