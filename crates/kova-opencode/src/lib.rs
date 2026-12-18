pub mod client;
#[cfg(target_os = "linux")]
pub mod installer;
#[cfg(target_os = "linux")]
pub mod managed;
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
