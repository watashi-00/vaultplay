//! Minimal PE resource parser that extracts the largest embedded icon as
//! ICO bytes. The input is treated as hostile: every read is bounds-checked
//! and every count is capped, so malformed files yield `None`, never a panic.

const MAX_PE_BYTES: usize = 256 * 1024 * 1024;
const MAX_SECTIONS: usize = 96;
const MAX_DIR_ENTRIES: usize = 512;
const MAX_VISITED: usize = 4096;
const MAX_ICONS: usize = 256;
const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;

fn u16_at(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

struct Section {
    vaddr: u32,
    vsize: u32,
    raw_ptr: u32,
}

fn rva_to_off(sections: &[Section], rva: u32) -> Option<usize> {
    for s in sections {
        if rva >= s.vaddr && rva < s.vaddr.saturating_add(s.vsize) {
            return (s.raw_ptr as usize).checked_add((rva - s.vaddr) as usize);
        }
    }
    None
}

/// One resource directory entry: (id, target). The high bit of `target`
/// marks a subdirectory; otherwise it points at a data entry. Named
/// entries are returned with their raw name offset as id and are filtered
/// out by callers that only accept numeric ids.
fn dir_entries(data: &[u8], off: usize) -> Option<Vec<(u32, bool, u32)>> {
    let named = u16_at(data, off.checked_add(12)?)? as usize;
    let ids = u16_at(data, off.checked_add(14)?)? as usize;
    let count = named.checked_add(ids)?;
    if count > MAX_DIR_ENTRIES {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let eoff = off.checked_add(16)?.checked_add(i.checked_mul(8)?)?;
        let name = u32_at(data, eoff)?;
        let target = u32_at(data, eoff.checked_add(4)?)?;
        out.push((name & 0x7fff_ffff, name & 0x8000_0000 != 0, target));
    }
    Some(out)
}

fn data_blob<'a>(
    data: &'a [u8],
    sections: &[Section],
    rsrc_off: usize,
    target: u32,
) -> Option<&'a [u8]> {
    let off = rsrc_off.checked_add((target & 0x7fff_ffff) as usize)?;
    let rva = u32_at(data, off)?;
    let size = u32_at(data, off.checked_add(4)?)? as usize;
    if size > MAX_IMAGE_BYTES {
        return None;
    }
    let start = rva_to_off(sections, rva)?;
    data.get(start..start.checked_add(size)?)
}

