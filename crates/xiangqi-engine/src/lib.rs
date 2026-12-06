//! UCI/UCCI protocol adapters and asynchronous external engine management.
//!
//! The process manager owns the engine process and serializes searches. Every
//! search result carries a generation, so consumers can discard obsolete data.
//! Compare result generations with [`EngineHandle::latest_generation`] when
//! consuming events: results queued before a replacement cannot be retracted.
//! Control commands await initial readiness. `Quit` needs no detected protocol,
//! but preserves submission order with earlier commands.
//! Supply a wake callback (for example, `egui::Context::request_repaint`) to
//! notify a UI without depending on a GUI framework here. Consume events
//! continuously because the public event channel is unbounded.
//!
//! Prefer [`EngineSession::shutdown`] over dropping the session for graceful
//! process termination and complete shutdown logs.

pub mod config;
pub mod manager;
pub mod protocol;
pub mod ucci;
pub mod uci;

pub use config::{ConfigError, EngineCatalog, EngineConfig, ResolvedEngineConfig};
pub use manager::{
    EngineError, EngineHandle, EngineManager, EngineSession, ManagerSettings, WakeCallback,
};
pub use protocol::{
    EngineCommand, EngineEvent, EngineOptionKind, EngineOptionMeta, EngineState, LogDir,
    ProtocolKind, Score, ScoreBound, SearchInfo, SearchLimits, SearchRequest,
};
