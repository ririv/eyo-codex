use super::HeadTailBuffer;
use super::SSH_WAYLAND_OUTPUT_MAX_BYTES;
use super::WaylandForwardOutcome;
use super::WaylandForwardTermination;
use pretty_assertions::assert_eq;

fn successful_output(chunks: &[&[u8]]) -> WaylandForwardOutcome {
    let mut output = HeadTailBuffer::default();
    for chunk in chunks {
        output.push_chunk(chunk);
    }
    WaylandForwardOutcome {
        termination: WaylandForwardTermination::ExitStatus(0),
        output,
    }
}

#[test]
fn empty_command_output_only_reports_termination() {
    let outcome = successful_output(&[]);

    assert!(!outcome.is_failure());
    assert_eq!(outcome.observed_bytes(), 0);
    assert_eq!(outcome.omitted_bytes(), 0);
    assert_eq!(
        outcome.diagnostic_summary(),
        "远端 Wayland 命令结束：ExitStatus(0)，输出 0 字节，省略 0 字节"
    );
}

#[test]
fn complete_command_output_is_appended_without_an_omission_marker() {
    let outcome = successful_output(&[b"abc", b"def"]);

    assert_eq!(outcome.observed_bytes(), 6);
    assert_eq!(outcome.omitted_bytes(), 0);
    assert_eq!(
        outcome.diagnostic_summary(),
        "远端 Wayland 命令结束：ExitStatus(0)，输出 6 字节，省略 0 字节\nabcdef"
    );
}

#[test]
fn command_output_retains_head_and_tail_at_the_configured_limit() {
    let half = SSH_WAYLAND_OUTPUT_MAX_BYTES / 2;
    let head = vec![b'a'; half];
    let tail = vec![b'z'; half];
    let outcome = successful_output(&[&head, b"middle", &tail]);

    assert_eq!(outcome.observed_bytes(), SSH_WAYLAND_OUTPUT_MAX_BYTES + 6);
    assert_eq!(outcome.omitted_bytes(), 6);
    assert_eq!(
        outcome.output.retained_bytes(),
        SSH_WAYLAND_OUTPUT_MAX_BYTES
    );
    assert_eq!(
        outcome.diagnostic_summary(),
        format!(
            "远端 Wayland 命令结束：ExitStatus(0)，输出 {} 字节，省略 6 字节\n{}\n... 6 bytes omitted ...\n{}",
            SSH_WAYLAND_OUTPUT_MAX_BYTES + 6,
            "a".repeat(half),
            "z".repeat(half),
        )
    );
}

#[test]
fn oversized_command_output_preserves_the_summary_budget() {
    let chunk = vec![b'x'; SSH_WAYLAND_OUTPUT_MAX_BYTES * 3];
    let outcome = successful_output(&[&chunk]);

    assert_eq!(outcome.observed_bytes(), chunk.len());
    assert_eq!(outcome.omitted_bytes(), SSH_WAYLAND_OUTPUT_MAX_BYTES * 2);
    assert_eq!(
        outcome.output.retained_bytes(),
        SSH_WAYLAND_OUTPUT_MAX_BYTES
    );
    assert!(outcome.diagnostic_summary().contains(&format!(
        "\n... {} bytes omitted ...\n",
        SSH_WAYLAND_OUTPUT_MAX_BYTES * 2,
    )));
}

#[test]
fn repeated_command_output_remains_bounded() {
    let chunk = [b'x'; 128];
    let chunks = vec![chunk.as_slice(); 1000];
    let outcome = successful_output(&chunks);
    let observed = chunk.len() * chunks.len();

    assert_eq!(outcome.observed_bytes(), observed);
    assert_eq!(
        outcome.omitted_bytes(),
        observed - SSH_WAYLAND_OUTPUT_MAX_BYTES
    );
    assert_eq!(
        outcome.output.retained_bytes(),
        SSH_WAYLAND_OUTPUT_MAX_BYTES
    );
    assert!(outcome.diagnostic_summary().ends_with(&"x".repeat(128)));
}

#[test]
fn complete_utf8_is_decoded_after_joining_chunks_and_head_tail() {
    let prefix = "a".repeat(SSH_WAYLAND_OUTPUT_MAX_BYTES / 2 - 1);
    let text = "中文".as_bytes();
    let outcome = successful_output(&[prefix.as_bytes(), &text[..1], &text[1..]]);

    assert_eq!(outcome.observed_bytes(), prefix.len() + text.len());
    assert_eq!(outcome.omitted_bytes(), 0);
    assert!(
        outcome
            .diagnostic_summary()
            .ends_with(&format!("\n{prefix}中文"))
    );
    assert!(!outcome.diagnostic_summary().contains('\u{fffd}'));
}

#[test]
fn failure_terminations_preserve_the_command_output() {
    for termination in [
        WaylandForwardTermination::ExitStatus(1),
        WaylandForwardTermination::ExitSignal(russh::Sig::TERM),
        WaylandForwardTermination::Disconnected,
    ] {
        let mut outcome = successful_output(&[b"failure detail"]);
        outcome.termination = termination;

        assert!(outcome.is_failure());
        assert_eq!(outcome.observed_bytes(), 14);
        assert_eq!(outcome.omitted_bytes(), 0);
        assert_eq!(
            outcome.diagnostic_summary(),
            format!(
                "远端 Wayland 命令结束：{:?}，输出 14 字节，省略 0 字节\nfailure detail",
                outcome.termination,
            )
        );
    }
}
