//! Privilege boundary for EasyTier rooms.
//!
//! Everything that touches file capabilities lives here: the
//! pinned EasyTier release table, the root grant run through
//! pkexec, and the caller authentication for the
//! `CAP_NET_RAW`-carrying room helper.
//!
//! Rules that do not bend:
//! - Only the pinned EasyTier binary (exact version, exact
//!   SHA-256 of the extracted `easytier-core`/`easytier-cli`)
//!   ever receives `CAP_NET_ADMIN`. Environment/PATH overrides are
//!   accepted only when their bytes match the pin; the root grant
//!   re-verifies the hash on the open file descriptor and never
//!   executes the target to ask its version.
//! - The grant validates both targets and every ancestor
//!   directory through `openat`/`O_NOFOLLOW` file descriptors
//!   (owner, mode, setuid/setgid, ACLs, hardlink count) before
//!   granting anything, grants with `fsetxattr` on those same
//!   descriptors, and on failure restores the exact prior
//!   capability xattrs and mode instead of erasing them.
//! - A file capability applies to whoever executes the binary,
//!   so the granted `easytier-core` is chmodded `0700` (invoking
//!   user only) and the helper authenticates its caller: when
//!   the helper process actually holds `CAP_NET_RAW`, the real
//!   uid must be on the root-owned authorized-uid list written
//!   by the grant. Other local users cannot borrow the
//!   capability. `contained-exec` needs no capability and drops
//!   all of them before exec.

use std::ffi::CString;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::path::{Component, Path, PathBuf};

use crate::{err, ExecError, Result};

/// Pinned official EasyTier release. Bump deliberately: update
/// the version, both zip checksums and the extracted-binary
/// checksums from the GitHub release assets (verify the zip
/// against its checksum first, then hash the extracted files),
/// update the Windows table in `vaultplay-windows`, then re-run
/// the two-node room test (docs/multiplayer.md).
pub const EASYTIER_VERSION: &str = "2.6.4";

#[derive(Clone, Copy, Debug)]
pub struct EasytierPin {
    pub arch: &'static str,
    pub url: &'static str,
    pub zip_sha256: &'static str,
    pub core_sha256: &'static str,
    pub cli_sha256: &'static str,
}

pub const EASYTIER_PINS: [EasytierPin; 2] = [
    EasytierPin {
        arch: "x86_64",
        url: "https://github.com/EasyTier/EasyTier/releases/download/v2.6.4/easytier-linux-x86_64-v2.6.4.zip",
        zip_sha256: "61b659eaedba658fa66fe47d17e1426cdd77e5d02fa15fed447bb4357c09dfd6",
        core_sha256: "35b854e0c5853c02733870488c977200f6aa06d09c08d5dc7f9f9e150e7be8d5",
        cli_sha256: "8da66644ec50dcf618fccf76780991f52dfbe2939797abc0efe0ef4d4c4d3383",
    },
    EasytierPin {
        arch: "aarch64",
        url: "https://github.com/EasyTier/EasyTier/releases/download/v2.6.4/easytier-linux-aarch64-v2.6.4.zip",
        zip_sha256: "f533ec25a7ea714e09f645615012200278058525795cc3bb690ff011aec1a70f",
        core_sha256: "7bd504e87cad52edacb9ea84ece7397d0afb911101de623a3dfc4a4dbd9e6bb6",
        cli_sha256: "11cd0c957e41057a49e2580ce6490d7bef8bde0a04602e5bd80a4b17cb30b984",
    },
];

pub fn easytier_pin() -> Option<&'static EasytierPin> {
    EASYTIER_PINS
        .iter()
        .find(|pin| pin.arch == std::env::consts::ARCH)
}

/// The version string a pinned binary reports (`2.6.4` or
/// `2.6.4-<git>`). Anything else is not the pinned release.
pub fn version_matches_pin(reported: &str) -> bool {
    reported == EASYTIER_VERSION
        || reported
            .strip_prefix(EASYTIER_VERSION)
            .map(|rest| rest.starts_with('-'))
            .unwrap_or(false)
}

pub fn sha256_reader(reader: &mut impl Read) -> Result<String> {
    let mut hasher = vaultplay_core::sha256::Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|e| ExecError::Message(format!("cannot read file to hash: {e}")))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| crate::io_error("cannot read file", path, &e))?;
    sha256_reader(&mut file)
}

fn sha256_fd(file: &std::fs::File) -> Result<String> {
    let mut file = file
        .try_clone()
        .map_err(|e| ExecError::Message(format!("cannot clone file descriptor: {e}")))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| ExecError::Message(format!("cannot seek file to hash: {e}")))?;
    sha256_reader(&mut file)
}

// ---------------------------------------------------------------------
// Authorized helper callers.
// ---------------------------------------------------------------------

/// Root-owned list of uids that completed the polkit grant, one
/// decimal uid per line. The helper consults it whenever it
/// actually holds CAP_NET_RAW.
pub const AUTHORIZED_UIDS_PATH: &str = "/etc/vaultplay/room-helper-authorized-uids";

pub fn parse_authorized_uids(text: &str) -> Result<Vec<u32>> {
    let mut uids = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let uid: u32 = line.parse().map_err(|_| {
            ExecError::Message(format!("invalid uid {line:?} in {AUTHORIZED_UIDS_PATH}"))
        })?;
        if uid == 0 {
            return err(format!(
                "uid 0 must not be listed in {AUTHORIZED_UIDS_PATH}"
            ));
        }
        if !uids.contains(&uid) {
            uids.push(uid);
        }
    }
    Ok(uids)
}

pub fn uid_is_authorized(uid: u32, list_text: &str) -> bool {
    uid != 0
        && parse_authorized_uids(list_text)
            .map(|uids| uids.contains(&uid))
            .unwrap_or(false)
}

