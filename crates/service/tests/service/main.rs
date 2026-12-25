//! The assembled service, exercised in process and over loopback connections.

mod example_http;
mod example_propagation;
mod example_reflection;
#[path = "../support/mod.rs"]
mod fixture;
mod health;
mod http;
mod limits;
mod parity;
mod shutdown;
mod support;
