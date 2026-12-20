use super::*;
use pretty_assertions::assert_eq;

#[test]
fn follows_runtime_lifecycle_instead_of_assuming_loaded_is_idle() {
    let states = [
        AgentStatus::PendingInit,
        AgentStatus::Running,
        AgentStatus::Completed(None),
        AgentStatus::Interrupted,
        AgentStatus::Errored("error".into()),
        AgentStatus::Shutdown,
        AgentStatus::NotFound,
    ];
    assert_eq!(
        states
            .into_iter()
            .map(status_from_agent)
            .collect::<Vec<_>>(),
        vec![
            ThreadStatus::Idle,
            ThreadStatus::Active {
                active_flags: vec![]
            },
            ThreadStatus::Idle,
            ThreadStatus::Idle,
            ThreadStatus::Idle,
            ThreadStatus::NotLoaded,
            ThreadStatus::NotLoaded,
        ]
    );
}