/// Extract the largest icon group from a PE executable as `.ico` bytes.
pub fn extract_exe_icon(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 0x40 || data.len() > MAX_PE_BYTES || &data[0..2] != b"MZ" {
        return None;
    }
    let pe_off = u32_at(data, 0x3c)? as usize;
    if data.get(pe_off..pe_off.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let coff = pe_off.checked_add(4)?;
    let n_sections = u16_at(data, coff.checked_add(2)?)? as usize;
    if n_sections == 0 || n_sections > MAX_SECTIONS {
        return None;
    }
    let opt_size = u16_at(data, coff.checked_add(16)?)? as usize;
    let opt = coff.checked_add(20)?;
    let magic = u16_at(data, opt)?;
    let dir_base = opt.checked_add(match magic {
        0x20b => 112, // PE32+
        0x10b => 96,  // PE32
        _ => return None,
    })?;
    // Resource directory is data-directory index 2 (offset 16).
    if dir_base.checked_add(24)? > opt.checked_add(opt_size)? {
        return None;
    }
    let rsrc_rva = u32_at(data, dir_base.checked_add(16)?)?;
    if rsrc_rva == 0 {
        return None;
    }
    let sec_off = opt.checked_add(opt_size)?;
    let mut sections = Vec::with_capacity(n_sections);
    for i in 0..n_sections {
        let off = sec_off.checked_add(i.checked_mul(40)?)?;
        let vsize = u32_at(data, off.checked_add(8)?)?;
        let vaddr = u32_at(data, off.checked_add(12)?)?;
        let raw_size = u32_at(data, off.checked_add(16)?)?;
        let raw_ptr = u32_at(data, off.checked_add(20)?)?;
        sections.push(Section {
            vaddr,
            vsize: vsize.max(raw_size),
            raw_ptr,
        });
    }
    let rsrc_off = rva_to_off(&sections, rsrc_rva)?;

    // Walk type -> name -> language. RT_ICON = 3, RT_GROUP_ICON = 14.
    let mut icons: Vec<(u32, &[u8])> = Vec::new();
    let mut groups: Vec<&[u8]> = Vec::new();
    let mut visited = 0usize;
    for (type_id, named, target) in dir_entries(data, rsrc_off)? {
        if named || (type_id != 3 && type_id != 14) || target & 0x8000_0000 == 0 {
            continue;
        }
        let name_dir = rsrc_off.checked_add((target & 0x7fff_ffff) as usize)?;
        for (name_id, _named, sub) in dir_entries(data, name_dir)? {
            visited += 1;
            if visited > MAX_VISITED || sub & 0x8000_0000 == 0 {
                continue;
            }
            let lang_dir = rsrc_off.checked_add((sub & 0x7fff_ffff) as usize)?;
            for (_lang, _n, leaf) in dir_entries(data, lang_dir)? {
                visited += 1;
                if visited > MAX_VISITED || leaf & 0x8000_0000 != 0 {
                    continue;
                }
                if let Some(blob) = data_blob(data, &sections, rsrc_off, leaf) {
                    if type_id == 14 {
                        if groups.len() < MAX_ICONS {
                            groups.push(blob);
                        }
                    } else if icons.len() < MAX_ICONS {
                        icons.push((name_id, blob));
                    }
                }
            }
        }
    }

    // Pick the group whose largest image has the biggest area.
    struct IconEntry<'a> {
        width: u32,
        height: u32,
        colors: u8,
        planes: u16,
        bitcount: u16,
        image: &'a [u8],
    }
    let mut best: Vec<IconEntry> = Vec::new();
    let mut best_area = 0u32;
    for group in groups {
        if group.len() < 6 {
            continue;
        }
        let count = match u16_at(group, 4) {
            Some(c) => (c as usize).min(MAX_ICONS),
            None => continue,
        };
        let mut entries = Vec::new();
        for i in 0..count {
            let off = 6 + i * 14;
            let rec = match group.get(off..off + 14) {
                Some(r) => r,
                None => break,
            };
            let icon_id = u16::from_le_bytes([rec[12], rec[13]]) as u32;
            let image = match icons.iter().find(|(id, _)| *id == icon_id) {
                Some((_, img)) if !img.is_empty() => *img,
                _ => continue,
            };
            entries.push(IconEntry {
                width: if rec[0] == 0 { 256 } else { rec[0] as u32 },
                height: if rec[1] == 0 { 256 } else { rec[1] as u32 },
                colors: rec[2],
                planes: u16::from_le_bytes([rec[4], rec[5]]),
                bitcount: u16::from_le_bytes([rec[6], rec[7]]),
                image,
            });
        }
        let area = entries
            .iter()
            .map(|e| e.width * e.height)
            .max()
            .unwrap_or(0);
        if !entries.is_empty() && area > best_area {
            best_area = area;
            best = entries;
        }
    }
    if best.is_empty() {
        return None;
    }
    best.sort_by_key(|e| std::cmp::Reverse(e.width * e.height));
    let total: usize = best.iter().map(|e| e.image.len()).sum();
    if total > MAX_OUTPUT_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(6 + 16 * best.len() + total);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(best.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * best.len();
    for e in &best {
        out.push((e.width % 256) as u8);
        out.push((e.height % 256) as u8);
        out.push(e.colors);
        out.push(0);
        out.extend_from_slice(&e.planes.to_le_bytes());
        out.extend_from_slice(&e.bitcount.to_le_bytes());
        out.extend_from_slice(&(e.image.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += e.image.len();
    }
    for e in &best {
        out.extend_from_slice(e.image);
    }
    Some(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeImports {
    /// "x86", "x64" or "arm64" from the COFF machine type.
    pub arch: Option<&'static str>,
    /// Imported DLL names, lowercased, de-duplicated, sorted.
    pub dlls: Vec<String>,
}

fn c_string(data: &[u8], off: usize) -> Option<String> {
    let slice = data.get(off..off.saturating_add(512).min(data.len()))?;
    let end = slice.iter().position(|b| *b == 0)?;
    let text = std::str::from_utf8(&slice[..end]).ok()?;
    Some(text.to_ascii_lowercase())
}

/// Parse the PE import directory: machine architecture plus imported
/// DLL names. Hostile-input safe like the icon parser: bounded reads,
/// capped counts, `None` on malformed files.
pub fn pe_imports(data: &[u8]) -> Option<PeImports> {
    if data.len() < 0x40 || data.len() > MAX_PE_BYTES || &data[0..2] != b"MZ" {
        return None;
    }
    let pe_off = u32_at(data, 0x3c)? as usize;
    if data.get(pe_off..pe_off.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let coff = pe_off.checked_add(4)?;
    let machine = u16_at(data, coff)?;
    let arch = match machine {
        0x14c => Some("x86"),
        0x8664 => Some("x64"),
        0xaa64 => Some("arm64"),
        _ => None,
    };
    let n_sections = u16_at(data, coff.checked_add(2)?)? as usize;
    if n_sections == 0 || n_sections > MAX_SECTIONS {
        return None;
    }
    let opt_size = u16_at(data, coff.checked_add(16)?)? as usize;
    let opt = coff.checked_add(20)?;
    let magic = u16_at(data, opt)?;
    let dir_base = opt.checked_add(match magic {
        0x20b => 112,
        0x10b => 96,
        _ => return None,
    })?;
    if dir_base.checked_add(16)? > opt.checked_add(opt_size)? {
        return None;
    }
    // Import directory is data-directory index 1 (offset 8).
    let import_rva = u32_at(data, dir_base.checked_add(8)?)?;
    let sec_off = opt.checked_add(opt_size)?;
    let mut sections = Vec::with_capacity(n_sections);
    for i in 0..n_sections {
        let off = sec_off.checked_add(i.checked_mul(40)?)?;
        let vsize = u32_at(data, off.checked_add(8)?)?;
        let vaddr = u32_at(data, off.checked_add(12)?)?;
        let raw_size = u32_at(data, off.checked_add(16)?)?;
        let raw_ptr = u32_at(data, off.checked_add(20)?)?;
        sections.push(Section {
            vaddr,
            vsize: vsize.max(raw_size),
            raw_ptr,
        });
    }
    let mut dlls = std::collections::BTreeSet::new();
    if import_rva != 0 {
        let mut desc = rva_to_off(&sections, import_rva)?;
        for _ in 0..512 {
            let name_rva = u32_at(data, desc.checked_add(12)?)?;
            let first_thunk = u32_at(data, desc.checked_add(16)?)?;
            if name_rva == 0 && first_thunk == 0 {
                break;
            }
            if name_rva != 0 {
                if let Some(off) = rva_to_off(&sections, name_rva) {
                    if let Some(name) = c_string(data, off) {
                        if name.ends_with(".dll") && name.len() > 4 {
                            dlls.insert(name);
                        }
                    }
                }
            }
            desc = desc.checked_add(20)?;
        }
    }
    Some(PeImports {
        arch,
        dlls: dlls.into_iter().collect(),
    })
}

/// Read at most 256 MiB of `path` and parse its imports.
pub fn pe_imports_file(path: &std::path::Path) -> Option<PeImports> {
    use std::io::Read;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_PE_BYTES as u64 {
        return None;
    }
    let mut data = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)
        .ok()?
        .read_to_end(&mut data)
        .ok()?;
    pe_imports(&data)
}
