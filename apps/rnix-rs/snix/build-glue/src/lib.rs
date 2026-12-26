pub mod builder;
pub mod builtin_builders;
pub mod fetchers;
pub mod fetchurl_derivation;
pub mod known_paths;
pub mod scheduler;
pub mod singleflight;

// Used as user agent in various HTTP Clients
const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
