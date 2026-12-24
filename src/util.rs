use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_std::fs::Dir;

use crate::confined;
use crate::paths::{PARTIAL_SUFFIX, TRASH_DIR};

/// Parse a raw query string into decoded key/value pairs (decoded exactly once).
pub fn parse_query(raw: Option<&str>) -> Vec<(String, String)> {
    raw.map(|q| {
        form_urlencoded::parse(q.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    })
    .unwrap_or_default()
}

pub fn query_get<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

pub fn query_all<'a>(pairs: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    pairs
        .iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .collect()
}

/// RFC 5987 `attr-char`: ALPHA / DIGIT / "!#$&+-.^_`|~"
fn is_attr_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b)
}

/// Build a `Content-Disposition` value with an ASCII fallback and a UTF-8
/// `filename*` parameter (RFC 6266 / RFC 5987).
pub fn content_disposition(disposition: &str, name: &str) -> String {
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\' && c != '%' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::with_capacity(name.len() * 3);
    for &b in name.as_bytes() {
        if is_attr_char(b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("{disposition}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

/// Milliseconds since the Unix epoch (negative before 1970), or 0 if unknown.
pub fn system_time_ms(t: io::Result<SystemTime>) -> i64 {
    match t {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
            Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
        },
        Err(_) => 0,
    }
}

pub fn system_time_secs(t: io::Result<SystemTime>) -> i64 {
    system_time_ms(t).div_euclid(1000)
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// (year, month, day, hour, minute, second) in UTC.
pub fn utc_parts(unix_secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = unix_secs.div_euclid(86_400);
    let rem = unix_secs.rem_euclid(86_400) as u32;
    let (y, m, d) = civil_from_days(days);
    (y, m, d, rem / 3600, (rem / 60) % 60, rem % 60)
}

/// MS-DOS (time, date) for a Unix timestamp, clamped to the DOS range.
pub fn dos_datetime(unix_secs: i64) -> (u16, u16) {
    let (y, mo, d, h, mi, s) = utc_parts(unix_secs);
    if y < 1980 {
        return (0, (1 << 5) | 1);
    }
    if y > 2107 {
        return ((23 << 11) | (59 << 5) | 29, (127 << 9) | (12 << 5) | 31);
    }
    let time = ((h as u16) << 11) | ((mi as u16) << 5) | ((s / 2) as u16);
    let date = (((y - 1980) as u16) << 9) | ((mo as u16) << 5) | (d as u16);
    (time, date)
}

pub fn timestamp_compact(unix_secs: i64) -> String {
    let (y, mo, d, h, mi, s) = utc_parts(unix_secs);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

pub fn now_secs() -> i64 {
    system_time_secs(Ok(SystemTime::now()))
}

/// Split a file name into (stem, extension-with-dot). Dotfiles have no extension.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// First free `name (n).ext` in `dir` (blocking).
pub fn unique_name(dir: &Dir, name: &str) -> io::Result<String> {
    let (stem, ext) = split_ext(name);
    for n in 1..100_000u32 {
        let candidate = format!("{stem} ({n}){ext}");
        match dir.symlink_metadata(&candidate) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Err(e) => return Err(e),
            Ok(_) => continue,
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name available",
    ))
}

/// Move `from` in `from_dir` to `to` in `to_dir` without ever replacing an
/// existing `to` (blocking). Fails with [`io::ErrorKind::AlreadyExists`] if
/// `to` exists. Both names are single components, looked up through the
/// handles and never through a path.
///
/// Atomic where the platform and filesystem allow it:
/// 1. `renameat2(RENAME_NOREPLACE)` on Linux, `renameatx_np(RENAME_EXCL)` on
///    macOS (files and folders);
/// 2. otherwise, for regular files, a hard link to `to` followed by removing
///    `from` (Windows/NTFS and other Unixes). If `from` can't be removed
///    (Windows: another program holds it open without delete sharing), the
///    new name is removed again and the error returned;
/// 3. otherwise (FAT/exFAT, some network shares, folders on Windows) a
///    check-then-rename, which can still race with a concurrent writer.
pub fn rename_noreplace(from_dir: &Dir, from: &str, to_dir: &Dir, to: &str) -> io::Result<()> {
    match native_noreplace(from_dir, from, to_dir, to) {
        Some(Ok(())) => return Ok(()),
        Some(Err(e)) if !native_unsupported(&e) => return Err(e),
        _ => {}
    }
    if from_dir.symlink_metadata(from)?.is_file() {
        match from_dir.hard_link(from, to_dir, to) {
            Ok(()) => return unlink_after_link(from_dir, from, to_dir, to),
            Err(e) if !link_unsupported(&e) => return Err(e),
            Err(_) => {}
        }
    }
    rename_checked(from_dir, from, to_dir, to)
}

/// Finish a move done by hard link: remove the old name. If that fails the
/// file has not moved, so undo the link and report the error. Reporting
/// success would leave two names for one file.
fn unlink_after_link(from_dir: &Dir, from: &str, to_dir: &Dir, to: &str) -> io::Result<()> {
    let Err(e) = from_dir.remove_file(from) else {
        return Ok(());
    };
    if let Err(e2) = to_dir.remove_file(to) {
        tracing::warn!("could not undo the link after a failed move: {e2}");
    }
    Err(e)
}

/// Fallback for filesystems with no no-replace primitive: refuse if `to`
/// exists, then rename. Not atomic.
fn rename_checked(from_dir: &Dir, from: &str, to_dir: &Dir, to: &str) -> io::Result<()> {
    match to_dir.symlink_metadata(to) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "target already exists",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => from_dir.rename(from, to_dir, to),
        Err(e) => Err(e),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn c_name(name: &str) -> io::Result<std::ffi::CString> {
    std::ffi::CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL"))
}

#[cfg(target_os = "linux")]
fn native_noreplace(from_dir: &Dir, from: &str, to_dir: &Dir, to: &str) -> Option<io::Result<()>> {
    use std::os::fd::{AsFd, AsRawFd};
    let (from, to) = match (c_name(from), c_name(to)) {
        (Ok(f), Ok(t)) => (f, t),
        (Err(e), _) | (_, Err(e)) => return Some(Err(e)),
    };
    // Raw syscall rather than libc's wrapper, which older musl lacks.
    // SAFETY: both pointers are valid NUL-terminated strings that outlive
    // the call, and both fds are open folder handles borrowed for the call;
    // renameat2 does not retain any of them.
    let r = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            from_dir.as_fd().as_raw_fd(),
            from.as_ptr(),
            to_dir.as_fd().as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    Some(if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    })
}

#[cfg(target_os = "macos")]
fn native_noreplace(from_dir: &Dir, from: &str, to_dir: &Dir, to: &str) -> Option<io::Result<()>> {
    use std::os::fd::{AsFd, AsRawFd};
    let (from, to) = match (c_name(from), c_name(to)) {
        (Ok(f), Ok(t)) => (f, t),
        (Err(e), _) | (_, Err(e)) => return Some(Err(e)),
    };
    // SAFETY: both pointers are valid NUL-terminated strings that outlive
    // the call, and both fds are open folder handles borrowed for the call;
    // renameatx_np does not retain any of them.
    let r = unsafe {
        libc::renameatx_np(
            from_dir.as_fd().as_raw_fd(),
            from.as_ptr(),
            to_dir.as_fd().as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    Some(if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn native_noreplace(_: &Dir, _: &str, _: &Dir, _: &str) -> Option<io::Result<()>> {
    None
}

/// The native no-replace rename isn't available here (old kernel, or a
/// filesystem without support for the flag).
fn native_unsupported(e: &io::Error) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(code) = e.raw_os_error()
        && [libc::EINVAL, libc::ENOSYS, libc::ENOTSUP, libc::EOPNOTSUPP].contains(&code)
    {
        return true;
    }
    e.kind() == io::ErrorKind::Unsupported
}

/// The filesystem can't hard-link (FAT/exFAT reports EPERM on Linux,
/// ERROR_INVALID_FUNCTION on Windows; some shares report "not supported").
pub(crate) fn link_unsupported(e: &io::Error) -> bool {
    #[cfg(windows)]
    if e.raw_os_error() == Some(1) {
        return true;
    }
    matches!(
        e.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
    )
}

static PARTIAL_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Hidden, unique temp-file name for an in-progress upload of `name`.
pub fn partial_name(name: &str) -> String {
    // Keep the whole name under typical 255-byte limits.
    let mut short = name;
    if short.len() > 120 {
        let mut cut = 120;
        while !short.is_char_boundary(cut) {
            cut -= 1;
        }
        short = &short[..cut];
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = PARTIAL_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(".{short}.{nanos:x}-{n}{PARTIAL_SUFFIX}")
}

/// Remove stale partial-upload files (older than `before`) anywhere under
/// the share. Symlinks are not followed, and neither is the trash at the share
/// root: a partial never reaches it, and it can be huge. Blocking.
///
/// Every folder is opened from the share handle when its turn comes, one
/// component at a time without following links (see [`crate::confined`]), and
/// files are removed through that folder's handle. A folder swapped for a link
/// after it was queued is therefore skipped instead of followed out of the
/// share.
pub fn sweep_partials(share: &Dir, before: SystemTime) -> usize {
    sweep_partials_with(share, before, |_| {})
}

/// [`sweep_partials`], calling `before_open` with each queued folder's
/// relative path just before it is opened (a test seam).
fn sweep_partials_with(
    share: &Dir,
    before: SystemTime,
    mut before_open: impl FnMut(&str),
) -> usize {
    let mut removed = 0;
    // Relative paths, not handles: one folder is open at a time, so a wide or
    // deep tree can't run out of file descriptors, and on Windows no open
    // handle blocks renaming or deleting a folder the sweep isn't reading.
    let mut stack = vec![String::new()];
    while let Some(rel) = stack.pop() {
        before_open(&rel);
        let Ok(dir) = confined::open_dir(share, &confined::trusted(&rel)) else {
            continue;
        };
        let Ok(entries) = dir.entries() else { continue };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            if ft.is_dir() {
                if let Some(name) = name.to_str() {
                    // Reserved ignoring case, like `paths::validate_component`.
                    if rel.is_empty() && name.eq_ignore_ascii_case(TRASH_DIR) {
                        continue;
                    }
                    stack.push(confined::join(&rel, name));
                }
            } else if name.to_string_lossy().ends_with(PARTIAL_SUFFIX) {
                let old = entry
                    .metadata()
                    .and_then(|m| confined::modified(&m))
                    .map(|m| m < before)
                    .unwrap_or(false);
                if old && dir.remove_file(&name).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    #[test]
    fn disposition() {
        let v = content_disposition("attachment", "it's \"weird\" #1 & 100%.txt");
        assert_eq!(
            v,
            "attachment; filename=\"it's _weird_ #1 & 100_.txt\"; filename*=UTF-8''it%27s%20%22weird%22%20#1%20&%20100%25.txt"
        );
        let v = content_disposition("inline", "日本語 ✓.pdf");
        assert!(v.starts_with("inline; filename=\"___ _.pdf\"; filename*=UTF-8''%E6%97%A5"));
    }

    #[test]
    fn civil() {
        assert_eq!(utc_parts(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc_parts(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(utc_parts(1_798_761_599), (2026, 12, 31, 23, 59, 59));
        assert_eq!(timestamp_compact(1_798_761_599), "20261231-235959");
        let (t, d) = dos_datetime(1_798_761_599);
        assert_eq!(d >> 9, 46);
        assert_eq!((d >> 5) & 0xF, 12);
        assert_eq!(d & 0x1F, 31);
        assert_eq!(t >> 11, 23);
        assert_eq!(dos_datetime(0), (0, 33));
    }

    fn open(p: &Path) -> Dir {
        Dir::open_ambient_dir(p, cap_std::ambient_authority()).expect("open dir")
    }

    #[test]
    fn unique() {
        let t = tempfile::tempdir().expect("tmp");
        std::fs::write(t.path().join("a.txt"), b"").expect("w");
        std::fs::write(t.path().join("a (1).txt"), b"").expect("w");
        let d = open(t.path());
        assert_eq!(unique_name(&d, "a.txt").expect("u"), "a (2).txt");
        assert_eq!(unique_name(&d, ".bashrc").expect("u"), ".bashrc (1)");
        assert_eq!(unique_name(&d, "noext").expect("u"), "noext (1)");
        assert!(partial_name("x.bin").ends_with(PARTIAL_SUFFIX));
        assert!(partial_name(&"é".repeat(200)).len() < 255);
    }

    fn check_no_replace(mv: fn(&Dir, &str, &Dir, &str) -> io::Result<()>) {
        let t = tempfile::tempdir().expect("tmp");
        let d = open(t.path());
        let p = |n: &str| t.path().join(n);
        // Same folder on both sides; the names are what the tests pass.
        let mv = |from: PathBuf, to: PathBuf| {
            let name = |p: &PathBuf| p.file_name().expect("name").to_string_lossy().to_string();
            mv(&d, &name(&from), &d, &name(&to))
        };
        std::fs::write(p("src"), b"src").expect("w");
        std::fs::write(p("file"), b"file").expect("w");
        std::fs::create_dir(p("dir")).expect("mkdir");
        std::fs::create_dir(p("emptydir")).expect("mkdir");

        // Existing file or (even empty) folder target: refused, nothing changes.
        for target in ["file", "dir", "emptydir"] {
            let e = mv(p("src"), p(target)).expect_err(target);
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "{target}");
        }
        let e = mv(p("dir"), p("emptydir")).expect_err("dir onto dir");
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(p("src")).expect("r"), b"src");
        assert_eq!(std::fs::read(p("file")).expect("r"), b"file");
        assert!(p("dir").is_dir() && p("emptydir").is_dir());

        // Free target: moved.
        mv(p("src"), p("moved")).expect("move file");
        assert!(!p("src").exists());
        assert_eq!(std::fs::read(p("moved")).expect("r"), b"src");
        mv(p("dir"), p("dir2")).expect("move dir");
        assert!(!p("dir").exists() && p("dir2").is_dir());
    }

    #[test]
    fn rename_noreplace_refuses_existing() {
        check_no_replace(rename_noreplace);
    }

    #[test]
    fn rename_checked_refuses_existing() {
        check_no_replace(rename_checked);
    }

    /// A move by hard link whose last step fails (the old name can't be
    /// removed) must undo the link and fail: the file has not moved (#161).
    #[cfg(unix)]
    #[test]
    fn unlink_after_link_undoes_the_link_when_the_old_name_stays() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().expect("tmp");
        let (src_dir, dst_dir) = (t.path().join("a"), t.path().join("b"));
        std::fs::create_dir(&src_dir).expect("mkdir");
        std::fs::create_dir(&dst_dir).expect("mkdir");
        std::fs::write(src_dir.join("f"), b"x").expect("w");
        let (from, to) = (open(&src_dir), open(&dst_dir));
        from.hard_link("f", &to, "g").expect("link");
        // No write access to the folder: the old name can't be removed.
        std::fs::set_permissions(&src_dir, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        let root = std::fs::write(src_dir.join("probe"), b"").is_ok();
        let r = unlink_after_link(&from, "f", &to, "g");
        std::fs::set_permissions(&src_dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        if root {
            return; // permissions don't stop root
        }
        assert!(r.is_err());
        assert_eq!(std::fs::read(src_dir.join("f")).expect("r"), b"x");
        assert!(!dst_dir.join("g").exists());
    }

    /// Create `path` (and its parent folders) with the given age.
    fn aged(path: &Path, age: Duration) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let f = std::fs::File::create(path).expect("create");
        f.set_modified(SystemTime::now() - age).expect("set mtime");
    }

    #[test]
    fn sweep_partials_removes_only_old_partials_at_any_depth() {
        let t = tempfile::tempdir().expect("tmp");
        let root = t.path();
        let hour = Duration::from_secs(3600);
        let old_partials = [
            ".a.1-0.lanshare-partial",
            "x/.b.2-0.lanshare-partial",
            "x/y/z/.c.3-0.lanshare-partial",
        ];
        for p in old_partials {
            aged(&root.join(p), 2 * hour);
        }
        // Newer than the cutoff, or not partials at all: both stay, however old.
        let kept = [
            ".new.4-0.lanshare-partial",
            "x/y/.new.5-0.lanshare-partial",
            "old.txt",
            "x/old.lanshare-partial.txt",
            "x/y/z/old.bin",
        ];
        for p in &kept[..2] {
            aged(&root.join(p), Duration::ZERO);
        }
        for p in &kept[2..] {
            aged(&root.join(p), 2 * hour);
        }

        let n = sweep_partials(&open(root), SystemTime::now() - hour);

        assert_eq!(n, old_partials.len());
        for p in old_partials {
            assert!(!root.join(p).exists(), "{p} should be gone");
        }
        for p in kept {
            assert!(root.join(p).exists(), "{p} should stay");
        }
        // The folders are left alone, even when emptied.
        assert!(root.join("x/y/z").is_dir());
    }

    /// The trash at the share root is never opened, whatever its case; a
    /// folder of that name deeper down is the user's own and is swept.
    #[test]
    fn sweep_partials_never_opens_the_trash() {
        let t = tempfile::tempdir().expect("tmp");
        let root = t.path();
        let hour = Duration::from_secs(3600);
        let in_trash = ".LanShare-Trash/id/.t.1-0.lanshare-partial";
        let in_x = "x/.a.2-0.lanshare-partial";
        let nested = "x/.lanshare-trash/.n.3-0.lanshare-partial";
        for p in [in_trash, in_x, nested] {
            aged(&root.join(p), 2 * hour);
        }

        let mut opened = Vec::new();
        let n = sweep_partials_with(&open(root), SystemTime::now() - hour, |rel| {
            opened.push(rel.to_string());
        });

        opened.sort();
        assert_eq!(opened, ["", "x", "x/.lanshare-trash"]);
        assert_eq!(n, 2);
        assert!(root.join(in_trash).exists(), "the trash must be left alone");
        assert!(!root.join(in_x).exists());
        assert!(!root.join(nested).exists());
    }

    #[test]
    fn sweep_partials_does_not_follow_symlinks() {
        let t = tempfile::tempdir().expect("tmp");
        let root = t.path().join("share");
        let outside = t.path().join("outside");
        let hour = Duration::from_secs(3600);
        aged(&root.join("keep.txt"), hour);
        aged(&outside.join(".o.1-0.lanshare-partial"), 2 * hour);
        aged(&outside.join("target.bin"), 2 * hour);
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // A folder link: its old partial must not be reached through it.
            symlink(&outside, root.join("dirlink")).expect("symlink dir");
            // A file link that looks like a stale partial: not removed, and
            // its target isn't touched either.
            symlink(
                outside.join("target.bin"),
                root.join(".l.2-0.lanshare-partial"),
            )
            .expect("symlink file");
        }

        // A cutoff in the future makes every partial "old".
        let n = sweep_partials(&open(&root), SystemTime::now() + hour);

        assert_eq!(n, 0);
        assert!(outside.join(".o.1-0.lanshare-partial").exists());
        assert!(outside.join("target.bin").exists());
        #[cfg(unix)]
        assert!(
            std::fs::symlink_metadata(root.join(".l.2-0.lanshare-partial")).is_ok(),
            "the symlink itself should stay"
        );
    }

    /// A folder queued by the sweep is renamed away and a link to an outside
    /// folder takes its place before the sweep reads it.
    #[cfg(unix)]
    #[test]
    fn sweep_partials_does_not_follow_folder_swapped_for_symlink() {
        let t = tempfile::tempdir().expect("tmp");
        let root = t.path().join("share");
        let outside = t.path().join("outside");
        let hour = Duration::from_secs(3600);
        aged(&root.join("x/.in.1-0.lanshare-partial"), 2 * hour);
        aged(&outside.join(".o.2-0.lanshare-partial"), 2 * hour);

        let mut swapped = false;
        let n = sweep_partials_with(&open(&root), SystemTime::now() + hour, |rel| {
            if rel == "x" {
                std::fs::rename(root.join("x"), root.join("moved")).expect("rename");
                std::os::unix::fs::symlink(&outside, root.join("x")).expect("symlink");
                swapped = true;
            }
        });

        assert!(swapped, "the hook should have seen the queued folder");
        assert!(
            outside.join(".o.2-0.lanshare-partial").exists(),
            "the sweep followed the link out of the share"
        );
        // The renamed folder is still in the share, but it is reached under a
        // name the sweep never queued, so its partial is left for the next run.
        assert_eq!(n, 0);
    }
}
