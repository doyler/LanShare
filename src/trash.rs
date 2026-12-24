//! The trash: deleted items wait in `.lanshare-trash/` at the share root until
//! they are restored or purged.
//!
//! Layout, in plain files (no database):
//!
//! ```text
//! .lanshare-trash/<id>/item        the moved file or folder, mtime untouched
//! .lanshare-trash/<id>/meta.json   {path, name, isDir, deletedAt}
//! ```
//!
//! A rename keeps the mtime, so the time of deletion (which the purge needs)
//! lives in `meta.json`. Every ID is unique, so deleting the same name twice
//! gives two entries.
//!
//! The previous version of a file that an upload or an editor save replaces
//! goes to the same store ([`replace_keeping`]), so it is listed, restored and
//! purged like a deleted file.
//!
//! Everything here is blocking and acts through folder handles, like the rest
//! of the writes (see [`crate::confined`]). The trash name is reserved in
//! [`crate::paths::validate_component`], so no client path can name it; this
//! module opens it itself, by name, below the share handle.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_std::fs::Dir;
use serde::{Deserialize, Serialize};

use crate::confined::{self, lstat_in, open_child_dir};
use crate::error::{AppError, AppResult};
use crate::paths::{PathError, TRASH_DIR};
use crate::util::{link_unsupported, now_secs, rename_noreplace, system_time_secs, unique_name};

/// Name of the moved item inside its entry folder.
const ITEM: &str = "item";
const META: &str = "meta.json";
/// A larger `meta.json` is not ours; it is not read.
const META_MAX: u64 = 64 * 1024;
/// Tries at a free name on restore, when another request takes it first.
const RESTORE_ATTEMPTS: usize = 20;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    /// Where the item was, relative to the share root.
    path: String,
    name: String,
    is_dir: bool,
    /// Unix seconds.
    deleted_at: i64,
}

/// One trashed item, as `GET /api/trash` lists it.
#[derive(Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrashEntry {
    pub id: String,
    /// Original path (relative to the share root).
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    /// 0 for a folder, like the file list.
    pub size: u64,
    /// Unix seconds.
    pub deleted_at: i64,
}

/// What a restore did, for the caller to announce.
#[derive(Debug)]
pub struct Restored {
    /// Where the item ended up (not the original path if the name was taken).
    pub path: String,
    /// Folders recreated on the way, outermost first.
    pub created: Vec<String>,
}

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn new_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}-{n}")
}

/// An ID from a client: one plain component, so it can't climb out of the
/// trash folder.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn check_id(id: &str) -> AppResult<()> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(AppError::bad_request("Invalid trash id"))
    }
}

