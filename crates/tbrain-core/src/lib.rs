pub mod config;
pub mod contract;
pub mod flag;
pub mod gitinfo;
pub mod hook;
pub mod hosts;
pub mod reindex;
pub mod origin;
pub mod role;
pub mod rules;
pub mod ruleops;
pub mod storage;
pub mod temporal;
pub mod search;
pub mod usage;
pub mod vector;
pub mod verify;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
