//! The HopSense scoring model, pure: statistics over probe samples, the
//! index and its three pillars, the per-application verdicts and their
//! words, the speed figures, and the web check's rules for one session
//! (`check`). No clock, file, socket or thread is touched here, which is what
//! lets the same code run in the agent, in the sink's vectors and, compiled
//! to WebAssembly, in a browser (`design/web-check.md`).

pub mod apps;
pub mod bench;
pub mod check;
pub mod figures;
pub mod json;
pub mod leg;
pub mod load;
pub mod merged;
pub mod recent;
pub mod round;
pub mod score;
pub mod series;