/// Open the trash folder, creating it if asked. `Ok(None)` if it doesn't exist.
fn open_trash(share: &Dir, create: bool) -> io::Result<Option<Dir>> {
    if create {
        match share.create_dir(TRASH_DIR) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    match open_child_dir(share, TRASH_DIR) {
        Ok(d) => Ok(Some(d)),
        Err(PathError::NotFound) if !create => Ok(None),
        Err(e) => Err(confined::path_io(e)),
    }
}

fn read_meta(entry: &Dir) -> Option<Meta> {
    let (mut file, md) = confined::open_file_in(entry, META).ok()?;
    if !md.is_file() || md.len() > META_MAX {
        return None;
    }
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    serde_json::from_str(&text).ok()
}

/// Write the entry's `meta.json` (and close it again: Windows won't rename a
/// folder holding an open handle on something inside it).
fn write_meta(entry: &Dir, rel: &str, leaf: &str, is_dir: bool, now: i64) -> io::Result<()> {
    let meta = Meta {
        path: rel.to_string(),
        name: leaf.to_string(),
        is_dir,
        deleted_at: now,
    };
    let mut file = confined::create_new_file(entry, META)?;
    file.write_all(&serde_json::to_vec(&meta)?)?;
    Ok(())
}

/// Move `leaf` (in `parent`, found at `rel`) into the trash and return its ID.
/// Never replaces anything. On failure nothing is left behind and the item
/// stays where it was; a move that crosses devices (a mount point inside the
/// share) fails with [`io::ErrorKind::CrossesDevices`].
pub fn move_in(
    share: &Dir,
    parent: &Dir,
    leaf: &str,
    rel: &str,
    is_dir: bool,
    now: i64,
) -> io::Result<String> {
    let trash = open_trash(share, true)?.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let id = new_id();
    trash.create_dir(&id)?;
    let moved = (|| -> io::Result<()> {
        let entry = open_child_dir(&trash, &id).map_err(confined::path_io)?;
        write_meta(&entry, rel, leaf, is_dir, now)?;
        rename_noreplace(parent, leaf, &entry, ITEM)
    })();
    match moved {
        Ok(()) => Ok(id),
        Err(e) => {
            if let Err(e2) = trash.remove_dir_all(&id) {
                tracing::warn!("could not clean up a failed trash move: {e2}");
            }
            Err(e)
        }
    }
}

/// Replace the file `leaf` (in `dir`, found at `rel`) by the finished upload
/// `partial` (a name in the same folder), keeping the old file in the trash.
///
/// The old file is hard-linked into a new trash entry first, then the partial
/// is renamed over it. `leaf` is never missing, so a concurrent download or
/// listing sees the old file and then the new one, and the old bytes and mtime
/// live on through the link (the same inode: nothing is copied). If the
/// rename fails the entry is removed again and `leaf` is untouched.
///
/// A filesystem that can't hard-link (FAT/exFAT, some network shares) gets a
/// move into the trash followed by the rename, with a window in between in
/// which `leaf` doesn't exist. If the rename then fails, the file is moved
/// back; should that fail too, the entry stays so the file isn't lost.
///
/// The caller holds the lock that keeps another overwrite from changing `leaf`
/// meanwhile. A trash that can't take the file (a mount point inside the share
/// gives [`io::ErrorKind::CrossesDevices`]) is an error and nothing is
/// replaced.
pub fn replace_keeping(
    share: &Dir,
    dir: &Dir,
    leaf: &str,
    rel: &str,
    partial: &str,
    now: i64,
) -> io::Result<()> {
    replace_keeping_with(share, dir, leaf, rel, partial, now, true)
}

fn replace_keeping_with(
    share: &Dir,
    dir: &Dir,
    leaf: &str,
    rel: &str,
    partial: &str,
    now: i64,
    allow_link: bool,
) -> io::Result<()> {
    let trash = open_trash(share, true)?.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let id = new_id();
    trash.create_dir(&id)?;
    // Set when the old file is only in the entry and couldn't be put back.
    let mut keep_entry = false;
    let done = (|| -> io::Result<()> {
        let entry = open_child_dir(&trash, &id).map_err(confined::path_io)?;
        write_meta(&entry, rel, leaf, false, now)?;
        if allow_link {
            match dir.hard_link(leaf, &entry, ITEM) {
                Ok(()) => return dir.rename(partial, dir, leaf),
                Err(e) if link_unsupported(&e) => {}
                Err(e) => return Err(e),
            }
        }
        rename_noreplace(dir, leaf, &entry, ITEM)?;
        let Err(e) = dir.rename(partial, dir, leaf) else {
            return Ok(());
        };
        if let Err(e2) = rename_noreplace(&entry, ITEM, dir, leaf) {
            tracing::warn!("could not put a file back after a failed replace: {e2}");
            keep_entry = true;
        }
        Err(e)
    })();
    if done.is_err()
        && !keep_entry
        && let Err(e) = trash.remove_dir_all(&id)
    {
        tracing::warn!("could not clean up a failed trash entry: {e}");
    }
    done
}

/// Every restorable item, newest deletion first.
pub fn list(share: &Dir) -> AppResult<Vec<TrashEntry>> {
    let Some(trash) = open_trash(share, false)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in trash.entries()? {
        let Ok(entry) = entry else { continue };
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if !valid_id(&id) {
            continue;
        }
        let Ok(dir) = open_child_dir(&trash, &id) else {
            continue;
        };
        // An entry whose move never finished has no item: not restorable.
        let Ok(item) = lstat_in(&dir, ITEM) else {
            continue;
        };
        let meta = read_meta(&dir).unwrap_or_else(|| Meta {
            // No readable metadata: it can still be restored, to the root.
            path: id.clone(),
            name: id.clone(),
            is_dir: item.is_dir(),
            deleted_at: entry_time(&entry),
        });
        out.push(TrashEntry {
            id,
            path: meta.path,
            name: meta.name,
            is_dir: item.is_dir(),
            size: if item.is_dir() { 0 } else { item.len() },
            deleted_at: meta.deleted_at,
        });
    }
    out.sort_by(|a, b| b.deleted_at.cmp(&a.deleted_at).then(b.id.cmp(&a.id)));
    Ok(out)
}

/// How many entries [`list`] would show: the ones with an item to restore.
/// Reads no metadata, since `/api/info` asks for it on every refresh. Zero if
/// the trash can't be read.
pub fn count(share: &Dir) -> usize {
    let Ok(Some(trash)) = open_trash(share, false) else {
        return 0;
    };
    let Ok(entries) = trash.entries() else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|id| valid_id(id))
        .filter_map(|id| open_child_dir(&trash, &id).ok())
        .filter(|dir| lstat_in(dir, ITEM).is_ok())
        .count()
}

