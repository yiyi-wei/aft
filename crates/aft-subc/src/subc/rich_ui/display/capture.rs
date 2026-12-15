use std::{cell::Cell, path::Path, thread::LocalKey};

use super::records::registry::{self, Build, Entry};
use cortexkit_role_tool_display::RecordSchema;
use serde_json::Value;

thread_local! {
    static TEST_RESOLVER: Cell<bool> = const { Cell::new(false) };
    static DETAIL_BYTE_LIMIT: Cell<Option<u64>> = const { Cell::new(None) };
}

pub(in crate::subc) use registry::pin as test_record_pin;

pub(in crate::subc) fn with_test_resolver<T>(f: impl FnOnce() -> T) -> T {
    scope(&TEST_RESOLVER, true, f)
}

pub(in crate::subc) fn with_detail_byte_limit_for_test<T>(limit: u64, f: impl FnOnce() -> T) -> T {
    scope(&DETAIL_BYTE_LIMIT, Some(limit), f)
}

fn scope<V: Copy + 'static, T>(
    key: &'static LocalKey<Cell<V>>,
    value: V,
    f: impl FnOnce() -> T,
) -> T {
    struct Reset<V: Copy + 'static>(&'static LocalKey<Cell<V>>, V);
    impl<V: Copy> Drop for Reset<V> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }
    let _reset = Reset(key, key.replace(value));
    f()
}

pub(super) fn detail_byte_limit_override() -> Option<u64> {
    DETAIL_BYTE_LIMIT.get()
}

pub(in crate::subc) struct ObservedPublication {
    pub kind: super::DisplayKind,
    pub call_key: String,
    pub schema_pin: String,
    pub body: Value,
}

impl super::ActiveCall {
    /// Observe synchronous publications for a call without configuring a writer.
    pub(in crate::subc) fn observe_publications<T>(
        call_key: &str,
        run: impl FnOnce() -> T,
    ) -> (T, Vec<ObservedPublication>) {
        struct Reset(Option<Vec<super::Publication>>);
        impl Drop for Reset {
            fn drop(&mut self) {
                super::TEST_SINK.replace(self.0.take());
            }
        }
        let _reset = Reset(super::TEST_SINK.replace(Some(Vec::new())));
        let result = run();
        let publications = super::TEST_SINK.take().unwrap();
        let publications = publications
            .into_iter()
            .filter(|item| item.identity.call_key == call_key)
            .map(|item| ObservedPublication {
                kind: item.kind,
                call_key: item.identity.call_key,
                schema_pin: item.identity.schema_pin,
                body: item.body,
            })
            .collect();
        (result, publications)
    }
}

pub(super) fn resolve_on_registration(tool: &str) -> Option<Entry> {
    TEST_RESOLVER
        .get()
        .then(|| registry::lookup(tool))
        .flatten()
}

pub(super) struct TestRecord {
    entry: Entry,
    arguments: Value,
    pub(super) facts: aft_tools::capture::Slot,
}

impl TestRecord {
    pub(super) fn new(entry: Entry, arguments: &Value) -> Self {
        Self {
            entry,
            arguments: arguments.clone(),
            facts: aft_tools::capture::Slot::new(super::detail_byte_limit() as usize),
        }
    }

    pub(super) fn schema(&self) -> RecordSchema {
        (self.entry.schema)()
    }

