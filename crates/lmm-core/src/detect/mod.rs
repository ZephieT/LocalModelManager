//! Start-up detection: hardware, engines, model files and running servers.

pub mod gguf;
pub(crate) mod gpu;
pub mod hardware;
pub mod models;
pub(crate) mod programs;
pub mod running;

pub use hardware::{detect_hardware, Hardware};
pub use models::{scan_models, CatalogEntry, ModelFormat};
pub use running::{probe_running, RunningServer};
