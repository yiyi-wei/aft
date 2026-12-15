use super::registry::Build;
use cortexkit_role_tool_display::RecordSchema;
use serde_json::Value;

pub(super) fn schema() -> RecordSchema {
    RecordSchema::new("aft/outline/1", 1, Default::default())
}

pub(super) fn build(input: Build<'_>) -> Option<Value> {
    input.stub()
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, sync::Arc, time::SystemTime};

    use crate::{
        context::AppContext,
        protocol::RawRequest,
        run_tool_call::ToolCallResult,
        subc::{self, rich_ui::display, test_support, wire, RouteIdentity},
    };
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use subc_protocol::tool_call::ToolCallRequest;

    const URL: &str = "http://127.0.0.1:9/page.md";
    #[cfg(not(windows))]
    const REFUSED: &str = "/aft-outline-do-not-exist.rs";
    #[cfg(windows)]
    const REFUSED: &str = "C:/aft-outline-do-not-exist.rs";

    struct Fixture {
        _dir: tempfile::TempDir,
        route: RouteIdentity,
        ctx: Arc<AppContext>,
    }

    impl Fixture {
        fn new() -> Self {
            let (dir, root) = test_support::test_root("display-outline");
            let mut route = test_support::route_identity(&root, "display-outline");
            let data = Arc::get_mut(&mut route.0).unwrap();
            data.role = subc::tool_provider::RouteRole::ToolProviderV1;
            let crate::sandbox_spawn::AuthenticatedPrincipal::RouteBind { principal_id, .. } =
                &mut data.spawn_principal
            else {
                panic!("expected a bound route");
            };
            *principal_id = Some("reserved:broca".into());
            let ctx = test_support::inspect_context(root.as_path());
            ctx.update_config(|config| {
                config.storage_dir = Some(root.as_path().join("storage"));
                config.url_fetch_allow_private = true;
            });
            fs::create_dir(root.as_path().join("src")).unwrap();
            fs::write(root.as_path().join("src/alpha.rs"), "fn alpha() {}\n").unwrap();
            fs::write(root.as_path().join("src/beta.rs"), "\nfn beta() {}\n").unwrap();
            fs::write(root.as_path().join("src/notes.txt"), "notes\n").unwrap();
            let source = "# Introduction\n\nSome text.\n";
            let cache = ctx.cache_dir();
            let path = crate::url_fetch::cache_content_path_for_url(&cache, URL, ".md");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, source).unwrap();
            fs::write(
                crate::url_fetch::cache_meta_path_for_url(&cache, URL),
                serde_json::to_vec(&json!({
                    "format_version": 1,
                    "url": URL,
                    "content_type": "text/markdown",
                    "extension": ".md",
                    "fetched_at": SystemTime::UNIX_EPOCH.elapsed().unwrap().as_millis() as u64,
                    "download_truncated": false,
                    "downloaded_bytes": source.len(),
                    "total_bytes": source.len(),
                }))
                .unwrap(),
            )
            .unwrap();
            Self {
                _dir: dir,
                route,
                ctx,
            }
        }

        fn root(&self) -> &Path {
            &self.route.project_root
        }

        fn call(
            &self,
            tool: &str,
            key: &str,
            arguments: Value,
            capture: bool,
        ) -> (
            ToolCallResult,
            Vec<(cortexkit_role_tool_display::DisplayKind, Value)>,
        ) {
            let mut call = ToolCallRequest::new(tool, arguments);
            let pin = display::test_record_pin(tool);
            call.call_key = Some(key.into());
            call.schema_pin = Some(pin.clone());
            let ledger_key = subc::tool_provider::LedgerEdge::key(&self.route, key);
            let (result, observed) = display::ActiveCall::observe_publications(key, || {
                if capture {
                    display::with_test_resolver(|| {
                        display::register(&ledger_key, &self.route, &call)
                    });
                }
                let translated = aft_tools::subc_translate::subc_translate(
                    "outline",
                    &call.arguments,
                    self.root(),
                )
                .unwrap();
                let request = RawRequest {
                    id: "outline-golden".into(),
                    command: translated.command,
                    params: Value::Object(translated.args),
                    lsp_hints: None,
                    session_id: None,
                };
                let _guard = display::enter(Some(&ledger_key));
                let response = crate::commands::outline::handle_outline(&request, &self.ctx);
                display::handler_ready(Some(&ledger_key), &response);
                display::reply(
                    &ledger_key,
                    false,
                    !response.success,
                    response.data["code"].as_str(),
                );
                let text = crate::subc_format::format_response("outline", &response, false);
                ToolCallResult { text, response }
            });
            let observed = observed
                .into_iter()
                .map(|item| {
                    assert_eq!(item.call_key, key);
                    assert_eq!(item.schema_pin, pin);
                    (item.kind, item.body)
                })
                .collect();
            (result, observed)
        }
    }

    fn reply_bytes(result: &ToolCallResult, negotiated: bool) -> Vec<u8> {
        let mut frame = wire::build_tool_response_frame(
            subc_protocol::PROTOCOL_VERSION,
            subc::route_key(1, 1),
            1,
            subc::control_flags(),
            result,
            wire::ToolResponsePolicy {
                output_scope: None,
                trust: subc::BindTrust::FirstParty,
                tool_result_body: negotiated,
                model_only: false,
                codemode: false,
            },
        )
        .unwrap();
        frame.project_tool_result().unwrap();
        frame.frame.body.to_vec()
    }

    #[test]
    fn outline_reply_golden() {
        let fixture = Fixture::new();
        for (case, input) in [
            ("file", json!({"target":"src/alpha.rs"})),
            ("folder", json!({"target":"src"})),
            ("array", json!({"target":["src/beta.rs","src/alpha.rs"]})),
            ("files", json!({"target":"src","files":true})),
            ("url", json!({"target":URL})),
            ("error", json!({"target":REFUSED})),
        ] {
            let (result, _) = fixture.call("outline", case, input, false);
            assert_eq!(
                result.response.success,
                case != "error",
                "{:?}",
                result.response
            );
            for negotiated in [false, true] {
                let bytes = reply_bytes(&result, negotiated);
                let root = serde_json::to_string(fixture.root()).unwrap();
                let normalized = String::from_utf8(bytes).unwrap().replace(&root[1..root.len()-1], "<root>");
                println!(
                    "{case} {negotiated} {:x}: {}",
                    Sha256::digest(&normalized),
                    normalized
                );
            }
        }
    }
}
