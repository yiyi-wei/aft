use std::cell::RefCell;

use super::super::{function_scope, heredoc_args::HeredocArgs, redirect_args};
use super::{AccessGrant, AccessOperation, GrantKind, Path, PermissionAsk};
use crate::bash_parse::decode_literal_word;
use tree_sitter::Node;

#[derive(Default)]
struct Capture {
    candidates: Vec<AccessGrant>,
    unknown: bool,
    protected_only: bool,
}

thread_local! {
    static CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) };
}

struct Restore(Option<Capture>);

impl Drop for Restore {
    fn drop(&mut self) {
        CAPTURE.replace(self.0.take());
    }
}

/// Supplement an escape scan only when considering a saved-program launch.
/// Keep the usual scanner's targets (including copied links and write scopes),
/// along with generic read candidates it does not recognize as operands.
pub fn capture_list_argument_targets(
    scan: impl FnOnce() -> Vec<PermissionAsk>,
    project: &Path,
    is_exempt: impl Fn(&Path) -> bool,
) -> (Vec<PermissionAsk>, Vec<AccessGrant>, bool) {
    let _restore = Restore(CAPTURE.replace(Some(Capture::default())));
    let (mut asks, omitted) = super::capture_omitted_targets(scan);
    let capture = CAPTURE.take().expect("the list argument capture is active");
    let mut seen = std::collections::HashSet::new();
    for candidate in capture.candidates {
        super::push_scoped_external_path(
            &mut asks,
            &mut seen,
            project,
            &candidate.path,
            AccessOperation::Read,
            candidate.kind,
            Some(&is_exempt),
        );
    }
    (asks, omitted, capture.unknown)
}

/// Keep literal arguments separate from the scanner's ordinary asks and
/// targets. A person sees the exact command on the Run once card, so unknown
/// arguments do not add new permission checks.
pub fn capture_escape_argument_targets<T>(scan: impl FnOnce() -> T) -> (T, Vec<AccessGrant>) {
    let _restore = Restore(CAPTURE.replace(Some(Capture {
        protected_only: true,
        ..Capture::default()
    })));
    let result = scan();
    let capture = CAPTURE
        .take()
        .expect("the escape argument capture is active");
    (result, capture.candidates)
}

pub(super) fn active() -> bool {
    CAPTURE.with_borrow(Option::is_some)
}

pub(in crate::bash_permissions) fn escape_active() -> bool {
    CAPTURE.with_borrow(|state| state.as_ref().is_some_and(|state| state.protected_only))
}

pub(super) fn collect<'a>(args: impl IntoIterator<Item = &'a str>, cwd: Option<&Path>) {
    CAPTURE.with_borrow_mut(|state| {
        if let Some(state) = state {
            state.collect(args, cwd);
        }
    });
}

pub(in crate::bash_permissions) fn collect_resolved_escape_path(path: std::path::PathBuf) {
    CAPTURE.with_borrow_mut(|state| {
        if let Some(state) = state.as_mut().filter(|state| state.protected_only) {
            state.push(path, false);
        }
    });
}

/// A computed command name or an unsupported option can make the permission
/// scan unreadable without hiding the other argument words. Use only checked
/// word boundaries, and resolve relative paths only where the directory walker
/// knows the working folder.
pub(super) fn recover_unreadable_arguments<'tree>(
    root: Node<'tree>,
    source: &str,
    commands: &[Node<'tree>],
    heredoc_args: &HeredocArgs<'tree>,
    cwd: Option<&Path>,
    cdpath: bool,
) {
    let head = |node: Node<'_>| {
        node.child_by_field_name("name")
            .and_then(|head| decode_literal_word(super::node_text(source, head)))
    };
    if commands.is_empty() {
        return;
    }
    let functions = function_scope::definitions(root, source);
    let is_function = |head: &str| functions.iter().any(|(name, _)| *name == head);
    let mut bases = std::collections::HashMap::new();
    if let Some(cwd) = cwd {
        super::walk_shell_commands_with_effects(
            source,
            cwd,
            &Path::is_dir,
            &|node| {
                head(node).is_none_or(|head| {
                    matches!(head.as_str(), "builtin" | "command" | "trap" | "enable")
                        || (cdpath && matches!(head.as_str(), "cd" | "pushd"))
                        || is_function(&head)
                })
            },
            &mut |node, cwd| {
                if node.kind() != "command" {
                    return;
                }
                bases
                    .entry(node.byte_range())
                    .and_modify(|previous| {
                        if *previous != cwd.map(Path::to_owned) {
                            *previous = None;
                        }
                    })
                    .or_insert_with(|| cwd.map(Path::to_owned));
            },
        );
    }
    for &node in commands {
        if head(node)
            .is_some_and(|head| super::CWD_COMMANDS.contains(&head.as_str()) && !is_function(&head))
        {
            continue;
        }
        if let Some(args) = redirect_args::arguments(node, source) {
            collect(
                args.into_iter()
                    .chain(heredoc_args.get(&node).into_iter().flatten().copied())
                    .map(|arg| super::node_text(source, arg)),
                bases.get(&node.byte_range()).and_then(Option::as_deref),
            );
        }
    }
}

