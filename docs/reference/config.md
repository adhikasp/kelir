# `config.toml`

**Summary:** every key kelir reads from its config file, grouped by feature, with the
type, default, override, effect and reader.
**Read this when:** setting a session up on a new machine, debugging a session that did
something unexpected, or adding a key (`src/config/mod.rs`: `RawConfig` and the `Raw*` tables).

Two files merge, machine first, project second (the project wins per key):

1. `KELIR_CONFIG` or `--config`, when set: that file instead of the machine layer; the project layer still applies;
2. else `<config>/config.toml` (`%APPDATA%\kelir` on Windows, `$XDG_CONFIG_HOME/kelir`
   or `~/.config/kelir` on Linux, `~/Library/Application Support/kelir` on macOS),
   then the nearest `.kelir/config.toml` walking up from the cwd.

A key nothing reads (a typo, a key of an older version, an unknown `[providers.<name>]`
table, `[notify]` hook or `[gates]` event) is ignored, and the rest of the file counts. kelir
names the key and its file, never the value: on stderr, as an `error` event with
`where: "config"` in the log of a new session, and in `kelir doctor`. A known key with a
value kelir cannot use is still an error, and so is a `provider` it does not know. A
literal API key is never read: keys come from the environment, `key_cmd` or
opencode's store.

The feature tables are `compaction`, `retry`, `children`, `channel`, `notify`
and `mcp`; their keys are nested, never flat aliases.

## Top level: one session

