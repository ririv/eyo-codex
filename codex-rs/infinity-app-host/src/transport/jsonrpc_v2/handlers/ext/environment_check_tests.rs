use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn checks_a_real_execution_channel() {
    check(&Environment::default_for_tests())
        .await
        .expect("实际执行通道应可用");
}

#[test]
fn uses_the_reported_shell_command_dialect() {
    assert_eq!(probe_arguments("cmd.exe"), vec!["/d", "/c", "exit 0"]);
    assert_eq!(
        probe_arguments("pwsh"),
        vec!["-NoProfile", "-NonInteractive", "-Command", "exit 0"]
    );
    assert_eq!(probe_arguments("bash"), vec!["-c", "exit 0"]);
}
