//! Safe path resolution. **Every** endpoint goes through this module to turn a
//! client-supplied relative path into a filesystem path inside the share root.
//!
//! Rules:
//! * Client paths are relative to the share root; `/` and `\` are both separators.
//! * The empty string means the root itself.
//! * Rejected: `.`/`..`, empty components (`a//b`, leading or trailing separators,
//!   i.e. absolute and UNC paths), drive specs (`C:`, also as in `C:\x`), NUL and control
//!   characters, LanShare temp-file names, and — on Windows — reserved device
//!   names, trailing dots/spaces and the characters `<>:"|?*`.
//! * Symlinks are never followed: any component that is a symlink is rejected.
//! * The canonicalized result must be inside the canonicalized root (component-wise
//!   `Path::starts_with`, never a string-prefix check).

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// Suffix of in-progress upload files. They are hidden and unaddressable.
pub const PARTIAL_SUFFIX: &str = ".lanshare-partial";

#[derive(Debug)]
pub enum PathError {
    EmptyComponent,
    DotComponent,
    Absolute,
    DrivePrefix,
    Nul,
    ControlChar,
    ReservedName(String),
    InvalidChar(char),
    TrailingDotOrSpace,
    Symlink,
    Escape,
    NotADirectory,
    NotFound,
    Io(io::Error),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyComponent => write!(f, "Invalid path: empty path component"),
            Self::DotComponent => write!(f, "Invalid path: '.' and '..' are not allowed"),
            Self::Absolute => write!(f, "Invalid path: absolute paths are not allowed"),
            Self::DrivePrefix => write!(f, "Invalid path: drive prefixes are not allowed"),
            Self::Nul => write!(f, "Invalid path: NUL byte"),
            Self::ControlChar => write!(f, "Invalid path: control characters are not allowed"),
            Self::ReservedName(n) => write!(f, "Invalid name: '{n}' is a reserved name"),
            Self::InvalidChar(c) => write!(f, "Invalid name: the character '{c}' is not allowed"),
            Self::TrailingDotOrSpace => {
                write!(f, "Invalid name: names may not end with a dot or space")
            }
            Self::Symlink => write!(f, "Symbolic links are not served"),
            Self::Escape => write!(f, "Invalid path: outside the shared folder"),
            Self::NotADirectory => write!(f, "Invalid path: a path component is not a folder"),
            Self::NotFound => write!(f, "Not found"),
            Self::Io(e) => write!(f, "I/O error: {}", e.kind()),
        }
    }
}

impl std::error::Error for PathError {}

/// A validated path inside the share root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafePath {
    /// Absolute filesystem path (inside the canonical root).
    pub abs: PathBuf,
    /// Normalized relative path using `/` separators; `""` for the root.
    pub rel: String,
}

impl SafePath {
    pub fn is_root(&self) -> bool {
        self.rel.is_empty()
    }
    /// Final component name (empty for the root).
    pub fn name(&self) -> &str {
        self.rel.rsplit('/').next().unwrap_or("")
    }
    /// Relative path of the parent directory (`""` for top-level items and root).
    pub fn parent_rel(&self) -> &str {
        match self.rel.rfind('/') {
            Some(i) => &self.rel[..i],
            None => "",
        }
    }
}

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
    "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6",
    "LPT7", "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³", "CONIN$", "CONOUT$",
];

/// Validate a single path component (file or folder name).
/// `windows_rules` enables the Windows-specific restrictions; it is a parameter
/// so that the rules can be unit-tested on every platform.
pub fn validate_component(c: &str, windows_rules: bool) -> Result<(), PathError> {
    if c.is_empty() {
        return Err(PathError::EmptyComponent);
    }
    if c == "." || c == ".." {
        return Err(PathError::DotComponent);
    }
    if c.contains('\0') {
        return Err(PathError::Nul);
    }
    if c.chars().any(|ch| ch.is_control()) {
        return Err(PathError::ControlChar);
    }
    if c.contains('/') || c.contains('\\') {
        return Err(PathError::InvalidChar(if c.contains('/') {
            '/'
        } else {
            '\\'
        }));
    }
    if c.ends_with(PARTIAL_SUFFIX) {
        return Err(PathError::ReservedName(c.to_string()));
    }
    if windows_rules {
        if let Some(bad) = c.chars().find(|ch| "<>:\"|?*".contains(*ch)) {
            return Err(PathError::InvalidChar(bad));
        }
        if c.ends_with('.') || c.ends_with(' ') {
            return Err(PathError::TrailingDotOrSpace);
        }
        // Reserved device names, also with an extension ("nul.txt") or trailing
        // whitespace before the extension ("CON .txt").
        let stem = c.split('.').next().unwrap_or(c).trim_end();
        if WINDOWS_RESERVED
            .iter()
            .any(|r| r.eq_ignore_ascii_case(stem))
        {
            return Err(PathError::ReservedName(c.to_string()));
        }
    }
    Ok(())
}

