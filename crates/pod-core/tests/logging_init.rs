#[test]
fn invalid_logging_config_and_second_init_return_errors() {
    std::env::set_var("LOG_FORMAT", "json");
    for level in ["not-a-level", "inof", "info,inof", "service=dbug", ""] {
        std::env::set_var("LOG_LEVEL", level);
        let error = pod_core::logging::init("test")
            .expect_err(level)
            .to_string();
        assert!(error.contains("LOG_LEVEL"), "{error}");
    }
    std::env::set_var("LOG_LEVEL", "info,service=debug");
    std::env::set_var("LOG_FORMAT", "invalid");
    assert!(pod_core::logging::init("test").is_err());
    std::env::set_var("LOG_FORMAT", "json");
    assert!(pod_core::logging::init("test").is_ok());
    assert!(pod_core::logging::init("test").is_err());
}
