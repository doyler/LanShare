//! Streaming ZIP writer (STORE method, data descriptors, ZIP64 when needed).
//!
//! The archive is produced on the fly by a background task and sent to the
//! response body through a small bounded channel, so memory stays flat no
//! matter how large the archive is. Because entries are stored (not
//! compressed) and sizes are taken from `stat` up front, the exact archive
//! length is known in advance and sent as `Content-Length`, which gives the
//! browser a real progress bar and ETA.
//!
//! Format notes:
//! * General purpose flag bit 3 (data descriptor) is set for files, because the
//!   CRC-32 is only known after streaming the data; bit 11 marks UTF-8 names.
//! * An entry whose size is ≥ 0xFFFFFFFF gets a ZIP64 extra field in its local
//!   header and a 64-bit data descriptor.
//! * The central directory uses ZIP64 extra fields for any overflowing size or
//!   offset, and a ZIP64 end-of-central-directory record + locator are written
//!   when there are ≥ 0xFFFF entries or the directory offset/size overflows.
//! * Each entry carries an "extended timestamp" (0x5455) extra field with the
//!   Unix mtime; the DOS date/time fields are UTC.
//! * Exactly `size` bytes (from stat) are read from each file. If a file shrank
//!   while being streamed the archive is aborted rather than silently corrupted.
//! * Nothing here keeps a filesystem path. The walk and every file open start
//!   from the share's directory handle and refuse symlinks ([`crate::confined`]),
//!   so a folder swapped for a link while a slow download runs is never
//!   followed: the archive stops instead of carrying a file from outside the
//!   share.

use std::collections::HashSet;
use std::io;

use bytes::{Bytes, BytesMut};
use cap_std::fs::Dir;
use futures_util::Stream;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;

use crate::confined::{self, Found};
use crate::paths::{PARTIAL_SUFFIX, PathError, validate_component};
use crate::state::AppState;
use crate::util::{dos_datetime, system_time_secs};
use crate::walk::Cancel;

const U32_MAX: u64 = 0xFFFF_FFFF;
const READ_CHUNK: usize = 1 << 20;
const FLUSH_AT: usize = 64 * 1024;

/// Top-level folder for a zip of the whole share, so extracting it never
/// scatters files into the current directory. The archive is `lanshare.zip`.
pub const ROOT_ZIP_DIR: &str = "lanshare";

#[derive(Debug, Clone)]
pub struct ZipEntry {
    /// Name inside the archive, `/`-separated; directories end with `/`.
    pub name: String,
    /// Path below the share root, `/`-separated; `""` for the root itself.
    pub rel: String,
    pub size: u64,
    pub mtime: i64,
    pub is_dir: bool,
}

impl ZipEntry {
    fn zip64_local(&self) -> bool {
        !self.is_dir && self.size >= U32_MAX
    }
}

/// Collect archive entries for the given selection. Entry names are relative to
/// each selected item's parent (so zipping `photos` yields `photos/...`); if the
/// share root itself is selected its contents go under [`ROOT_ZIP_DIR`]`/`.
/// Symlinks, special files (FIFOs, sockets, devices), partial uploads and names
/// that aren't valid portable path components are skipped. Duplicate names are
/// skipped. A folder selected again under another spelling (same device and
/// inode) is walked only once, so a long list of repeats costs one walk.
/// Blocking; fails with `Interrupted` once `cancel` is set.
pub fn collect_entries(share: &Dir, items: &[Found], cancel: &Cancel) -> io::Result<Vec<ZipEntry>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut walked = HashSet::new();
    for item in items {
        cancel.check()?;
        let md = &item.md;
        if md.file_type().is_symlink() {
            continue;
        }
        let prefix = if item.is_root() {
            ROOT_ZIP_DIR
        } else {
            item.name()
        };
        if !md.is_dir() {
            if !md.is_file() {
                continue;
            }
            push(
                &mut out,
                &mut seen,
                ZipEntry {
                    name: prefix.to_string(),
                    rel: item.rel.clone(),
                    size: md.len(),
                    mtime: system_time_secs(confined::modified(md)),
                    is_dir: false,
                },
            );
            continue;
        }
        if !walked.insert(dir_id(md, item)) {
            continue;
        }
        push(
            &mut out,
            &mut seen,
            ZipEntry {
                name: format!("{prefix}/"),
                rel: item.rel.clone(),
                size: 0,
                mtime: system_time_secs(confined::modified(md)),
                is_dir: true,
            },
        );
        walk_dir(share, &item.rel, prefix, &mut out, &mut seen, cancel)?;
    }
    Ok(out)
}

/// Identity of a directory, independent of how it was spelled.
#[cfg(unix)]
type DirId = (u64, u64);
#[cfg(not(unix))]
type DirId = String;

