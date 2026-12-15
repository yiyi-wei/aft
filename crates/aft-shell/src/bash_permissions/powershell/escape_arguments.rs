use std::path::Path;

use super::{heads, lex, paths, policy, ScannedCommand};
use crate::bash_permissions::scan::list_arguments::{collect_resolved_escape_path, option_key};

pub(super) fn collect(
    commands: Vec<ScannedCommand>,
    cwd: &Path,
    legacy: bool,
    has_unreadable_effects: bool,
) {
    let cwd = super::super::scan::resolve_on_disk(cwd);
    // The PowerShell scanner flattens nested commands, so their order does not
    // tell us the working directory after a location change.
    let relative_cwd = (!has_unreadable_effects
        && (commands.len() == 1
            || commands.iter().all(|command| {
                let raw = &command.raw_words[0];
                let head = String::from_utf16_lossy(&command.words[0]);
                policy::is_static_word(raw)
                    && !paths::changes_directory(heads::canonical(&head, legacy))
            })))
    .then_some(cwd.as_path());

    for command in commands {
        if command.method {
            continue;
        }
        let head = String::from_utf16_lossy(&command.words[0]);
        let canonical = heads::canonical(&head, legacy);
        let cmdlet = matches!(
            heads::classify(&head, canonical, legacy),
            heads::Head::Cmdlet(_)
        );
        let mut literal_path = false;
        for (raw, word) in command.raw_words.iter().zip(&command.words).skip(1) {
            let Ok(word) = String::from_utf16(word) else {
                continue;
            };
            if raw == "--%" {
                break;
            }
            let add = |raw: &str, word: &str, literal| {
                if let Some(path) = paths::resolve(raw, word, literal, relative_cwd) {
                    collect_resolved_escape_path(path);
                }
            };
            add(raw, &word, literal_path);
            let (value_raw, value, literal) =
                if let Some((raw, word, literal)) = option_value(raw, &word, cmdlet) {
                    add(raw, word, literal);
                    (raw, word, literal)
                } else {
                    (raw.as_str(), word.as_str(), literal_path)
                };
            // A cmdlet receives unquoted comma-separated elements as separate
            // arguments. Keep the literal elements even if one is expanded.
            if cmdlet
                && value_raw == value
                && value.contains(',')
                && !value.contains(['\'', '"', '`', '(', ')', '{', '}'])
            {
                for part in value.split(',') {
                    add(part, part, literal);
                }
            }
            literal_path = cmdlet && raw.eq_ignore_ascii_case("-LiteralPath");
        }
    }
}

fn option_value<'a>(raw: &'a str, word: &'a str, cmdlet: bool) -> Option<(&'a str, &'a str, bool)> {
    if cmdlet {
        let colon = raw.find(':')?;
        lex::parameter_colon(&raw[..=colon]).then_some(())?;
        Some((
            &raw[colon + 1..],
            word.split_once(':')?.1,
            raw[..colon].eq_ignore_ascii_case("-LiteralPath"),
        ))
    } else {
        let (key, value_raw) = raw.split_once('=')?;
        option_key(key).then_some((value_raw, word.split_once('=')?.1, false))
    }
}
