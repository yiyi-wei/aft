use super::registry::Build;
use cortexkit_role_tool_display::RecordSchema;
use serde_json::Value;

pub(super) fn schema() -> RecordSchema {
    RecordSchema::new("aft/grep/1", 1, Default::default())
}

pub(super) fn build(input: Build<'_>) -> Option<Value> {
    input.stub()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subc::*;
    use serde_json::json;

    async fn exchange(
        root: &ProjectRootId,
        route: RouteIdentity,
        call: &subc_protocol::tool_call::ToolCallRequest,
    ) -> WriterFrame {
        let ctx = test_support::inspect_context(root.as_path());
        let executor = Arc::new(Executor::new());
        assert!(executor.register_actor(root.clone(), ctx));
        let routes = HashMap::from([(route_key(41, 1), route)]);
        let frame = Frame::build(
            FrameType::Request,
            control_flags(),
            41,
            1,
            7,
            serde_json::to_vec(call).unwrap(),
        )
        .unwrap();
        tool_provider::route_tests::exchange_decoded_with_actor(
            DecodedFrame {
                parsed_body: Default::default(),
                confinement: None,
                launch_restore: None,
                codemode_policies: None,
                frame,
                phase_trace: PhaseTrace::new(Instant::now()),
            },
            &routes,
            &executor,
            &Arc::new(DispatchPathMetrics::new()),
            |req, ctx| {
                let mut reply = crate::commands::grep::handle_grep(&req, ctx);
                if reply.success {
                    reply.data["search_ms"] = json!(1.25);
                }
                reply
            },
        )
        .await
    }

    #[tokio::test]
    async fn grep_wire_golden() {
        let (_dir, root) = test_support::test_root("grep-record-golden");
        std::fs::write(root.as_path().join("witness.txt"), "é needle needle\n").unwrap();
        for negotiated in [false, true] {
            let mut route = test_support::route_identity(&root, "grep-record-golden");
            Arc::get_mut(&mut route.0).unwrap().tool_result_body = negotiated;
            for pattern in ["needle", " ["] {
                let call = subc_protocol::tool_call::ToolCallRequest::new(
                    "grep",
                    json!({"pattern": pattern, "path": "witness.txt"}),
                );
                let reply = exchange(&root, route.clone(), &call).await;
                let bytes = String::from_utf8(reply.body.to_vec()).unwrap();
                let root_json = json!(root.as_path()).to_string();
                println!(
                    "{negotiated} {pattern:?} {}",
                    bytes.replace(root_json.trim_matches('"'), "<root>")
                );
                assert_eq!(reply.header.ty, FrameType::Response);
            }
        }
    }
}
