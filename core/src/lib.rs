//! HopSense probe core.
//!
//! It began as a port of the Linux reference implementation (Nexthop,
//! `nexthopd`, version 0.2.26), and a module ported from it names the
//! Python module it ports. The reference is where the behaviour spec
//! (`spec/behavior-spec.json`) began, not a target: the spec's golden
//! vectors (`spec/vectors/*.json`) hold this crate and the sink's scorer to
//! the same verdicts. Much of the crate (the report file, support,
//! enrolment, leaving, pairing) has no reference counterpart.
//!
//! The honesty rules the reference learnt the hard way are kept, not
//! re-derived: a figure is `None` rather than invented; a result wrong in
//! direction is withheld, never clamped to the flattering side; a leg that
//! stops answering while something beyond it still does is quiet, not down;
//! and a scoring sentinel is never shown as a measurement.

pub const SPEC_VERSION: &str = "1.3.5";
pub const REFERENCE_VERSION: &str = "0.2.26";
pub const PROTOCOL_VERSION: u32 = 1;

// The pure model lives in its own crate so it can also build for
// WebAssembly; re-exported so every `crate::score` and
// `hopsense_core::score` path is unchanged.
pub use hopsense_model::{apps, bench, figures, leg, load, merged, recent, round, score, series};

pub mod atomic;
pub mod awake;
pub mod away;
pub mod browser;
pub mod capacity;
pub mod connect;
pub mod content;
pub mod dashlink;
pub mod enrolcode;
pub mod fingerprint;
pub mod hours;
pub mod identity;
pub mod kicks;
pub mod leave;
pub mod minute;
pub mod modules;
pub mod pairing;
pub mod partial;
pub mod pathtrace;
pub mod peak;
pub mod platform;
pub mod probe;
pub mod reach;
pub mod report;
pub mod reportfile;
pub mod seam;
pub mod sockets;
pub mod statedir;
pub mod store;
pub mod support;
pub mod trace;
pub mod traffic;
pub mod updateask;
pub mod vpn;
pub mod weburl;
pub mod wifi;
pub mod wifinames;
pub mod wire;