/// Is `c` (the first component of a client path) a drive spec such as `C:`?
///
/// Everywhere, an exact `<letter>:` is rejected. That also catches `C:\x` and
/// `c:/x`, because the separator split leaves `C:` as the first component. A
/// longer name like `A: note.txt` is a legal file name on Unix, so it is only
/// rejected under Windows rules, where `<letter>:<anything>` is drive-relative.
fn is_drive_prefix(c: &str, windows_rules: bool) -> bool {
    let b = c.as_bytes();
    let starts_like_drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    starts_like_drive && (windows_rules || b.len() == 2)
}

/// Split and validate a client relative path into its components.
pub fn split_rel(rel: &str, windows_rules: bool) -> Result<Vec<&str>, PathError> {
    if rel.is_empty() {
        return Ok(Vec::new());
    }
    if rel.contains('\0') {
        return Err(PathError::Nul);
    }
    if rel.starts_with('/') || rel.starts_with('\\') {
        return Err(PathError::Absolute);
    }
    let parts: Vec<&str> = rel.split(['/', '\\']).collect();
    if let Some(first) = parts.first()
        && is_drive_prefix(first, windows_rules)
    {
        return Err(PathError::DrivePrefix);
    }
    for p in &parts {
        validate_component(p, windows_rules)?;
    }
    Ok(parts)
}

/// Component-wise containment check (NOT a string-prefix check).
pub fn is_within(root: &Path, candidate: &Path) -> bool {
    candidate.starts_with(root)
}

/// Canonicalize the share root. Must be called once at startup.
pub fn canonical_root(root: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(root)
}

pub(crate) fn windows_rules() -> bool {
    cfg!(windows)
}

/// Check every existing component under `root` for symlinks. Returns the
/// metadata of the last component if it exists.
fn walk_no_symlinks(root: &Path, parts: &[&str]) -> Result<Option<std::fs::Metadata>, PathError> {
    let mut cur = root.to_path_buf();
    let mut last = None;
    for (i, p) in parts.iter().enumerate() {
        cur.push(p);
        match std::fs::symlink_metadata(&cur) {
            Ok(md) => {
                if md.file_type().is_symlink() {
                    return Err(PathError::Symlink);
                }
                if i + 1 < parts.len() && !md.is_dir() {
                    return Err(PathError::NotADirectory);
                }
                last = Some(md);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if i + 1 == parts.len() {
                    return Ok(None);
                }
                return Err(PathError::NotFound);
            }
            Err(e) if e.kind() == io::ErrorKind::NotADirectory => {
                return Err(PathError::NotADirectory);
            }
            Err(e) => return Err(PathError::Io(e)),
        }
    }
    Ok(last)
}

/// Resolve a path that must already exist. (Blocking: call from `spawn_blocking`
/// or via [`resolve_existing_async`].)
pub fn resolve_existing(root: &Path, rel: &str) -> Result<SafePath, PathError> {
    let parts = split_rel(rel, windows_rules())?;
    if parts.is_empty() {
        return Ok(SafePath {
            abs: root.to_path_buf(),
            rel: String::new(),
        });
    }
    if walk_no_symlinks(root, &parts)?.is_none() {
        return Err(PathError::NotFound);
    }
    let joined = parts.iter().fold(root.to_path_buf(), |acc, p| acc.join(p));
    let canon = std::fs::canonicalize(&joined).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            PathError::NotFound
        } else {
            PathError::Io(e)
        }
    })?;
    if !is_within(root, &canon) {
        return Err(PathError::Escape);
    }
    Ok(SafePath {
        abs: canon,
        rel: parts.join("/"),
    })
}