| key | type | default | override | effect | source |
|---|---|---|---|---|---|
| `provider` | string | `openrouter` | `--provider` | which of the three providers this session uses (on a resume, the log's unless the flag names another) | `src/config/load.rs:load` |
| `model` | string | `deepseek/deepseek-v4.1-flash-1017` | `--model` | the model id sent with every request (`provider/model` sets the provider too; a resume keeps the log's unless the flag names another) | `src/config/load.rs:load` |
| `shell` | string or array of strings | a Git for Windows `bash.exe` (installed path or a real Git bash on PATH), else `cmd.exe /C` on Windows; `bash` on PATH, else `$SHELL`, else `sh`, each with `-c`, elsewhere. A bare `shell = "bash"` on Windows resolves to a real Git bash, never the WSL stub. | — | argv prefix for `bash` tool calls and `kelir bg run` | `src/config/resolve.rs:resolve_shell` |
| `spill_limit` | integer (bytes) | `10240` | — | output above this is spilled to a file and the model sees a notice | `src/config/load.rs:load` |
| `max_steps` | integer | unset; `0` also means unlimited | `--max-steps` | cap the steps of one turn; reaching it pauses the turn | `src/config/load.rs:load` |
| `cache_ttl` | string | unset: provider default | — | `cache_control.ttl` (`5m`, `1h`) | `src/config/load.rs:load` |
| `prompt` | path | embedded `src/prompt.md` | — | base prompt; `<cwd>/.kelir/prompt.md` still wins | `src/config/resolve.rs:load_prompt` |
| `window` | integer (tokens) | provider metadata, else `128000` | — | context window when a provider publishes none | `src/config/load.rs:load` |
| `model_windows` | table of integers keyed by model id | empty | — | per-model window overrides | `src/config/load.rs:load` |
| `promote_after` | integer (seconds) | `600`; `0` disables | `KELIR_PROMOTE_AFTER` | promote a still-running bash call to a background job | `src/config/resolve.rs:promote_after` |
| `warn_prompt_tokens` | integer | `150000`; `0` turns it off | — | one `note{kind:"prompt_tokens"}` event and screen line when a prompt grows past it, never sent to the model | `src/config/load.rs:load` |
| `skills_dirs` | array of paths | empty (the default directories are always searched) | — | extra read-only skill directories | `src/config/load.rs:load` |
| `instructions` | array of paths | empty | — | instruction files every session on this machine reads, after `<config>/AGENTS.md` and before the project's; a machine setting, ignored in a project config | `src/config/load.rs` |
| `memory_dir` | path | unset | — | directory of notes rendered into the frozen system; later edits arrive as `source` messages | `src/config/load.rs:load` |
| `gates` | table | unset | — | gates at the six named points; see `docs/reference/gates.md` | `src/config/load.rs` |
| `trusted_projects` | array of paths | empty | `KELIR_TRUST_PROJECT` | machine-only: projects whose own gates may run; a project layer's `gates` is ignored elsewhere | `src/config/load.rs:load` |
| `providers` | table keyed by provider name | built-in provider defaults | — | per-provider settings for `openrouter`, `opencode-go`, `local` and `chatgpt`; see [providers](providers.md) | `src/config/load.rs` |

## `[providers.<name>]`

| key | type | default | override | effect | source |
|---|---|---|---|---|---|
| `base_url` | string | provider's endpoint | `KELIR_BASE_URL` | proxy, gateway or mock server | `src/config/load.rs:load` |
| `key_env` | string | `OPENROUTER_API_KEY` / `KELIR_GO_API_KEY` | — | variable read first for the key | `src/config/load.rs:load` |
| `key_cmd` | array of strings | unset | — | command whose trimmed stdout is the key; only its file name is recorded | `src/config/load.rs:load` |
| `refresh_cmd` | array of strings | unset | — | only opencode's store: run once when the credential is expired or near expiry, then re-read it | `src/config/load.rs:load` |
| `key_header` | string | `Authorization` | — | machine-only header for the resolved key | `src/config/load.rs:load` |
| `key_prefix` | string | `"Bearer "` for Authorization, empty otherwise | — | machine-only prefix; include any separator yourself | `src/config/load.rs:load` |
| `include_stream_usage` | bool | `true` | — | send the optional Chat Completions `stream_options.include_usage` | `src/config/load.rs:load` |
| `extra_headers` | table of strings | empty | — | add or replace headers on Chat Completions and model discovery (case-insensitive) | `src/config/load.rs:load` |
| `reasoning_field` | string | provider default | — | request field for reasoning effort | `src/config/load.rs:load` |
| `reasoning_effort` | `low`, `medium`, `high`, `none` | `medium` | — | `none` sends no field; an explicit value overrides provider model metadata | `src/config/load.rs:load` |
| `send_reasoning` | bool | `true` | — | resend past reasoning as `reasoning_content` | `src/config/load.rs:load` |
| `session_header` | string | `x-opencode-session` for Go | — | header carrying the session id | `src/config/load.rs:load` |
| `max_concurrent_requests` | integer | unset: no limit | — | concurrency cap across local kelir processes | `src/config/load.rs:load` |

## `[compaction]`

| key | type | default | effect | source |
|---|---|---|---|---|
| `auto_at` | float in `(0, 1]` | `0.8` | fraction of the window that triggers compaction | `src/config/load.rs:load` |
| `at_tokens` | integer | `150000`; `0` disables | absolute soft target | `src/config/load.rs:load` |
| `at_bytes` | integer | `25165824` (24 MiB); `0` disables | request-body size that triggers compaction, whatever the token count says | `src/config/load.rs:load` |
| `background_at` | float in `[0, 1)` | `0.9`; `0` disables | fraction of the token trigger at which the summary starts in the background while the turn goes on | `src/config/load.rs:load` |
| `prompt` | path | embedded default in `src/core/compact.rs` | summary prompt; `<config>/compact.md` is read when unset | `src/config/resolve.rs:load_compact_prompt` |
| `keep` | integer | `4` | messages kept verbatim | `src/config/load.rs:load` |

## `[retry]`

| key | type | default | effect | source |
|---|---|---|---|---|
| `base_ms` | integer | `2000` | first backoff | `src/config/resolve.rs:retry_policy` |
| `cap_ms` | integer | `120000` | backoff ceiling; must be at least `base_ms` | `src/config/resolve.rs:retry_policy` |
| `max_wait` | integer (seconds) | `1800`; `0` = unlimited | per-request wait budget | `src/config/resolve.rs:retry_policy` |
| `max_attempts` | integer | unset | optional attempt cap inside the budget | `src/config/resolve.rs:retry_policy` |

## `[children]`

| key | type | default | effect | source |
|---|---|---|---|---|
| `max_depth` | integer | `3` | deepest child (root is 0) | `src/config/load.rs:load` |
| `max_per_agent` | integer | `10` | live children per agent | `src/config/load.rs:load` |
| `max_live_descendants` | integer | `16` | live descendants per root | `src/config/load.rs:load` |

## `[channel]`

| key | type | default | effect | source |
|---|---|---|---|---|
| `max_active` | integer | `4` | conversations answered at once | `src/config/load.rs:load` |
| `per_conversation_rpm` | integer | `20` | messages per conversation per minute | `src/config/load.rs:load` |
| `global_rpm` | integer | `120` | messages across all conversations per minute | `src/config/load.rs:load` |
| `fallback` | string | `Sorry — I couldn't finish that. Please try again.` | reply when a channel turn fails | `src/config/load.rs:load` |
| `spool_limit` | integer (bytes) | `8388608` | compact the spool above this size | `src/config/load.rs:load` |

## `[notify]`

| key | type | default | effect | source |
|---|---|---|---|---|
| `hooks` | table of command strings or lists | empty | `turn_done`, `error`, `paused`, `bg_settled`, `child_settled`: scrubbed shell hooks, 30 s timeout, rate-limited | `src/config/resolve.rs:notify` |
| `terminal` | boolean | `false` | emit an OSC terminal record on a TTY | `src/config/resolve.rs:notify` |
| `terminal_kind` | string | empty | `osc9` or `osc777` | `src/config/resolve.rs:notify` |
| `rate_limit` | integer (seconds) | `0` | minimum interval between terminal records | `src/config/resolve.rs:notify` |
| `title` | string | empty | title used by the terminal record | `src/config/resolve.rs:notify` |

## `[mcp.servers.<name>]`

MCP servers used to live in a second file; they are now part of `config.toml`.
The two layers merge by server name: a project's `[mcp.servers.x]` replaces the
machine's whole, never field by field.

| key | type | default | effect | source |
|---|---|---|---|---|
| `servers` | table | empty | every MCP server, keyed by name | `src/config/load.rs:load` |
| `command` | string | required | program to start | `src/features/mcp/config.rs:from_raw` |
| `args` | array of strings | empty | argv after the command | `src/features/mcp/config.rs:from_raw` |
| `env` | table of strings | empty | server-only environment; never printed | `src/features/mcp/config.rs:from_raw` |
| `description` | string | empty | first line shown by `kelir mcp ls` | `src/features/mcp/config.rs:from_raw` |
| `channel` | boolean | `false` | connect when the session starts | `src/features/mcp/config.rs:from_raw` |
| `timeout` | integer (seconds) | unset (no deadline); `0` is refused | optional cap on one call; a call with no cap is promoted to a bg job by the bash tool | `src/features/mcp/config.rs:from_raw` |
| `reply_tool` | string | channel default | tool a channel server sends answers with | `src/features/mcp/config.rs:from_raw` |
| `declare_capabilities` | array of strings | empty | capabilities announced at `initialize`; permission relays are refused | `src/features/mcp/config.rs:from_raw` |

A name is letters, digits, `-` or `_`, and not `ls`. A malformed value is
reported with its table and field but never its value: an error reaches the
model and the log, and a server's `env` may hold a secret.
