//! Reads confined to the share root.
//!
//! Every read endpoint (list, download, count, exists, zip) goes through this
//! module. [`paths`](crate::paths) turns a client path into a checked *string*,
//! and a string checked once can mean something else by the time it is opened:
//! a folder renamed away and another one moved in its place makes an
//! intermediate component a symlink that points outside the share.
//!
//! So nothing here keeps a path. The server holds one directory handle on the
//! share root for its whole life, and each lookup starts from it and opens one
//! component at a time, relative to the previous handle and without following
//! symlinks (`cap-std`, which uses `openat`-style calls on Unix and handle
//! relative opens on Windows). A symlink anywhere on the path, at any moment,
//! is refused with [`PathError::Symlink`], and `..` and absolute paths are
//! refused before any filesystem call. There is no second walk to race.
//!
//! Handles are short-lived: one folder handle at a time per walk. Walks keep
//! relative paths on their stack and reopen from the root, so a wide or deep
//! tree can't run the process out of file descriptors.
//!
//! Everything here blocks: call it from `spawn_blocking`.

use std::io;
use std::time::SystemTime;

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, Metadata, OpenOptions};

use crate::paths::{PathError, split_rel, windows_rules};

/// An existing item under the share, as found by [`resolve`].
#[derive(Debug)]
pub struct Found {
    /// Normalized relative path using `/` separators; `""` for the root.
    pub rel: String,
    /// `lstat` of the item, taken relative to its parent folder's handle.
    pub md: Metadata,
}

impl Found {
    pub fn is_root(&self) -> bool {
        self.rel.is_empty()
    }
    /// Final component name (empty for the root).
    pub fn name(&self) -> &str {
        self.rel.rsplit('/').next().unwrap_or("")
    }
}

/// Components of a relative path that came from a folder listing, not from a
/// client. Their names were already checked (`validate_component`, so none
/// holds a separator), and a name like `C:` that `split_rel` would take for a
/// drive spec is a valid file name on Unix, so it is not validated again.
pub fn trusted(rel: &str) -> Vec<&str> {
    if rel.is_empty() {
        Vec::new()
    } else {
        rel.split('/').collect()
    }
}

/// `dir` + `name` as a relative path (`dir` is `""` for the root).
pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// Modification time of an item, as a `std` time.
pub fn modified(md: &Metadata) -> io::Result<SystemTime> {
    md.modified().map(cap_std::time::SystemTime::into_std)
}

fn map_io(e: io::Error) -> PathError {
    match e.kind() {
        io::ErrorKind::NotFound => PathError::NotFound,
        io::ErrorKind::NotADirectory => PathError::NotADirectory,
        _ => PathError::Io(e),
    }
}

/// Open the folder `name` inside `dir`, refusing a symlink.
fn step(dir: &Dir, name: &str) -> Result<Dir, PathError> {
    match dir.open_dir_nofollow(name) {
        Ok(d) => Ok(d),
        // Ask why, instead of trusting the errno: it differs by OS, and a
        // link must always be reported as one.
        Err(e) => match dir.symlink_metadata(name) {
            Ok(md) if md.file_type().is_symlink() => Err(PathError::Symlink),
            Ok(md) if !md.is_dir() => Err(PathError::NotADirectory),
            _ => Err(map_io(e)),
        },
    }
}

/// Open the folder at `parts` below the share root. No component may be a
/// symlink. No parts opens the root itself.
pub fn open_dir(share: &Dir, parts: &[&str]) -> Result<Dir, PathError> {
    let mut cur = share.try_clone().map_err(PathError::Io)?;
    for p in parts {
        cur = step(&cur, p)?;
    }
    Ok(cur)
}

/// `lstat` the item at `parts`, relative to its parent folder's handle. A
/// symlink is [`PathError::Symlink`]; a missing item is [`PathError::NotFound`].
pub fn stat(share: &Dir, parts: &[&str]) -> Result<Metadata, PathError> {
    let Some((leaf, parents)) = parts.split_last() else {
        return share.dir_metadata().map_err(map_io);
    };
    let parent = open_dir(share, parents)?;
    let md = parent.symlink_metadata(leaf).map_err(map_io)?;
    if md.file_type().is_symlink() {
        return Err(PathError::Symlink);
    }
    Ok(md)
}

