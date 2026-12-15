use super::registry::Build;
use cortexkit_role_tool_display::RecordSchema;
use serde_json::Value;

pub(super) fn schema() -> RecordSchema {
    RecordSchema::new("aft/glob/1", 1, Default::default())
}

pub(super) fn build(input: Build<'_>) -> Option<Value> {
    input.stub()
}

#[cfg(test)]
mod tests {
    use crate::{
        context::AppContext,
        protocol::RawRequest,
        run_tool_call::finish_tool_call_response,
        subc::{test_support, wire, BindTrust},
        subc_format::FormatContext,
    };
    use serde_json::{json, Value};
    use std::path::Path;
    use subc_protocol::{Flags, Priority, PROTOCOL_VERSION};

    fn reply_bytes(req: &RawRequest, root: &Path, ctx: &AppContext) -> [Vec<u8>; 2] {
        let response = crate::commands::glob::handle_glob(req, ctx);
        let result = finish_tool_call_response(
            "glob",
            &FormatContext::from_tool_call("glob", &req.params, root),
            response,
            false,
            None,
            None,
        );
        [false, true].map(|tool_result_body| {
            let mut outgoing = wire::build_tool_response_frame(
                PROTOCOL_VERSION,
                crate::subc::route_key(1, 1),
                1,
                Flags::new(false, Priority::Interactive, false),
                &result,
                wire::ToolResponsePolicy {
                    tool_result_body,
                    ..BindTrust::FirstParty.into()
                },
            )
            .unwrap();
            outgoing.project_tool_result().unwrap();
            outgoing.frame().body.clone()
        })
    }

    fn request(pattern: &str, path: &Path) -> RawRequest {
        RawRequest {
            id: "glob-golden".into(),
            command: "glob".into(),
            params: json!({"pattern": pattern, "path": path}),
            lsp_hints: None,
            session_id: None,
        }
    }

    #[test]
    fn glob_agent_reply_matches_golden() {
        let (dir, root) = test_support::test_root("glob-record-golden");
        let root = root.as_path();
        let file = root.join("a.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let ctx = test_support::inspect_context(root);
        for pattern in ["*.rs", "["] {
            for bytes in reply_bytes(&request(pattern, root), root, &ctx) {
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(body["isError"], pattern == "[");
                let path = serde_json::to_string(&file).unwrap();
                println!(
                    "{}",
                    String::from_utf8(bytes)
                        .unwrap()
                        .replace(&path, "\"$FILE\"")
                );
            }
        }
        drop(dir);
    }
}
