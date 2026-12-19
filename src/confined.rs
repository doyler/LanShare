//! Reads and writes confined to the share root.
//!
//! Every endpoint (list, download, count, exists, zip, upload, mkdir, rename,
//! delete) goes through this module. [`paths`](crate::paths) turns a client
//! path into a checked *string*,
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
//! Writes open the *parent* folder this way and then act on one leaf name
//! through that handle (`openat`, `renameat2`, `unlinkat`, `mkdirat`), so the
//! name is never looked up through a path that could have changed. A handle
//! must not outlive the operation it was opened for: on Windows an open folder
//! handle blocks renaming or deleting that folder, so an upload re-opens its
//! parent for each step instead of holding it while the body streams.
//!
//! Everything here blocks: call it from `spawn_blocking`.

use std::io;
use std::time::SystemTime;

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, Metadata, OpenOptions};

use crate::paths::{MAX_WRITE_PATH, PathError, SafePath, split_rel, windows_rules};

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

/// A confined lookup failure as an `io::Error` of the matching kind. A link
/// met on the way is `PermissionDenied`: it is refused, not missing.
pub fn path_io(e: PathError) -> io::Error {
    match e {
        PathError::Io(e) => e,
        PathError::NotFound => io::Error::from(io::ErrorKind::NotFound),
        PathError::NotADirectory => io::Error::from(io::ErrorKind::NotADirectory),
        other => io::Error::new(io::ErrorKind::PermissionDenied, other.to_string()),
    }
}

fn map_io(e: io::Error) -> PathError {
    match e.kind() {
        io::ErrorKind::NotFound => PathError::NotFound,
        io::ErrorKind::NotADirectory => PathError::NotADirectory,
        _ => PathError::Io(e),
    }
}

/// Open the folder `name` inside `dir`, refusing a symlink.
pub fn open_child_dir(dir: &Dir, name: &str) -> Result<Dir, PathError> {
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
        cur = open_child_dir(&cur, p)?;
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
    resolve_with_parent(share, rel).map(|(found, _)| found)
}

/// [`resolve`], also returning the handle of the folder the item sits in, so
/// the caller can open the item without walking the path a second time (see
/// [`open_child_dir`] and [`open_file_in`]). For the root the handle is the
/// share itself; check [`Found::is_root`] before opening a child.
pub fn resolve_with_parent(share: &Dir, rel: &str) -> Result<(Found, Dir), PathError> {
    let parts = split_rel(rel, windows_rules())?;
    let rel = parts.join("/");
    let Some((leaf, parents)) = parts.split_last() else {
        let md = share.dir_metadata().map_err(map_io)?;
        let parent = share.try_clone().map_err(PathError::Io)?;
        return Ok((Found { rel, md }, parent));
    };
    let parent = open_dir(share, parents)?;
    let md = parent.symlink_metadata(leaf).map_err(map_io)?;
    if md.file_type().is_symlink() {
        return Err(PathError::Symlink);
    }
    Ok((Found { rel, md }, parent))
}

/// `lstat` the item `name` inside `dir`: [`PathError::NotFound`] if missing,
/// [`PathError::Symlink`] if it is a link.
pub fn lstat_in(dir: &Dir, name: &str) -> Result<Metadata, PathError> {
    let md = dir.symlink_metadata(name).map_err(map_io)?;
    if md.file_type().is_symlink() {
        return Err(PathError::Symlink);
    }
    Ok(md)
}

/// A client path for something that may not exist yet (the target of an
/// upload, mkdir or rename), resolved up to its parent folder.
#[derive(Debug)]
pub struct NewTarget {
    pub path: SafePath,
    /// Handle on the parent folder. Short-lived: drop it as soon as the
    /// operation that needs it is done.
    pub parent: Dir,
    /// Relative paths of the folders created on the way (see [`resolve_new`]).
    pub created: Vec<String>,
    /// `lstat` of the item itself, if it exists. A symlink is refused, except
    /// by [`resolve_new_taking_links`].
    pub existing: Option<Metadata>,
}

