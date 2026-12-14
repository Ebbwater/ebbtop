//! Library interface for ebbtop_agent functionality.

pub mod args;
pub mod containers;
pub mod containers_db;
pub mod discovery;
pub mod envfile;
pub mod gpu;
pub mod io_rate;
pub mod io_sample;
pub mod kill;
pub mod metrics;
pub mod observations;
pub mod pairing;
pub mod platform;
pub mod probe;
pub mod proc_util;
pub mod proto;
pub mod recorder;
pub mod redact;
pub mod secret;
pub mod server;
pub mod state;
pub mod types;
pub mod upgrade;
pub mod ws;

pub use metrics::{collect_journal_entries, collect_process_metrics};
pub use state::{AppState, AuthScope, CacheEntry};
pub use types::{
    DetailedProcessInfo, JournalEntry, JournalResponse, KillOutcome, LogLevel,
    ProcessMetricsResponse,
};