/// Parse the `CapPrm:` line of /proc/self/status (hex mask).
pub fn parse_cap_prm(status: &str) -> Option<u64> {
    status.lines().find_map(|line| {
        line.strip_prefix("CapPrm:")
            .and_then(|rest| u64::from_str_radix(rest.trim(), 16).ok())
    })
}

fn process_permitted_caps() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| parse_cap_prm(&status))
        .unwrap_or(0)
}

/// Authenticate a caller of a privileged helper mode
/// (`reflect`). The check only bites when this process actually
/// holds CAP_NET_RAW in its permitted set — that is the
/// privilege being protected. Without the capability (tests,
/// degraded capture) there is nothing to borrow and the mode
/// runs unprivileged. With it, the real uid must be on the
/// root-owned authorized list written by the grant, the
/// effective uid must equal the real uid (never setuid/root),
/// and the list file itself must be root-owned and not writable
/// by group/other.
pub fn authorize_helper_caller() -> Result<()> {
    let ruid = unsafe { libc::getuid() };
    let euid = unsafe { libc::geteuid() };
    if euid != ruid || euid == 0 {
        return err("room helper must run as the invoking user, not setuid/root");
    }
    if process_permitted_caps() & (1u64 << libc::CAP_NET_RAW) == 0 {
        return Ok(());
    }
    authorize_uid_against_file(ruid, Path::new(AUTHORIZED_UIDS_PATH), 0)
}

/// Is the current uid already on the authorized list? The
/// grant caller uses this to avoid skipping authorization when
/// the capabilities happen to be present already (manual setcap,
/// or another user's grant on a shared helper).
pub fn current_uid_is_authorized() -> bool {
    let uid = unsafe { libc::getuid() };
    authorize_uid_against_file(uid, Path::new(AUTHORIZED_UIDS_PATH), 0).is_ok()
}

fn authorize_uid_against_file(uid: u32, path: &Path, expected_owner: u32) -> Result<()> {
    let file = open_nofollow_read(path).map_err(|e| {
        ExecError::Message(format!(
            "cannot verify room helper authorization ({e}); \
             run the one-time permission grant first"
        ))
    })?;
    let meta = file
        .metadata()
        .map_err(|e| ExecError::Message(format!("{}: {e}", path.display())))?;
    if !meta.is_file()
        || meta.uid() != expected_owner
        || meta.mode() & 0o022 != 0
        || meta.nlink() != 1
    {
        return err(format!(
            "authorized-uid list {} is not a root-owned regular file; refusing",
            path.display()
        ));
    }
    let mut text = String::new();
    let mut file = file;
    file.read_to_string(&mut text)
        .map_err(|e| ExecError::Message(format!("{}: {e}", path.display())))?;
    if uid_is_authorized(uid, &text) {
        Ok(())
    } else {
        err(format!(
            "uid {uid} is not authorized to use the privileged room helper; \
             run the one-time permission grant as this user first"
        ))
    }
}

/// Drop every capability (effective, permitted, inheritable and
/// ambient). `contained-exec` needs none, so it sheds the file
/// capability before exec instead of carrying it into a gamescope
/// child.
pub fn drop_all_capabilities() -> Result<()> {
    #[repr(C)]
    struct CapHeader {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CapData {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    let header = CapHeader {
        version: 0x2008_0522, // _LINUX_CAPABILITY_VERSION_3
        pid: 0,
    };
    let data = [CapData::default(); 2];
    let rc = unsafe { libc::syscall(libc::SYS_capset, &header as *const CapHeader, data.as_ptr()) };
    if rc != 0 {
        return err(format!(
            "cannot drop capabilities: {}",
            std::io::Error::last_os_error()
        ));
    }
    // Ambient capabilities would survive exec; clear them too.
    // PR_CAP_AMBIENT = 47, PR_CAP_AMBIENT_CLEAR_ALL = 4.
    unsafe { libc::prctl(47, 4, 0, 0, 0) };
    Ok(())
}

// ---------------------------------------------------------------------
// POSIX ACL inspection.
// ---------------------------------------------------------------------

const ACL_USER_OBJ: u16 = 0x01;
const ACL_USER: u16 = 0x02;
const ACL_GROUP_OBJ: u16 = 0x04;
const ACL_GROUP: u16 = 0x08;
const ACL_MASK: u16 = 0x10;
const ACL_OTHER: u16 = 0x20;

/// Parse a `system.posix_acl_access` xattr value into
/// (tag, perm, id) entries. Pure, so it is unit-tested with
/// synthetic ACLs.
pub fn parse_posix_acl(data: &[u8]) -> Result<Vec<(u16, u16, u32)>> {
    if data.len() < 4 || (data.len() - 4) % 8 != 0 {
        return err("malformed POSIX ACL xattr");
    }
    let version = u32::from_ne_bytes(data[0..4].try_into().expect("4 bytes"));
    if version != 2 {
        return err(format!("unsupported POSIX ACL version {version}"));
    }
    let mut entries = Vec::new();
    for chunk in data[4..].as_chunks::<8>().0 {
        let tag = u16::from_ne_bytes(chunk[0..2].try_into().expect("2 bytes"));
        let perm = u16::from_ne_bytes(chunk[2..4].try_into().expect("2 bytes"));
        let id = u32::from_ne_bytes(chunk[4..8].try_into().expect("4 bytes"));
        if perm & !0o7 != 0 {
            return err("malformed POSIX ACL permission bits");
        }
        entries.push((tag, perm, id));
    }
    Ok(entries)
}

/// Does this ACL grant anything beyond the plain mode bits we
/// already validated? Named user/group entries with any
/// permission, and group/mask/other write, are all extra grants
/// a capability-bearing file must not carry: a named-user
/// execute entry would hand the capability to that user, and a
/// write entry would let them replace the binary.
pub fn acl_grants_extra(data: &[u8]) -> Result<bool> {
    acl_grants_extra_allowing(data, false)
}

/// `allow_other_write` is only for a root-owned sticky ancestor
/// directory (/tmp shape), where other-write cannot rename
/// another user's files.
fn acl_grants_extra_allowing(data: &[u8], allow_other_write: bool) -> Result<bool> {
    let mut seen_singletons: Vec<u16> = Vec::new();
    for (tag, perm, _id) in parse_posix_acl(data)? {
        match tag {
            ACL_USER_OBJ => {}
            ACL_USER | ACL_GROUP => {
                if perm != 0 {
                    return Ok(true);
                }
            }
            ACL_GROUP_OBJ | ACL_MASK => {
                if perm & 0o2 != 0 {
                    return Ok(true);
                }
            }
            ACL_OTHER => {
                if perm & 0o2 != 0 && !allow_other_write {
                    return Ok(true);
                }
            }
            _ => return err(format!("unknown POSIX ACL tag {tag:#x}")),
        }
        if matches!(tag, ACL_USER_OBJ | ACL_GROUP_OBJ | ACL_MASK | ACL_OTHER) {
            if seen_singletons.contains(&tag) {
                return err("duplicate POSIX ACL singleton entry");
            }
            seen_singletons.push(tag);
        }
    }
    Ok(false)
}

fn fgetxattr_bytes(fd: RawFd, name: &str) -> Result<Option<Vec<u8>>> {
    let c_name = CString::new(name).expect("static xattr name");
    let size = unsafe { libc::fgetxattr(fd, c_name.as_ptr(), std::ptr::null_mut(), 0) };
    if size < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENODATA) {
            return Ok(None);
        }
        return Err(ExecError::Message(format!(
            "cannot read xattr {name}: {error}"
        )));
    }
    let mut data = vec![0u8; size as usize];
    let len = unsafe {
        libc::fgetxattr(
            fd,
            c_name.as_ptr(),
            data.as_mut_ptr() as *mut libc::c_void,
            data.len(),
        )
    };
    if len < 0 {
        return Err(ExecError::Message(format!(
            "cannot read xattr {name}: {}",
            std::io::Error::last_os_error()
        )));
    }
    data.truncate(len as usize);
    Ok(Some(data))
}