/// The write-side counterpart of [`resolve`]: validate a client path, open its
/// parent folder from the share root without following links, and look at the
/// last component. With `create_parents`, missing parent folders are created
/// (through the handle of the folder above each one). The root itself is not a
/// valid target. A path over [`MAX_WRITE_PATH`] bytes is refused
/// ([`PathError::TooLong`]) before anything is created. On an error nothing is left behind: the folders this call
/// created are removed again (see [`remove_created`]); on success the caller
/// owns [`NewTarget::created`].
pub fn resolve_new(share: &Dir, rel: &str, create_parents: bool) -> Result<NewTarget, PathError> {
    resolve_new_with(share, rel, create_parents, false)
}

/// [`resolve_new`], except that a symlink in the last component is not refused:
/// it is reported in [`NewTarget::existing`] like any other item holding the
/// name. A symlink in a parent component is still refused. Only for a caller
/// that never writes through the last component, such as a restore, which
/// renames into a free name and leaves the link as it is.
pub fn resolve_new_taking_links(
    share: &Dir,
    rel: &str,
    create_parents: bool,
) -> Result<NewTarget, PathError> {
    resolve_new_with(share, rel, create_parents, true)
}

fn resolve_new_with(
    share: &Dir,
    rel: &str,
    create_parents: bool,
    link_leaf_is_taken: bool,
) -> Result<NewTarget, PathError> {
    // Before `split_rel`, so that a path of a million components is not even
    // split. `/` and `\` are one byte each, so the length is the same either way.
    if rel.len() > MAX_WRITE_PATH {
        return Err(PathError::TooLong);
    }
    let parts = split_rel(rel, windows_rules())?;
    let Some((leaf, parents)) = parts.split_last() else {
        return Err(PathError::EmptyComponent);
    };
    let mut created = Vec::new();
    match walk_to_leaf(
        share,
        leaf,
        parents,
        create_parents,
        link_leaf_is_taken,
        &mut created,
    ) {
        Ok((parent, existing)) => Ok(NewTarget {
            path: SafePath {
                rel: parts.join("/"),
            },
            parent,
            created,
            existing,
        }),
        Err(e) => {
            // Nothing was announced and no caller gets `created`, so leave the
            // share as this request found it. The walk's handles are closed
            // by now, as Windows requires before a folder can go.
            remove_created(share, &created);
            Err(e)
        }
    }
}

/// The part of [`resolve_new_with`] that can fail after it has created
/// folders. Each one is pushed to `created` as soon as it exists, so the
/// caller can remove them whatever the error.
fn walk_to_leaf(
    share: &Dir,
    leaf: &str,
    parents: &[&str],
    create_parents: bool,
    link_leaf_is_taken: bool,
    created: &mut Vec<String>,
) -> Result<(Dir, Option<Metadata>), PathError> {
    let mut parent = share.try_clone().map_err(PathError::Io)?;
    for (i, p) in parents.iter().enumerate() {
        parent = match open_child_dir(&parent, p) {
            Err(PathError::NotFound) if create_parents => {
                match parent.create_dir(p) {
                    Ok(()) => created.push(parents[..=i].join("/")),
                    // Raced with another request that made it first.
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(PathError::Io(e)),
                }
                open_child_dir(&parent, p)?
            }
            other => other?,
        };
    }
    let looked_up = if link_leaf_is_taken {
        parent.symlink_metadata(leaf).map_err(map_io)
    } else {
        lstat_in(&parent, leaf)
    };
    let existing = match looked_up {
        Ok(md) => Some(md),
        Err(PathError::NotFound) => None,
        Err(e) => return Err(e),
    };
    Ok((parent, existing))
}

/// Remove the folders a request created (see [`NewTarget::created`]), deepest
/// first, and return the parent of each one that went. Only `remove_dir`,
/// which fails on a folder that isn't empty: a parallel request may have put a
/// file or a folder in one, and then it stays (as do its parents, which can't
/// be empty either). Failures are ignored. Only the names in `created` are
/// touched, never anything that was there before. Drop the handle on the
/// folder the request worked in first, or Windows refuses.
pub fn remove_created(share: &Dir, created: &[String]) -> Vec<String> {
    let mut removed = Vec::new();
    for rel in created.iter().rev() {
        let parts = trusted(rel);
        let Some((leaf, parents)) = parts.split_last() else {
            continue;
        };
        if let Ok(dir) = open_dir(share, parents)
            && dir.remove_dir(leaf).is_ok()
        {
            removed.push(parents.join("/"));
        }
    }
    removed
}

