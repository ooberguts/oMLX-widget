//! oMLX Client: use the models another Mac shares, from a Windows PC.

pub mod client;
pub mod discover;
pub mod hermes;
pub mod pairing;
pub mod store;
pub mod update;
pub mod wsl;
pub mod yaml;

pub const VERSION: &str = env!("APP_VERSION");
