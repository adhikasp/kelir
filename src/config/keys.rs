//! Every key `config.toml` accepts, and what happens to one it does not.
//!
//! One unknown key must not stop every session on a machine: a config is copied between machines and
//! releases, and a typo in it would take all of them down at once. So a key nobody reads is dropped
//! before the file is parsed and named in a warning. A key kelir *does* read with a value it cannot
//! use is still an error: guessing there would run a session with a setting the owner did not choose.
use crate::features::gates::{Event, GATE_KEYS};
use crate::provider::settings::PROVIDERS;

/// The keys of each table; `*` stands for a name the owner chose. A table that is missing here is not
/// looked into (`model_windows`, `extra_headers` and `env` hold the owner's own names).
pub const TABLES: &[(&str, &[&str])] = &[
    (
        "",
        &[
            "provider",
            "model",
            "shell",
            "spill_limit",
            "max_steps",
            "cache_ttl",
            "prompt",
            "instructions",
            "window",
            "model_windows",
            "promote_after",
            "warn_prompt_tokens",
            "skills_dirs",
            "memory_dir",
            "gates",
            "trusted_projects",
            "providers",
            "compaction",
            "retry",
            "children",
            "channel",
            "notify",
            "mcp",
        ],
    ),
    (
        "compaction",
        &[
            "auto_at",
            "at_tokens",
            "at_bytes",
            "background_at",
            "prompt",
            "keep",
        ],
    ),
    ("retry", &["base_ms", "cap_ms", "max_wait", "max_attempts"]),
    (
        "children",
        &["max_depth", "max_per_agent", "max_live_descendants"],
    ),
    (
        "channel",
        &[
            "max_active",
            "per_conversation_rpm",
            "global_rpm",
            "fallback",
            "spool_limit",
        ],
    ),
    (
        "notify",
        &[
            "terminal",
            "terminal_kind",
            "rate_limit",
            "title",
            "turn_done",
            "error",
            "paused",
            "bg_settled",
            "child_settled",
        ],
    ),
    ("mcp", &["servers"]),
    (
        "mcp.servers.*",
        &[
            "command",
            "args",
            "env",
            "description",
            "reply_tool",
            "declare_capabilities",
            "channel",
            "timeout",
        ],
    ),
    ("providers", &PROVIDERS),
    (
        "providers.*",
        &[
            "base_url",
            "key_env",
            "key_header",
            "key_prefix",
            "key_cmd",
            "refresh_cmd",
            "extra_headers",
            "reasoning_field",
            "reasoning_effort",
            "send_reasoning",
            "include_stream_usage",
            "session_header",
            "max_concurrent_requests",
        ],
    ),
];

/// Drop every key of `layer` that nothing reads, and say so in `warnings`. `place` names the file.
/// The value is never quoted: a key pasted under the wrong name is still a key.
pub(super) fn drop_unknown(layer: &mut toml::Value, place: &str, warnings: &mut Vec<String>) {
    let Some(root) = layer.as_table_mut() else {
        return;
    };
    let mut dropped = Vec::new();
    for (path, known) in TABLES {
        let steps: Vec<&str> = path.split('.').filter(|step| !step.is_empty()).collect();
        visit(root, &steps, String::new(), &mut |table, at| {
            retain(table, at, |key| known.contains(&key), &mut dropped);
        });
    }
    if let Some(gates) = root.get_mut("gates").and_then(toml::Value::as_table_mut) {
        retain(
            gates,
            "gates",
            |key| Event::parse(key).is_some(),
            &mut dropped,
        );
        for (event, entry) in gates.iter_mut() {
            let items = match entry {
                toml::Value::Array(items) => items.iter_mut().collect(),
                one => vec![one],
            };
            for table in items.into_iter().filter_map(toml::Value::as_table_mut) {
                retain(
                    table,
                    &format!("gates.{event}"),
                    |key| GATE_KEYS.contains(&key),
                    &mut dropped,
                );
            }
        }
    }
    warnings.extend(dropped.into_iter().map(|(at, key)| {
        let table = if at.is_empty() {
            String::new()
        } else {
            format!(" in [{at}]")
        };
        format!("{place}: unknown key `{key}`{table} is ignored")
    }));
}

