use super::registry::Build;
use cortexkit_role_tool_display::RecordSchema;
use serde_json::Value;

pub(super) fn schema() -> RecordSchema {
    RecordSchema::new("aft/bash-watch/1", 1, Default::default())
}

pub(super) fn build(input: Build<'_>) -> Option<Value> {
    input.stub()
}

#[cfg(all(test, unix))]
mod tests {
    use crate::bash_background::persistence::{create_task_layout, write_task_at, PersistedTask};
    use crate::blocking_wait::ReplyBudget;
    use crate::commands::bash_watch::handle_deferred_yieldable;
    use crate::config::Config;
    use crate::context::AppContext;
    use crate::protocol::{BgTaskStatus, RawRequest, Response};
    use crate::pending_response::DeferredResponseWake;
    use crate::sandbox_spawn::with_authenticated_principal;
    use crate::subc::{self, RouteIdentity};
    use aft_engine::test_bridge::bash_remote::ReplyBudgetTestExt as _;
    use serde_json::json;
    use std::{
        sync::{atomic::AtomicU64, Arc},
        time::{Duration, Instant},
    };

    const TASK: &str = "bash-0123456789abcdef";
    const COMMAND: &str = "exit 7";
    const MATCH: &str = "SWORD-LILAC-914";
    const OUTPUT: &str = "not part of the match: SWORD-LILAC-914, also not matched\n";
    static MATCH_ELAPSED_MS: AtomicU64 = AtomicU64::new(13);

    fn fixture() -> (tempfile::TempDir, RouteIdentity, Arc<AppContext>) {
        let (dir, root) = subc::test_support::test_root("display-bash-watch");
        let mut route = subc::test_support::route_identity(&root, "watch-record");
        let data = Arc::get_mut(&mut route.0).unwrap();
        data.role = subc::tool_provider::RouteRole::ToolProviderV1;
        let crate::sandbox_spawn::AuthenticatedPrincipal::RouteBind { principal_id, .. } =
            &mut data.spawn_principal
        else {
            panic!("expected a bound route");
        };
        *principal_id = Some("reserved:broca".into());
        let ctx = Arc::new(crate::test_context(
            Box::new(crate::parser::TreeSitterProvider::new()),
            Config {
                project_root: Some(root.as_path().into()),
                storage_dir: Some(root.as_path().join("storage")),
                ..Config::default()
            },
        ));
        (dir, route, ctx)
    }

    fn terminal_task(route: &RouteIdentity, ctx: &AppContext) {
        with_authenticated_principal(route.spawn_principal.clone(), || {
            let project = route.root.as_path().to_path_buf();
            let storage = crate::bash_background::task_storage_dir(ctx);
            let resolved = create_task_layout(&storage, &route.session, TASK).unwrap();
            let mut metadata = PersistedTask::starting(
                TASK.into(),
                route.session.clone(),
                COMMAND.into(),
                project.clone(),
                Some(project),
                None,
                false,
                false,
            );
            metadata.mark_terminal(BgTaskStatus::Failed, Some(7), None);
            metadata.started_at = 1_000;
            metadata.finished_at = Some(3_000);
            metadata.duration_ms = Some(2_000);
            metadata.completion_has_secret_placeholders = Some(false);
            metadata.completion_has_env_secrets = Some(false);
            metadata.completion_has_non_ticket_env_secrets = Some(false);
            write_task_at(&resolved, &metadata).unwrap();
            std::fs::write(&resolved.paths.stdout, OUTPUT).unwrap();
            std::fs::write(&resolved.paths.stderr, "").unwrap();
            std::fs::write(&resolved.paths.exit, "7\n").unwrap();
        });
    }

    async fn watch(
        route: &RouteIdentity,
        ctx: &Arc<AppContext>,
        session: &str,
        observation_only: bool,
    ) -> Response {
        let wake = DeferredResponseWake::default();
        let request = RawRequest {
            id: "watch-record".into(),
            command: "bash_watch".into(),
            params: json!({"task_id":TASK,"pattern":MATCH,"timeout_ms":1_000}),
            lsp_hints: None,
            session_id: Some(session.into()),
        };
        let outcome = {
            let _wake = wake.install();
            with_authenticated_principal(route.spawn_principal.clone(), || {
                let budget = ReplyBudget::from(Instant::now()).with_manual_clock(&MATCH_ELAPSED_MS);
                handle_deferred_yieldable(
                    &request,
                    Arc::clone(ctx),
                    budget,
                    observation_only,
                    None,
                    None,
                )
            })
        };
        match outcome {
            crate::response_finalize::DispatchOutcome::Immediate(response) => response,
            crate::response_finalize::DispatchOutcome::Deferred(mut pending) => {
                tokio::time::timeout(Duration::from_secs(10), wake.notified())
                    .await
                    .unwrap();
                (pending.poll)(ctx).expect("reply queued before wake")
            }
        }
    }

    fn wire_bodies(route: &RouteIdentity, response: Response) -> [String; 2] {
        let result = crate::run_tool_call::finish_tool_call_response(
            "bash_watch",
            &Default::default(),
            response,
            false,
            None,
            None,
        );
        [false, true].map(|tool_result_body| {
            let mut policy = subc::wire::ToolResponsePolicy::for_retention();
            policy.tool_result_body = tool_result_body;
            let mut outgoing = subc::wire::build_tool_response_frame(
                subc_protocol::PROTOCOL_VERSION,
                subc::route_key(7, 3),
                42,
                subc::control_flags(),
                &result,
                policy,
            )
            .unwrap();
            outgoing.project_tool_result().unwrap();
            String::from_utf8(outgoing.frame.body)
                .unwrap()
                .replace(route.root.as_path().to_str().unwrap(), "<fixture-root>")
        })
    }

    #[tokio::test]
    async fn bash_watch_reply_golden() {
        let (_dir, route, ctx) = fixture();
        terminal_task(&route, &ctx);
        let response = watch(&route, &ctx, &route.session, false).await;
        assert!(response.success, "{response:?}");
        for body in wire_bodies(&route, response) {
            println!("MATCH GOLDEN: {body}");
        }
        let response = watch(&route, &ctx, "other-session", true).await;
        assert!(!response.success, "{response:?}");
        for body in wire_bodies(&route, response) {
            println!("ERROR GOLDEN: {body}");
        }
    }
}
