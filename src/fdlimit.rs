//! Raise the open-file soft limit at startup (#118).
//!
//! Every connection, zip stream and SSE stream holds a file descriptor. The
//! default soft limit is low (256 on macOS, 1024 on most Linux), and once it
//! is reached `accept` fails with `EMFILE` for everyone. Raising the soft
//! limit toward the hard limit makes that much harder to hit by accident. It
//! is not a defence: a host that wants to starve the server can still open
//! more connections than any limit allows (see README → Security).

/// The highest soft limit we ask for. macOS refuses more than `OPEN_MAX`
/// (10240) even when the hard limit is "unlimited"; `libc` doesn't export it.
#[cfg(target_os = "macos")]
const CAP: u64 = 10_240;
#[cfg(target_os = "linux")]
const CAP: u64 = 65_536;

/// The soft limit to ask for, or `None` if the current one is already there.
/// Never lowers an existing limit.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn target(soft: u64, hard: u64, cap: u64) -> Option<u64> {
    let want = hard.min(cap);
    (soft < want).then_some(want)
}

/// Raise the soft `RLIMIT_NOFILE` toward `min(hard, a sane cap)`.
///
/// Best effort: a failure is logged at debug level and startup goes on.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn raise_nofile_limit() {
    match raise(CAP) {
        Ok((old, new)) if old != new => {
            tracing::debug!("open-file limit raised from {old} to {new}");
        }
        Ok((old, _)) => tracing::debug!("open-file limit is already {old}"),
        Err(e) => tracing::debug!("could not raise the open-file limit: {e}"),
    }
}

/// Windows has no such limit worth raising; other Unixes are left alone.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn raise_nofile_limit() {}

/// The current `RLIMIT_NOFILE`, soft and hard.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_limit() -> std::io::Result<libc::rlimit> {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `lim` is a valid, writable `rlimit`.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(lim)
}

/// Returns the soft limit before and after, as the kernel reports it.
///
/// The "after" is read back because `setrlimit` can succeed and still set
/// less than was asked: XNU clamps the soft limit to `kern.maxfilesperproc`.
///
/// `rlim_t` is `u32` on 32-bit Linux, hence the casts that clippy sees as
/// no-ops on 64-bit targets.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::unnecessary_cast)]
fn raise(cap: u64) -> std::io::Result<(u64, u64)> {
    let mut lim = read_limit()?;
    let old = lim.rlim_cur as u64;
    let Some(want) = target(old, lim.rlim_max as u64, cap) else {
        return Ok((old, old));
    };
    lim.rlim_cur = want as libc::rlim_t;
    // SAFETY: `lim` is a valid `rlimit`.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((old, read_limit()?.rlim_cur as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raises_to_the_hard_limit_when_below_the_cap() {
        assert_eq!(target(256, 4096, 65_536), Some(4096));
    }

    #[test]
    fn stops_at_the_cap() {
        assert_eq!(target(256, 1_000_000, 65_536), Some(65_536));
        assert_eq!(target(256, u64::MAX, 10_240), Some(10_240));
    }

    #[test]
    fn never_lowers_the_limit() {
        assert_eq!(target(65_536, 65_536, 65_536), None);
        assert_eq!(target(200_000, 1_000_000, 65_536), None);
        assert_eq!(target(1024, 1024, 65_536), None);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[allow(clippy::unnecessary_cast)]
    fn real_raise_stays_within_bounds() {
        // Only ever raises, so it can't starve tests running beside it.
        let (old, new) = raise(CAP).expect("raise");
        let lim = read_limit().expect("getrlimit");
        assert_eq!(lim.rlim_cur as u64, new);
        // Not `new == target`: macOS may clamp below it (#144). `old.max`
        // covers a soft limit that was already above the cap.
        assert!(old <= new, "lowered the limit: {old} -> {new}");
        let ceiling = old.max((lim.rlim_max as u64).min(CAP));
        assert!(new <= ceiling, "{new} is above {ceiling}");
    }
}
