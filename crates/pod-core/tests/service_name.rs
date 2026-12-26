//! Every log line names the service, in both formats.

use serde_json::Value;
use std::process::Command;

const CHILD: &str = "POD_SERVICE_NAME_CHILD";
/// It must be escaped in JSON.
const NAME: &str = r#"na"med\"#;

/// Run this test again as a process that logs in this format, and return its output.
fn logs(test: &str, format: &str) -> String {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, "1")
        .env("LOG_FORMAT", format)
        .env("LOG_LEVEL", "info")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let logs = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{logs}");
    logs
}

fn log_events() {
    // End the line that the test runner began.
    println!();
    pod_core::logging::init(NAME).unwrap();
    tracing::info!(target: "library", "outside");
    let span = tracing::info_span!("request", request_id = "r-1", operation = "GET");
    span.record("operation", "GET /test");
    span.in_scope(|| tracing::info!(count = 1, "inside"));
}

#[test]
fn json_lines_name_the_service() {
    if std::env::var_os(CHILD).is_some() {
        return log_events();
    }
    let logs = logs("json_lines_name_the_service", "json");
    let lines: Vec<Value> = logs
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{logs}");
    for line in &lines {
        assert_eq!(line["service"], NAME, "{logs}");
        assert_eq!(line["level"], "INFO", "{logs}");
        assert!(line["timestamp"].is_string(), "{logs}");
    }
    assert_eq!(lines[0]["target"], "library");
    assert_eq!(lines[0]["fields"]["message"], "outside");
    assert_eq!(lines[1]["fields"]["count"], 1);
    assert_eq!(lines[1]["span"]["request_id"], "r-1");
    assert_eq!(lines[1]["span"]["operation"], "GET /test");
}

#[test]
fn pretty_events_name_the_service() {
    if std::env::var_os(CHILD).is_some() {
        return log_events();
    }
    let logs = logs("pretty_events_name_the_service", "pretty");
    for message in ["outside", "inside"] {
        let line = logs.lines().find(|line| line.contains(message)).unwrap();
        assert!(line.starts_with(&format!("{NAME} ")), "{logs}");
    }
    assert_eq!(logs.matches(NAME).count(), 2, "{logs}");
    assert!(logs.contains("GET /test"), "{logs}");
}
