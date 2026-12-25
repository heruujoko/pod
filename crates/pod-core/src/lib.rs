pub mod client;
mod error;
mod health;
mod layer;
pub mod logging;
mod meta;
pub mod server;
pub mod telemetry;

pub use error::{AppError, ErrorBody, ErrorEnvelope, ErrorKind, FieldDetail};
pub use health::HealthCheck;
pub use layer::{record_http_operation, LoggedBody, RequestLayer, RequestService};
pub use meta::{Actor, RequestMeta, TransportKind};

pub type Result<T> = std::result::Result<T, AppError>;
