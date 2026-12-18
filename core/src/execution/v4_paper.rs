//! V4 paper helpers (retired production open path).
//!
//! Lifecycle management (price/rug/exit + `ManagerRegistry` commands) lives in
//! the shared [`super::manager::manage_position`] path. Paper sell fills for
//! open paper rows are produced by [`super::paper::simulate_paper_sell_v4`],
//! invoked from the shared manager.
//!
//! Production paper opens are retired: the watcher never opens paper on the
//! eligible V4 leader path (`production_paper_disabled`). The former
//! `try_open` entrypoint was deleted so it cannot be rewired as a production
//! open by mistake — do not reintroduce a durable paper-open helper here.
