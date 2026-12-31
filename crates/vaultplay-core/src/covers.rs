//! Cover art: image structure validation, Steam capsule lookup (exact
//! title match only) and a capped HTTPS fetch. Network failures are
//! transient errors, distinct from "no match", so callers do not mark a
//! retry cooldown for a flaky connection. A definitive HTTP 404 for every
//! capsule candidate is a no-match, not a transient failure.

use crate::{normalize_game_name, Error, Result};
use std::io::Read;
use std::path::Path;

/// Hard cap for any single Steam response (search JSON or image).
pub const STEAM_RESPONSE_CAP: usize = 2 * 1024 * 1024;
/// Hard cap for a stored cover image.
pub const COVER_CAP: usize = 8 * 1024 * 1024;
const MAX_DIMENSION: u32 = 16_384;
const MAX_PIXELS: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageKind {
    Jpeg,
    Png,
    Webp,
    Ico,
}

pub(crate) fn image_kind(bytes: &[u8]) -> Option<ImageKind> {
    if bytes.len() >= 3 && &bytes[0..3] == b"\xff\xd8\xff" {
        Some(ImageKind::Jpeg)
    } else if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        Some(ImageKind::Png)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageKind::Webp)
    } else if bytes.len() >= 4 && &bytes[0..4] == b"\0\0\x01\0" {
        Some(ImageKind::Ico)
    } else {
        None
    }
}

fn dims_ok(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_DIMENSION
        && height <= MAX_DIMENSION
        && (width as u64) * (height as u64) <= MAX_PIXELS
}

