pub mod config;
pub mod dream;
pub mod flag;
pub mod hook;
pub mod hosts;
pub mod role;
pub mod scheduler;
pub mod storage;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