#[cfg(unix)]
fn dir_id(md: &cap_std::fs::Metadata, _item: &Found) -> DirId {
    use cap_std::fs::MetadataExt;
    (md.dev(), md.ino())
}

/// No stable file index off Unix without an open handle; the lowercased
/// relative path stands in (Windows file names are case-insensitive).
#[cfg(not(unix))]
fn dir_id(_md: &cap_std::fs::Metadata, item: &Found) -> DirId {
    item.rel.to_lowercase()
}

fn push(out: &mut Vec<ZipEntry>, seen: &mut HashSet<String>, e: ZipEntry) {
    if e.name.len() < u16::MAX as usize && seen.insert(e.name.clone()) {
        out.push(e);
    }
}

fn walk_dir(
    share: &Dir,
    dir_rel: &str,
    prefix: &str,
    out: &mut Vec<ZipEntry>,
    seen: &mut HashSet<String>,
    cancel: &Cancel,
) -> io::Result<()> {
    #[cfg(test)]
    tests::WALKS.with(|w| w.set(w.get() + 1));
    // Depth-first with an explicit stack; children sorted for stable output.
    // The stack holds relative paths, not handles: a folder is opened from the
    // share handle when its turn comes and closed again, so a wide or deep
    // tree never holds more than one folder open.
    let mut stack: Vec<(String, String)> = vec![(dir_rel.to_string(), prefix.to_string())];
    while let Some((d_rel, pre)) = stack.pop() {
        cancel.check()?;
        let dir = confined::open_dir(share, &confined::trusted(&d_rel)).map_err(path_io)?;
        let mut children: Vec<(String, cap_std::fs::DirEntry)> = Vec::new();
        for entry in dir.entries()? {
            let Ok(entry) = entry else { continue };
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.ends_with(PARTIAL_SUFFIX) || validate_component(&name, false).is_err() {
                continue;
            }
            children.push((name, entry));
        }
        children.sort_by(|a, b| a.0.cmp(&b.0));
        let mut subdirs = Vec::new();
        for (name, entry) in children {
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let Ok(md) = entry.metadata() else { continue };
            let rel = format!("{pre}/{name}");
            let child_rel = confined::join(&d_rel, &name);
            let mtime = system_time_secs(confined::modified(&md));
            if md.is_dir() {
                push(
                    out,
                    seen,
                    ZipEntry {
                        name: format!("{rel}/"),
                        rel: child_rel.clone(),
                        size: 0,
                        mtime,
                        is_dir: true,
                    },
                );
                subdirs.push((child_rel, rel));
            } else if md.is_file() {
                push(
                    out,
                    seen,
                    ZipEntry {
                        name: rel,
                        rel: child_rel,
                        size: md.len(),
                        mtime,
                        is_dir: false,
                    },
                );
            }
        }
        // Reverse so the stack pops them in sorted order.
        stack.extend(subdirs.into_iter().rev());
    }
    Ok(())
}

/// A confined lookup failure as an `io::Error` of the matching kind. A link
/// met on the way is `PermissionDenied`: it is refused, not missing.
fn path_io(e: PathError) -> io::Error {
    match e {
        PathError::Io(e) => e,
        PathError::NotFound => io::Error::from(io::ErrorKind::NotFound),
        PathError::NotADirectory => io::Error::from(io::ErrorKind::NotADirectory),
        other => io::Error::new(io::ErrorKind::PermissionDenied, other.to_string()),
    }
}

fn flags(e: &ZipEntry) -> u16 {
    if e.is_dir { 0x0800 } else { 0x0808 }
}

fn version_needed(zip64: bool) -> u16 {
    if zip64 { 45 } else { 20 }
}

fn ext_timestamp(buf: &mut Vec<u8>, mtime: i64) {
    let t = mtime.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    buf.extend_from_slice(&0x5455u16.to_le_bytes());
    buf.extend_from_slice(&5u16.to_le_bytes());
    buf.push(1); // mtime present
    buf.extend_from_slice(&t.to_le_bytes());
}

fn local_header(e: &ZipEntry) -> Vec<u8> {
    let zip64 = e.zip64_local();
    let mut extra = Vec::with_capacity(32);
    if zip64 {
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&16u16.to_le_bytes());
        extra.extend_from_slice(&0u64.to_le_bytes()); // uncompressed (in descriptor)
        extra.extend_from_slice(&0u64.to_le_bytes()); // compressed (in descriptor)
    }
    ext_timestamp(&mut extra, e.mtime);
    let (time, date) = dos_datetime(e.mtime);
    let size_field: u32 = if zip64 { 0xFFFF_FFFF } else { 0 };
    let mut h = Vec::with_capacity(30 + e.name.len() + extra.len());
    h.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    h.extend_from_slice(&version_needed(zip64).to_le_bytes());
    h.extend_from_slice(&flags(e).to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes()); // method: store
    h.extend_from_slice(&time.to_le_bytes());
    h.extend_from_slice(&date.to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes()); // crc (in descriptor)
    h.extend_from_slice(&size_field.to_le_bytes());
    h.extend_from_slice(&size_field.to_le_bytes());
    h.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
    h.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    h.extend_from_slice(e.name.as_bytes());
    h.extend_from_slice(&extra);
    h
}