fn be32(bytes: &[u8], off: usize) -> Option<u32> {
    let b = bytes.get(off..off + 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn le16(bytes: &[u8], off: usize) -> Option<u16> {
    let b = bytes.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn le32(bytes: &[u8], off: usize) -> Option<u32> {
    let b = bytes.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Parse image dimensions from the header. `bytes` may be only the head
/// of a larger file; completeness is checked separately.
pub(crate) fn image_dimensions(bytes: &[u8]) -> Option<(ImageKind, u32, u32)> {
    match image_kind(bytes)? {
        ImageKind::Png => {
            // Signature, then IHDR chunk: length 13, "IHDR", w, h.
            if be32(bytes, 8)? != 13 || bytes.get(12..16)? != b"IHDR" {
                return None;
            }
            let (w, h) = (be32(bytes, 16)?, be32(bytes, 20)?);
            dims_ok(w, h).then_some((ImageKind::Png, w, h))
        }
        ImageKind::Jpeg => {
            // Walk marker segments until a start-of-frame (SOF0/1/2) or
            // start-of-scan. A magic-only or truncated header fails.
            let mut off = 2usize;
            loop {
                if *bytes.get(off)? != 0xff {
                    return None;
                }
                let mut marker = *bytes.get(off + 1)?;
                let mut marker_off = off;
                while marker == 0xff {
                    // Fill bytes before a marker.
                    marker_off += 1;
                    marker = *bytes.get(marker_off + 1)?;
                }
                off = marker_off;
                match marker {
                    0xd8 => return None,        // repeated SOI
                    0xd9 | 0xda => return None, // EOI/SOS before any SOF
                    0x01 | 0xd0..=0xd7 => {
                        off += 2; // standalone markers, no length
                    }
                    _ => {
                        let len = u16::from_be_bytes([*bytes.get(off + 2)?, *bytes.get(off + 3)?])
                            as usize;
                        if len < 2 {
                            return None;
                        }
                        if matches!(marker, 0xc0..=0xc2) {
                            if len < 7 {
                                return None;
                            }
                            let h = u16::from_be_bytes([*bytes.get(off + 5)?, *bytes.get(off + 6)?])
                                as u32;
                            let w = u16::from_be_bytes([*bytes.get(off + 7)?, *bytes.get(off + 8)?])
                                as u32;
                            return dims_ok(w, h).then_some((ImageKind::Jpeg, w, h));
                        }
                        off = off.checked_add(2 + len)?;
                    }
                }
            }
        }
        ImageKind::Webp => {
            let chunk: [u8; 4] = bytes.get(12..16)?.try_into().ok()?;
            let (w, h) = match &chunk {
                b"VP8X" => {
                    // Flags/reserved (4), then 24-bit LE (w-1), (h-1).
                    let w = le32(bytes, 24)? & 0x00ff_ffff;
                    let h = le32(bytes, 27)? & 0x00ff_ffff;
                    (w + 1, h + 1)
                }
                b"VP8L" => {
                    if *bytes.get(20)? != 0x2f {
                        return None;
                    }
                    let bits = le32(bytes, 21)?;
                    ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
                }
                b"VP8 " => {
                    // Frame tag (3), start code 9d 01 2a, scale/dims.
                    if bytes.get(23..26)? != b"\x9d\x01\x2a" {
                        return None;
                    }
                    let w = (le16(bytes, 26)? & 0x3fff) as u32;
                    let h = (le16(bytes, 28)? & 0x3fff) as u32;
                    (w, h)
                }
                _ => return None,
            };
            dims_ok(w, h).then_some((ImageKind::Webp, w, h))
        }
        ImageKind::Ico => {
            let count = le16(bytes, 4)? as usize;
            if count == 0 || count > 256 {
                return None;
            }
            let mut best = (0u32, 0u32);
            for i in 0..count {
                let off = 6 + i * 16;
                let entry = bytes.get(off..off + 16)?;
                let w = if entry[0] == 0 { 256 } else { entry[0] as u32 };
                let h = if entry[1] == 0 { 256 } else { entry[1] as u32 };
                if w * h > best.0 * best.1 {
                    best = (w, h);
                }
            }
            dims_ok(best.0, best.1).then_some((ImageKind::Ico, best.0, best.1))
        }
    }
}

/// Full structural validation of image bytes being stored: header,
/// dimensions, size cap and completeness (EOI/IEND/RIFF size/ICO entry
/// bounds), so a truncated magic-only file is rejected.
pub(crate) fn valid_image_bytes(bytes: &[u8]) -> Option<ImageKind> {
    if bytes.is_empty() || bytes.len() > COVER_CAP {
        return None;
    }
    let (kind, _, _) = image_dimensions(bytes)?;
    let complete = match kind {
        ImageKind::Jpeg => bytes.len() >= 4 && &bytes[bytes.len() - 2..] == b"\xff\xd9",
        ImageKind::Png => {
            bytes.len() >= 45
                && &bytes[bytes.len() - 12..] == b"\x00\x00\x00\x00IEND\xae\x42\x60\x82"
        }
        ImageKind::Webp => {
            le32(bytes, 4).map(|riff| riff as usize + 8 == bytes.len()) == Some(true)
        }
        ImageKind::Ico => {
            let count = le16(bytes, 4).unwrap_or(0) as usize;
            count > 0
                && (0..count).all(|i| {
                    let off = 6 + i * 16;
                    match (le32(bytes, off + 8), le32(bytes, off + 12)) {
                        (Some(size), Some(offset)) => {
                            size > 0
                                && (offset as usize)
                                    .checked_add(size as usize)
                                    .map(|end| end <= bytes.len())
                                    .unwrap_or(false)
                        }
                        _ => false,
                    }
                })
        }
    };
    complete.then_some(kind)
}

/// A cover file is usable only if it is a regular file (never a FIFO,
/// device or directory: opening those could block), within the size
/// cap, with a structurally valid header/dimensions and the expected
/// completeness tail. A broken file must not block fallbacks.
pub(crate) fn valid_image_file(path: &Path) -> bool {
    // metadata() follows symlinks: a symlink to a FIFO is still a FIFO.
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return false,
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > COVER_CAP as u64 {
        return false;
    }
    let size = meta.len() as usize;
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    if size <= 256 * 1024 {
        let mut bytes = Vec::with_capacity(size);
        return file.read_to_end(&mut bytes).is_ok() && valid_image_bytes(&bytes).is_some();
    }
    // Large file: validate header from the head and completeness from
    // the tail instead of reading the whole cover on every refresh.
    use std::io::{Seek, SeekFrom};
    let mut head = vec![0u8; 64 * 1024];
    if file.read_exact(&mut head).is_err() {
        return false;
    }
    let (kind, _, _) = match image_dimensions(&head) {
        Some(dims) => dims,
        None => return false,
    };
    match kind {
        ImageKind::Webp => le32(&head, 4).map(|riff| riff as usize + 8 == size) == Some(true),
        ImageKind::Ico => {
            // Entry table lives in the head; bounds against real size.
            let count = le16(&head, 4).unwrap_or(0) as usize;
            count > 0
                && (0..count).all(|i| {
                    let off = 6 + i * 16;
                    match (le32(&head, off + 8), le32(&head, off + 12)) {
                        (Some(sz), Some(offset)) => {
                            sz > 0
                                && (offset as usize)
                                    .checked_add(sz as usize)
                                    .map(|end| end <= size)
                                    .unwrap_or(false)
                        }
                        _ => false,
                    }
                })
        }
        ImageKind::Jpeg | ImageKind::Png => {
            let tail_len = if kind == ImageKind::Jpeg { 2 } else { 12 };
            if file.seek(SeekFrom::End(-(tail_len as i64))).is_err() {
                return false;
            }
            let mut tail = vec![0u8; tail_len];
            if file.read_exact(&mut tail).is_err() {
                return false;
            }
            if kind == ImageKind::Jpeg {
                tail.as_slice() == b"\xff\xd9"
            } else {
                tail.as_slice() == b"\x00\x00\x00\x00IEND\xae\x42\x60\x82"
            }
        }
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Read at most `cap` bytes; one byte more is an error. The cap is
/// enforced during the read, so a chunked/lying response cannot make
/// the buffer grow past `cap + 1` (seam for tests).
pub(crate) fn read_capped(reader: &mut dyn Read, cap: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(cap.min(64 * 1024));
    let mut chunk = [0u8; 8192];
    loop {
        let want = (cap + 1).saturating_sub(out.len()).min(chunk.len());
        if want == 0 {
            return Err(Error::msg(format!("cover response exceeds {cap} byte cap")));
        }
        match reader.read(&mut chunk[..want]) {
            Ok(0) => return Ok(out),
            Ok(n) => {
                out.extend_from_slice(&chunk[..n]);
                if out.len() > cap {
                    return Err(Error::msg(format!("cover response exceeds {cap} byte cap")));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::msg(format!("cover fetch failed: {e}"))),
        }
    }
}

/// Fetch `url` over HTTPS with an 8s global timeout, refusing bodies
/// larger than `cap` bytes. The body is streamed with a hard cap while
/// reading (curl's `--max-filesize` alone does not bound chunked
/// responses), redirects may only stay on HTTPS, and an HTTP error
/// status is reported as [`Error::HttpStatus`] so callers can tell a
/// definitive 404 from a transport failure.
pub fn fetch_url_capped(url: &str, cap: usize) -> Result<Vec<u8>> {
    if !url.starts_with("https://") {
        return Err(Error::msg(format!("refusing non-HTTPS cover URL: {url}")));
    }
    // System curl instead of a bundled TLS stack: the lookup is opt-in
    // and rare, and dropping rustls/aws-lc keeps the binary and idle
    // memory down. argv only, no shell. `%{http_code}` is written to
    // stderr so stdout stays the pure body for streaming.
    let mut child = std::process::Command::new("curl")
        .args([
            "-sSL",
            "--max-time",
            "8",
            "--max-filesize",
            &cap.saturating_add(1).to_string(),
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "-w",
            "%{stderr}%{http_code}",
            url,
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| Error::msg(format!("cover fetch failed: cannot run curl: {e}")))?;
    // Drain stderr on a thread so a chatty curl cannot deadlock us.
    let stderr_thread = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.by_ref().take(4096).read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        })
    });
    let body = match child.stdout.take() {
        Some(mut stdout) => read_capped(&mut stdout, cap),
        None => Err(Error::msg("cover fetch failed: no curl stdout")),
    };
    if body.is_err() {
        let _ = child.kill();
    }
    let status = child
        .wait()
        .map_err(|e| Error::msg(format!("cover fetch failed: {e}")))?;
    let stderr = stderr_thread
        .and_then(|t| t.join().ok())
        .unwrap_or_default();
    // The write-out code is the last three digits curl printed.
    let http_code: Option<u16> = stderr
        .trim_end()
        .get(stderr.trim_end().len().saturating_sub(3)..)
        .and_then(|tail| tail.parse().ok());
    if let Some(code) = http_code {
        if code >= 400 {
            return Err(Error::HttpStatus(code));
        }
    }
    let body = body?;
    if !status.success() {
        let detail: String = stderr.chars().take(200).collect();
        return Err(Error::msg(format!(
            "cover fetch failed: curl exited with {status}: {}",
            detail.trim()
        )));
    }
    Ok(body)
}

/// Look up a Steam capsule for `name` using `fetch` for every request.
/// Only an exact normalized-title match is accepted: a wrong edition is
/// worse than no cover. `Ok(None)` means no match (including every
/// capsule candidate answering a definitive 404); `Err` means the
/// lookup itself failed (transport, malformed response, oversized) and
/// may be retried later. An empty/un-normalizable name never reaches
/// the network. Prefer `Library::find_steam_cover_for`, which also
/// enforces the opt-in setting and the retry cooldown.
pub fn find_steam_cover(
    name: &str,
    fetch: &dyn Fn(&str) -> Result<Vec<u8>>,
) -> Result<Option<(Vec<u8>, String)>> {
    let wanted = normalize_game_name(name);
    if wanted.is_empty() {
        return Ok(None);
    }
    let search_url = format!(
        "https://store.steampowered.com/api/storesearch/?term={}&cc=US&l=english",
        url_encode(name)
    );
    let raw = fetch(&search_url)?;
    if raw.len() > STEAM_RESPONSE_CAP {
        return Err(Error::msg("Steam search response exceeds size cap"));
    }
    let data: serde_json::Value = serde_json::from_slice(&raw)
        .map_err(|e| Error::msg(format!("invalid Steam search response: {e}")))?;
    // A response without an items array is malformed, not "no match":
    // it must not start the 7-day no-match cooldown.
    let items = match data.get("items").and_then(|v| v.as_array()) {
        Some(items) => items,
        None => {
            return Err(Error::msg(
                "invalid Steam search response: missing items array",
            ))
        }
    };
    let mut app_id: Option<u64> = None;
    for item in items {
        let item_name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if normalize_game_name(item_name) != wanted {
            continue;
        }
        // Accept a numeric id, or a string of digits; anything else is
        // not interpolated into a URL. An exact-title item with an
        // unusable id is a malformed response, not a no-match.
        let id = match item.get("id") {
            Some(serde_json::Value::Number(n)) => n.as_u64(),
            Some(serde_json::Value::String(s))
                if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) =>
            {
                s.parse::<u64>().ok()
            }
            _ => None,
        };
        match id.filter(|id| *id > 0) {
            Some(id) => {
                app_id = Some(id);
                break;
            }
            None => {
                return Err(Error::msg(
                    "invalid Steam search response: exact match without a valid app id",
                ))
            }
        }
    }
    let app_id = match app_id {
        Some(id) => id,
        None => return Ok(None),
    };
    let mut last_err: Option<Error> = None;
    let mut saw_definitive_miss = false;
    for filename in [
        "library_600x900_2x.jpg",
        "library_600x900.jpg",
        "capsule_616x353.jpg",
        "header.jpg",
    ] {
        let url = format!("https://cdn.akamai.steamstatic.com/steam/apps/{app_id}/{filename}");
        match fetch(&url) {
            Ok(blob) => {
                if blob.len() > STEAM_RESPONSE_CAP {
                    return Err(Error::msg("Steam cover response exceeds size cap"));
                }
                if blob.len() > 8000 && valid_image_bytes(&blob) == Some(ImageKind::Jpeg) {
                    return Ok(Some((blob, url)));
                }
                // Fetched but unusable (placeholder/error page): the
                // server answered, so this candidate definitively has
                // no usable capsule; try the next one.
                saw_definitive_miss = true;
            }
            Err(Error::HttpStatus(404)) => {
                // Definitive: this candidate does not exist.
                saw_definitive_miss = true;
            }
            Err(e) => last_err = Some(e),
        }
    }
    match last_err {
        // At least one candidate failed at the transport level and no
        // candidate produced a cover: transient, retry later. A mix of
        // 404s and transport errors is still transient.
        Some(e) => Err(e),
        None if saw_definitive_miss => Ok(None),
        None => Ok(None),
    }
}