fn retain(
    table: &mut toml::Table,
    at: &str,
    known: impl Fn(&str) -> bool,
    dropped: &mut Vec<(String, String)>,
) {
    table.retain(|key, _| {
        let keep = known(key);
        if !keep {
            dropped.push((at.to_string(), key.to_string()));
        }
        keep
    });
}

/// Call `act` with every table `steps` leads to and its dotted name.
fn visit(
    table: &mut toml::Table,
    steps: &[&str],
    at: String,
    act: &mut dyn FnMut(&mut toml::Table, &str),
) {
    let Some((step, rest)) = steps.split_first() else {
        act(table, &at);
        return;
    };
    for (key, value) in table.iter_mut() {
        if (*step == "*" || step == key)
            && let Some(inner) = value.as_table_mut()
        {
            let at = if at.is_empty() {
                key.clone()
            } else {
                format!("{at}.{key}")
            };
            visit(inner, rest, at, act);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dropped(text: &str) -> (toml::Value, Vec<String>) {
        let mut value: toml::Value = toml::from_str(text).unwrap();
        let mut warnings = Vec::new();
        drop_unknown(&mut value, "config.toml", &mut warnings);
        (value, warnings)
    }

    #[test]
    fn an_unknown_key_is_dropped_and_named_without_its_value() {
        let (value, warnings) = dropped(
            "model = \"m\"\nmodle = \"secret-a\"\n[providers.local]\nkey = \"secret-b\"\n\
             [providers.other]\nbase_url = \"secret-c\"\n[mcp.servers.a]\ncommand = \"c\"\ncmd = \"secret-d\"\n\
             [notify]\nturn_done = \"x\"\nturn_dne = \"secret-e\"\n",
        );
        assert_eq!(
            warnings,
            [
                "config.toml: unknown key `modle` is ignored",
                "config.toml: unknown key `turn_dne` in [notify] is ignored",
                "config.toml: unknown key `cmd` in [mcp.servers.a] is ignored",
                "config.toml: unknown key `other` in [providers] is ignored",
                "config.toml: unknown key `key` in [providers.local] is ignored",
            ]
        );
        let left = value.to_string();
        assert!(!left.contains("secret-"), "{left}");
        assert!(left.contains("turn_done"), "{left}");
    }

    #[test]
    fn names_the_owner_chose_are_not_keys() {
        let (_, warnings) = dropped(
            "[model_windows]\n\"a/b\" = 5\n[providers.local.extra_headers]\nx-any = \"1\"\n\
             [mcp.servers.mine]\ncommand = \"c\"\nenv = { ANY = \"1\" }\n\
             [gates.before_tool]\ncommand = \"c\"\nenv = { ANY = \"1\" }\n",
        );
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn a_gate_block_from_an_older_release_is_ignored() {
        let (value, warnings) = dropped(
            "[gates.timebox]\nbuiltin = \"timebox\"\n[[gates.turn_end]]\ncommand = \"c\"\nmax_denies = 2\n",
        );
        assert_eq!(
            warnings,
            [
                "config.toml: unknown key `timebox` in [gates] is ignored",
                "config.toml: unknown key `max_denies` in [gates.turn_end] is ignored",
            ]
        );
        assert!(value["gates"]["turn_end"][0].get("command").is_some());
    }

    #[test]
    fn the_notify_hooks_are_the_events_notify_knows() {
        let (_, keys) = TABLES.iter().find(|(name, _)| *name == "notify").unwrap();
        for kind in crate::features::notify::KINDS {
            assert!(keys.contains(&kind), "{kind}");
        }
    }

    /// The tables above and the structs that read them are two lists: a key in only one of them would
    /// be dropped unread, or stop a session.
    #[test]
    fn the_structs_read_exactly_the_keys_listed() {
        for (table, keys) in TABLES {
            if ["notify", "providers", "mcp"].contains(table) {
                continue;
            }
            let at = table.replace('*', "openrouter");
            let head = if at.is_empty() {
                at
            } else {
                format!("[{at}]\n")
            };
            let error =
                toml::from_str::<crate::config::raw::RawConfig>(&format!("{head}bogus = 1\n"))
                    .expect_err("a struct that takes any key")
                    .to_string();
            let listed = error.split("expected").nth(1).unwrap_or_default();
            let mut read: Vec<&str> = listed.split('`').skip(1).step_by(2).collect();
            let mut said = keys.to_vec();
            read.sort_unstable();
            said.sort_unstable();
            assert_eq!(read, said, "[{table}]");
        }
    }
}
