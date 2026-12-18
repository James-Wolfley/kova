pub mod client;
pub mod compatibility;
#[cfg(any(target_os = "linux", windows))]
pub mod installer;
#[cfg(any(target_os = "linux", windows))]
pub mod managed;
#[cfg(windows)]
mod windows;
pub mod pairing;
pub mod tracker;
pub mod watcher;

pub use client::{
    OpenCodeClient, PromptFileAttachment, SessionExcerpt, SessionInspection, SessionPage,
    SessionSummary,
};
pub use pairing::{OpenCodeError, PairedServer, parse_pair_candidates, redeem_and_verify};
pub use tracker::{WorkerCompletion, WorkerReport, WorkerTracker};
pub use watcher::{ExecutionPhase, OpenCodeEvent, run_sse_watcher};
