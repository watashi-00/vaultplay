//! Split from the former single-file core; see `lib.rs`.

use super::{Error, Result};

/// Validate and normalize CPU/RAM limits. CPU is `1%`..=`6400%`. RAM is a
/// number (decimals allowed, minimum 0.1 of the unit, so `0.5G` works)
/// plus a `K`/`M`/`G`/`T` suffix, capped at 1T total.
pub fn validate_limits(cpu: &str, mem: &str) -> Result<(String, String)> {
    let cpu = cpu.trim();
    let cpu_digits = cpu.strip_suffix('%').unwrap_or("");
    let cpu_val: u32 = if !cpu_digits.is_empty() && cpu_digits.bytes().all(|b| b.is_ascii_digit()) {
        cpu_digits.parse().unwrap_or(u32::MAX)
    } else {
        0
    };
    if cpu_val == 0 || cpu_val > 6400 {
        return Err(Error::msg("CPU limit must look like 400% (1% to 6400%)."));
    }

    let mem = mem.trim().to_ascii_uppercase();
    let (number, unit) = match mem.chars().last() {
        Some(u @ ('K' | 'M' | 'G' | 'T')) => (&mem[..mem.len() - 1], u),
        _ => return Err(Error::msg("RAM limit must look like 8G, 512M or 1.5G.")),
    };
    let (int_part, frac_part) = match number.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (number, None),
    };
    let digits_ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits_ok(int_part)
        || frac_part
            .map(|f| !digits_ok(f) || f.len() > 6)
            .unwrap_or(false)
        || int_part.len() > 12
    {
        return Err(Error::msg("RAM limit must look like 8G, 512M or 1.5G."));
    }
    let value: f64 = number
        .parse()
        .map_err(|_| Error::msg("RAM limit must look like 8G, 512M or 1.5G."))?;
    let unit_bytes: f64 = match unit {
        'K' => 1024.0,
        'M' => 1024.0_f64.powi(2),
        'G' => 1024.0_f64.powi(3),
        _ => 1024.0_f64.powi(4),
    };
    if value < 0.1 || value * unit_bytes > 1024.0_f64.powi(4) {
        return Err(Error::msg(
            "RAM limit must be at least 0.1 of its unit and at most 1T.",
        ));
    }
    // Normalize: strip leading zeros and trailing fractional zeros.
    let int_norm = int_part.trim_start_matches('0');
    let int_norm = if int_norm.is_empty() { "0" } else { int_norm };
    let mem_norm = match frac_part {
        Some(frac) => {
            let frac = frac.trim_end_matches('0');
            if frac.is_empty() {
                format!("{int_norm}{unit}")
            } else {
                format!("{int_norm}.{frac}{unit}")
            }
        }
        None => format!("{int_norm}{unit}"),
    };
    Ok((format!("{cpu_val}%"), mem_norm))
}

/// Maximum the host can offer: every logical CPU, capped at the 6400%
/// validation ceiling. Respects CPU affinity/cgroup quotas where the
/// platform reports them.
pub fn host_max_cpu_limit() -> String {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    format_cpu_limit(cpus)
}

pub(crate) fn format_cpu_limit(logical_cpus: usize) -> String {
    let percent = logical_cpus.saturating_mul(100).clamp(100, 6400);
    format!("{percent}%")
}

/// Maximum the host can offer: total usable physical RAM, floored to
/// 0.1 GiB and capped at the 1T validation ceiling.
pub fn host_max_mem_limit() -> String {
    match total_physical_memory() {
        Some(bytes) => format_ram_limit(bytes),
        None => "1T".to_string(),
    }
}

pub(crate) fn total_physical_memory() -> Option<u64> {
    #[cfg(unix)]
    unsafe {
        let pages = libc::sysconf(libc::_SC_PHYS_PAGES);
        let page_size = libc::sysconf(libc::_SC_PAGE_SIZE);
        if pages > 0 && page_size > 0 {
            return Some((pages as u64).saturating_mul(page_size as u64));
        }
    }
    None
}

pub(crate) fn format_ram_limit(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    const MAX_GIB: u64 = 1024; // validation ceiling: 1T
    if bytes >= MAX_GIB * GIB {
        return "1T".to_string();
    }
    if bytes >= GIB {
        // Floor to 0.1 GiB so the limit never exceeds physical RAM.
        let tenths = bytes / (GIB / 10);
        let whole = tenths / 10;
        let frac = tenths % 10;
        if frac == 0 {
            return format!("{whole}G");
        }
        return format!("{whole}.{frac}G");
    }
    let mib = (bytes / MIB).max(1);
    format!("{mib}M")
}

// ---------------------------------------------------------------------------
// Model types
// ---------------------------------------------------------------------------
