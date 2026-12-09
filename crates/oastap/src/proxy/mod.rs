//! Transparent HTTP/1.1 verification reverse proxy (`docs/architecture.md` §5).
//!
//! The response path (`server::handle` → upstream → `TeeBody::poll_frame`) never validates,
//! waits on queues, or takes blocking locks (P1). Captured exchanges are assembled in separate
//! tasks and verified on dedicated OS threads (`pipeline`).

pub mod budget;
pub mod exec;
pub mod forward;
pub mod pipeline;
pub mod server;
pub mod shutdown;
pub mod tee;

#[cfg(test)]
mod tests;
