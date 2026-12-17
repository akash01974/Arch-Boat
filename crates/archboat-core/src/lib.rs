pub mod autostart;
pub mod config;
pub mod desktop;
pub mod desktop_session;
pub mod docker;
pub mod doctor;
pub mod error;
pub mod lifecycle;
pub mod logs;
pub mod metrics;
pub mod notify;
pub mod packages;
pub mod sandbox_proxy;
pub mod security;
pub mod session;

pub use error::{ArchBoatError, Result};
