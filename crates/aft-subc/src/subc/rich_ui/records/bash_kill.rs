use super::registry::Build;
use cortexkit_role_tool_display::RecordSchema;
use serde_json::Value;

pub(super) fn schema() -> RecordSchema {
    RecordSchema::new("aft/bash-kill/1", 1, Default::default())
}

pub(super) fn build(input: Build<'_>) -> Option<Value> {
    input.stub()
}

#[cfg(all(test, unix))]
mod tests {
    use crate::bash_background::persistence::{task_paths, write_task, PersistedTask};
    use crate::context::AppContext;
    use crate::protocol::{BgTaskStatus, RawRequest, Response};
    use crate::run_tool_call::{run_tool_call, ToolCallContext, ToolCallOutcome, ToolCallResult};
    use crate::subc::{wire, BindTrust};
    use serde_json::json;
    use std::{path::Path, sync::Arc};
    use subc_protocol::{Flags, Priority, PROTOCOL_VERSION};

    const TASK: &str = "bash-5294f850dad78cb2";
    const MISSING: &str = "bash-5294f850dad78cb3";
    const SESSION: &str = "display-kill-session";

    fn context(root: &Path) -> AppContext {
        crate::test_context(
            Box::new(crate::parser::TreeSitterProvider::new()),
            crate::config::Config {
                project_root: Some(root.to_owned()),
                storage_dir: Some(root.join("storage")),
                ..Default::default()
            },
        )
    }

    fn seed_finished(ctx: &AppContext, root: &Path, status: BgTaskStatus) -> u64 {
        let storage = crate::bash_background::task_storage_dir(ctx);
        let paths = task_paths(&storage, SESSION, TASK).unwrap();
        let mut metadata = PersistedTask::starting(
            TASK.into(),
            SESSION.into(),
            "printf 'kill fixture output\\n'; exit 7".into(),
            root.to_owned(),
            Some(root.to_owned()),
            None,
            false,
            false,
        );
        metadata.mark_terminal(status, Some(7), None);
        metadata.duration_ms = Some(25);
        metadata.started_at = metadata.finished_at.unwrap() - 25;
        metadata.completion_has_env_secrets = Some(false);
        write_task(&paths.json, &metadata).unwrap();
        std::fs::write(&paths.stdout, "kill fixture output\n").unwrap();
        std::fs::write(&paths.stderr, "").unwrap();
        metadata.started_at
    }

    fn invoke(
        ctx: &AppContext,
        root: &Path,
        task: &str,
        dispatch: &dyn Fn(RawRequest, &AppContext) -> Response,
    ) -> ToolCallResult {
        let args = json!({"taskId":task});
        let format = crate::subc_format::FormatContext::from_tool_call("bash_kill", &args, root);
        let call = ToolCallContext {
            project_root: root.to_owned(),
            session_id: Some(SESSION.into()),
            request_id: "kill-golden".into(),
            diagnostics_on_edit: false,
            preview: false,
            edit_slot_survives: None,
            report_registration_downgrade: false,
            standard_edit_grammar: true,
            head_catalog_key: None,
            disabled_tools: Some(Arc::new(Vec::new())),
            worker_session: false,
            host_tool_names: None,
        };
        let finalizer = |response: &mut Response, text: &mut String| {
            crate::response_finalize::finalize_tool_response(
                response,
                text,
                ctx,
                SESSION,
                "bash_kill",
                false,
            );
        };
        let ToolCallOutcome::Unary(result) = run_tool_call(
            "bash_kill",
            args,
            &format,
            &call,
            ctx,
            dispatch,
            Some(&finalizer),
            None,
        );
        result
    }

    fn wire_body(result: &ToolCallResult, tool_result_body: bool) -> String {
        let mut frame = wire::build_tool_response_frame(
            PROTOCOL_VERSION,
            crate::subc::route_key(1, 1),
            1,
            Flags::new(false, Priority::Interactive, false),
            result,
            wire::ToolResponsePolicy {
                tool_result_body,
                ..BindTrust::FirstParty.into()
            },
        )
        .unwrap();
        frame.project_tool_result().unwrap();
        String::from_utf8(frame.frame.body).unwrap()
    }

    #[test]
    fn bash_kill_record_reply_golden() {
        let root = tempfile::tempdir().unwrap();
        let ctx = context(root.path());
        let started_at = seed_finished(&ctx, root.path(), BgTaskStatus::Failed);
        let dispatch =
            |req: RawRequest, ctx: &AppContext| crate::commands::bash_kill::handle(&req, ctx);
        for task in [MISSING, TASK] {
            let result = invoke(&ctx, root.path(), task, &dispatch);
            assert_eq!(
                result.response.success,
                task == TASK,
                "{:?}",
                result.response.data
            );
            for native in [false, true] {
                println!(
                    "{task} {native}: {}",
                    wire_body(&result, native)
                        .replace(root.path().to_str().unwrap(), "@ROOT@")
                        .replace(&started_at.to_string(), "@START@")
                );
            }
        }
        ctx.bash_background().shutdown();
    }
}
