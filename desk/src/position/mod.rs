pub mod decide;
pub mod manager;

pub use decide::{decide_exit, ExitAction, ExitReason, PositionMarks};
pub use manager::{recover_open_positions, spawn_manager};
