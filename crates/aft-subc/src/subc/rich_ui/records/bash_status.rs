use super::registry::Build;
use cortexkit_role_tool_display::RecordSchema;
use serde_json::Value;

pub(super) fn schema() -> RecordSchema {
    RecordSchema::new("aft/bash-status/1", 1, Default::default())
}

pub(super) fn build(input: Build<'_>) -> Option<Value> {
    input.stub()
}

#[cfg(test)]
mod tests {
    use crate::bash_background::{
        persistence::{create_task_layout, write_task_at, BgMode, PersistedTask, ResolvedTask},
        BgTaskStatus,
    };
    use crate::context::AppContext;
    use crate::protocol::{RawRequest, Response};
    use serde_json::{json, Value};
    use std::{fs, path::PathBuf};

    const SESSION: &str = "status-session";
    const TASK: &str = "bash-00000000000000a1";
    const MISSING: &str = "bash-00000000000000a2";
    const STARTED: u64 = 1_700_000_000_000;
    const FINISHED: u64 = STARTED + 1350;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        ctx: AppContext,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap().join("project");
            fs::create_dir(&root).unwrap();
            let ctx = crate::test_context(
                Box::new(crate::parser::TreeSitterProvider::new()),
                crate::config::Config {
                    project_root: Some(root.clone()),
                    storage_dir: Some(root.join("storage")),
                    harness: Some(crate::harness::Harness::Runner),
                    ..Default::default()
                },
            );
            ctx.bash_background().set_harness(crate::harness::Harness::Runner);
            Self { _dir: dir, root, ctx }
        }

        fn seed(&self, mode: BgMode, running: bool) -> ResolvedTask {
            let storage = crate::bash_background::task_storage_dir(&self.ctx);
            let layout = create_task_layout(&storage, SESSION, TASK).unwrap();
            let mut task = PersistedTask::starting(
                TASK.into(), SESSION.into(), "printf sample".into(), self.root.clone(),
                Some(self.root.clone()), None, true, false,
            );
            task.harness = Some(crate::harness::Harness::Runner.storage_segment());
            task.started_at = STARTED;
            task.mode = mode;
            if running {
                task.status = BgTaskStatus::Running;
            } else {
                task.mark_terminal(BgTaskStatus::Failed, Some(13), None);
                task.finished_at = Some(FINISHED);
                task.duration_ms = Some(1350);
            }
            task.completion_has_env_secrets = Some(false);
            task.completion_has_non_ticket_env_secrets = Some(false);
            write_task_at(&layout, &task).unwrap();
            fs::write(&layout.paths.stdout, b"stdout sample\n").unwrap();
            fs::write(&layout.paths.stderr, b"stderr sample!\n").unwrap();
            fs::write(&layout.paths.pty, b"pty sample\r\n").unwrap();
            layout
        }

        fn status(&self, args: Value, session: &str, observation_only: bool) -> Response {
            let request: RawRequest = serde_json::from_value(json!({
                "id":"status-reply", "command":"bash_status", "session_id":session, "params":args,
            })).unwrap();
            crate::commands::bash_status::handle_with_observation_only(&request, &self.ctx, observation_only)
        }

        fn encoded(&self, response: Response, negotiated: bool) -> String {
            use crate::subc::{manifest::control_flags, route_state::route_key,
                wire::{build_tool_response_frame, ToolResponsePolicy}, ToolCallResult};
            let mut policy = ToolResponsePolicy::for_retention();
            policy.tool_result_body = negotiated;
            let text = aft_tools::subc_format::format_response("bash_status", &response, false);
            let mut frame = build_tool_response_frame(
                subc_protocol::PROTOCOL_VERSION, route_key(41, 1), 7, control_flags(),
                &ToolCallResult { text, response }, policy,
            ).unwrap();
            frame.project_tool_result().unwrap();
            let quote = |value: &str| serde_json::to_string(value).unwrap();
            let root = quote(self.root.to_str().unwrap());
            String::from_utf8(frame.body.clone()).unwrap().replace(&root[1..root.len()-1], "${PROJECT}")
        }
    }

    #[test]
    fn bash_status_reply_golden() {
        let fixture = Fixture::new();
        fixture.seed(BgMode::Pipes, false);
        fixture.ctx.bash_background().replay_session(
            &crate::bash_background::task_storage_dir(&fixture.ctx), SESSION,
        ).unwrap();
        for negotiated in [false, true] {
            for arguments in [json!({"task_id": TASK, "output_offset": 1, "stderr_offset": 2}), json!({"task_id": MISSING})] {
                let response = fixture.status(arguments, SESSION, true);
                println!("STATUS GOLDEN: {}", fixture.encoded(response, negotiated));
            }
        }
    }
}
