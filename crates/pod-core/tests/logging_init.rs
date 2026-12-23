#[test]
fn invalid_logging_config_and_second_init_return_errors() {
    std::env::set_var("LOG_LEVEL", "not-a-level");
    std::env::set_var("LOG_FORMAT", "json");
    assert!(pod_core::logging::init().is_err());
    std::env::set_var("LOG_LEVEL", "info");
    std::env::set_var("LOG_FORMAT", "invalid");
    assert!(pod_core::logging::init().is_err());
    std::env::set_var("LOG_FORMAT", "json");
    assert!(pod_core::logging::init().is_ok());
    assert!(pod_core::logging::init().is_err());
}