fn entry_time(entry: &cap_std::fs::DirEntry) -> i64 {
    entry
        .metadata()
        .and_then(|m| confined::modified(&m))
        .map(|t| system_time_secs(Ok(t)))
        .unwrap_or(0)
}

/// Put an item back where it was, recreating missing folders on the way. If
/// something has taken its name meanwhile (a symlink counts, and is left
/// alone), it gets `name (1).ext` instead.
pub fn restore(share: &Dir, id: &str) -> AppResult<Restored> {
    check_id(id)?;
    let trash = open_trash(share, false)?.ok_or_else(not_found)?;
    let entry = open_child_dir(&trash, id)?;
    lstat_in(&entry, ITEM)?;
    let meta = read_meta(&entry).unwrap_or_else(|| Meta {
        path: id.to_string(),
        name: id.to_string(),
        is_dir: false,
        deleted_at: 0,
    });
    let target = confined::resolve_new_taking_links(share, &meta.path, true)?;
    let created = target.created;
    let parent = target.parent;
    let name = target.path.name().to_string();
    let placed = place(&entry, &parent, &name, target.existing.is_some());
    // Close the folder before removing any: Windows refuses otherwise.
    drop(parent);
    let candidate = match placed {
        Ok(candidate) => candidate,
        Err(e) => {
            // Nothing was put back, so nothing was announced either: leave
            // the share as this request found it.
            confined::remove_created(share, &created);
            return Err(e);
        }
    };
    let path = confined::join(target.path.parent_rel(), &candidate);
    drop(entry);
    // The item is back; a leftover entry folder is only clutter (the purge
    // takes it, and the list skips it).
    if let Err(e) = trash.remove_dir_all(id) {
        tracing::warn!("could not remove a restored trash entry: {e}");
    }
    Ok(Restored { path, created })
}

/// Move the item out of its trash entry into `parent`, under `name` or, if
/// that is taken, the first free `name (N).ext`. Returns the name it got.
fn place(entry: &Dir, parent: &Dir, name: &str, mut taken: bool) -> AppResult<String> {
    let mut candidate = name.to_string();
    for _ in 0..RESTORE_ATTEMPTS {
        if taken {
            candidate = unique_name(parent, name)?;
        }
        match rename_noreplace(entry, ITEM, parent, &candidate) {
            Ok(()) => return Ok(candidate),
            // Another request took the name between the check and the move.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => taken = true,
            Err(e) => return Err(e.into()),
        }
    }
    Err(AppError::conflict(
        "Could not find a free name to restore to",
    ))
}

