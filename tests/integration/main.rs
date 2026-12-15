//! Integration tests that can share a process and run in parallel.
//! Tests that depend on timing or process-wide state belong in `tests/isolated`.
#[path = "../common/mod.rs"]
mod common;

mod alignment;
mod alignment_candidates;
mod backup;
mod batch_review;
mod catalog;
mod cli;
mod concurrency;
mod external_analytical;
mod external_maintenance;
mod external_raw;
mod external_recovery;
mod hoot;
mod import_progress;
mod interpretation;
mod maintenance;
mod mappings;
mod readable_consumers;
mod readable_signals;
mod readable_sql;
mod real_fixtures;
mod recipes;
mod regeneration;
#[cfg(feature = "server")]
mod server;
mod sync;
