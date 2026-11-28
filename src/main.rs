#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod chat;
mod components;
mod screens;
mod theme;

/// The single place that picks the network backend.
/// (A mock backend lived here during UI development; see git history.)
use lumora_net as net;

fn main() -> iced::Result {
    app::run()
}
