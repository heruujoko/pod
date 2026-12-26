#[test]
fn panic_outside_a_request_is_visible_and_fails() {
    const CHILD: &str = "POD_PANIC_LOGGING_CHILD";
    if std::env::var_os(CHILD).is_some() {
        pod_core::logging::init("named").unwrap();
        panic!("SENTINEL-startup-secret");
    }
    for level in ["info", "off", "service=debug"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "panic_outside_a_request_is_visible_and_fails",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("LOG_FORMAT", "json")
            .env("LOG_LEVEL", level)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let logs = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            logs.matches("panic_logging.rs").count(),
            1,
            "{level}: {logs}"
        );
        if level == "info" {
            assert!(logs.contains("\"message\":\"panic\""), "{logs}");
            assert!(logs.contains("\"line\":"), "{logs}");
            assert!(logs.contains("\"service\":\"named\""), "{logs}");
        } else {
            assert!(logs.contains("panic at "), "{level}: {logs}");
        }
        assert!(!logs.contains("SENTINEL-startup-secret"), "{logs}");
    }
}
