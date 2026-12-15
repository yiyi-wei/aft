use std::collections::HashMap;
use std::path::{Component, Path};

use serde_json::{json, Map, Value};

use super::super::NEAREST_NAME_SOURCE;
use crate::{capture, protocol::Response};

const EMPTY_DETAIL_BYTES: usize = br#"{"files":[]}"#.len();

pub struct SearchFacts {
    pub shown_results: usize,
    pub shown_files: usize,
    pub result_count: usize,
    pub file_count: usize,
    pub complete: bool,
    pub more_available: bool,
    pub engine_capped: bool,
    files: Files,
}

pub(super) fn finished(response: &Response, root: Option<&Path>, slot: &capture::Slot) {
    let root = root.unwrap_or_else(|| Path::new(""));
    if let Some(facts) = SearchFacts::from_response(response, root, slot.detail_limit()) {
        slot.store(capture::Facts::Search(facts));
    }
}

impl SearchFacts {
    pub fn from_response(response: &Response, root: &Path, limit: usize) -> Option<Self> {
        if !response.success {
            return None;
        }
        let data = &response.data;
        let rows = data["results"].as_array()?;
        let result_count = count(&data["result_count"])?;
        let shown_results = count(&data["rendered_results"]).unwrap_or(result_count);

        // The text renderer walks file groups, not a prefix of the ranks.
        // Borrow the finished rows here; only entries that fit the detail
        // budget will be retained in the capture slot.
        let mut group_index = HashMap::new();
        let mut groups: Vec<(&str, Vec<&Value>)> = Vec::new();
        for row in rows {
            let path = row["file"].as_str()?;
            let index = *group_index.entry(path).or_insert_with(|| {
                groups.push((path, Vec::new()));
                groups.len() - 1
            });
            groups[index].1.push(row);
        }

        let file_count = groups.len();
        let mut files = Files::default();
        let mut remaining = shown_results;
        let mut shown_files = 0;
        let mut budget_cut = false;
        for (path, group) in groups {
            if remaining == 0 {
                break;
            }
            let shown_here = remaining.min(group.len());
            remaining -= shown_here;
            shown_files += 1;

            if budget_cut {
                continue;
            }
            let Some(path) = project_path(path, root) else {
                continue;
            };
            // Only the first true text match becomes the file header. Nearest
            // names have line locations but are not matches in the renderer.
            let promoted = group.iter().position(|row| {
                row["location"] == "matching line" && row["source"] != NEAREST_NAME_SOURCE
            });
            let in_render_order = promoted.map(|index| group[index]).into_iter().chain(
                group
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, row)| (Some(i) != promoted).then_some(row)),
            );
            let mut file = json!({"path": path, "results": []});
            let file_bytes = bytes(&file) + usize::from(!files.items.is_empty());
            let file_results = file["results"].as_array_mut().unwrap();
            for (index, row) in in_render_order.enumerate() {
                if index == shown_here {
                    break;
                }
                let result = result_entry(row);
                let growth = bytes(&result) + if index == 0 { file_bytes } else { 1 };
                let omitted = shown_results - files.kept - 1;
                if EMPTY_DETAIL_BYTES + files.bytes + growth + cut_bytes(omitted) > limit {
                    budget_cut = true;
                    break;
                }
                file_results.push(result);
                files.bytes += growth;
                files.kept += 1;
            }
            if !file_results.is_empty() {
                files.items.push(file);
            }
        }

        Some(Self {
            shown_results,
            shown_files,
            result_count,
            file_count,
            complete: data["complete"] == true,
            more_available: data["more_available"] == true,
            engine_capped: data["engine_capped"] == true,
            files,
        })
    }

    /// Input that left the record has priority over the already bounded rows.
    /// Make room by removing whole results from the end of the renderer's walk.
    pub fn detail(self, mut body: Map<String, Value>, limit: usize) -> Option<Value> {
        body.insert("files".into(), json!([]));
        let base = bytes(&body);
        let mut files = self.files;
        loop {
            let omitted = self.shown_results - files.kept;
            if base + files.bytes + cut_bytes(omitted) <= limit {
                body.insert("files".into(), Value::Array(files.items));
                if omitted != 0 {
                    body.insert("truncated".into(), json!(true));
                    body.insert("omittedItems".into(), json!(omitted));
                }
                return Some(Value::Object(body));
            }
            files.pop()?;
        }
    }
}

