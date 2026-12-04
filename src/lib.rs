pub mod admin;
pub mod auth;
pub mod backend;
pub mod balance;
pub mod bungeecord;
pub mod codec;
pub mod commands;
pub mod component;
pub mod config;
pub mod console;
pub mod hud;
pub mod limits;
#[rustfmt::skip]
pub mod packets;
pub mod messages;
pub mod metrics;
pub mod perms;
pub mod ping;
pub mod plugins;
pub mod protocol;
pub mod proxy_protocol;
pub mod seamless;
pub mod session;
pub mod tab;
#[cfg(test)]
mod tests;
pub mod versions;
pub mod world;