    pub(super) fn build(
        &self,
        body: &mut Value,
        root: &Path,
        error: bool,
        consent_denied: bool,
    ) -> Option<Value> {
        (self.entry.build)(Build {
            body,
            arguments: &self.arguments,
            root,
            facts: self.facts.take(),
            detail_limit: self.facts.detail_limit(),
            error,
            consent_denied,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::{db::call_ledger::Key, protocol::RawRequest, subc::RouteIdentity};
    use aft_tools::capture::current;
    use subc_protocol::tool_call::ToolCallRequest;

    fn setup(test: &str) -> (tempfile::TempDir, RouteIdentity) {
        let (dir, root) = crate::subc::test_support::test_root(test);
        let mut route = crate::subc::test_support::route_identity(&root, test);
        let data = Arc::get_mut(&mut route.0).unwrap();
        data.role = crate::subc::tool_provider::RouteRole::ToolProviderV1;
        let crate::sandbox_spawn::AuthenticatedPrincipal::RouteBind { principal_id, .. } =
            &mut data.spawn_principal
        else {
            panic!("expected a bound route")
        };
        *principal_id = Some("reserved:broca".into());
        (dir, route)
    }

    fn call(route: &RouteIdentity, tool: &str, name: &str, pin: String) -> (Key, ToolCallRequest) {
        let mut call = ToolCallRequest::new(tool, json!({"path":"input.txt"}));
        call.call_key = Some(name.into());
        call.schema_pin = Some(pin);
        (
            crate::subc::tool_provider::LedgerEdge::key(route, name),
            call,
        )
    }

    fn sink() {
        TEST_SINK.with(|sink| sink.replace(Some(Vec::new())));
    }

    fn writes() -> Vec<Publication> {
        TEST_SINK.with(|sink| std::mem::take(sink.borrow_mut().as_mut().unwrap()))
    }

    fn shipped_bash(route: &RouteIdentity, name: &str) {
        let pin = crate::subc::tool_views::SHIPPED
            .keys()
            .find(|pin| crate::subc::tool_views::has_bash_tail(pin))
            .unwrap()
            .clone();
        let (key, call) = call(route, "bash", name, pin);
        let before = counters::value_for_test(Registered);
        register(&key, route, &call);
        assert!(counters::value_for_test(Registered) > before);
        reply(&key, false, true, Some("failed"));
        let observed = writes();
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].kind, DisplayKind::Record);
        assert_eq!(observed[0].identity.call_key, name);
        assert_eq!(observed[0].body["phase"], "foreground_finished");
    }

    fn assert_stub_batch(call: &ToolCallRequest) -> Value {
        let observed = writes();
        assert_eq!(observed.len(), 2);
        for item in &observed {
            assert_eq!(item.identity.call_key, *call.call_key.as_ref().unwrap());
            assert_eq!(item.identity.schema_pin, *call.schema_pin.as_ref().unwrap());
            assert_eq!(item.batch_start, 0);
        }
        assert_eq!(observed[0].kind, DisplayKind::Record);
        assert_eq!(observed[0].body["outcome"], "success");
        assert_eq!(observed[1].kind, DisplayKind::Detail);
        observed[1].body.clone()
    }

    #[test]
    fn resolver_admission_is_separate_from_sink_and_handler_reply() {
        let (dir, route) = setup("display-resolver-admission");
        let (key, call) = call(&route, "read", "read-resolver", test_record_pin("read"));
        let file = dir.path().join("input.txt");
        std::fs::write(&file, "public read result\n").unwrap();
        let context = crate::subc::test_support::inspect_context(dir.path());
        let request = RawRequest {
            id: "read-resolver".into(),
            command: "read".into(),
            params: json!({"file":file}),
            lsp_hints: None,
            session_id: None,
        };
        let invoke = || {
            let _guard = enter(Some(&key));
            let response = crate::commands::read::handle_read(&request, &context);
            // Stand in for a producer until the read builder consumes its facts.
            let collected = current().map(|slot| slot.detail_limit());
            handler_ready(Some(&key), &response);
            assert!(response.success, "{:?}", response.data);
            (serde_json::to_value(response).unwrap(), collected)
        };

        sink();
        shipped_bash(&route, "read-resolver-bash-control");
        let (unknown, unknown_call) = self::call(
            &route,
            "bash",
            "read-resolver-unknown",
            "unknown-pin".into(),
        );
        let before = counters::value_for_test(RegisterUnknownView);
        register(&unknown, &route, &unknown_call);
        assert!(counters::value_for_test(RegisterUnknownView) > before);
        reply(&unknown, false, true, None);
        assert!(writes().is_empty());

        let before = counters::value_for_test(RegisterUnsupportedTool);
        register(&key, &route, &call);
        assert!(counters::value_for_test(RegisterUnsupportedTool) > before);
        let (uncaptured, collected) = invoke();
        assert_eq!(collected, None);
        reply(&key, false, false, None);
        assert!(writes().is_empty());

        with_detail_byte_limit_for_test(256, || {
            let before = counters::value_for_test(Registered);
            with_test_resolver(|| register(&key, &route, &call));
            assert!(counters::value_for_test(Registered) > before);
            let (captured, collected) = invoke();
            assert_eq!(collected, Some(256));
            assert_eq!(uncaptured, captured);
            reply(&key, false, false, None);
            let detail = assert_stub_batch(&call);
            assert_eq!(detail_byte_limit(), 256);
            assert_eq!(
                records::cut_detail(detail.clone(), detail_byte_limit() as usize),
                Some(detail)
            );
        });
        assert!(current().is_none());
    }

    #[test]
    fn publishing_threads_use_admitted_resolver_and_observe_switch_off() {
        let (_dir, route) = setup("display-resolver-threading");
        let (on_key, on) = call(
            &route,
            "search",
            "search-resolver-on",
            test_record_pin("search"),
        );
        let (off_key, off) = call(
            &route,
            "search",
            "search-resolver-off",
            test_record_pin("search"),
        );
        sink();
        with_test_resolver(|| register(&on_key, &route, &on));
        assert!(writes().is_empty());
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            threads.spawn(|| {
                start.wait();
                sink();
                shipped_bash(&route, "search-publisher-on-control");
                {
                    let _guard = enter(Some(&on_key));
                    assert!(current().is_some());
                }
                reply(&on_key, false, false, None);
                assert_stub_batch(&on);
            });
            threads.spawn(|| {
                start.wait();
                sink();
                shipped_bash(&route, "search-publisher-off-control");
                let before = counters::value_for_test(RegisterUnsupportedTool);
                register(&off_key, &route, &off);
                assert!(counters::value_for_test(RegisterUnsupportedTool) > before);
                {
                    let _guard = enter(Some(&off_key));
                    assert!(current().is_none());
                }
                reply(&off_key, false, false, None);
                assert!(writes().is_empty());
            });
        });
    }

    #[test]
    fn aliases_are_admitted_with_separate_pins_and_the_same_schema() {
        let (_dir, route) = setup("display-resolver-aliases");
        sink();
        for [qualified, alias] in [
            ["aft_search", "search"],
            ["aft_outline", "outline"],
            ["aft_zoom", "zoom"],
        ] {
            assert_eq!(
                (super::registry::lookup(qualified).unwrap().schema)(),
                (super::registry::lookup(alias).unwrap().schema)()
            );
            for name in [qualified, alias] {
                let (key, call) = call(&route, name, name, test_record_pin(name));
                with_test_resolver(|| register(&key, &route, &call));
                {
                    let _guard = enter(Some(&key));
                    assert!(current().is_some());
                }
                reply(&key, false, false, None);
                assert_stub_batch(&call);
            }
        }
    }
}
