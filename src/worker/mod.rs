pub mod budget;
pub mod handoff;
#[cfg(test)]
mod handoff_slot_tests;
pub mod orchestrator;
pub mod pipeline;
pub mod reattach;
pub mod scheduler;
pub mod watchdog;
pub mod worktree;

// Worker orchestration — spawns, monitors, recovers agents per card