/// Delete one entry for good.
pub fn remove(share: &Dir, id: &str) -> AppResult<()> {
    check_id(id)?;
    let trash = open_trash(share, false)?.ok_or_else(not_found)?;
    if !lstat_in(&trash, id)?.is_dir() {
        return Err(not_found());
    }
    trash.remove_dir_all(id)?;
    Ok(())
}

fn not_found() -> AppError {
    AppError::not_found("No such item in the trash")
}

/// Remove every entry deleted more than `days` days before `now` (Unix
/// seconds), and return how many went. An entry with no readable metadata
/// counts from its folder's mtime; one whose move never finished goes the
/// same way once it is old enough. `days == 0` purges nothing.
pub fn purge(share: &Dir, now: i64, days: u32) -> usize {
    if days == 0 {
        return 0;
    }
    let cutoff = now.saturating_sub(i64::from(days) * 86_400);
    let Ok(Some(trash)) = open_trash(share, false) else {
        return 0;
    };
    let Ok(entries) = trash.entries() else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if !valid_id(&id) {
            continue;
        }
        let deleted_at = match open_child_dir(&trash, &id) {
            Ok(dir) => read_meta(&dir)
                .map(|m| m.deleted_at)
                .unwrap_or_else(|| entry_time(&entry)),
            Err(_) => continue,
        };
        if deleted_at < cutoff {
            match trash.remove_dir_all(&id) {
                Ok(()) => removed += 1,
                Err(e) => tracing::warn!("could not purge a trash entry: {e}"),
            }
        }
    }
    removed
}

