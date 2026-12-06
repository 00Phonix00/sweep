pub mod admin;
#[cfg(any(target_os = "linux", test))]
pub mod analytics;
pub mod anticheat;
pub mod auth;
pub mod backend;
pub mod balance;
pub mod bungeecord;
pub mod codec;
pub mod commands;
pub mod component;
pub mod config;
pub mod console;
pub mod control;
pub mod floodgate;
pub mod gui;
pub mod hud;
pub mod items;
pub mod limbo;
pub mod limits;
#[rustfmt::skip]
pub mod packets;
pub mod messages;
pub mod metrics;
pub mod npc;
pub mod perms;
pub mod ping;
pub mod plugins;
pub mod protocol;
pub mod proxy_protocol;
pub mod seamless;
pub mod session;
pub mod tab;
pub mod teams;
#[cfg(test)]
mod tests;
pub mod versions;
pub mod world;
