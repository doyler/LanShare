//! Log filtering.
//!
//! `tracing_subscriber` bridges the `log` crate into `tracing`, so third-party
//! crates that log through `log` (`notify`, `mio`, …) show up in our output
//! with their real module path as the target. A global level alone lets their
//! `INFO` records through, such as `notify`'s benign "unable to remove watch
//! descriptor from inotify" when a watched folder is deleted (#28).
//!
//! LanShare's own records (target `lanshare…`) get `INFO`, or `DEBUG` with
//! `--verbose`. Every other crate is limited to `WARN`, verbose or not, so real
//! problems still show and routine chatter doesn't.

use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The target filter for the given verbosity.
pub fn filter(verbose: bool) -> Targets {
    let own = if verbose {
        LevelFilter::DEBUG
    } else {
        LevelFilter::INFO
    };
    Targets::new()
        .with_default(LevelFilter::WARN)
        .with_target("lanshare", own)
}

/// Install the global subscriber (and the `log` → `tracing` bridge).
pub fn init(verbose: bool) {
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_target(false))
        .with(filter(verbose))
        .init();
}