fn data_descriptor(e: &ZipEntry, crc: u32) -> Vec<u8> {
    if e.is_dir {
        return Vec::new();
    }
    let mut d = Vec::with_capacity(24);
    d.extend_from_slice(&0x0807_4b50u32.to_le_bytes());
    d.extend_from_slice(&crc.to_le_bytes());
    if e.zip64_local() {
        d.extend_from_slice(&e.size.to_le_bytes());
        d.extend_from_slice(&e.size.to_le_bytes());
    } else {
        d.extend_from_slice(&(e.size as u32).to_le_bytes());
        d.extend_from_slice(&(e.size as u32).to_le_bytes());
    }
    d
}

fn central_header(e: &ZipEntry, crc: u32, offset: u64) -> Vec<u8> {
    let sizes64 = e.zip64_local();
    let offset64 = offset >= U32_MAX;
    let mut extra = Vec::with_capacity(48);
    if sizes64 || offset64 {
        let mut z = Vec::with_capacity(24);
        if sizes64 {
            z.extend_from_slice(&e.size.to_le_bytes());
            z.extend_from_slice(&e.size.to_le_bytes());
        }
        if offset64 {
            z.extend_from_slice(&offset.to_le_bytes());
        }
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&(z.len() as u16).to_le_bytes());
        extra.extend_from_slice(&z);
    }
    ext_timestamp(&mut extra, e.mtime);
    let (time, date) = dos_datetime(e.mtime);
    let size32: u32 = if sizes64 { 0xFFFF_FFFF } else { e.size as u32 };
    let off32: u32 = if offset64 { 0xFFFF_FFFF } else { offset as u32 };
    let mode: u32 = if e.is_dir { 0o040755 } else { 0o100644 };
    let ext_attr = (mode << 16) | if e.is_dir { 0x10 } else { 0 };
    let mut h = Vec::with_capacity(46 + e.name.len() + extra.len());
    h.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    h.extend_from_slice(&((3u16 << 8) | 45).to_le_bytes()); // made by: Unix, 4.5
    h.extend_from_slice(&version_needed(sizes64 || offset64).to_le_bytes());
    h.extend_from_slice(&flags(e).to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes());
    h.extend_from_slice(&time.to_le_bytes());
    h.extend_from_slice(&date.to_le_bytes());
    h.extend_from_slice(&crc.to_le_bytes());
    h.extend_from_slice(&size32.to_le_bytes());
    h.extend_from_slice(&size32.to_le_bytes());
    h.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
    h.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes()); // comment len
    h.extend_from_slice(&0u16.to_le_bytes()); // disk number start
    h.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
    h.extend_from_slice(&ext_attr.to_le_bytes());
    h.extend_from_slice(&off32.to_le_bytes());
    h.extend_from_slice(e.name.as_bytes());
    h.extend_from_slice(&extra);
    h
}

fn end_records(count: u64, cd_start: u64, cd_size: u64) -> Vec<u8> {
    let mut b = Vec::with_capacity(22 + 56 + 20);
    let need64 = count >= 0xFFFF || cd_start >= U32_MAX || cd_size >= U32_MAX;
    if need64 {
        let eocd64_offset = cd_start + cd_size;
        b.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
        b.extend_from_slice(&44u64.to_le_bytes());
        b.extend_from_slice(&((3u16 << 8) | 45).to_le_bytes());
        b.extend_from_slice(&45u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&count.to_le_bytes());
        b.extend_from_slice(&count.to_le_bytes());
        b.extend_from_slice(&cd_size.to_le_bytes());
        b.extend_from_slice(&cd_start.to_le_bytes());
        // locator
        b.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&eocd64_offset.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
    }
    let n16: u16 = if count >= 0xFFFF {
        0xFFFF
    } else {
        count as u16
    };
    let size32: u32 = if need64 { 0xFFFF_FFFF } else { cd_size as u32 };
    let off32: u32 = if need64 { 0xFFFF_FFFF } else { cd_start as u32 };
    b.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&n16.to_le_bytes());
    b.extend_from_slice(&n16.to_le_bytes());
    b.extend_from_slice(&size32.to_le_bytes());
    b.extend_from_slice(&off32.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b
}