/// Validate a client path and look it up: the read-side counterpart of
/// `paths::resolve_existing`, with the same errors for the same inputs.
pub fn resolve(share: &Dir, rel: &str) -> Result<Found, PathError> {
    let parts = split_rel(rel, windows_rules())?;
    let md = stat(share, &parts)?;
    Ok(Found {
        rel: parts.join("/"),
        md,
    })
}

/// Open the file at `parts` for reading, beneath its parent folder's handle and
/// without following a symlink. Returns the file and its `fstat`, so the type
/// and size describe what was opened rather than what the path named a moment
/// ago. Not a regular file (a folder, or a FIFO swapped in since the lookup) is
/// for the caller to refuse.
pub fn open_file(
    share: &Dir,
    parts: &[&str],
) -> Result<(std::fs::File, std::fs::Metadata), PathError> {
    let Some((leaf, parents)) = parts.split_last() else {
        return Err(PathError::Io(io::Error::from(io::ErrorKind::IsADirectory)));
    };
    let parent = open_dir(share, parents)?;
    let mut opts = OpenOptions::new();
    opts.read(true).follow(FollowSymlinks::No);
    // A FIFO must not block the open (nothing writes to it).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    cap_std::fs::OpenOptionsExt::custom_flags(&mut opts, libc::O_NONBLOCK);
    let file = match parent.open_with(leaf, &opts) {
        Ok(f) => f.into_std(),
        Err(e) => {
            return Err(match parent.symlink_metadata(leaf) {
                Ok(md) if md.file_type().is_symlink() => PathError::Symlink,
                _ => map_io(e),
            });
        }
    };
    let md = file.metadata().map_err(PathError::Io)?;
    Ok((file, md))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_std::ambient_authority;
    use std::fs;

    fn setup() -> (tempfile::TempDir, Dir) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("share");
        fs::create_dir_all(root.join("sub/deeper")).expect("mkdir");
        fs::write(root.join("sub/file.txt"), b"hi").expect("write");
        fs::write(root.join("top.txt"), b"top").expect("write");
        fs::create_dir_all(tmp.path().join("outside")).expect("mkdir");
        fs::write(tmp.path().join("outside/secret.txt"), b"secret").expect("write");
        let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("open root");
        (tmp, dir)
    }

    fn parts(rel: &str) -> Vec<&str> {
        trusted(rel)
    }

    #[test]
    fn resolves_files_folders_and_the_root() {
        let (_t, share) = setup();
        let f = resolve(&share, "sub/file.txt").expect("file");
        assert_eq!(f.rel, "sub/file.txt");
        assert_eq!(f.name(), "file.txt");
        assert!(f.md.is_file());
        assert_eq!(f.md.len(), 2);
        assert!(resolve(&share, "sub").expect("dir").md.is_dir());
        let root = resolve(&share, "").expect("root");
        assert!(root.is_root() && root.md.is_dir());
        assert!(matches!(resolve(&share, "nope"), Err(PathError::NotFound)));
        assert!(matches!(
            resolve(&share, "sub/nope/x"),
            Err(PathError::NotFound)
        ));
        assert!(matches!(
            resolve(&share, "sub/file.txt/x"),
            Err(PathError::NotADirectory)
        ));
    }

    #[test]
    fn hostile_paths_are_refused_before_any_lookup() {
        let (_t, share) = setup();
        for p in [
            "..",
            "../outside/secret.txt",
            "sub/../../outside",
            "/etc/passwd",
            "sub//file.txt",
            "sub/",
        ] {
            assert!(resolve(&share, p).is_err(), "{p}");
        }
    }

    #[test]
    fn trusted_parts_split_on_slash_only() {
        assert!(trusted("").is_empty());
        assert_eq!(trusted("a/b"), vec!["a", "b"]);
        // A name `split_rel` would call a drive spec is an ordinary name here.
        assert_eq!(trusted("C:/x"), vec!["C:", "x"]);
        assert_eq!(join("", "a"), "a");
        assert_eq!(join("a/b", "c"), "a/b/c");
    }

    #[test]
    fn open_file_reads_the_file_and_describes_it() {
        let (_t, share) = setup();
        let (mut f, md) = open_file(&share, &parts("sub/file.txt")).expect("open");
        assert!(md.is_file());
        assert_eq!(md.len(), 2);
        let mut s = String::new();
        io::Read::read_to_string(&mut f, &mut s).expect("read");
        assert_eq!(s, "hi");
        assert!(matches!(
            open_file(&share, &parts("sub/nope")),
            Err(PathError::NotFound)
        ));
        assert!(open_file(&share, &[]).is_err());
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use std::os::unix::fs::symlink;
        use std::path::Path;

        fn link(t: &tempfile::TempDir, from: &str, to: &Path) {
            symlink(to, t.path().join("share").join(from)).expect("symlink");
        }

        #[test]
        fn a_symlink_at_any_component_is_refused() {
            let (t, share) = setup();
            link(&t, "leaf.txt", &t.path().join("outside/secret.txt"));
            link(&t, "dir", &t.path().join("outside"));
            link(&t, "sub/inner", &t.path().join("outside"));
            link(&t, "inside", &t.path().join("share/sub"));
            for rel in [
                "leaf.txt",
                "dir",
                "dir/secret.txt",
                "sub/inner",
                "sub/inner/secret.txt",
                // Even a link that stays inside the share is never followed.
                "inside",
                "inside/file.txt",
            ] {
                assert!(
                    matches!(resolve(&share, rel), Err(PathError::Symlink)),
                    "stat {rel}"
                );
                assert!(
                    matches!(open_file(&share, &parts(rel)), Err(PathError::Symlink)),
                    "open {rel}"
                );
            }
            assert!(matches!(
                open_dir(&share, &parts("sub/inner")),
                Err(PathError::Symlink)
            ));
        }

        /// The point of the module: after a swap, a lookup meets the link and
        /// refuses it; a handle opened before the swap keeps its folder.
        #[test]
        fn a_folder_swapped_for_a_link_is_never_followed() {
            let (t, share) = setup();
            let share_dir = t.path().join("share");
            let held = open_dir(&share, &parts("sub")).expect("open before the swap");
            fs::rename(share_dir.join("sub"), share_dir.join("sub-old")).expect("mv");
            symlink(t.path().join("outside"), share_dir.join("sub")).expect("ln");

            assert!(matches!(
                open_file(&share, &parts("sub/secret.txt")),
                Err(PathError::Symlink)
            ));
            assert!(matches!(
                open_dir(&share, &parts("sub")),
                Err(PathError::Symlink)
            ));
            // The handle still sees the folder it was opened on.
            assert!(held.symlink_metadata("file.txt").is_ok());
            assert!(held.symlink_metadata("secret.txt").is_err());
        }

        #[test]
        fn the_root_handle_outlives_a_swap_of_the_root_path() {
            let (t, share) = setup();
            let root = t.path().join("share");
            fs::rename(&root, t.path().join("share-old")).expect("mv");
            symlink(t.path().join("outside"), &root).expect("ln");
            assert!(resolve(&share, "top.txt").is_ok());
            assert!(matches!(
                resolve(&share, "secret.txt"),
                Err(PathError::NotFound)
            ));
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        #[test]
        fn a_fifo_does_not_block_the_open() {
            let (t, share) = setup();
            let fifo = t.path().join("share/pipe");
            let c = std::ffi::CString::new(fifo.to_str().expect("utf8")).expect("cstr");
            // SAFETY: `c` is a valid NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            let (_f, md) = open_file(&share, &parts("pipe")).expect("opens without blocking");
            assert!(!md.is_file() && !md.is_dir());
        }
    }
}
