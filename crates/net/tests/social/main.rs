//! Friends, DMs, presence, invites and watch-party messages between in-process nodes.
//! Nodes use `start_with` (fixed key + own temp dir + in-process address registry), so no
//! internet discovery is needed.

mod avatar;
mod calls;
mod common;
mod discovery;
mod friends;
mod party;