/// Resolve a path whose parent must exist but whose final component may or may
/// not exist (targets of mkdir/rename/upload). The leaf must not be a symlink.
/// Resolving the root itself is an error.
pub fn resolve_new(root: &Path, rel: &str) -> Result<SafePath, PathError> {
    let parts = split_rel(rel, windows_rules())?;
    let Some((leaf, parent_parts)) = parts.split_last() else {
        return Err(PathError::EmptyComponent);
    };
    walk_no_symlinks(root, &parts)?;
    let parent = parent_parts
        .iter()
        .fold(root.to_path_buf(), |acc, p| acc.join(p));
    let parent_canon = std::fs::canonicalize(&parent).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            PathError::NotFound
        } else {
            PathError::Io(e)
        }
    })?;
    if !is_within(root, &parent_canon) {
        return Err(PathError::Escape);
    }
    if !parent_canon.is_dir() {
        return Err(PathError::NotADirectory);
    }
    Ok(SafePath {
        abs: parent_canon.join(leaf),
        rel: parts.join("/"),
    })
}

/// Like [`resolve_new`], but first creates any missing parent directories
/// (each one validated, none of them may be a symlink). Returns the resolved
/// target and the relative paths of directories that were created.
pub fn resolve_new_create_parents(
    root: &Path,
    rel: &str,
) -> Result<(SafePath, Vec<String>), PathError> {
    let parts = split_rel(rel, windows_rules())?;
    let Some((_, parent_parts)) = parts.split_last() else {
        return Err(PathError::EmptyComponent);
    };
    let mut created = Vec::new();
    let mut cur = root.to_path_buf();
    for (i, p) in parent_parts.iter().enumerate() {
        cur.push(p);
        match std::fs::symlink_metadata(&cur) {
            Ok(md) if md.file_type().is_symlink() => return Err(PathError::Symlink),
            Ok(md) if !md.is_dir() => return Err(PathError::NotADirectory),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => match std::fs::create_dir(&cur) {
                Ok(()) => created.push(parent_parts[..=i].join("/")),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {} // raced with another upload
                Err(e) => return Err(PathError::Io(e)),
            },
            Err(e) => return Err(PathError::Io(e)),
        }
    }
    Ok((resolve_new(root, rel)?, created))
}

/// Async wrappers that run the blocking resolution on the blocking pool.
pub async fn resolve_existing_async(root: PathBuf, rel: String) -> Result<SafePath, PathError> {
    tokio::task::spawn_blocking(move || resolve_existing(&root, &rel))
        .await
        .map_err(|e| PathError::Io(io::Error::other(e)))?
}