/// [`purge`] as of now.
pub fn purge_now(share: &Dir, days: u32) -> usize {
    purge(share, now_secs(), days)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn open(p: &Path) -> Dir {
        Dir::open_ambient_dir(p, cap_std::ambient_authority()).expect("open dir")
    }

    fn trash_file(share: &Dir, parent: &Dir, name: &str, rel: &str, now: i64) -> String {
        let is_dir = parent.symlink_metadata(name).expect("md").is_dir();
        move_in(share, parent, name, rel, is_dir, now).expect("move in")
    }

    #[test]
    fn ids_are_single_plain_components() {
        assert!(valid_id(&new_id()));
        for bad in ["", "..", "a/b", "a\\b", "../x", ".", "a b", &"x".repeat(65)] {
            assert!(!valid_id(bad), "{bad:?}");
        }
        assert_ne!(new_id(), new_id());
    }

    #[test]
    fn a_trashed_file_comes_back_with_its_bytes_and_mtime() {
        let t = tempfile::tempdir().expect("tmp");
        fs::write(t.path().join("a.txt"), b"hello").expect("w");
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        fs::File::options()
            .write(true)
            .open(t.path().join("a.txt"))
            .expect("open")
            .set_modified(old)
            .expect("mtime");
        let share = open(t.path());
        let id = trash_file(&share, &share, "a.txt", "a.txt", 5);
        assert!(!t.path().join("a.txt").exists());
        let listed = list(&share).expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0].id.as_str(), listed[0].size), (id.as_str(), 5));
        let back = restore(&share, &id).expect("restore");
        assert_eq!(back.path, "a.txt");
        assert_eq!(fs::read(t.path().join("a.txt")).expect("read"), b"hello");
        let mtime = fs::metadata(t.path().join("a.txt"))
            .and_then(|m| m.modified())
            .expect("mtime");
        assert_eq!(mtime, old);
        assert!(list(&share).expect("list").is_empty());
    }

    #[test]
    fn restore_takes_a_free_name_and_recreates_parents() {
        let t = tempfile::tempdir().expect("tmp");
        fs::create_dir_all(t.path().join("d/e")).expect("mk");
        fs::write(t.path().join("d/e/x.txt"), b"old").expect("w");
        let share = open(t.path());
        let parent = open(&t.path().join("d/e"));
        let id = trash_file(&share, &parent, "x.txt", "d/e/x.txt", 1);
        drop(parent);
        fs::remove_dir_all(t.path().join("d")).expect("rm");
        let back = restore(&share, &id).expect("restore");
        assert_eq!(back.path, "d/e/x.txt");
        assert_eq!(back.created, ["d", "d/e"]);
        assert_eq!(fs::read(t.path().join("d/e/x.txt")).expect("r"), b"old");

        // The name is taken now: the second copy gets a new one.
        let parent = open(&t.path().join("d/e"));
        let id = trash_file(&share, &parent, "x.txt", "d/e/x.txt", 2);
        fs::write(t.path().join("d/e/x.txt"), b"new").expect("w");
        let back = restore(&share, &id).expect("restore");
        assert_eq!(back.path, "d/e/x (1).txt");
        assert_eq!(fs::read(t.path().join("d/e/x.txt")).expect("r"), b"new");
        assert_eq!(fs::read(t.path().join("d/e/x (1).txt")).expect("r"), b"old");
    }

    /// Trash `<root>/a/b/x.txt`, then `a` itself, so a restore has to recreate
    /// `a/b`. Returns the entry's id. With `keep_a`, `a/other.txt` is put back
    /// first, so `a` exists when the restore runs.
    #[cfg(unix)]
    fn trash_nested(t: &Path, share: &Dir, keep_a: bool) -> String {
        fs::create_dir_all(t.join("a/b")).expect("mk");
        fs::write(t.join("a/b/x.txt"), b"x").expect("w");
        let parent = open(&t.join("a/b"));
        let id = trash_file(share, &parent, "x.txt", "a/b/x.txt", 1);
        drop(parent);
        fs::remove_dir_all(t.join("a/b")).expect("rm");
        if !keep_a {
            fs::remove_dir(t.join("a")).expect("rm");
        }
        id
    }

    /// Make the move out of the trash entry fail: the entry stays readable but
    /// can't be changed. Returns false when permissions don't bite (root).
    #[cfg(unix)]
    fn block_entry(t: &Path, id: &str) -> bool {
        use std::os::unix::fs::PermissionsExt;
        let entry = t.join(TRASH_DIR).join(id);
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o500)).expect("chmod");
        if fs::write(entry.join("probe"), b"").is_ok() {
            fs::remove_file(entry.join("probe")).expect("rm");
            return false;
        }
        true
    }

    #[cfg(unix)]
    fn unblock_entry(t: &Path, id: &str) {
        use std::os::unix::fs::PermissionsExt;
        let entry = t.join(TRASH_DIR).join(id);
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o700)).expect("chmod");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_restore_removes_the_folders_it_created() {
        let t = tempfile::tempdir().expect("tmp");
        let share = open(t.path());
        let id = trash_nested(t.path(), &share, false);
        if !block_entry(t.path(), &id) {
            return;
        }
        let err = restore(&share, &id);
        unblock_entry(t.path(), &id);
        assert!(err.is_err(), "the move should have failed");
        assert!(!t.path().join("a").exists(), "a and a/b are left behind");
        // The item is still in the trash, so a later restore can succeed.
        let back = restore(&share, &id).expect("restore");
        assert_eq!(back.created, ["a", "a/b"]);
        assert_eq!(fs::read(t.path().join("a/b/x.txt")).expect("r"), b"x");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_restore_keeps_folders_that_were_already_there() {
        let t = tempfile::tempdir().expect("tmp");
        let share = open(t.path());
        let id = trash_nested(t.path(), &share, true);
        fs::write(t.path().join("a/other.txt"), b"o").expect("w");
        if !block_entry(t.path(), &id) {
            return;
        }
        let err = restore(&share, &id);
        unblock_entry(t.path(), &id);
        assert!(err.is_err(), "the move should have failed");
        assert!(!t.path().join("a/b").exists());
        assert_eq!(fs::read(t.path().join("a/other.txt")).expect("r"), b"o");
    }

    /// Trash `notes.txt` (holding `body`) from a fresh share.
    #[cfg(unix)]
    fn trash_notes(t: &Path, share: &Dir, body: &[u8]) -> String {
        fs::write(t.join("notes.txt"), body).expect("w");
        trash_file(share, share, "notes.txt", "notes.txt", 1)
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_at_the_old_name_counts_as_taken() {
        let t = tempfile::tempdir().expect("tmp");
        let share = open(t.path());
        let id = trash_notes(t.path(), &share, b"old");
        let target = t.path().join("nowhere");
        std::os::unix::fs::symlink(&target, t.path().join("notes.txt")).expect("ln");
        let back = restore(&share, &id).expect("restore");
        assert_eq!(back.path, "notes (1).txt");
        assert_eq!(fs::read(t.path().join("notes (1).txt")).expect("r"), b"old");
        assert_eq!(
            fs::read_link(t.path().join("notes.txt")).expect("ln"),
            target
        );
        assert!(!target.exists(), "nothing was written through the link");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_share_at_the_old_name_is_left_alone() {
        let t = tempfile::tempdir().expect("tmp");
        let outside = tempfile::tempdir().expect("tmp");
        let share = open(t.path());
        let id = trash_notes(t.path(), &share, b"old");
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, b"secret").expect("w");
        std::os::unix::fs::symlink(&secret, t.path().join("notes.txt")).expect("ln");
        let back = restore(&share, &id).expect("restore");
        assert_eq!(back.path, "notes (1).txt");
        assert_eq!(fs::read(t.path().join("notes (1).txt")).expect("r"), b"old");
        assert_eq!(fs::read(&secret).expect("r"), b"secret");
        assert_eq!(
            fs::read_link(t.path().join("notes.txt")).expect("ln"),
            secret
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_in_a_parent_of_the_old_path_is_still_refused() {
        // (a) `a` is a folder and `a/b` a link; (b) `a` itself is a link.
        for link_a in [false, true] {
            let t = tempfile::tempdir().expect("tmp");
            let outside = tempfile::tempdir().expect("tmp");
            let share = open(t.path());
            let id = trash_nested(t.path(), &share, !link_a);
            if link_a {
                std::os::unix::fs::symlink(outside.path(), t.path().join("a")).expect("ln");
            } else {
                std::os::unix::fs::symlink(outside.path(), t.path().join("a/b")).expect("ln");
            }
            let err = restore(&share, &id);
            assert!(err.is_err(), "restored through a link (link_a={link_a})");
            let outside_entries = fs::read_dir(outside.path()).expect("ls").count();
            assert_eq!(
                outside_entries, 0,
                "wrote through the link (link_a={link_a})"
            );
            let a = fs::symlink_metadata(t.path().join("a")).expect("a");
            assert_eq!(a.file_type().is_symlink(), link_a, "a was replaced");
            assert_eq!(list(&share).expect("list").len(), 1, "the entry went");
        }
    }

    /// `doc.txt` (old bytes, an old mtime) next to a finished upload `.p`.
    fn doc_and_partial(t: &Path) -> SystemTime {
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        fs::write(t.join("doc.txt"), b"old").expect("w");
        fs::File::options()
            .write(true)
            .open(t.join("doc.txt"))
            .expect("open")
            .set_modified(old)
            .expect("mtime");
        fs::write(t.join(".p"), b"new").expect("w");
        old
    }

    /// The old version is restorable beside the new one, whether the old file
    /// was kept by a hard link or (no hard links here) by a move.
    #[test]
    fn a_replaced_file_comes_back_as_a_copy_beside_the_new_one() {
        for allow_link in [true, false] {
            let t = tempfile::tempdir().expect("tmp");
            let old = doc_and_partial(t.path());
            let share = open(t.path());
            replace_keeping_with(&share, &share, "doc.txt", "doc.txt", ".p", 7, allow_link)
                .expect("replace");
            assert_eq!(fs::read(t.path().join("doc.txt")).expect("r"), b"new");
            assert!(!t.path().join(".p").exists());
            let listed = list(&share).expect("list");
            assert_eq!(listed.len(), 1, "allow_link={allow_link}");
            assert_eq!((listed[0].path.as_str(), listed[0].size), ("doc.txt", 3));
            assert_eq!(listed[0].deleted_at, 7);
            let back = restore(&share, &listed[0].id).expect("restore");
            assert_eq!(back.path, "doc (1).txt", "never replaces the newer file");
            assert_eq!(fs::read(t.path().join("doc (1).txt")).expect("r"), b"old");
            assert_eq!(fs::read(t.path().join("doc.txt")).expect("r"), b"new");
            let mtime = fs::metadata(t.path().join("doc (1).txt"))
                .and_then(|m| m.modified())
                .expect("mtime");
            assert_eq!(mtime, old, "allow_link={allow_link}");
        }
    }

    /// A rename that fails leaves the old file where it was, no trash entry
    /// and nothing else behind.
    #[test]
    fn a_failed_replace_leaves_the_original_and_no_entry() {
        for allow_link in [true, false] {
            let t = tempfile::tempdir().expect("tmp");
            doc_and_partial(t.path());
            fs::remove_file(t.path().join(".p")).expect("rm");
            let share = open(t.path());
            let err =
                replace_keeping_with(&share, &share, "doc.txt", "doc.txt", ".p", 7, allow_link)
                    .expect_err("no partial to move in");
            assert_eq!(err.kind(), io::ErrorKind::NotFound);
            assert_eq!(fs::read(t.path().join("doc.txt")).expect("r"), b"old");
            assert!(
                list(&share).expect("list").is_empty(),
                "allow_link={allow_link}"
            );
            let left: Vec<_> = fs::read_dir(t.path().join(TRASH_DIR))
                .expect("ls")
                .collect();
            assert!(left.is_empty(), "an entry folder was left behind");
        }
    }

    #[test]
    fn deleting_the_same_name_twice_keeps_both() {
        let t = tempfile::tempdir().expect("tmp");
        let share = open(t.path());
        fs::write(t.path().join("a"), b"1").expect("w");
        let a = trash_file(&share, &share, "a", "a", 1);
        fs::write(t.path().join("a"), b"22").expect("w");
        let b = trash_file(&share, &share, "a", "a", 2);
        assert_ne!(a, b);
        let sizes: Vec<_> = list(&share).expect("list").iter().map(|e| e.size).collect();
        assert_eq!(sizes, [2, 1], "newest first");
    }

    #[test]
    fn purge_removes_only_old_entries() {
        let t = tempfile::tempdir().expect("tmp");
        let share = open(t.path());
        let day = 86_400;
        let now = 100 * day;
        fs::write(t.path().join("old"), b"").expect("w");
        fs::write(t.path().join("new"), b"").expect("w");
        let old = trash_file(&share, &share, "old", "old", now - 31 * day);
        let new = trash_file(&share, &share, "new", "new", now - 29 * day);
        assert_eq!(purge(&share, now, 0), 0, "0 days purges nothing");
        assert_eq!(purge(&share, now, 30), 1);
        let ids: Vec<_> = list(&share)
            .expect("list")
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(ids, [new]);
        assert!(!t.path().join(TRASH_DIR).join(old).exists());
    }

    #[test]
    fn remove_and_restore_refuse_odd_ids() {
        let t = tempfile::tempdir().expect("tmp");
        let share = open(t.path());
        for bad in ["", "..", "a/b", "../x"] {
            assert_eq!(
                remove(&share, bad).expect_err("bad id").status.as_u16(),
                400
            );
            assert_eq!(
                restore(&share, bad).expect_err("bad id").status.as_u16(),
                400
            );
        }
        assert_eq!(
            remove(&share, "nope").expect_err("missing").status.as_u16(),
            404
        );
        assert_eq!(
            restore(&share, "nope")
                .expect_err("missing")
                .status
                .as_u16(),
            404
        );
    }
}
