//! oMLX Client: use the models another Mac shares, from a Windows PC.

pub mod client;
pub mod discover;
pub mod easy_pair;
pub mod hermes;
pub mod history;
pub mod live;
pub mod net;
pub mod pairing;
pub mod report;
pub mod store;
pub mod update;
pub mod usage;
pub mod wsl;
pub mod yaml;

pub const VERSION: &str = env!("APP_VERSION");
