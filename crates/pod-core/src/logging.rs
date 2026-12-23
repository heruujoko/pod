use std::{error::Error, str::FromStr};
use tracing_subscriber::{filter::LevelFilter, util::SubscriberInitExt, Layer};

pub fn init() -> Result<(), Box<dyn Error + Send + Sync>> {
    let level = env_or_default("LOG_LEVEL", "info")?;
    let level = LevelFilter::from_str(&level)?;
    let format = env_or_default("LOG_FORMAT", "json")?;
    match format.as_str() {
        "json" => tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().json().with_filter(level))
            .try_init()?,
        "pretty" => tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().pretty().with_filter(level))
            .try_init()?,
        _ => return Err(format!("invalid LOG_FORMAT: {format}").into()),
    }
    Ok(())
}
use tracing_subscriber::prelude::*;

pub fn log_error(error: &crate::AppError) {
    let mut chain = Vec::new();
    let mut cause = std::error::Error::source(error);
    while let Some(e) = cause {
        chain.push(e.to_string());
        cause = e.source();
    }
    tracing::error!(error = %error, causes = ?chain, "request error");
}

fn env_or_default(key: &str, default: &str) -> Result<String, std::env::VarError> {
    match std::env::var(key) {
        Ok(value) => Ok(value),
        Err(std::env::VarError::NotPresent) => Ok(default.into()),
        Err(error) => Err(error),
    }
}