fn count(value: &Value) -> Option<usize> {
    usize::try_from(value.as_u64()?).ok()
}

#[derive(Default)]
struct Files {
    items: Vec<Value>,
    kept: usize,
    // Encoded file objects and their commas, excluding the outer array brackets.
    bytes: usize,
}

impl Files {
    fn pop(&mut self) -> Option<()> {
        let file = self.items.last_mut()?;
        let results = file["results"].as_array_mut().unwrap();
        self.bytes -= bytes(&results.pop().unwrap());
        if results.is_empty() {
            self.bytes -= bytes(file) + usize::from(self.items.len() > 1);
            self.items.pop();
        } else {
            self.bytes -= 1;
        }
        self.kept -= 1;
        Some(())
    }
}

fn bytes(value: &impl serde::Serialize) -> usize {
    // These objects contain only strings, booleans and integers. Key order
    // does not change the byte count of their canonical JSON encoding.
    serde_json::to_vec(value).expect("search detail JSON").len()
}

fn cut_bytes(omitted: usize) -> usize {
    if omitted == 0 {
        0
    } else {
        br#","omittedItems":,"truncated":true"#.len() + omitted.ilog10() as usize + 1
    }
}

fn project_path(path: &str, root: &Path) -> Option<String> {
    let path = Path::new(path);
    #[cfg(windows)]
    let normalized;
    let path = if path.is_absolute() {
        if let Ok(relative) = path.strip_prefix(root) {
            relative
        } else {
            #[cfg(windows)]
            {
                // Indexed file paths may start with `\\?\` while the configured
                // root does not. Compare spellings without reopening either.
                use crate::windows_path::normalize_windows_path;
                normalized = normalize_windows_path(path);
                normalized.strip_prefix(normalize_windows_path(root)).ok()?
            }
            #[cfg(not(windows))]
            return None;
        }
    } else {
        path
    };
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn result_entry(row: &Value) -> Value {
    let mut result = Map::new();
    for field in ["name", "kind"] {
        if let Some(value) = row[field].as_str() {
            result.insert(field.into(), json!(value));
        }
    }
    let line = row["line"].as_u64();
    for (field, wire) in [("startLine", "start_line"), ("endLine", "end_line")] {
        if let Some(value) = row[wire].as_u64().or(line) {
            result.insert(field.into(), json!(value));
        }
    }
    let location = match row["location"].as_str() {
        Some("matching line") => "matching_line",
        Some("line range") => "line_range",
        _ if line.is_some() => "matching_line",
        _ => "file_summary",
    };
    result.insert("location".into(), json!(location));
    let source = row["source"].as_str();
    let evidence = if row["hybrid_boosted"] == true || source == Some("hybrid") {
        Some("both")
    } else {
        match source {
            Some("semantic") => Some("meaning"),
            Some("lexical" | "exact" | "anchored" | "literal" | "regex") => Some("words"),
            _ => None,
        }
    };
    if let Some(evidence) = evidence {
        result.insert("match".into(), json!(evidence));
    }
    if let Some(snippet) = row["snippet"]
        .as_str()
        .or_else(|| row["line_text"].as_str())
    {
        result.insert("snippet".into(), json!(snippet));
    }
    Value::Object(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::semantic_search::{
        format_result_sections_counted, result_to_json, search_response, HybridResult,
        SearchResponseParts, TextualHits,
    };
    use crate::{protocol::RawRequest, symbols::SymbolKind};

    #[cfg(windows)]
    #[test]
    fn project_path_accepts_verbatim_files_under_a_dos_root_only() {
        let root = Path::new(r"C:\work\project");
        assert_eq!(
            project_path(r"\\?\C:\work\project\src\lib.rs", root).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(project_path(r"\\?\C:\work\other\src\lib.rs", root), None);
        assert_eq!(
            project_path(r"\\?\C:\work\project\..\secret.rs", root),
            None
        );
    }

    fn row(
        root: &Path,
        file: &str,
        name: &str,
        kind: SymbolKind,
        source: &'static str,
    ) -> HybridResult {
        HybridResult {
            file: root.join(file),
            name: name.into(),
            kind,
            start_line: 2,
            end_line: 4,
            exported: false,
            score: 1.0,
            source,
            semantic_score: None,
            lexical_score: None,
            hybrid_boosted: false,
            exact: false,
            textual_evidence: false,
            fusion_score: 1.0,
            snippet: String::new(),
        }
    }

    #[test]
    fn capture_replays_ranked_renderer_walk_even_when_it_cuts_mid_file() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let mut symbol = row(root, "z.rs", "symbol_hit", SymbolKind::Function, "semantic");
        symbol.snippet = "line one\nline two".into();
        let summary = row(root, "a.rs", "about_a", SymbolKind::FileSummary, "semantic");
        let mut line = row(root, "z.rs", "z_match", SymbolKind::FileSummary, "exact");
        line.textual_evidence = true;
        line.hybrid_boosted = true;
        line.snippet = "first rendered line".into();
        let late_name = format!("late_symbol_{}", "x".repeat(200));
        let late = row(root, "z.rs", &late_name, SymbolKind::Function, "anchored");
        let results = vec![symbol, summary, line, late];
        let request: RawRequest = serde_json::from_value(json!({
            "id": "search-walk", "command": "semantic_search", "query": "fixture"
        }))
        .unwrap();

        let render = |text_budget, more_available| {
            let (text, shown) = format_result_sections_counted(
                &results,
                root,
                None,
                text_budget,
                TextualHits::Matches,
            );
            search_response(
                &request,
                SearchResponseParts {
                    query: "fixture",
                    interpreted_as: "hybrid",
                    query_kind: "identifier",
                    semantic_status: "ready",
                    status: "ready",
                    complete: true,
                    text,
                    results: results.iter().map(result_to_json).collect(),
                    more_available,
                    engine_capped: false,
                    fully_degraded: false,
                    warnings: Vec::new(),
                    extras: Map::from_iter([("rendered_results".into(), json!(shown))]),
                },
            )
        };

        let full = render(2048, false);
        assert!(full.data.get("results_list_envelope").is_none());
        let full_facts = SearchFacts::from_response(&full, root, 2048).unwrap();
        assert_eq!((full_facts.shown_results, full_facts.shown_files), (4, 2));
        assert_eq!((full_facts.result_count, full_facts.file_count), (4, 2));
        let full_detail = full_facts.detail(Map::new(), 2048).unwrap();
        let files = full_detail["files"].as_array().unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0]["path"], "z.rs");
        assert_eq!(
            files[0]["results"],
            json!([
            {"name":"z_match","kind":"file_summary","startLine":3,"endLine":5,
                 "location":"matching_line","match":"both","snippet":"first rendered line"},
            {"name":"symbol_hit","kind":"function","startLine":3,"endLine":5,
                 "location":"line_range","match":"meaning","snippet":"line one\nline two"},
            {"name":late_name,"kind":"function","startLine":3,"endLine":5,
                 "location":"line_range","match":"words","snippet":""},
            ])
        );
        assert_eq!(
            files[1],
            json!({"path":"a.rs", "results":[
            {"name":"about_a","kind":"file_summary","location":"file_summary",
                 "match":"meaning","snippet":""},
            ]})
        );

        let cut = render(160, true);
        let text = cut.data["text"].as_str().unwrap();
        assert!(text.contains("first rendered line\n  symbol_hit"), "{text}");
        assert!(text.contains("line one\n      line two"), "{text}");
        assert!(
            !text.contains("a.rs") && !text.contains("late_symbol"),
            "{text}"
        );
        assert_eq!(
            cut.data["results_list_envelope"]["total"],
            json!({"kind":"exact", "value":4})
        );
        let facts = SearchFacts::from_response(&cut, root, 2048).unwrap();
        assert_eq!(cut.data["rendered_results"], facts.shown_results);
        assert_eq!((facts.shown_results, facts.shown_files), (2, 1));
        let cut_detail = facts.detail(Map::new(), 2048).unwrap();
        assert_eq!(
            cut_detail,
            json!({"files":[{"path":"z.rs", "results":[
                files[0]["results"][0], files[0]["results"][1],
            ]}]})
        );
    }
}