/// Exact archive size for these entries (mirrors the writer; CRCs don't change
/// any lengths).
pub fn archive_len(entries: &[ZipEntry]) -> u64 {
    let mut offset = 0u64;
    let mut offsets = Vec::with_capacity(entries.len());
    for e in entries {
        offsets.push(offset);
        offset += local_header(e).len() as u64;
        offset += if e.is_dir { 0 } else { e.size };
        offset += data_descriptor(e, 0).len() as u64;
    }
    let cd_start = offset;
    for (e, off) in entries.iter().zip(&offsets) {
        offset += central_header(e, 0, *off).len() as u64;
    }
    let cd_size = offset - cd_start;
    offset + end_records(entries.len() as u64, cd_start, cd_size).len() as u64
}

type Chunk = Result<Bytes, io::Error>;

struct Out {
    tx: mpsc::Sender<Chunk>,
    buf: BytesMut,
    offset: u64,
}

impl Out {
    fn put(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
        self.offset += data.len() as u64;
    }

    async fn send(&mut self, b: Bytes) -> io::Result<()> {
        self.tx
            .send(Ok(b))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client went away"))
    }

    async fn flush(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            let b = self.buf.split().freeze();
            self.send(b).await?;
        }
        Ok(())
    }

    async fn maybe_flush(&mut self) -> io::Result<()> {
        if self.buf.len() >= FLUSH_AT {
            self.flush().await?;
        }
        Ok(())
    }
}

async fn write_archive(st: &AppState, entries: Vec<ZipEntry>, out: &mut Out) -> io::Result<()> {
    let mut central: Vec<(u32, u64)> = Vec::with_capacity(entries.len());
    for e in &entries {
        let offset = out.offset;
        out.put(&local_header(e));
        let mut crc = crc32fast::Hasher::new();
        if !e.is_dir {
            out.flush().await?;
            let file = open_entry(st, e).await?;
            let mut reader = file.take(e.size);
            let mut remaining = e.size;
            while remaining > 0 {
                let want = remaining.min(READ_CHUNK as u64) as usize;
                let mut chunk = BytesMut::with_capacity(want);
                let n = reader.read_buf(&mut chunk).await?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "file shrank while being zipped",
                    ));
                }
                crc.update(&chunk);
                remaining -= n as u64;
                out.offset += n as u64;
                out.send(chunk.freeze()).await?;
            }
        }
        let crc = crc.finalize();
        out.put(&data_descriptor(e, crc));
        central.push((crc, offset));
        out.maybe_flush().await?;
    }
    let cd_start = out.offset;
    for (e, (crc, off)) in entries.iter().zip(&central) {
        out.put(&central_header(e, *crc, *off));
        out.maybe_flush().await?;
    }
    let cd_size = out.offset - cd_start;
    out.put(&end_records(entries.len() as u64, cd_start, cd_size));
    out.flush().await
}

/// Open an entry's file, from the share handle and without following a link.
/// A link swapped in since the walk, or anything that is no longer a regular
/// file, ends the archive.
async fn open_entry(st: &AppState, e: &ZipEntry) -> io::Result<tokio::fs::File> {
    let st = st.clone();
    let rel = e.rel.clone();
    let file = tokio::task::spawn_blocking(move || -> io::Result<std::fs::File> {
        let (file, md) =
            confined::open_file(&st.share, &confined::trusted(&rel)).map_err(path_io)?;
        if !md.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file any more",
            ));
        }
        Ok(file)
    })
    .await
    .map_err(io::Error::other)??;
    Ok(tokio::fs::File::from_std(file))
}