pub async fn resolve_new_async(root: PathBuf, rel: String) -> Result<SafePath, PathError> {
    tokio::task::spawn_blocking(move || resolve_new(&root, &rel))
        .await
        .map_err(|e| PathError::Io(io::Error::other(e)))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Inputs that must be rejected on every platform.
    const HOSTILE: &[&str] = &[
        "..",
        "../",
        "../etc/passwd",
        "a/../../etc",
        "a/..",
        "./a",
        ".",
        "a/./b",
        "..\\windows",
        "a\\..\\..\\b",
        "/etc/passwd",
        "/",
        "\\",
        "\\\\server\\share",
        "//server/share",
        "\\\\?\\C:\\Windows",
        "\\\\.\\pipe\\x",
        "C:",
        "C:\\Windows",
        "c:/windows",
        "Z:\\",
        "a\0b",
        "\0",
        "a/\0",
        "a//b",
        "a/",
        "a\\",
        "a/\\b",
        "tab\there",
        "new\nline",
        "\u{7f}del",
        ".x.lanshare-partial",
        "dir/.secret.123-1.lanshare-partial",
    ];

    /// Additionally rejected when Windows rules are active.
    const HOSTILE_WINDOWS: &[&str] = &[
        "CON",
        "con",
        "NUL",
        "nul.txt",
        "dir/aux",
        "COM1",
        "com9.log",
        "LPT1",
        "PRN.tar.gz",
        "CON .txt",
        "CONIN$",
        "trailing.",
        "trailing ",
        "dir./x",
        "a<b",
        "a>b",
        "a:b",
        "stream.txt:ads",
        "C:foo",
        "A: note.txt",
        "B: dir/f.txt",
        "a\"b",
        "a|b",
        "a?b",
        "a*b",
    ];

    /// Valid names that must be accepted everywhere.
    const OK: &[&str] = &[
        "",
        "a",
        "a/b/c",
        "a\\b",
        "it's \"weird\" #1 & 100%.txt",
        "日本語 ✓.pdf",
        "%2e%2e",
        "%2e%2e/%2f",
        "...",
        "..a",
        "a..",
        ".hidden",
        "CONSOLE",
        "COM10",
        "name with spaces",
        "emoji 🎉.png",
        "x.lanshare-partial.txt",
        "A: note.txt",
        "B: dir/f.txt",
        "C:foo",
        "x/a:b",
    ];

    fn ok_unix_only(s: &str) -> bool {
        // These contain characters that are only invalid on Windows.
        s.contains('"') || s.contains('?') || s.contains(':') || s.ends_with('.')
    }

    #[test]
    fn hostile_inputs_rejected() {
        for input in HOSTILE {
            assert!(
                split_rel(input, false).is_err(),
                "should reject (unix rules): {input:?}"
            );
            assert!(
                split_rel(input, true).is_err(),
                "should reject (windows rules): {input:?}"
            );
        }
    }

    #[test]
    fn windows_specific_rejected() {
        for input in HOSTILE_WINDOWS {
            assert!(
                split_rel(input, true).is_err(),
                "should reject with windows rules: {input:?}"
            );
        }
    }

    #[test]
    fn valid_inputs_accepted() {
        for input in OK {
            assert!(split_rel(input, false).is_ok(), "should accept: {input:?}");
            if !ok_unix_only(input) {
                assert!(
                    split_rel(input, true).is_ok(),
                    "should accept with windows rules: {input:?}"
                );
            }
        }
    }

    #[test]
    fn only_exact_drive_specs_rejected_on_unix() {
        for ok in ["A: note.txt", "B: dir/f.txt", "C:foo", "x/a:b", "a:b/c"] {
            assert!(
                split_rel(ok, false).is_ok(),
                "unix rules should accept {ok:?}"
            );
            assert!(
                split_rel(ok, true).is_err(),
                "windows rules should reject {ok:?}"
            );
        }
        for bad in ["A:", "c:", "C:\\x", "c:/x", "C:/Windows", "Z:\\"] {
            assert!(
                matches!(split_rel(bad, false), Err(PathError::DrivePrefix)),
                "unix rules should reject drive spec {bad:?}"
            );
        }
        // The drive spec test only applies to the first component.
        assert!(split_rel("x/C:", false).is_ok());
    }

    #[test]
    fn backslash_is_separator() {
        assert_eq!(split_rel("a\\b/c", false).ok(), Some(vec!["a", "b", "c"]));
    }

    #[test]
    fn string_prefix_is_not_containment() {
        assert!(!is_within(Path::new("/share"), Path::new("/share2/secret")));
        assert!(!is_within(Path::new("/share"), Path::new("/shared")));
        assert!(is_within(Path::new("/share"), Path::new("/share/x")));
        assert!(is_within(Path::new("/share"), Path::new("/share")));
    }

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("share");
        fs::create_dir_all(root.join("sub/deeper")).expect("mkdir");
        fs::write(root.join("sub/file.txt"), b"hi").expect("write");
        fs::create_dir_all(tmp.path().join("share2")).expect("mkdir");
        fs::write(tmp.path().join("share2/secret.txt"), b"secret").expect("write");
        fs::write(tmp.path().join("outside.txt"), b"secret").expect("write");
        let root = canonical_root(&root).expect("canon");
        (tmp, root)
    }

    #[test]
    fn resolve_basic() {
        let (_t, root) = setup();
        let p = resolve_existing(&root, "sub/file.txt").expect("resolve");
        assert_eq!(p.rel, "sub/file.txt");
        assert!(p.abs.starts_with(&root));
        assert_eq!(p.name(), "file.txt");
        assert_eq!(p.parent_rel(), "sub");
        let r = resolve_existing(&root, "").expect("root");
        assert!(r.is_root());
        assert_eq!(r.abs, root);
        assert!(matches!(
            resolve_existing(&root, "nope"),
            Err(PathError::NotFound)
        ));
        assert!(matches!(
            resolve_existing(&root, "sub/file.txt/x"),
            Err(PathError::NotADirectory)
        ));
    }

    #[test]
    fn resolve_rejects_traversal_to_sibling() {
        let (_t, root) = setup();
        for p in [
            "../share2/secret.txt",
            "..\\share2\\secret.txt",
            "../outside.txt",
        ] {
            assert!(resolve_existing(&root, p).is_err(), "{p}");
            assert!(resolve_new(&root, p).is_err(), "{p}");
        }
        // The root path itself must never be accepted in absolute form.
        let abs = root.join("sub/file.txt");
        let abs = abs.to_string_lossy();
        assert!(resolve_existing(&root, &abs).is_err());
    }

    #[test]
    fn literal_percent_names_stay_inside() {
        let (_t, root) = setup();
        // "%2e%2e" is what the server sees after a single decode of "%252e%252e":
        // it's a literal (odd) file name, never a parent reference.
        let p = resolve_new(&root, "%2e%2e").expect("new");
        assert_eq!(p.abs, root.join("%2e%2e"));
    }

    #[test]
    fn resolve_new_semantics() {
        let (_t, root) = setup();
        let p = resolve_new(&root, "sub/new.txt").expect("new");
        assert_eq!(p.abs, root.join("sub").join("new.txt"));
        assert!(resolve_new(&root, "").is_err());
        assert!(matches!(
            resolve_new(&root, "missing/new.txt"),
            Err(PathError::NotFound)
        ));
        let (p, created) = resolve_new_create_parents(&root, "x/y/z.txt").expect("parents");
        assert_eq!(created, vec!["x".to_string(), "x/y".to_string()]);
        assert_eq!(p.abs, root.join("x").join("y").join("z.txt"));
        assert!(root.join("x").join("y").is_dir());
        assert!(resolve_new_create_parents(&root, "q/../../z.txt").is_err());
        assert!(!root.join("q").exists());
    }

    /// On a real Windows build the Windows rules must be active without any
    /// flag, in every resolver, against the real (verbatim `\\?\`) root.
    #[cfg(windows)]
    #[test]
    fn windows_rules_enforced_at_runtime() {
        let (_t, root) = setup();
        assert!(
            windows_rules(),
            "cfg!(windows) must enable the Windows rules"
        );
        assert!(
            root.to_string_lossy().starts_with(r"\\?\"),
            "canonical root should be a verbatim path: {root:?}"
        );
        for name in ["CON", "nul.txt", "a:b", "trailing."] {
            for rel in [name.to_string(), format!("sub/{name}")] {
                assert!(
                    split_rel(&rel, windows_rules()).is_err(),
                    "split_rel {rel:?}"
                );
                assert!(
                    resolve_existing(&root, &rel).is_err(),
                    "resolve_existing {rel:?}"
                );
                assert!(resolve_new(&root, &rel).is_err(), "resolve_new {rel:?}");
                assert!(
                    resolve_new_create_parents(&root, &format!("new/{rel}")).is_err(),
                    "resolve_new_create_parents new/{rel:?}"
                );
                assert!(
                    resolve_new_create_parents(&root, &format!("{rel}/x.txt")).is_err(),
                    "resolve_new_create_parents {rel:?}/x.txt"
                );
            }
        }
        // Nothing was created by the rejected calls.
        assert!(!root.join("new").exists());
        let mut names: Vec<String> = fs::read_dir(&root)
            .expect("read_dir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(names, vec!["sub".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escapes_rejected() {
        use std::os::unix::fs::symlink;
        let (t, root) = setup();
        symlink(t.path().join("outside.txt"), root.join("link.txt")).expect("symlink");
        symlink(t.path().join("share2"), root.join("linkdir")).expect("symlink");
        symlink(root.join("sub"), root.join("innerlink")).expect("symlink");
        assert!(matches!(
            resolve_existing(&root, "link.txt"),
            Err(PathError::Symlink)
        ));
        assert!(matches!(
            resolve_existing(&root, "linkdir/secret.txt"),
            Err(PathError::Symlink)
        ));
        assert!(matches!(
            resolve_new(&root, "linkdir/new.txt"),
            Err(PathError::Symlink)
        ));
        assert!(matches!(
            resolve_new(&root, "link.txt"),
            Err(PathError::Symlink)
        ));
        assert!(matches!(
            resolve_new_create_parents(&root, "linkdir/a/b.txt"),
            Err(PathError::Symlink)
        ));
        // Even symlinks that stay inside the root are not followed.
        assert!(matches!(
            resolve_existing(&root, "innerlink/file.txt"),
            Err(PathError::Symlink)
        ));
        assert!(!t.path().join("share2/a").exists());
    }
}