/// Open the parent folder of `rel` (a normalized relative path from an earlier
/// lookup) and return it with the final name. Not the root.
pub fn open_parent<'a>(share: &Dir, rel: &'a str) -> Result<(Dir, &'a str), PathError> {
    let parts = trusted(rel);
    let Some((leaf, parents)) = parts.split_last() else {
        return Err(PathError::EmptyComponent);
    };
    Ok((open_dir(share, parents)?, leaf))
}

/// Create the file `name` inside `dir`, failing if anything (a symlink too)
/// is already there.
pub fn create_new_file(dir: &Dir, name: &str) -> io::Result<std::fs::File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true).follow(FollowSymlinks::No);
    dir.open_with(name, &opts).map(cap_std::fs::File::into_std)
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
    open_file_in(&open_dir(share, parents)?, leaf)
}

/// [`open_file`] for a file whose parent folder is already open.
pub fn open_file_in(
    parent: &Dir,
    leaf: &str,
) -> Result<(std::fs::File, std::fs::Metadata), PathError> {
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
    fn resolve_with_parent_hands_back_the_folder_holding_the_item() {
        let (_t, share) = setup();
        let (f, parent) = resolve_with_parent(&share, "sub/file.txt").expect("file");
        assert_eq!((f.rel.as_str(), f.name()), ("sub/file.txt", "file.txt"));
        let (file, md) = open_file_in(&parent, f.name()).expect("open");
        assert!(md.is_file() && md.len() == 2);
        drop(file);
        let (f, parent) = resolve_with_parent(&share, "sub").expect("dir");
        assert!(f.md.is_dir());
        let inner = open_child_dir(&parent, f.name()).expect("child");
        assert!(inner.metadata("file.txt").expect("stat").is_file());
        let (f, parent) = resolve_with_parent(&share, "").expect("root");
        assert!(f.is_root() && parent.metadata("top.txt").is_ok());
        assert!(matches!(
            resolve_with_parent(&share, "nope"),
            Err(PathError::NotFound)
        ));
        assert!(matches!(
            resolve_with_parent(&share, "sub/file.txt/x"),
            Err(PathError::NotADirectory)
        ));
        // A file is not a folder, and a missing leaf is not found.
        let (_, parent) = resolve_with_parent(&share, "sub/file.txt").expect("file");
        assert!(matches!(
            open_child_dir(&parent, "file.txt"),
            Err(PathError::NotADirectory)
        ));
        assert!(matches!(
            open_file_in(&parent, "nope"),
            Err(PathError::NotFound)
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
    fn remove_created_removes_only_empty_folders_deepest_first() {
        let (_t, share) = setup();
        share.create_dir_all("n/m").expect("mk");
        let created = vec!["n".to_string(), "n/m".to_string()];
        // A parallel request put a file in the inner folder: both stay.
        share.write("n/m/f", b"1").expect("w");
        assert!(remove_created(&share, &created).is_empty());
        assert!(share.is_dir("n/m"));
        // Only the inner folder is empty: it goes, its parent has a file.
        share.remove_file("n/m/f").expect("rm");
        share.write("n/g", b"2").expect("w");
        assert_eq!(remove_created(&share, &created), ["n"]);
        assert!(!share.exists("n/m"));
        assert!(share.is_file("n/g"));
        // Both empty: both go, and the parents come back in removal order.
        share.remove_file("n/g").expect("rm");
        share.create_dir("n/m").expect("mk");
        assert_eq!(remove_created(&share, &created), ["n", ""]);
        assert!(!share.exists("n"));
        // A folder that is already gone is skipped.
        assert!(remove_created(&share, &created).is_empty());
    }

    #[test]
    fn failed_resolve_new_removes_the_folders_it_created() {
        let (_t, share) = setup();
        let long = "n".repeat(300);
        // The leaf is refused after `x/` and `x/y/` were made: both go.
        assert!(resolve_new(&share, &format!("x/y/{long}"), true).is_err());
        assert!(!share.exists("x"));
        // `x/` was there before, so it stays; only `x/y/` goes.
        share.create_dir("x").expect("mk");
        assert!(resolve_new(&share, &format!("x/y/{long}"), true).is_err());
        assert!(share.is_dir("x"));
        assert!(!share.exists("x/y"));
        // The success path still hands the folders it made to the caller.
        let t = resolve_new(&share, "x/y/z.txt", true).expect("parents");
        assert_eq!(t.created, ["x/y"]);
        assert!(share.is_dir("x/y"));
    }

    /// A write path is bounded, so `created` (every folder's whole path)
    /// stays small; reads are not, or a deeper tree couldn't be browsed.
    #[test]
    fn write_paths_are_bounded_and_read_paths_are_not() {
        let (_t, share) = setup();
        let over = format!("{}bbb", "a/".repeat(2047));
        assert_eq!(over.len(), MAX_WRITE_PATH + 1);
        for create in [true, false] {
            assert!(matches!(
                resolve_new(&share, &over, create),
                Err(PathError::TooLong)
            ));
            assert!(matches!(
                resolve_new_taking_links(&share, &over, create),
                Err(PathError::TooLong)
            ));
        }
        assert!(!share.exists("a"), "nothing was created");
        // The same length, spelled with backslashes, counts the same.
        assert!(matches!(
            resolve_new(&share, &over.replace('/', "\\"), true),
            Err(PathError::TooLong)
        ));
        // Exactly the bound is fine.
        let at = format!("{}bb", "a/".repeat(2047));
        assert_eq!(at.len(), MAX_WRITE_PATH);
        let t = resolve_new(&share, &at, false).expect_err("no parents");
        assert!(matches!(t, PathError::NotFound), "{t}");
        // A tree deeper than the bound can still be read.
        let rel = format!("{}f", "a/".repeat(2049));
        assert!(split_rel(&rel, false).is_ok());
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

    #[test]
    fn resolve_new_semantics() {
        let (_t, share) = setup();
        let t = resolve_new(&share, "sub/new.txt", false).expect("new");
        assert_eq!(t.path.rel, "sub/new.txt");
        assert_eq!(t.path.name(), "new.txt");
        assert_eq!(t.path.parent_rel(), "sub");
        assert!(t.existing.is_none() && t.created.is_empty());
        let t = resolve_new(&share, "sub/file.txt", false).expect("existing");
        assert!(t.existing.expect("md").is_file());
        assert!(matches!(
            resolve_new(&share, "", false),
            Err(PathError::EmptyComponent)
        ));
        assert!(matches!(
            resolve_new(&share, "missing/new.txt", false),
            Err(PathError::NotFound)
        ));
        assert!(matches!(
            resolve_new(&share, "sub/file.txt/x", true),
            Err(PathError::NotADirectory)
        ));
        let t = resolve_new(&share, "x/y/z.txt", true).expect("parents");
        assert_eq!(t.created, vec!["x".to_string(), "x/y".to_string()]);
        assert!(t.parent.symlink_metadata("z.txt").is_err());
        // The parents exist now, so a second call creates nothing.
        let t = resolve_new(&share, "x/y/z.txt", true).expect("again");
        assert!(t.created.is_empty());
        // "%2e%2e" is what the server sees after one decode of "%252e%252e":
        // an ordinary (odd) name, never a parent reference.
        assert!(resolve_new(&share, "%2e%2e", false).is_ok());
    }

    #[test]
    fn hostile_new_paths_are_refused_and_create_nothing() {
        let (t, share) = setup();
        for p in [
            "q/../../z.txt",
            "../outside/new.txt",
            "/etc/new",
            "q//z",
            "q/",
            "q/.z.1-0.lanshare-partial",
        ] {
            assert!(resolve_new(&share, p, true).is_err(), "{p}");
        }
        assert!(!t.path().join("share/q").exists());
        assert!(!t.path().join("outside/new.txt").exists());
    }

    #[test]
    fn open_parent_splits_off_the_name() {
        let (_t, share) = setup();
        let (dir, leaf) = open_parent(&share, "sub/file.txt").expect("parent");
        assert_eq!(leaf, "file.txt");
        assert!(dir.symlink_metadata("file.txt").is_ok());
        let (dir, leaf) = open_parent(&share, "top.txt").expect("top");
        assert_eq!(leaf, "top.txt");
        assert!(dir.symlink_metadata("sub").is_ok());
        assert!(open_parent(&share, "").is_err());
    }

    #[test]
    fn create_new_file_never_replaces() {
        let (_t, share) = setup();
        let dir = open_dir(&share, &parts("sub")).expect("dir");
        let mut f = create_new_file(&dir, "made.txt").expect("create");
        io::Write::write_all(&mut f, b"x").expect("write");
        let e = create_new_file(&dir, "made.txt").expect_err("exists");
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        let e = create_new_file(&dir, "file.txt").expect_err("exists");
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
    }

    /// Windows rules are on without any flag, in the write resolver too.
    #[cfg(windows)]
    #[test]
    fn windows_rules_enforced_at_runtime() {
        let (_t, share) = setup();
        for name in ["CON", "nul.txt", "a:b", "trailing."] {
            for rel in [name.to_string(), format!("sub/{name}")] {
                assert!(resolve(&share, &rel).is_err(), "resolve {rel:?}");
                assert!(resolve_new(&share, &rel, false).is_err(), "new {rel:?}");
                assert!(
                    resolve_new(&share, &format!("new/{rel}"), true).is_err(),
                    "new new/{rel:?}"
                );
                assert!(
                    resolve_new(&share, &format!("{rel}/x.txt"), true).is_err(),
                    "new {rel:?}/x.txt"
                );
            }
        }
        // Nothing was created by the rejected calls.
        let mut names: Vec<String> = share
            .entries()
            .expect("entries")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(names, vec!["sub".to_string(), "top.txt".to_string()]);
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

        #[test]
        fn new_targets_refuse_a_link_at_any_component_and_create_nothing() {
            let (t, share) = setup();
            link(&t, "dir", &t.path().join("outside"));
            link(&t, "sub/inner", &t.path().join("outside"));
            link(&t, "leaf.txt", &t.path().join("outside/secret.txt"));
            for rel in [
                "dir/new.txt",
                "dir/a/b.txt",
                "sub/inner/new.txt",
                "sub/inner/a/b.txt",
                // The last component too: an upload must not write through it.
                "leaf.txt",
                "dir",
            ] {
                for create in [false, true] {
                    assert!(
                        matches!(resolve_new(&share, rel, create), Err(PathError::Symlink)),
                        "{rel} (create_parents: {create})"
                    );
                }
            }
            let outside = t.path().join("outside");
            assert!(!outside.join("new.txt").exists() && !outside.join("a").exists());
            assert_eq!(fs::read(outside.join("secret.txt")).expect("r"), b"secret");
        }

        /// A handle opened before a swap keeps writing into its own folder, and
        /// a lookup after the swap meets the link instead of following it.
        #[test]
        fn writes_through_a_handle_stay_in_its_folder_after_a_swap() {
            let (t, share) = setup();
            let share_dir = t.path().join("share");
            let held = open_dir(&share, &parts("sub")).expect("open before the swap");
            fs::rename(share_dir.join("sub"), share_dir.join("sub-old")).expect("mv");
            symlink(t.path().join("outside"), share_dir.join("sub")).expect("ln");

            create_new_file(&held, "made.txt").expect("create");
            held.rename("file.txt", &held, "renamed.txt")
                .expect("rename");
            held.create_dir("newdir").expect("mkdir");
            assert!(share_dir.join("sub-old/made.txt").is_file());
            assert!(share_dir.join("sub-old/renamed.txt").is_file());
            assert!(share_dir.join("sub-old/newdir").is_dir());
            let outside = t.path().join("outside");
            assert!(!outside.join("made.txt").exists());
            assert!(!outside.join("newdir").exists());

            assert!(matches!(
                resolve_new(&share, "sub/other.txt", true),
                Err(PathError::Symlink)
            ));
            assert!(matches!(
                open_parent(&share, "sub/secret.txt"),
                Err(PathError::Symlink)
            ));
            assert_eq!(fs::read(outside.join("secret.txt")).expect("r"), b"secret");
        }

        #[test]
        fn removing_through_a_parent_handle_never_follows_a_link() {
            let (t, share) = setup();
            let share_dir = t.path().join("share");
            symlink(t.path().join("outside"), share_dir.join("dirlink")).expect("ln");
            // A link where a folder was expected: at most the link itself goes,
            // and what it points to is neither emptied nor removed.
            share.remove_dir_all("dirlink").expect("remove the link");
            assert!(share.symlink_metadata("dirlink").is_err());
            assert!(t.path().join("outside/secret.txt").is_file());
            symlink(
                t.path().join("outside/secret.txt"),
                share_dir.join("filelink"),
            )
            .expect("ln");
            share.remove_file("filelink").expect("remove the link");
            assert!(t.path().join("outside/secret.txt").is_file());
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
