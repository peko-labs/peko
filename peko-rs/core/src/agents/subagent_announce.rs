//! What a delegated run is told about itself, ahead of its task.

/// How the run stands and where its result goes. The task follows it, once
/// ([`build_subagent_task_message`]).
#[must_use]
pub fn build_subagent_system_prompt(
    parent_session_key: &str,
    child_session_key: &str,
    depth: u32,
) -> String {
    format!(
        "[Subagent Context]\n\
         You are running as a subagent (depth {depth}) in session {child_session_key}; your parent \
         session is {parent_session_key}.\n\
         Your final text message is your result: it goes to your requester when this run ends, so \
         nothing needs polling or sending. An empty one returns nothing.\n\
         Delegated runs share your principal's concurrency limit; a refused request can succeed \
         after an existing run finishes."
    )
}

/// The task itself.
#[must_use]
pub fn build_subagent_task_message(task: &str) -> String {
    format!("[Subagent Task]\n\n{task}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_told_its_task_and_where_its_result_goes_once() {
        let text = format!(
            "{}\n\n{}",
            build_subagent_system_prompt("parent:session:key", "child:session:key", 2),
            build_subagent_task_message("Analyze data")
        );
        for said_once in [
            "Analyze data",
            "depth 2",
            "child:session:key",
            "parent:session:key",
            "your result",
        ] {
            assert_eq!(text.matches(said_once).count(), 1, "{said_once}: {text}");
        }
    }
}
