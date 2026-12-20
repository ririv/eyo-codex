use super::*;

#[tokio::test]
async fn snapshot_starts_at_sequence_one_and_advances_after_output() {
    let state = Mutex::new(ProcessState::default());
    let (wake_tx, _wake_rx) = watch::channel(0);
    let events = ExecProcessEventLog::new(8, 1024);
    let output_notify = Notify::new();

    publish_output(
        &state,
        &wake_tx,
        &events,
        &output_notify,
        ExecOutputStream::Stdout,
        b"hello".to_vec(),
    )
    .await;

    let response = snapshot_process(&state, 0, usize::MAX, true).await;
    assert_eq!(response.chunks.len(), 1);
    assert_eq!(response.chunks[0].seq, 1);
    assert_eq!(response.next_seq, 2);
}

#[tokio::test]
async fn bounded_snapshot_keeps_the_next_unread_sequence() {
    let state = Mutex::new(ProcessState::default());
    let (wake_tx, _wake_rx) = watch::channel(0);
    let events = ExecProcessEventLog::new(8, 1024);
    let output_notify = Notify::new();
    for bytes in [b"first".to_vec(), b"second".to_vec()] {
        publish_output(
            &state,
            &wake_tx,
            &events,
            &output_notify,
            ExecOutputStream::Stdout,
            bytes,
        )
        .await;
    }

    let response = snapshot_process(&state, 0, 5, false).await;
    assert_eq!(response.chunks.len(), 1);
    assert_eq!(response.next_seq, 2);
}
