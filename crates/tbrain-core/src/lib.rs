pub mod config;
pub mod contract;
pub mod dream;
pub mod flag;
pub mod gitinfo;
pub mod hook;
pub mod hosts;
pub mod reindex;
pub mod role;
pub mod rules;
pub mod ruleops;
pub mod scheduler;
pub mod storage;
pub mod search;
pub mod usage;
pub mod verify;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
