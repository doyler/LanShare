//! Validation of client-supplied relative paths. [`split_rel`] turns one into
//! checked components; [`crate::confined`] then opens them below the share
//! root, and **every** endpoint goes through it. This module never touches the
//! filesystem for a client path: a path checked here and opened again by name
//! could mean something else by then.
//!
//! Rules:
//! * Client paths are relative to the share root; `/` and `\` are both separators.
//! * The empty string means the root itself.
//! * Rejected: `.`/`..`, empty components (`a//b`, leading or trailing separators,
//!   i.e. absolute and UNC paths), drive specs (`C:`, also as in `C:\x`), NUL and control
//!   characters, LanShare temp-file and trash-folder names, and — on Windows — reserved device
//!   names, trailing dots/spaces and the characters `<>:"|?*`.
//! * Symlinks are never followed: any component that is a symlink is rejected
//!   (by `confined`, which opens each component without following links).

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// Suffix of in-progress upload files. They are hidden and unaddressable.
pub const PARTIAL_SUFFIX: &str = ".lanshare-partial";

/// Name of the hidden trash folder at the share root. Reserved (ignoring case,
/// for macOS and Windows) so it can't be listed, addressed or created.
pub const TRASH_DIR: &str = ".lanshare-trash";

/// The longest path, in bytes, a request may create or move something to.
/// Creating a path takes memory in proportion to the square of its number of
/// components (the request remembers every folder's whole path, to undo them
/// on a failure), and a client controls how many it sends. Reads are linear
/// and not bounded: a tree deeper than this stays browsable.
pub const MAX_WRITE_PATH: usize = 4096;

#[derive(Debug)]
pub enum PathError {
    TooLong,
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
            Self::TooLong => write!(
                f,
                "Invalid path: longer than {MAX_WRITE_PATH} bytes to create or move to"
            ),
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
    /// Normalized relative path using `/` separators; `""` for the root.
    pub rel: String,
}

impl SafePath {
    /// Final component name (empty for the root).
    pub fn name(&self) -> &str {
        self.rel.rsplit('/').next().unwrap_or("")
    }
    /// Relative path of the parent directory (`""` for top-level items and root).
    pub fn parent_rel(&self) -> &str {
        parent_rel(&self.rel)
    }
}

/// Parent of a normalized relative path (`""` for top-level items and root).
pub fn parent_rel(rel: &str) -> &str {
    rel.rfind('/').map_or("", |i| &rel[..i])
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
    if c.ends_with(PARTIAL_SUFFIX) || c.eq_ignore_ascii_case(TRASH_DIR) {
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

/// Canonicalize the share root. Must be called once at startup.
pub fn canonical_root(root: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(root)
}

pub(crate) fn windows_rules() -> bool {
    cfg!(windows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_rel_of_relative_paths() {
        assert_eq!(parent_rel(""), "");
        assert_eq!(parent_rel("a"), "");
        assert_eq!(parent_rel("a/b/c"), "a/b");
    }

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
}
