//! The assembled service, exercised in process and over loopback connections.

mod example_http; // pod:example:line
mod example_propagation; // pod:example:line
mod example_reflection; // pod:example:line
#[path = "../support/mod.rs"]
mod fixture;
mod health;
mod http;
mod limits;
mod parity;
mod shutdown;
mod support; // pod:example:line
