//! Native HTTP/1.1 + SSE + gzip + Tailscale + Chat + Planner server.

pub mod askpass;
pub mod bridge;
pub mod chat_service;
pub mod computers;
pub mod desk;
pub mod http;
pub mod kb;
pub mod kb_curator;
pub mod kb_git;
pub mod kb_github;
pub mod kb_tidy;
pub mod mirror;
pub mod routes;
pub mod sessions;
pub mod tailscale;
pub mod usage;

pub use bridge::TabitBridge;
pub use chat_service::ChatService;
pub use http::{ServerConfig, TabitServer};
pub use mirror::MirrorPoller;
pub use routes::AppRouter;
