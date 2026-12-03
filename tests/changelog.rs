//! `.github/scripts/changelog-section.sh` turns the `## [X.Y.Z]` section of
//! CHANGELOG.md into the GitHub Release notes. `release.yml` only runs on a
//! tag push, so the script is exercised here instead, on a fixture and on the
//! real changelog.

#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Command, Output};

const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/.github/scripts/changelog-section.sh"
);

const FIXTURE: &str = "\
# Changelog

## [Unreleased]

- Not released yet ([#9]).

## [1.2.3] - 2026-01-02

### Fixed

- Something ([#1], [#2]).
- A sibling release is not this one ([#30]).

## [1.2.30] - 2026-01-03

- The ten-times release ([#7]).

## [1.2.2] - 2026-01-01

Initial release ([#5]).

[Unreleased]: https://example.test/compare/v1.2.3...HEAD
[1.2.3]: https://example.test/compare/v1.2.2...v1.2.3
[#1]: https://example.test/issues/1
[#2]: https://example.test/issues/2
[#5]: https://example.test/issues/5
[#7]: https://example.test/issues/7
[#9]: https://example.test/issues/9
[#30]: https://example.test/issues/30
";

fn run(version: &str, changelog: Option<&str>) -> Output {
    let mut cmd = Command::new("bash");
    cmd.arg(SCRIPT).arg(version);
    if let Some(path) = changelog {
        cmd.arg(path);
    }
    cmd.output().expect("run changelog-section.sh")
}

fn fixture() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("CHANGELOG.md");
    std::fs::write(&path, FIXTURE).expect("write fixture");
    let path = path.to_str().expect("utf-8 path").to_owned();
    (dir, path)
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn prints_only_the_requested_section_with_the_links_it_uses() {
    let (_dir, path) = fixture();
    let out = run("1.2.3", Some(&path));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);

    assert!(text.contains("- Something ([#1], [#2])."), "{text}");
    // The links are appended, and only those the section uses. `[#30]` is
    // used, and `[#3]` would be a prefix of it, so check exact lines.
    let lines: Vec<&str> = text.lines().collect();
    for def in [
        "[#1]: https://example.test/issues/1",
        "[#2]: https://example.test/issues/2",
        "[#30]: https://example.test/issues/30",
    ] {
        assert!(lines.contains(&def), "missing {def} in:\n{text}");
    }
    for other in ["[#5]", "[#7]", "[#9]", "[Unreleased]", "[1.2.3]:"] {
        assert!(!text.contains(other), "unexpected {other} in:\n{text}");
    }
    // Nothing from the neighbouring sections, and no section heading.
    for other in ["Not released yet", "ten-times", "Initial release", "## ["] {
        assert!(!text.contains(other), "unexpected {other:?} in:\n{text}");
    }
    assert!(!text.starts_with('\n') && text.ends_with('\n') && !text.ends_with("\n\n"));
}

#[test]
fn a_version_is_not_matched_by_prefix() {
    let (_dir, path) = fixture();
    let text = stdout(&run("1.2.30", Some(&path)));
    assert!(text.contains("ten-times"), "{text}");
    assert!(!text.contains("Something"), "{text}");
}

#[test]
fn the_last_section_stops_before_the_link_list() {
    let (_dir, path) = fixture();
    let out = run("1.2.2", Some(&path));
    assert!(out.status.success());
    let text = stdout(&out);
    assert_eq!(
        text,
        "Initial release ([#5]).\n\n[#5]: https://example.test/issues/5\n"
    );
}

#[test]
fn a_missing_section_is_an_error() {
    let (_dir, path) = fixture();
    for version in ["9.9.9", "1.2", "Unreleased", "v1.2.3", ""] {
        let out = run(version, Some(&path));
        assert!(!out.status.success(), "{version:?} should fail");
        assert!(out.stdout.is_empty(), "{version:?} printed notes");
        assert!(!out.stderr.is_empty(), "{version:?} gave no reason");
    }
}

#[test]
fn an_empty_section_is_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("CHANGELOG.md");
    std::fs::write(
        &path,
        "## [Unreleased]\n\n## [2.0.0] - 2026-01-01\n\n## [1.0.0]\n\nx\n",
    )
    .expect("write");
    let out = run("2.0.0", Some(path.to_str().expect("utf-8 path")));
    assert!(!out.status.success());
}

fn real_changelog() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("CHANGELOG.md")
}

/// A tag is only accepted when its version matches Cargo.toml, so this is the
/// check that cutting a release without writing its section fails here, in
/// CI, and not after the builds.
#[test]
fn the_changelog_has_a_section_for_the_current_version() {
    let out = run(
        env!("CARGO_PKG_VERSION"),
        Some(real_changelog().to_str().unwrap()),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn every_reference_in_the_real_notes_resolves() {
    let out = run("0.1.1", Some(real_changelog().to_str().unwrap()));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    let mut refs = 0;
    let mut rest = text.as_str();
    while let Some(i) = rest.find("[#") {
        let tail = &rest[i..];
        let end = tail.find(']').expect("closing bracket");
        let label = &tail[..=end];
        if !tail[end + 1..].starts_with(':') {
            refs += 1;
            let def = format!("\n{label}: https://github.com/doyler/LanShare/");
            assert!(
                text.contains(&def) || text.starts_with(&def[1..]),
                "{label} has no definition in:\n{text}"
            );
        }
        rest = &tail[end + 1..];
    }
    assert!(refs > 0, "0.1.1 notes cite no issues? {text}");
}

/// Notes for `1.0.0` from a changelog whose only section is `body`.
fn notes_of(body: &str) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("CHANGELOG.md");
    std::fs::write(&path, format!("## [1.0.0] - 2026-01-01\n\n{body}")).expect("write");
    let out = run("1.0.0", Some(path.to_str().expect("utf-8 path")));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout(&out)
}

// GitHub shows every newline in a Release body as a line break, so a changelog
// entry wrapped at 80 columns would look ragged there. The script joins what
// Markdown itself would join, and nothing else.

#[test]
fn wrapped_entries_are_joined_into_one_line() {
    let text = notes_of(
        "### Fixed\n\n\
         - A long entry that was\n  wrapped over\n  three lines ([#1]).\n\
         - A second entry, also\n  wrapped ([#2]).\n",
    );
    assert_eq!(
        text,
        "### Fixed\n\n\
         - A long entry that was wrapped over three lines ([#1]).\n\
         - A second entry, also wrapped ([#2]).\n"
    );
}

#[test]
fn nested_bullets_keep_their_own_lines() {
    let text = notes_of(
        "- Parent entry that\n  wraps ([#1]).\n  - First child that\n    wraps too.\n  - Second child.\n- Next.\n",
    );
    assert_eq!(
        text,
        "- Parent entry that wraps ([#1]).\n  - First child that wraps too.\n  - Second child.\n- Next.\n"
    );
}

#[test]
fn paragraphs_numbers_and_code_fences_are_respected() {
    let body = "Intro line one\nand line two.\n\n1. First step\n   continues.\n2. Second step.\n\n```sh\nlanshare --dir .\n  --verbose\n```\n\nAfter the fence.\n";
    assert_eq!(
        notes_of(body),
        "Intro line one and line two.\n\n1. First step continues.\n2. Second step.\n\n```sh\nlanshare --dir .\n  --verbose\n```\n\nAfter the fence.\n"
    );
}

#[test]
fn a_hard_line_break_is_kept() {
    // Two trailing spaces, or a backslash, ask Markdown for a line break.
    let text = notes_of("- First line  \n  second line\n- Other\\\n  tail\n");
    assert_eq!(text, "- First line  \n  second line\n- Other\\\n  tail\n");
}

/// A wrapped entry that slips into the real changelog would show up in the
/// Release as ragged lines, so check the published sections come out joined:
/// the only indented lines left are nested bullets.
#[test]
fn the_real_notes_have_no_wrapped_lines() {
    let path = real_changelog();
    let path = path.to_str().unwrap();
    for version in ["0.1.1", "0.1.2", env!("CARGO_PKG_VERSION")] {
        let out = run(version, Some(path));
        assert!(out.status.success(), "{version}");
        for line in stdout(&out).lines() {
            if line.starts_with(char::is_whitespace) {
                assert!(
                    line.trim_start().starts_with("- "),
                    "{version}: wrapped line in the notes: {line:?}"
                );
            }
        }
    }
}
