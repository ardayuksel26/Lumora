#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod brand;
mod call;
mod chat;
mod components;
mod icons;
mod native;
mod remote_access;
mod remote_input;
mod room_ui;
mod media;
mod screens;
mod settings;
mod theme;
mod update;
mod video;
mod voice;
mod watchparty;

/// The single place that picks the network backend.
/// (A mock backend lived here during UI development; see git history.)
use lumora_net as net;

fn main() -> iced::Result {
    // Logs: set RUST_LOG, e.g. `RUST_LOG=info,lumora_net=debug`.
    if std::env::var_os("RUST_LOG").is_some() {
        tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    }
    let result = app::run();
    // Friends / DM writes are batched; don't exit with some still in memory.
    net::flush_storage();
    result
}