fn check_acl_fd(fd: RawFd, path: &Path) -> Result<()> {
    check_acl_fd_allowing(fd, path, false)
}

fn check_acl_fd_allowing(fd: RawFd, path: &Path, allow_other_write: bool) -> Result<()> {
    match fgetxattr_bytes(fd, "system.posix_acl_access") {
        Ok(None) => Ok(()),
        Ok(Some(data)) => {
            if acl_grants_extra_allowing(&data, allow_other_write)? {
                err(format!(
                    "{} carries a POSIX ACL granting access beyond its mode; refusing",
                    path.display()
                ))
            } else {
                Ok(())
            }
        }
        // Filesystems without ACL support report ENOTSUP; the
        // mode bits are then the whole story. Anything else
        // fails closed.
        Err(e) if e.to_string().contains("Operation not supported") => Ok(()),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------------
// Grant target validation through openat/O_NOFOLLOW.
// ---------------------------------------------------------------------

fn open_nofollow_read(path: &Path) -> Result<std::fs::File> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| ExecError::Message("path contains NUL".to_string()))?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return err(format!(
            "cannot open {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    /// easytier-core: must belong to the invoking user exactly.
    /// A root-owned copy would hand CAP_NET_ADMIN to every local
    /// user who can execute it.
    EasytierCore { uid: u32 },
    /// The helper itself: root-owned, ancestors root-owned.
    Helper,
}

pub struct GrantTarget {
    pub path: PathBuf,
    pub file: std::fs::File,
    pub mode: u32,
    pub dev: u64,
    pub ino: u64,
    pub prior_capability: Option<Vec<u8>>,
}

/// Open a grant target component by component with
/// `openat(O_NOFOLLOW)`, validating every ancestor directory
/// (owner, group/other write, setuid/setgid, ACL) and the final
/// file (regular, single hardlink, owner, mode, ACL) on the
/// open descriptors. There is no symlink-swap window between
/// check and grant, and a writable ancestor cannot be used to
/// replace the target after validation.
fn open_grant_target(path: &Path, kind: TargetKind) -> Result<GrantTarget> {
    if !path.is_absolute() {
        return err(format!("grant path must be absolute: {}", path.display()));
    }
    let mut components: Vec<&std::ffi::OsStr> = Vec::new();
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => components.push(name),
            _ => {
                return err(format!(
                    "grant path must not contain . or ..: {}",
                    path.display()
                ))
            }
        }
    }
    let Some((file_name, ancestors)) = components.split_last() else {
        return err(format!("grant path names no file: {}", path.display()));
    };
    let ancestor_owner_ok = |owner: u32| match kind {
        TargetKind::EasytierCore { uid } => owner == uid || owner == 0,
        TargetKind::Helper => owner == 0,
    };
    let mut dir = {
        let fd = unsafe {
            libc::open(
                c"/".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return err(format!(
                "cannot open /: {}",
                std::io::Error::last_os_error()
            ));
        }
        unsafe { std::fs::File::from_raw_fd(fd) }
    };
    let mut walked = PathBuf::from("/");
    for name in ancestors {
        walked.push(name);
        let c_name = CString::new(name.as_bytes())
            .map_err(|_| ExecError::Message("path contains NUL".to_string()))?;
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return err(format!(
                "cannot open grant ancestor {}: {}",
                walked.display(),
                std::io::Error::last_os_error()
            ));
        }
        let next = unsafe { std::fs::File::from_raw_fd(fd) };
        let meta = next
            .metadata()
            .map_err(|e| ExecError::Message(format!("{}: {e}", walked.display())))?;
        if !meta.is_dir() || !ancestor_owner_ok(meta.uid()) {
            return err(format!(
                "grant ancestor {} is owned by uid {}, refusing",
                walked.display(),
                meta.uid()
            ));
        }
        if meta.mode() & 0o6000 != 0 {
            return err(format!(
                "grant ancestor {} is setuid/setgid, refusing",
                walked.display()
            ));
        }
        // Group/other-writable ancestors let someone else replace
        // the target. A root-owned sticky directory (/tmp shape)
        // is the one exception: only the file owner can rename.
        let sticky_root = meta.mode() & 0o1000 != 0 && meta.uid() == 0;
        if meta.mode() & 0o022 != 0 && !sticky_root {
            return err(format!(
                "grant ancestor {} is group/other-writable, refusing",
                walked.display()
            ));
        }
        check_acl_fd_allowing(next.as_raw_fd(), &walked, sticky_root)?;
        dir = next;
    }
    let c_name = CString::new(file_name.as_bytes())
        .map_err(|_| ExecError::Message("path contains NUL".to_string()))?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return err(format!(
            "cannot open grant target {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file
        .metadata()
        .map_err(|e| ExecError::Message(format!("{}: {e}", path.display())))?;
    if !meta.is_file() {
        return err(format!(
            "grant target is not a regular file: {}",
            path.display()
        ));
    }
    if meta.nlink() != 1 {
        return err(format!(
            "grant target {} has {} hardlinks; a capability would apply to every name",
            path.display(),
            meta.nlink()
        ));
    }
    match kind {
        TargetKind::EasytierCore { uid } if meta.uid() != uid => {
            return err(format!(
                "grant target {} is owned by uid {}, not the invoking user; \
                 a shared copy must not receive CAP_NET_ADMIN",
                path.display(),
                meta.uid()
            ));
        }
        TargetKind::Helper if meta.uid() != 0 => {
            return err(format!(
                "grant helper {} is owned by uid {}, not root",
                path.display(),
                meta.uid()
            ));
        }
        _ => {}
    }
    if meta.mode() & 0o7000 != 0 {
        return err(format!(
            "grant target {} is setuid/setgid/sticky, refusing",
            path.display()
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return err(format!(
            "grant target {} is group/other-writable, refusing",
            path.display()
        ));
    }
    if meta.mode() & 0o100 == 0 {
        return err(format!(
            "grant target {} is not owner-executable",
            path.display()
        ));
    }
    check_acl_fd(file.as_raw_fd(), path)?;
    let prior_capability = fgetxattr_bytes(file.as_raw_fd(), "security.capability")?;
    Ok(GrantTarget {
        path: path.to_path_buf(),
        mode: meta.mode() & 0o7777,
        dev: meta.dev(),
        ino: meta.ino(),
        file,
        prior_capability,
    })
}

/// Is this helper binary safe to run as root through pkexec and
/// to carry a file capability? Root-owned, single hardlink, no
/// setuid/setgid, not group/other-writable, no extra ACL
/// grants, and every ancestor directory root-owned and not
/// replaceable by an unprivileged process. A helper in
/// `~/.local/bin` fails this on purpose: pkexec must never
/// execute a user-writable binary as root.
pub fn helper_is_privileged(path: &Path) -> bool {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return false;
    };
    open_grant_target(&canonical, TargetKind::Helper).is_ok()
}

// ---------------------------------------------------------------------
// security.capability xattr.
// ---------------------------------------------------------------------

/// security.capability xattr, VFS revision 2:
/// magic_etc (revision | effective bit), permitted[2], inheritable[2].
fn capability_xattr(cap: i32) -> [u8; 20] {
    let mut data = [0u8; 20];
    let magic: u32 = 0x0200_0000 | 1; // revision 2, effective
    data[0..4].copy_from_slice(&magic.to_ne_bytes());
    if (0..64).contains(&cap) {
        let permitted: u64 = 1u64 << cap;
        data[4..8].copy_from_slice(&(permitted as u32).to_ne_bytes());
        data[8..12].copy_from_slice(&((permitted >> 32) as u32).to_ne_bytes());
    }
    data
}

/// Parse a security.capability xattr into
/// (permitted, inheritable, effective, rootid). Handles VFS
/// revisions 1 (12 bytes), 2 (20 bytes) and 3 (24 bytes, with
/// the user-namespace rootid).
pub fn parse_capability_xattr(data: &[u8]) -> Option<(u64, u64, bool, Option<u32>)> {
    if data.len() < 4 {
        return None;
    }
    let magic = u32::from_ne_bytes(data[0..4].try_into().ok()?);
    let effective = magic & 1 != 0;
    let word = |offset: usize| -> Option<u32> {
        data.get(offset..offset + 4)
            .map(|bytes| u32::from_ne_bytes(bytes.try_into().expect("4 bytes")))
    };
    match magic & 0xff00_0000 {
        0x0100_0000 => {
            if data.len() != 12 {
                return None;
            }
            Some((word(4)? as u64, word(8)? as u64, effective, None))
        }
        0x0200_0000 => {
            if data.len() != 20 {
                return None;
            }
            Some((
                word(4)? as u64 | ((word(8)? as u64) << 32),
                word(12)? as u64 | ((word(16)? as u64) << 32),
                effective,
                None,
            ))
        }
        0x0300_0000 => {
            if data.len() != 24 {
                return None;
            }
            Some((
                word(4)? as u64 | ((word(8)? as u64) << 32),
                word(12)? as u64 | ((word(16)? as u64) << 32),
                effective,
                Some(word(20)?),
            ))
        }
        _ => None,
    }
}

/// Exactly this capability, permitted and effective, nothing
/// inheritable, nothing else, and (revision 3) rooted in the
/// initial user namespace. A binary carrying extra capabilities
/// does not count as granted; the grant rewrites it to the exact
/// set.
pub fn capability_xattr_is_exact(data: &[u8], cap: i32) -> bool {
    if !(0..64).contains(&cap) {
        return false;
    }
    match parse_capability_xattr(data) {
        Some((permitted, inheritable, effective, rootid)) => {
            effective
                && permitted == (1u64 << cap)
                && inheritable == 0
                && rootid.map(|id| id == 0).unwrap_or(true)
        }
        None => false,
    }
}

/// Does this file carry exactly the given file capability?
/// Used for status/doctor without spawning getcap. Symlinks are
/// refused: the capability that matters is the one on the file
/// that will actually execute.
pub fn has_file_capability(path: &Path, cap: i32) -> bool {
    let Ok(file) = open_nofollow_read(path) else {
        return false;
    };
    match fgetxattr_bytes(file.as_raw_fd(), "security.capability") {
        Ok(Some(data)) => capability_xattr_is_exact(&data, cap),
        _ => false,
    }
}

fn fsetxattr_bytes(fd: RawFd, name: &str, data: &[u8]) -> std::io::Result<()> {
    let c_name = CString::new(name).expect("static xattr name");
    let rc = unsafe {
        libc::fsetxattr(
            fd,
            c_name.as_ptr(),
            data.as_ptr() as *const libc::c_void,
            data.len(),
            0,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn fremovexattr_name(fd: RawFd, name: &str) -> std::io::Result<()> {
    let c_name = CString::new(name).expect("static xattr name");
    let rc = unsafe { libc::fremovexattr(fd, c_name.as_ptr()) };
    if rc != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENODATA) {
            return Ok(());
        }
        return Err(error);
    }
    Ok(())
}

/// Restore a capability xattr to its exact prior value: rewrite
/// the old bytes when there were any, remove only when there
/// were none. Rollback must never erase a pre-existing grant.
fn restore_capability(fd: RawFd, prior: Option<&[u8]>) -> std::io::Result<()> {
    match prior {
        Some(data) => fsetxattr_bytes(fd, "security.capability", data),
        None => fremovexattr_name(fd, "security.capability"),
    }
}

// ---------------------------------------------------------------------
// The grant itself.
// ---------------------------------------------------------------------

/// Record `uid` on the authorized list (root, during grant).
/// The directory and file are created root-owned when absent
/// and validated (no symlink, root-owned, not group/other
/// writable, single hardlink) when present.
fn ensure_authorized_uid(uid: u32) -> Result<()> {
    ensure_authorized_uid_in(Path::new(AUTHORIZED_UIDS_PATH), uid, 0)
}

fn ensure_authorized_uid_in(path: &Path, uid: u32, expected_owner: u32) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| ExecError::Message("authorized-uid path has no parent".into()))?;
    match std::fs::create_dir(parent) {
        Ok(()) => {
            let _ = std::fs::set_permissions(
                parent,
                std::os::unix::fs::PermissionsExt::from_mode(0o755),
            );
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return err(format!("cannot create {}: {e}", parent.display())),
    }
    let dir_meta = std::fs::symlink_metadata(parent)
        .map_err(|e| ExecError::Message(format!("{}: {e}", parent.display())))?;
    if !dir_meta.is_dir()
        || dir_meta.file_type().is_symlink()
        || dir_meta.uid() != expected_owner
        || dir_meta.mode() & 0o022 != 0
    {
        return err(format!(
            "{} is not a root-owned directory; refusing",
            parent.display()
        ));
    }
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| ExecError::Message("path contains NUL".to_string()))?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o644,
        )
    };
    if fd < 0 {
        return err(format!(
            "cannot open {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file
        .metadata()
        .map_err(|e| ExecError::Message(format!("{}: {e}", path.display())))?;
    if !meta.is_file()
        || meta.uid() != expected_owner
        || meta.mode() & 0o022 != 0
        || meta.nlink() != 1
    {
        return err(format!(
            "{} is not a root-owned regular file; refusing",
            path.display()
        ));
    }
    // The helper reads this list as the invoking user, so the
    // mode must be exactly 0644 regardless of the grant's umask
    // (a group-only umask would lock the authorized user out).
    if unsafe { libc::fchmod(file.as_raw_fd(), 0o644) } != 0 {
        return err(format!(
            "cannot set permissions on {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| ExecError::Message(format!("{}: {e}", path.display())))?;
    let uids = parse_authorized_uids(&text)?;
    if !uids.contains(&uid) {
        file.seek(SeekFrom::End(0))
            .and_then(|_| writeln!(file, "{uid}"))
            .and_then(|_| file.sync_all())
            .map_err(|e| ExecError::Message(format!("cannot update {}: {e}", path.display())))?;
    }
    Ok(())
}

/// The mutating half of the grant, parameterized over its
/// operations so rollback is unit-tested with fakes: chmod the
/// core owner-only, set both capabilities, record the
/// authorized uid. Any failure restores the exact prior
/// capability xattrs and the prior core mode — a pre-existing
/// grant is never erased by a failed re-grant.
#[allow(clippy::too_many_arguments)]
fn apply_grant(
    prior_core_capability: Option<&[u8]>,
    prior_helper_capability: Option<&[u8]>,
    mut chmod_core: impl FnMut(u32) -> std::io::Result<()>,
    prior_core_mode: u32,
    mut set_helper_capability: impl FnMut() -> std::io::Result<()>,
    mut set_core_capability: impl FnMut() -> std::io::Result<()>,
    mut authorize: impl FnMut() -> Result<()>,
    mut restore_core_capability: impl FnMut(Option<&[u8]>) -> std::io::Result<()>,
    mut restore_helper_capability: impl FnMut(Option<&[u8]>) -> std::io::Result<()>,
) -> Result<()> {
    let attempt = (|| -> Result<()> {
        // chmod first: it can clear file capabilities, so the
        // capability is set after the mode is final. 0700 keeps
        // other local users from executing the capability at all.
        chmod_core(0o700).map_err(|e| {
            ExecError::Message(format!("cannot restrict easytier-core permissions: {e}"))
        })?;
        set_helper_capability().map_err(|e| {
            ExecError::Message(format!("cannot grant CAP_NET_RAW to the helper: {e}"))
        })?;
        set_core_capability().map_err(|e| {
            ExecError::Message(format!("cannot grant CAP_NET_ADMIN to easytier-core: {e}"))
        })?;
        authorize()
    })();
    if let Err(error) = attempt {
        // Mode first (chmod can clear capabilities), then the
        // exact prior xattrs.
        let _ = chmod_core(prior_core_mode);
        let _ = restore_core_capability(prior_core_capability);
        let _ = restore_helper_capability(prior_helper_capability);
        return Err(error);
    }
    Ok(())
}

/// Grant-mode entry for the helper binary (run through pkexec
/// as root): set exactly one file capability on each of the two
/// binaries and authorize the invoking uid for the helper.
/// This is the whole privilege surface of room mode:
/// easytier-core gets CAP_NET_ADMIN (create the TUN), the
/// reflector helper gets CAP_NET_RAW (capture broadcast, spoof
/// reinject source). The game and the VaultPlay UI never get
/// capabilities.
///
/// Hardening, because this runs as root on paths named by an
/// unprivileged caller:
/// - The helper itself must be root-owned and not replaceable
///   by the invoking user (`helper_is_privileged` on
///   `/proc/self/exe`); pkexec executing a user-writable binary
///   would be a root code execution hole behind a
///   plausible-looking prompt.
/// - The helper target must be this very executable (same
///   device and inode), and the EasyTier target must be the
///   pinned release: name, owner, ancestors, mode, ACLs,
///   hardlinks, and the SHA-256 of both `easytier-core` and its
///   sibling `easytier-cli` verified on the open descriptors.
///   The target is never executed as root to ask its version;
///   the hash pin identifies the exact 2.6.4 build.
/// - All validation happens before anything is granted, and a
///   failed grant restores the prior state exactly.
pub fn grant_capabilities(easytier_core: &Path, helper: &Path) -> Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        return err("grant must run as root through pkexec");
    }
    let uid: u32 = std::env::var("PKEXEC_UID")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|uid| *uid != 0)
        .ok_or_else(|| ExecError::Message("PKEXEC_UID missing".to_string()))?;
    let pin = easytier_pin().ok_or_else(|| {
        ExecError::Message(format!(
            "no pinned EasyTier build for architecture {}; refusing grant",
            std::env::consts::ARCH
        ))
    })?;
    let self_exe = std::fs::canonicalize("/proc/self/exe")
        .map_err(|e| ExecError::Message(format!("cannot resolve own executable: {e}")))?;
    if !helper_is_privileged(&self_exe) {
        return err(format!(
            "refusing to run grant from {}: the privileged helper must be \
             root-owned and not user-writable (install it to /usr/bin or \
             /usr/local/libexec/vaultplay, or grant manually with setcap)",
            self_exe.display()
        ));
    }
    if easytier_core
        .file_name()
        .map(|n| n != "easytier-core")
        .unwrap_or(true)
    {
        return err(format!(
            "grant target {} is not named easytier-core",
            easytier_core.display()
        ));
    }
    // Validate everything before granting anything.
    let core = open_grant_target(easytier_core, TargetKind::EasytierCore { uid })?;
    let helper_target = open_grant_target(helper, TargetKind::Helper)?;
    let self_meta = std::fs::metadata(&self_exe)
        .map_err(|e| ExecError::Message(format!("{}: {e}", self_exe.display())))?;
    if helper_target.dev != self_meta.dev() || helper_target.ino != self_meta.ino() {
        return err(format!(
            "grant helper target {} is not this executable ({})",
            helper.display(),
            self_exe.display()
        ));
    }
    if core.dev == helper_target.dev && core.ino == helper_target.ino {
        return err("easytier-core and the helper are the same file");
    }
    let core_hash = sha256_fd(&core.file)?;
    if core_hash != pin.core_sha256 {
        return err(format!(
            "refusing to grant CAP_NET_ADMIN to {}: SHA-256 {core_hash} does not \
             match the pinned EasyTier {EASYTIER_VERSION} build ({})",
            easytier_core.display(),
            pin.core_sha256
        ));
    }
    let cli_path = easytier_core.with_file_name("easytier-cli");
    let cli = open_grant_target(&cli_path, TargetKind::EasytierCore { uid })?;
    let cli_hash = sha256_fd(&cli.file)?;
    if cli_hash != pin.cli_sha256 {
        return err(format!(
            "refusing grant: {} SHA-256 {cli_hash} does not match the pinned \
             EasyTier {EASYTIER_VERSION} build ({})",
            cli_path.display(),
            pin.cli_sha256
        ));
    }
    let core_fd = core.file.as_raw_fd();
    let helper_fd = helper_target.file.as_raw_fd();
    apply_grant(
        core.prior_capability.as_deref(),
        helper_target.prior_capability.as_deref(),
        |mode| {
            if unsafe { libc::fchmod(core_fd, mode as libc::mode_t) } != 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        },
        core.mode,
        || {
            fsetxattr_bytes(
                helper_fd,
                "security.capability",
                &capability_xattr(libc::CAP_NET_RAW),
            )
        },
        || {
            fsetxattr_bytes(
                core_fd,
                "security.capability",
                &capability_xattr(libc::CAP_NET_ADMIN),
            )
        },
        || ensure_authorized_uid(uid),
        |prior| restore_capability(core_fd, prior),
        |prior| restore_capability(helper_fd, prior),
    )?;
    println!(
        "granted CAP_NET_RAW to {} and authorized uid {uid} for the room helper",
        helper.display()
    );
    println!(
        "granted CAP_NET_ADMIN to {} (pinned EasyTier {EASYTIER_VERSION}, sha256 {})",
        easytier_core.display(),
        pin.core_sha256
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn pin_table_is_well_formed() {
        for pin in EASYTIER_PINS {
            assert!(pin
                .url
                .starts_with("https://github.com/EasyTier/EasyTier/releases/download/"));
            assert!(pin.url.contains(EASYTIER_VERSION), "{}", pin.arch);
            for hash in [pin.zip_sha256, pin.core_sha256, pin.cli_sha256] {
                assert_eq!(hash.len(), 64, "{}", pin.arch);
                assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
            }
        }
        assert!(version_matches_pin("2.6.4"));
        assert!(version_matches_pin("2.6.4-8428a89d"));
        assert!(!version_matches_pin("2.6.3"));
        assert!(!version_matches_pin("2.6.40"));
        assert!(!version_matches_pin(""));
    }

    #[test]
    fn authorized_uid_list_parsing_and_rejection() {
        assert!(uid_is_authorized(1000, "1000\n1001\n"));
        assert!(!uid_is_authorized(1002, "1000\n1001\n"));
        assert!(!uid_is_authorized(0, "0\n"));
        assert!(!uid_is_authorized(1000, ""));
        assert!(!uid_is_authorized(1000, "not-a-uid\n"));
        assert!(parse_authorized_uids("1000\n1000\n").unwrap() == vec![1000]);
        assert!(parse_authorized_uids("0\n").is_err());
        // Caller auth against a real file: listed uid passes,
        // unlisted uid is rejected.
        let dir = std::env::temp_dir().join(format!(
            "vaultplay-auth-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.join("room-helper-authorized-uids");
        let me = unsafe { libc::getuid() };
        ensure_authorized_uid_in(&path, 4242, me).unwrap();
        ensure_authorized_uid_in(&path, 4242, me).unwrap();
        // Readable by the authorized user regardless of umask.
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
        assert!(authorize_uid_against_file(4242, &path, me).is_ok());
        assert!(authorize_uid_against_file(4243, &path, me).is_err());
        // A group/other-writable list is refused even for a
        // listed uid.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(authorize_uid_against_file(4242, &path, me).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cap_prm_parsing() {
        let status = "Name:\thelper\nCapInh:\t0000000000000000\nCapPrm:\t0000000000002000\n";
        assert_eq!(parse_cap_prm(status), Some(1u64 << 13));
        assert_eq!(parse_cap_prm("Name:\tx\n"), None);
    }

    fn acl_bytes(entries: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut data = 2u32.to_ne_bytes().to_vec();
        for (tag, perm, id) in entries {
            data.extend_from_slice(&tag.to_ne_bytes());
            data.extend_from_slice(&perm.to_ne_bytes());
            data.extend_from_slice(&id.to_ne_bytes());
        }
        data
    }

    #[test]
    fn acl_extra_grants_detected() {
        // Plain mode-equivalent ACL: no extra grant.
        let plain = acl_bytes(&[
            (ACL_USER_OBJ, 0o7, u32::MAX),
            (ACL_GROUP_OBJ, 0o5, u32::MAX),
            (ACL_OTHER, 0o5, u32::MAX),
        ]);
        assert!(!acl_grants_extra(&plain).unwrap());
        // Named user with execute: hands the capability over.
        let named = acl_bytes(&[
            (ACL_USER_OBJ, 0o7, u32::MAX),
            (ACL_USER, 0o1, 1001),
            (ACL_MASK, 0o5, u32::MAX),
            (ACL_GROUP_OBJ, 0o5, u32::MAX),
            (ACL_OTHER, 0o5, u32::MAX),
        ]);
        assert!(acl_grants_extra(&named).unwrap());
        // Group write through mask/group_obj.
        let group_write = acl_bytes(&[
            (ACL_USER_OBJ, 0o7, u32::MAX),
            (ACL_GROUP_OBJ, 0o7, u32::MAX),
            (ACL_MASK, 0o7, u32::MAX),
            (ACL_OTHER, 0o5, u32::MAX),
        ]);
        assert!(acl_grants_extra(&group_write).unwrap());
        // Named entry with no permissions is inert.
        let inert = acl_bytes(&[
            (ACL_USER_OBJ, 0o7, u32::MAX),
            (ACL_USER, 0, 1001),
            (ACL_GROUP_OBJ, 0o5, u32::MAX),
            (ACL_OTHER, 0o5, u32::MAX),
        ]);
        assert!(!acl_grants_extra(&inert).unwrap());
        assert!(acl_grants_extra(b"junk").is_err());
    }

    #[test]
    fn capability_xattr_exactness() {
        let admin = capability_xattr(libc::CAP_NET_ADMIN);
        assert!(capability_xattr_is_exact(&admin, libc::CAP_NET_ADMIN));
        assert!(!capability_xattr_is_exact(&admin, libc::CAP_NET_RAW));
        // Extra permitted capability: not exact.
        let mut extra = admin;
        extra[5] |= 1 << (libc::CAP_NET_RAW - 8);
        assert!(!capability_xattr_is_exact(&extra, libc::CAP_NET_ADMIN));
        // Not effective: not granted.
        let mut ineffective = admin;
        ineffective[0] &= !1;
        assert!(!capability_xattr_is_exact(
            &ineffective,
            libc::CAP_NET_ADMIN
        ));
        // Inheritable set: not exact.
        let mut inheritable = admin;
        inheritable[12] = 1;
        assert!(!capability_xattr_is_exact(
            &inheritable,
            libc::CAP_NET_ADMIN
        ));
        // Revision 3 with a non-root rootid: not exact; rootid 0 is.
        let mut v3 = admin.to_vec();
        v3[3] = 0x03;
        v3.extend_from_slice(&1000u32.to_ne_bytes());
        assert!(!capability_xattr_is_exact(&v3, libc::CAP_NET_ADMIN));
        let mut v3_root = admin.to_vec();
        v3_root[3] = 0x03;
        v3_root.extend_from_slice(&0u32.to_ne_bytes());
        assert!(capability_xattr_is_exact(&v3_root, libc::CAP_NET_ADMIN));
        // Revision 1 layout.
        let mut v1 = vec![0u8; 12];
        v1[0..4].copy_from_slice(&0x0100_0001u32.to_ne_bytes());
        v1[4..8].copy_from_slice(&(1u32 << libc::CAP_NET_RAW).to_ne_bytes());
        assert!(capability_xattr_is_exact(&v1, libc::CAP_NET_RAW));
        assert!(!capability_xattr_is_exact(b"junk", libc::CAP_NET_RAW));
        assert!(!capability_xattr_is_exact(&admin, 64));
    }

    #[test]
    fn grant_target_rejects_symlink_hardlink_setuid_and_writable() {
        use std::os::unix::fs::MetadataExt;
        let dir = std::env::temp_dir().join(format!(
            "vaultplay-grant-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let target = dir.join("easytier-core");
        std::fs::write(&target, b"bin").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let uid = std::fs::metadata(&target).unwrap().uid();
        // Ancestors here are /tmp (sticky root) plus a user dir:
        // accepted for the invoking uid.
        assert!(open_grant_target(&target, TargetKind::EasytierCore { uid }).is_ok());
        // Wrong invoking uid: refused (shared copy).
        if uid != 0 {
            assert!(
                open_grant_target(&target, TargetKind::EasytierCore { uid: uid + 4242 }).is_err()
            );
        }
        // Helper kind: user-owned is refused.
        if uid != 0 {
            assert!(open_grant_target(&target, TargetKind::Helper).is_err());
        }
        // Symlink to a valid file: O_NOFOLLOW refuses it.
        let link = dir.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(open_grant_target(&link, TargetKind::EasytierCore { uid }).is_err());
        // Symlinked ancestor directory: refused.
        let dir_link =
            std::env::temp_dir().join(format!("vaultplay-grant-link-{}", std::process::id()));
        let _ = std::fs::remove_file(&dir_link);
        std::os::unix::fs::symlink(&dir, &dir_link).unwrap();
        assert!(open_grant_target(
            &dir_link.join("easytier-core"),
            TargetKind::EasytierCore { uid }
        )
        .is_err());
        let _ = std::fs::remove_file(&dir_link);
        // Relative path: refused.
        assert!(
            open_grant_target(Path::new("easytier-core"), TargetKind::EasytierCore { uid })
                .is_err()
        );
        // Hardlink: capability would apply to both names.
        let hard = dir.join("hardlink");
        std::fs::hard_link(&target, &hard).unwrap();
        assert!(open_grant_target(&target, TargetKind::EasytierCore { uid }).is_err());
        std::fs::remove_file(&hard).unwrap();
        // Group-writable: refused.
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(open_grant_target(&target, TargetKind::EasytierCore { uid }).is_err());
        // Setuid: refused.
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o4755)).unwrap();
        assert!(open_grant_target(&target, TargetKind::EasytierCore { uid }).is_err());
        // Non-executable: refused.
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(open_grant_target(&target, TargetKind::EasytierCore { uid }).is_err());
        // Group/other-writable ancestor: refused.
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(open_grant_target(&target, TargetKind::EasytierCore { uid }).is_err());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_writable_helper_is_not_privileged() {
        let exe = std::env::current_exe().unwrap();
        assert!(!helper_is_privileged(&exe));
        assert!(!helper_is_privileged(Path::new("/nonexistent/helper")));
    }

    #[test]
    fn rollback_restores_prior_capabilities_exactly() {
        use std::cell::RefCell;
        // Failure at authorize: both prior xattrs are restored
        // byte-for-byte (not removed), and the prior mode too.
        let log: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let prior_core = capability_xattr(libc::CAP_NET_ADMIN);
        let prior_helper = capability_xattr(libc::CAP_NET_RAW);
        let result = apply_grant(
            Some(&prior_core),
            Some(&prior_helper),
            |mode| {
                log.borrow_mut().push(format!("chmod {mode:o}"));
                Ok(())
            },
            0o755,
            || Ok(()),
            || Ok(()),
            || err("authorize failed"),
            |prior| {
                log.borrow_mut().push(format!(
                    "restore core {}",
                    if prior == Some(&prior_core[..]) {
                        "prior"
                    } else {
                        "WRONG"
                    }
                ));
                Ok(())
            },
            |prior| {
                log.borrow_mut().push(format!(
                    "restore helper {}",
                    if prior == Some(&prior_helper[..]) {
                        "prior"
                    } else {
                        "WRONG"
                    }
                ));
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(
            log.into_inner(),
            vec![
                "chmod 700",
                "chmod 755",
                "restore core prior",
                "restore helper prior"
            ]
        );
        // No prior capability: rollback removes (restores None).
        let restored: RefCell<Vec<bool>> = RefCell::new(Vec::new());
        let result = apply_grant(
            None,
            None,
            |_| Ok(()),
            0o755,
            || Ok(()),
            || Err(std::io::Error::from_raw_os_error(libc::EPERM)),
            || Ok(()),
            |prior| {
                restored.borrow_mut().push(prior.is_none());
                Ok(())
            },
            |prior| {
                restored.borrow_mut().push(prior.is_none());
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(restored.into_inner(), vec![true, true]);
        // Success: no restore calls.
        let restored: RefCell<usize> = RefCell::new(0);
        let result = apply_grant(
            Some(&prior_core),
            Some(&prior_helper),
            |_| Ok(()),
            0o755,
            || Ok(()),
            || Ok(()),
            || Ok(()),
            |_| {
                *restored.borrow_mut() += 1;
                Ok(())
            },
            |_| {
                *restored.borrow_mut() += 1;
                Ok(())
            },
        );
        assert!(result.is_ok());
        assert_eq!(*restored.borrow(), 0);
    }
}