impl Capture {
    fn collect<'a>(&mut self, args: impl IntoIterator<Item = &'a str>, cwd: Option<&Path>) {
        let mut options = true;
        for arg in args {
            let Some(word) = decode_literal_word(arg) else {
                // Require one-time approval when Bash can compute arguments
                // at runtime. Today's glob matches need not be the same.
                self.unknown = true;
                continue;
            };
            if options && word == "--" {
                options = false;
                continue;
            }
            if word.is_empty() || (options && word == "-") {
                continue;
            }
            let is_flag = options && word.starts_with('-');
            // A flag or number does not create an outside-project ask by
            // itself, but it can still be the literal name of a denied file.
            self.path(&word, cwd, is_flag || (options && numeric(&word)));
            if let Some(value) = word.strip_prefix('@') {
                self.path(value, cwd, false);
            }
            if options || !word.starts_with('-') {
                if let Some((_, value)) = word.split_once('=').filter(|(key, _)| option_key(key)) {
                    // This includes assignment-style operands such as `if=FILE`.
                    self.path(value, cwd, false);
                    if let Some(value) = value.strip_prefix('@') {
                        self.path(value, cwd, false);
                    }
                }
                if let Some(short) = word.strip_prefix('-').filter(|s| !s.starts_with('-')) {
                    // A single dash does not tell us where the option name
                    // ends. Check every possible value against protected files,
                    // but do not ask for outside access to speculative suffixes.
                    for (at, _) in short.char_indices().skip(1) {
                        self.path(&short[at..], cwd, true);
                    }
                }
            }
        }
    }

    fn path(&mut self, text: &str, cwd: Option<&Path>, protected_only: bool) {
        if text.is_empty() || remote_url(text) || super::is_device_file(text) {
            return;
        }
        if text.split_once(':').is_some_and(|(scheme, rest)| {
            scheme.eq_ignore_ascii_case("file") && rest.starts_with('/')
        }) {
            self.unknown = true;
            return;
        }
        let path = super::joined_path(text, cwd).and_then(|path| {
            super::resolve_physical_using(&path, |path| {
                // Do not guess the path when no person will approve the
                // command and a filesystem error prevents resolving it.
                super::super::path_resolution::resolve(path, false)
            })
        });
        let Some(path) = path else {
            self.unknown = true;
            return;
        };
        self.push(path, protected_only);
    }

    fn push(&mut self, path: std::path::PathBuf, protected_only: bool) {
        let kind = if path.is_dir() {
            GrantKind::Subtree
        } else {
            GrantKind::File
        };
        if !self.protected_only {
            super::record_omitted_target(&path, AccessOperation::Read, kind);
        }
        if self.protected_only || !protected_only {
            self.candidates.push(AccessGrant {
                path,
                operation: AccessOperation::Read,
                kind,
            });
        }
    }
}

pub(in crate::bash_permissions) fn option_key(key: &str) -> bool {
    let name = key
        .strip_prefix("--")
        .or_else(|| key.strip_prefix('-'))
        .unwrap_or(key);
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn numeric(text: &str) -> bool {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn remote_url(text: &str) -> bool {
    // URL schemes known not to name local files. Other colon-containing
    // strings can be local paths, including ordinary filenames with a colon.
    text.split_once("://").is_some_and(|(scheme, authority)| {
        !authority.is_empty()
            && ["http", "https", "ftp", "ssh", "git", "sftp"]
                .iter()
                .any(|known| scheme.eq_ignore_ascii_case(known))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_arguments_check_copied_link_targets_and_flag_unresolved_reads() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("out")).unwrap();
        std::fs::write(root.join("fixture.txt"), "source fixture").unwrap();
        let relocated_target = root.join("out/fixture.txt");
        std::fs::write(&relocated_target, "destination fixture").unwrap();
        std::os::unix::fs::symlink("fixture.txt", root.join("source")).unwrap();
        let (_, targets, unknown) = capture_list_argument_targets(
            || {
                super::super::scan_with_project_root(
                    "cp -R -P source out/copied; xcodebuild @out/copied",
                    &root,
                    &root,
                )
            },
            &root,
            |_| false,
        );
        // The copy scan reports the relative link's relocated destination.
        // The later argument reaches the copy region, which isn't on disk
        // yet, so it cannot be resolved well enough for a saved-list launch.
        assert!(
            targets.iter().any(|grant| {
                grant.operation == AccessOperation::Write && grant.path == relocated_target
            }),
            "{targets:?}"
        );
        assert!(unknown);
    }
}