/// Start streaming an archive. Returns the byte stream for the response body.
pub fn stream_archive(
    st: AppState,
    entries: Vec<ZipEntry>,
) -> impl Stream<Item = Chunk> + Send + 'static {
    let (tx, rx) = mpsc::channel::<Chunk>(8);
    tokio::spawn(async move {
        let mut out = Out {
            tx: tx.clone(),
            buf: BytesMut::with_capacity(FLUSH_AT * 2),
            offset: 0,
        };
        if let Err(e) = write_archive(&st, entries, &mut out).await
            && e.kind() != io::ErrorKind::BrokenPipe
        {
            tracing::warn!("zip stream aborted: {e}");
            let _ = tx.send(Err(e)).await;
        }
    });
    futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|c| (c, rx)) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use std::cell::Cell;
    use std::io::Read;
    use std::path::Path;

    thread_local! {
        /// Tree walks started on this thread (counted in `walk_dir`).
        pub(super) static WALKS: Cell<usize> = const { Cell::new(0) };
    }

    fn walks() -> usize {
        WALKS.with(Cell::get)
    }

    /// Application state for a share rooted at `base`.
    fn state(base: &Path) -> AppState {
        crate::build_app(crate::ServerConfig {
            root: base.to_path_buf(),
            read_only: false,
            max_upload: None,
            trash_days: 30,
            allow_hosts: Vec::new(),
            ignore_names: Vec::new(),
            watch: false,
        })
        .expect("build app")
        .1
    }

    fn open(base: &Path) -> Dir {
        Dir::open_ambient_dir(base, cap_std::ambient_authority()).expect("open share")
    }

    fn found(share: &Dir, rel: &str) -> Found {
        confined::resolve(share, rel).expect("resolve")
    }

    async fn collect(st: &AppState, entries: Vec<ZipEntry>) -> Vec<u8> {
        let mut s = Box::pin(stream_archive(st.clone(), entries));
        let mut v = Vec::new();
        while let Some(c) = s.next().await {
            v.extend_from_slice(&c.expect("chunk"));
        }
        v
    }

    // `"` is not allowed in Windows file names.
    #[cfg(not(windows))]
    const WEIRD: &str = "it's \"weird\" #1 & 100%.txt";
    #[cfg(windows)]
    const WEIRD: &str = "it's weird #1 & 100%.txt";

    #[tokio::test]
    async fn roundtrip_small_archive() {
        let t = tempfile::tempdir().expect("tmp");
        let root = t.path().join("photos");
        std::fs::create_dir_all(root.join("2026/日本語")).expect("mkdir");
        std::fs::create_dir_all(root.join("empty")).expect("mkdir");
        std::fs::write(root.join("2026/日本語/✓.txt"), b"unicode").expect("w");
        std::fs::write(root.join(WEIRD), b"weird").expect("w");
        std::fs::write(root.join(".x.1-1.lanshare-partial"), b"partial").expect("w");
        let st = state(t.path());
        let item = found(&st.share, "photos");
        let entries = collect_entries(&st.share, &[item], &Cancel::new()).expect("collect");
        let expected_len = archive_len(&entries);
        let bytes = collect(&st, entries).await;
        assert_eq!(bytes.len() as u64, expected_len);

        let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("valid zip");
        let mut names: Vec<String> = (0..z.len())
            .map(|i| {
                z.by_index(i)
                    .expect("entry")
                    .name()
                    .expect("name")
                    .to_string()
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "photos/".to_string(),
                "photos/2026/".into(),
                "photos/2026/日本語/".into(),
                "photos/2026/日本語/✓.txt".into(),
                "photos/empty/".into(),
                format!("photos/{WEIRD}"),
            ]
        );
        let mut s = String::new();
        z.by_name("photos/2026/日本語/✓.txt")
            .expect("by name")
            .read_to_string(&mut s)
            .expect("read");
        assert_eq!(s, "unicode");
    }

    #[test]
    fn root_selection_is_wrapped_in_a_folder() {
        let t = tempfile::tempdir().expect("tmp");
        std::fs::create_dir_all(t.path().join("sub")).expect("mkdir");
        std::fs::write(t.path().join("a.txt"), b"a").expect("w");
        std::fs::write(t.path().join("sub/b.txt"), b"b").expect("w");
        let share = open(t.path());
        let root = found(&share, "");
        let names: Vec<String> = collect_entries(&share, &[root], &Cancel::new())
            .expect("collect")
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(
            names,
            [
                "lanshare/",
                "lanshare/a.txt",
                "lanshare/sub/",
                "lanshare/sub/b.txt"
            ]
        );
    }

    #[test]
    fn nested_selection_keeps_both_trees() {
        let t = tempfile::tempdir().expect("tmp");
        std::fs::create_dir_all(t.path().join("a/b")).expect("mkdir");
        std::fs::write(t.path().join("a/x.txt"), b"x").expect("w");
        std::fs::write(t.path().join("a/b/y.txt"), b"y").expect("w");
        let share = open(t.path());
        let sel = |rel: &str| found(&share, rel);
        let names: Vec<String> = collect_entries(&share, &[sel("a"), sel("a/b")], &Cancel::new())
            .expect("collect")
            .into_iter()
            .map(|e| e.name)
            .collect();
        // Entries as produced before dedupe existed (b9801ea).
        assert_eq!(
            names,
            ["a/", "a/b/", "a/x.txt", "a/b/y.txt", "b/", "b/y.txt"]
        );
    }

    fn selection(share: &Dir, rels: &[&str]) -> Vec<Found> {
        rels.iter().map(|r| found(share, r)).collect()
    }

    fn entry_names(share: &Dir, items: &[Found]) -> Vec<String> {
        collect_entries(share, items, &Cancel::new())
            .expect("collect")
            .into_iter()
            .map(|e| e.name)
            .collect()
    }

    #[test]
    fn repeated_folder_is_walked_once() {
        let t = tempfile::tempdir().expect("tmp");
        std::fs::create_dir_all(t.path().join("a/b")).expect("mkdir");
        std::fs::write(t.path().join("a/b/y.txt"), b"y").expect("w");
        let share = open(t.path());
        let one = selection(&share, &["a"]);
        let before = walks();
        let want = entry_names(&share, &one);
        assert_eq!(walks() - before, 1);

        let many = selection(&share, &vec!["a"; 1000]);
        let before = walks();
        assert_eq!(entry_names(&share, &many), want);
        assert_eq!(walks() - before, 1, "1,000 repeats must walk the tree once");
    }

    #[test]
    fn repeated_root_is_walked_once() {
        let t = tempfile::tempdir().expect("tmp");
        std::fs::create_dir_all(t.path().join("sub")).expect("mkdir");
        std::fs::write(t.path().join("sub/f.txt"), b"f").expect("w");
        let share = open(t.path());
        let root = || found(&share, "");
        let items: Vec<Found> = (0..50).map(|_| root()).collect();
        let before = walks();
        assert_eq!(entry_names(&share, &items), entry_names(&share, &[root()]));
        assert_eq!(walks() - before, 2, "one walk per call, not per item");
    }

    #[cfg(unix)]
    #[test]
    fn hardlinked_files_keep_their_own_entries() {
        let t = tempfile::tempdir().expect("tmp");
        std::fs::write(t.path().join("x"), b"x").expect("w");
        std::fs::hard_link(t.path().join("x"), t.path().join("y")).expect("link");
        let share = open(t.path());
        let items = selection(&share, &["x", "y", "x"]);
        assert_eq!(entry_names(&share, &items), ["x", "y"]);
    }

    #[test]
    fn cancelled_collect_stops() {
        let t = tempfile::tempdir().expect("tmp");
        std::fs::create_dir_all(t.path().join("a/b")).expect("mkdir");
        let share = open(t.path());
        let cancel = Cancel::new();
        cancel.cancel();
        let err =
            collect_entries(&share, &selection(&share, &["a"]), &cancel).expect_err("cancelled");
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);

        // Cancelling between directories stops a walk that is already running.
        let cancel = Cancel::new();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        cancel.cancel();
        let err = walk_dir(&share, "a", "a", &mut out, &mut seen, &cancel).expect_err("cancelled");
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(out.is_empty());
    }

    fn u16_at(b: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(b[at..at + 2].try_into().expect("2 bytes"))
    }
    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
    }
    fn u64_at(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
    }

    /// The data of the extra field `id` in `extra`, if present.
    fn extra_field(extra: &[u8], id: u16) -> Option<&[u8]> {
        let mut at = 0;
        while at + 4 <= extra.len() {
            let len = usize::from(u16_at(extra, at + 2));
            let data = &extra[at + 4..at + 4 + len];
            if u16_at(extra, at) == id {
                return Some(data);
            }
            at += 4 + len;
        }
        assert_eq!(at, extra.len(), "malformed extra field area");
        None
    }

    /// The extra-field area of a central (`46`) or local (`30`) header, using the
    /// name and extra lengths stored in the header itself.
    fn header_extra(h: &[u8], fixed: usize, name_len_at: usize) -> &[u8] {
        let name = usize::from(u16_at(h, name_len_at));
        let extra = usize::from(u16_at(h, name_len_at + 2));
        assert_eq!(h.len(), fixed + name + extra, "header length fields");
        &h[fixed + name..]
    }

    fn file(size: u64) -> ZipEntry {
        ZipEntry {
            name: "big.bin".into(),
            rel: String::new(),
            size,
            mtime: 0,
            is_dir: false,
        }
    }

    const CD_FIXED: usize = 46;
    const LOCAL_FIXED: usize = 30;

    #[test]
    fn zip64_end_records_when_many_entries() {
        // EOCD64 (56) + locator (20) + classic EOCD (22).
        let rec = end_records(70_000, 10, 20);
        assert_eq!(rec.len(), 56 + 20 + 22);
        // EOCD64.
        assert_eq!(u32_at(&rec, 0), 0x0606_4b50);
        assert_eq!(u64_at(&rec, 4), 44, "size of the rest of the record");
        assert_eq!(u16_at(&rec, 14), 45, "version needed");
        assert_eq!(u32_at(&rec, 16), 0, "this disk");
        assert_eq!(u32_at(&rec, 20), 0, "central directory disk");
        assert_eq!(u64_at(&rec, 24), 70_000, "entries on this disk");
        assert_eq!(u64_at(&rec, 32), 70_000, "entries in total");
        assert_eq!(u64_at(&rec, 40), 20, "central directory size");
        assert_eq!(u64_at(&rec, 48), 10, "central directory offset");
        // Locator: points at the EOCD64, which follows the central directory.
        assert_eq!(u32_at(&rec, 56), 0x0706_4b50);
        assert_eq!(u32_at(&rec, 60), 0, "disk with the EOCD64");
        assert_eq!(u64_at(&rec, 64), 10 + 20, "EOCD64 offset");
        assert_eq!(u32_at(&rec, 72), 1, "total disks");
        // Classic EOCD carries placeholders for everything that overflowed.
        assert_eq!(u32_at(&rec, 76), 0x0605_4b50);
        assert_eq!(u16_at(&rec, 84), 0xFFFF, "entries on this disk");
        assert_eq!(u16_at(&rec, 86), 0xFFFF, "entries in total");
        assert_eq!(u32_at(&rec, 88), 0xFFFF_FFFF, "central directory size");
        assert_eq!(u32_at(&rec, 92), 0xFFFF_FFFF, "central directory offset");
        assert_eq!(u16_at(&rec, 96), 0, "comment length");

        // Each limit alone is enough to need the ZIP64 records, and the large
        // value must survive in the EOCD64.
        let big = 5u64 << 30;
        let rec = end_records(3, big, 20);
        assert_eq!(rec.len(), 98);
        assert_eq!(u64_at(&rec, 24), 3);
        assert_eq!(u64_at(&rec, 40), 20);
        assert_eq!(u64_at(&rec, 48), big);
        assert_eq!(u64_at(&rec, 64), big + 20);
        let rec = end_records(3, 10, big);
        assert_eq!(rec.len(), 98);
        assert_eq!(u64_at(&rec, 40), big);
        assert_eq!(u64_at(&rec, 48), 10);
        assert_eq!(u64_at(&rec, 64), 10 + big);
        // Below every limit: just the classic EOCD, with real values.
        let rec = end_records(10, 10, 20);
        assert_eq!(rec.len(), 22);
        assert_eq!(u32_at(&rec, 0), 0x0605_4b50);
        assert_eq!(u16_at(&rec, 8), 10);
        assert_eq!(u16_at(&rec, 10), 10);
        assert_eq!(u32_at(&rec, 12), 20, "central directory size");
        assert_eq!(u32_at(&rec, 16), 10, "central directory offset");
        // 0xFFFF entries is the placeholder, so it needs the ZIP64 records too.
        assert_eq!(end_records(0xFFFF, 10, 20).len(), 98);
        assert_eq!(end_records(0xFFFE, 10, 20).len(), 22);
    }

    #[test]
    fn zip64_central_extra_for_large_offsets() {
        let size = 5u64 << 30;
        let offset = 6u64 << 30;
        let e = file(size);
        let h = central_header(&e, 0, offset);
        // 46 fixed + name + zip64 extra (4 + 24) + timestamp extra (9)
        assert_eq!(h.len(), CD_FIXED + 7 + 28 + 9);
        assert_eq!(u32_at(&h, 0), 0x0201_4b50);
        assert_eq!(u16_at(&h, 6), 45, "version needed");
        assert_eq!(u32_at(&h, 20), 0xFFFF_FFFF, "compressed size placeholder");
        assert_eq!(u32_at(&h, 24), 0xFFFF_FFFF, "uncompressed size placeholder");
        assert_eq!(u32_at(&h, 42), 0xFFFF_FFFF, "offset placeholder");
        let z = extra_field(header_extra(&h, CD_FIXED, 28), 0x0001).expect("zip64 extra");
        // Only the fields whose 32-bit value is 0xFFFFFFFF, in this fixed order.
        assert_eq!(z.len(), 24);
        assert_eq!(u64_at(z, 0), size, "uncompressed size");
        assert_eq!(u64_at(z, 8), size, "compressed size");
        assert_eq!(u64_at(z, 16), offset, "local header offset");

        // Big file at a small offset: sizes only, the offset stays in 32 bits.
        let h = central_header(&e, 0, 1234);
        assert_eq!(u16_at(&h, 6), 45);
        assert_eq!(u32_at(&h, 20), 0xFFFF_FFFF);
        assert_eq!(u32_at(&h, 24), 0xFFFF_FFFF);
        assert_eq!(u32_at(&h, 42), 1234, "real offset");
        let z = extra_field(header_extra(&h, CD_FIXED, 28), 0x0001).expect("zip64 extra");
        assert_eq!(z.len(), 16);
        assert_eq!(u64_at(z, 0), size);
        assert_eq!(u64_at(z, 8), size);

        // Small file at a big offset: the offset alone, sizes stay in 32 bits.
        let small = file(100);
        let h = central_header(&small, 0, offset);
        assert_eq!(u16_at(&h, 6), 45);
        assert_eq!(u32_at(&h, 20), 100, "real compressed size");
        assert_eq!(u32_at(&h, 24), 100, "real uncompressed size");
        assert_eq!(u32_at(&h, 42), 0xFFFF_FFFF, "offset placeholder");
        let z = extra_field(header_extra(&h, CD_FIXED, 28), 0x0001).expect("zip64 extra");
        assert_eq!(z.len(), 8);
        assert_eq!(u64_at(z, 0), offset);

        // Small file at a small offset: no zip64 anything.
        let h = central_header(&small, 0, 1234);
        assert_eq!(u16_at(&h, 6), 20, "version needed");
        assert_eq!(u32_at(&h, 20), 100);
        assert_eq!(u32_at(&h, 24), 100);
        assert_eq!(u32_at(&h, 42), 1234);
        assert_eq!(extra_field(header_extra(&h, CD_FIXED, 28), 0x0001), None);

        // The local header defers the real sizes to the data descriptor.
        let lh = local_header(&e);
        assert_eq!(lh.len(), LOCAL_FIXED + 7 + 20 + 9);
        assert_eq!(u32_at(&lh, 0), 0x0403_4b50);
        assert_eq!(u16_at(&lh, 4), 45, "version needed");
        assert_eq!(u32_at(&lh, 18), 0xFFFF_FFFF, "compressed size placeholder");
        assert_eq!(
            u32_at(&lh, 22),
            0xFFFF_FFFF,
            "uncompressed size placeholder"
        );
        let z = extra_field(header_extra(&lh, LOCAL_FIXED, 26), 0x0001).expect("zip64 extra");
        assert_eq!(z.len(), 16);
        assert_eq!(u64_at(z, 0), 0, "uncompressed size (in the descriptor)");
        assert_eq!(u64_at(z, 8), 0, "compressed size (in the descriptor)");
        let lh = local_header(&small);
        assert_eq!(u16_at(&lh, 4), 20);
        assert_eq!(
            extra_field(header_extra(&lh, LOCAL_FIXED, 26), 0x0001),
            None
        );

        // ZIP64 descriptor: signature, crc, then two 8-byte sizes.
        let d = data_descriptor(&e, 0xDEAD_BEEF);
        assert_eq!(d.len(), 24);
        assert_eq!(u32_at(&d, 0), 0x0807_4b50);
        assert_eq!(u32_at(&d, 4), 0xDEAD_BEEF);
        assert_eq!(u64_at(&d, 8), size, "compressed size");
        assert_eq!(u64_at(&d, 16), size, "uncompressed size");
        let d = data_descriptor(&small, 7);
        assert_eq!(d.len(), 16);
        assert_eq!(u32_at(&d, 8), 100);
        assert_eq!(u32_at(&d, 12), 100);
    }

    /// A one-file archive of `name`, with the entry list taken (and so the
    /// size stat'd) before the test changes the file.
    fn single_file_entries(st: &AppState, name: &str) -> Vec<ZipEntry> {
        let item = found(&st.share, name);
        collect_entries(&st.share, &[item], &Cancel::new()).expect("collect")
    }

    #[tokio::test]
    async fn shrinking_file_aborts_the_stream() {
        let t = tempfile::tempdir().expect("tmp");
        std::fs::write(t.path().join("a.bin"), vec![7u8; 5000]).expect("w");
        let st = state(t.path());
        let entries = single_file_entries(&st, "a.bin");
        let expected_len = archive_len(&entries);
        std::fs::write(t.path().join("a.bin"), vec![7u8; 100]).expect("shrink");

        let mut s = Box::pin(stream_archive(st.clone(), entries));
        let mut got = Vec::new();
        let mut failure = None;
        while let Some(c) = s.next().await {
            match c {
                Ok(b) => got.extend_from_slice(&b),
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        let e = failure.expect("the stream must end with an error");
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
        assert!(s.next().await.is_none(), "nothing follows the error");
        // What was sent is short of the advertised length and isn't an archive.
        assert!((got.len() as u64) < expected_len);
        assert!(zip::ZipArchive::new(std::io::Cursor::new(got)).is_err());
    }

    #[tokio::test]
    async fn growing_file_is_cut_to_its_statd_size() {
        let t = tempfile::tempdir().expect("tmp");
        let original = vec![1u8; 5000];
        std::fs::write(t.path().join("a.bin"), &original).expect("w");
        let st = state(t.path());
        let entries = single_file_entries(&st, "a.bin");
        let expected_len = archive_len(&entries);
        let mut grown = original.clone();
        grown.extend_from_slice(&[2u8; 3000]);
        std::fs::write(t.path().join("a.bin"), &grown).expect("grow");

        let bytes = collect(&st, entries).await;
        assert_eq!(bytes.len() as u64, expected_len, "length stays as promised");
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("valid zip");
        let mut data = Vec::new();
        // Reading to the end also verifies the CRC.
        z.by_name("a.bin")
            .expect("entry")
            .read_to_end(&mut data)
            .expect("read");
        assert_eq!(data, original);
    }
}
