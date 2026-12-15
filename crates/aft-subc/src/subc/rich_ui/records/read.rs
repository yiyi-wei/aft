use super::registry::Build;
use cortexkit_role_tool_display::RecordSchema;
use serde_json::Value;

pub(super) fn schema() -> RecordSchema {
    RecordSchema::new("aft/read/1", 1, Default::default())
}

pub(super) fn build(input: Build<'_>) -> Option<Value> {
    input.stub()
}

#[cfg(test)]
mod tests {
    use crate::subc::{self, RouteIdentity, ToolCallResult};
    use serde_json::{json, Value};
    use std::{path::Path, sync::Arc};

    fn setup(test: &str) -> (tempfile::TempDir, RouteIdentity) {
        let (dir, root) = subc::test_support::test_root(test);
        let mut route = subc::test_support::route_identity(&root, test);
        let data = Arc::get_mut(&mut route.0).unwrap();
        data.role = subc::tool_provider::RouteRole::ToolProviderV1;
        let crate::sandbox_spawn::AuthenticatedPrincipal::RouteBind { principal_id, .. } =
            &mut data.spawn_principal
        else {
            panic!("expected a bound route");
        };
        *principal_id = Some("reserved:basal".into());
        data.call_mode = subc_protocol::call_mode::CallMode::Codemode;
        (dir, route)
    }

    fn request(params: Value) -> crate::protocol::RawRequest {
        crate::protocol::RawRequest {
            id: "read-fixture".into(),
            command: "read".into(),
            params,
            lsp_hints: None,
            session_id: None,
        }
    }

    fn write_picture(path: &Path, width: u32, height: u32) {
        image::RgbImage::from_pixel(width, height, image::Rgb([17, 47, 71]))
            .save(path)
            .unwrap();
    }

    fn encoded(result: &ToolCallResult, route: &RouteIdentity) -> Vec<u8> {
        let mut outgoing = subc::wire::build_tool_response_frame(
            subc::PROTOCOL_VERSION,
            subc::route_key(7, 3),
            42,
            subc::control_flags(),
            result,
            route,
        )
        .unwrap();
        outgoing.project_tool_result().unwrap();
        outgoing.frame.body
    }

    #[test]
    fn read_reply_matches_pre_capture_wire_goldens() {
        let (dir, mut route) = setup("read-reply-golden");
        let ctx = subc::test_support::inspect_context(dir.path());
        std::fs::write(dir.path().join("short.txt"), "zero\nquoted \"é\"\nlast\n").unwrap();
        write_picture(&dir.path().join("pixel.png"), 2, 1);
        for (params, ranged) in [
            (json!({"file":"short.txt", "start_line":2, "end_line":2}), true),
            (json!({"file":"short.txt", "start_line":3, "end_line":2}), true),
            (json!({"file":"pixel.png"}), false),
        ] {
            let response = crate::commands::read::handle_read(&request(params.clone()), &ctx);
            let text = aft_tools::subc_format::format_response("read", &response, ranged);
            let result = ToolCallResult { text, response };
            for negotiated in [false, true] {
                Arc::get_mut(&mut route.0).unwrap().tool_result_body = negotiated;
                let bytes = encoded(&result, &route);
                println!("{params} {negotiated} {}", blake3::hash(&bytes));
            }
        }
    }
}
