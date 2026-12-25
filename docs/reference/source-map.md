# Source map

**Summary:** source files and their responsibilities.
**Read this when:** you know the feature and need to find its implementation.

The core owns the loop; features plug into its boundary trait. The source map
check requires exactly one row for every Rust file under src.

## Top level

| file | owns |
|---|---|
| `src/lib.rs` | module declarations |
| `src/main.rs` | CLI entry point and dispatch |
| `src/main_cli.rs` | run arguments and CLI helpers |
| `src/config/mod.rs` | machine and project configuration |
| `src/config/load.rs` | config discovery, file loading and merge |
| `src/config/raw.rs` | raw TOML shapes, defaults and provider constants |
| `src/config/resolve.rs` | typed configuration resolution |
| `src/config/types.rs` | public config types and the accepted-key list |
| `src/paths.rs` | per-OS state and config directories |
| `src/util.rs` | small shared helpers: hashing, truncation, redaction, path strings |
| `src/util/bounds.rs` | verified bounds |
| `src/envs.rs` | environment variables |

## `src/core/` — the loop; knows no feature by name

| file | owns |
|---|---|
| `src/core/mod.rs` | loop boundary order |
| `src/core/models.rs` | resolve model targets for startup and the model verb |
| `src/core/boundary.rs` | feature hook interface |
| `src/core/session.rs` | fold → request → stream → log → tools → boundaries |
| `src/core/session/boot.rs` | startup options and session preparation |
| `src/core/session/lifecycle.rs` | session creation and log reopen |
| `src/core/session/mainloop.rs` | run, idle, and boundary helpers |
| `src/core/session/mainloop/policy.rs` | resume, exit, and retry rules |
| `src/core/session/toolloop.rs` | tool batches and process cancellation |
| `src/core/session/toolloop/policy.rs` | cancellation and one result per call |
| `src/core/session/toolloop/policy_tests.rs` | cancellation and late-result tests |
| `src/core/session/turnloop.rs` | provider attempts and retries |
| `src/core/session/turnloop/policy.rs` | stop, end, follow-up, and pause ordering at turn boundaries |
| `src/core/session/verbloop.rs` | the verb half: accept, parse, log and apply verbs |
| `src/core/session/compactloop.rs` | compaction in the session loop |
| `src/core/session/compactbg.rs` | background compaction: the summary asked for ahead of the threshold |
| `src/core/session/model.rs` | model capabilities and request shaping |
| `src/core/session/report.rs` | turn reporting and final state answers |
| `src/core/session/view.rs` | message folding, attachment import and view checks |
| `src/core/session/types.rs` | Session and its local types |
| `src/core/session/util.rs` | result events, prompts, and tasks |
| `src/core/session/tests.rs` | session loop unit tests |
| `src/core/verbs.rs` | verb parsing and scheduling |
| `src/core/verbs/partition.rs` | stable command queue extraction |
| `src/core/compact.rs` | conversation summarization |
| `src/core/compact/policy.rs` | compaction cuts and human pins |
| `src/core/compact/policy_tests.rs` | compaction policy tests |

## `src/log/` — the event log, the only source of truth

| file | owns |
|---|---|
| `src/log/mod.rs` | event v1, fold, resume, and spill |
| `src/log/event/mod.rs` | the event log and its append contract |
| `src/log/event/log.rs` | the append-only JSONL writer and reader |
| `src/log/event/log/tests.rs` | tests of reading a log in chunks |
| `src/log/event/journal.rs` | when a log's bytes reach the disk: at once or in the background |
| `src/log/event/decode.rs` | one log line straight into its event |
| `src/log/event/slice.rs` | a long string left in the log file, by position |
| `src/log/event/log/framing.rs` | proven JSONL record boundaries and last-record repair policy |
| `src/log/event/log/sequence.rs` | proven journal sequence validation and cursor reservation |
| `src/log/event/types.rs` | event bodies: usage, calls, notes and the event enum |
| `src/log/event/payload.rs` | payload representation, blobs and call helpers |
| `src/log/event/size.rs` | how much context an event is: `tok` and `ctx` |
| `src/log/event/spill.rs` | large-payload spilling to the blob directory |
| `src/log/fold.rs` | build context from the event log |
| `src/log/fold/policy.rs` | summary supersession and image budgets |
| `src/log/fold/policy_tests.rs` | summary and image budget tests |
| `src/log/replay.rs` | recorded steps priced under another context policy |
| `src/log/replay/policy.rs` | the replay policies and their command-line syntax |
| `src/log/replay/tests.rs` | replay model and policy tests |
| `src/log/resume.rs` | continuing a session from its log |
| `src/log/resume/policy.rs` | verified recovery decisions |
| `src/log/spill.rs` | excerpts of oversized output |

## `src/provider/` — requests, streams, keys and governor

| file | owns |
|---|---|
| `src/provider/mod.rs` | API client for Chat Completions and ChatGPT plan Responses |
| `src/provider/body.rs` | a request body streamed from the log |
| `src/provider/body/tests.rs` | tests of the request body |
| `src/provider/chat.rs` | chat messages in the Chat Completions shape |
| `src/provider/responses.rs` | ChatGPT plan Responses request and streaming adapter |
| `src/provider/responses/policy.rs` | proved completion order |
| `src/provider/tests/chatgpt_transport.rs` | authenticated Responses HTTP fixtures |
| `src/provider/siwc.rs` | ChatGPT authentication lifecycle |
| `src/provider/siwc/exchange.rs` | OAuth token exchange and machine-readable refresh errors |
| `src/provider/siwc/store.rs` | private, atomically written account vault and refresh lock |
| `src/provider/siwc/tests.rs` | loopback, token rotation, and OIDC verification fixtures |
| `src/provider/sse.rs` | the incremental SSE parser (bytes to events) |
| `src/provider/sse/fields.rs` | SSE field and payload parsing |
| `src/provider/sse/framing.rs` | SSE frame boundaries and consumption |
| `src/provider/stream.rs` | assembling a stream into one assistant turn |
| `src/provider/stream/policy.rs` | tool fragment routing |
| `src/provider/retry.rs` | what to retry, backoff and the provider's own `Retry-After` |
| `src/provider/retry/timing.rs` | jitter, retry budgets, and duration spans |
| `src/provider/models.rs` | fetch provider model metadata |
| `src/provider/keys.rs` | key sources and their precedence |
| `src/provider/governor.rs` | the client-side per-provider concurrency cap |
| `src/provider/usage.rs` | the token tally and the status it answers |

## `src/sys/` — the one runner and the OS primitives

| file | owns |
|---|---|
| `src/sys/mod.rs` | the process boundary: the only way `src/` starts a process |
| `src/sys/runner.rs` | child process runner |
| `src/sys/scope.rs` | Linux per-command systemd scope with memory limits |
| `src/sys/shell.rs` | shell arguments and script files |
| `src/sys/signals.rs` | Ctrl-C / SIGTERM as the session's own `stop` |
| `src/sys/proc/mod.rs` | tool-child process grouping, so a stop kills the whole tree |
| `src/sys/proc/core.rs` | process groups and tree probes |
| `src/sys/proc/ctty.rs` | tool child terminal isolation |
| `src/sys/proc/mac.rs` | macOS process start time |
| `src/sys/proc/win.rs` | the Windows Job Object shim and handle helpers |
| `src/sys/atomic.rs` | atomic file updates |
| `src/sys/joblock.rs` | single-flight: one lock per named job |
| `src/sys/perm.rs` | owner-only creation of the socket, pipe and token file |
| `src/sys/trust.rs` | socket token and job ownership |

## `src/features/` — one directory per feature

| file | owns |
|---|---|
| `src/features/mod.rs` | feature registry and boundary hooks |
| `src/features/attachments.rs` | pasted images as session files plus a pointer in the prompt |
| `src/features/memory.rs` | a configured notes directory, loaded as sources |
| `src/features/models.rs` | the models/window feature: metadata, window size, model swaps |
| `src/features/notify.rs` | `[notify]` hooks and event notifications |
| `src/features/bg/mod.rs` | background jobs: shim, status files and `bg` verbs |
| `src/features/bg/shim.rs` | the detached bg process itself |
| `src/features/bg/warm.rs` | a call's shim and scope, started before the call is complete |
| `src/features/bg/cli.rs` | the `kelir bg` command line |
| `src/features/bg/launch.rs` | launching a bg job |
| `src/features/bg/status.rs` | reading and writing bg status files |
| `src/features/bg/text.rs` | bg job text and notices |
| `src/features/channel/mod.rs` | channel mode: chat bridges through MCP |
| `src/features/channel/driver.rs` | the channel driver and its durable spool |
| `src/features/channel/message.rs` | channel message shapes |
| `src/features/channel/run.rs` | running a channel round trip |
| `src/features/children/mod.rs` | children: registry, caps and the hand-off to a child process |
| `src/features/children/feature.rs` | the session side of the `child` verbs |
| `src/features/children/ls_index.rs` | `ls-summary.json` row cache |
| `src/features/children/cli.rs` | `kelir run --child`, `kelir brief`, `kelir kill`, `kelir ls` |
| `src/features/children/ops.rs` | root registry operations and child settling |
| `src/features/gates/mod.rs` | gates: the only way a veto or nudge enters the core |
| `src/features/gates/feature.rs` | the gates feature: builds the runner from config and skills |
| `src/features/gates/config.rs` | gate declarations and `[gates]` configuration |
| `src/features/gates/decision.rs` | gate decision parsing |
| `src/features/gates/runner.rs` | running external gates at their boundaries |
| `src/features/gates/limits.rs` | gate timeouts, process caps and the token sweep |
| `src/features/gates/builtin/mod.rs` | built-in gates behind the external gate interface |
| `src/features/gates/builtin/task_budget.rs` | opt-in guidance for a bounded task |
| `src/features/gates/builtin/hint.rs` | `builtin = "hint"`: "might be relevant: name - description" |
| `src/features/gates/builtin/timebox.rs` | `builtin = "timebox"`: a turn with a clock does not end before it runs out, and the steering it sends |
| `src/features/gates/builtin/timebox/judge.rs` | the timebox's one Decisions API call: the questions, reading an answer, and the provider request |
| `src/features/herdr/mod.rs` | herdr agent status: one OSC 7501 record per change |
| `src/features/herdr/ctx.rs` | the one frozen herdr line in the system sources |
| `src/features/mcp/mod.rs` | MCP as a CLI |
| `src/features/mcp/feature.rs` | the MCP feature: broker lifecycle and internal verbs |
| `src/features/mcp/broker.rs` | the session-side MCP broker |
| `src/features/mcp/cli.rs` | the `kelir mcp` client side |
| `src/features/mcp/config.rs` | `[mcp.servers.<name>]` parsing |
| `src/features/mcp/args.rs` | `k=v` arguments and schema checks |
| `src/features/mcp/rpc.rs` | the small stdio JSON-RPC client |
| `src/features/mcp/render.rs` | a `tools/call` result as CLI text and exit code |
| `src/features/names/mod.rs` | named sessions: `names/<name>` to a session id |
| `src/features/names/namedrun.rs` | `run --name --single-flight`: scheduler flags |
| `src/features/sources/mod.rs` | sources: instruction files, skills and memory in the prompt |
| `src/features/sources/feature.rs` | the sources feature and its on-disk watcher |
| `src/features/sources/source/mod.rs` | the source tree: base prompt, instructions, skills |
| `src/features/sources/source/discover.rs` | discovering source files and skills directories |
| `src/features/sources/source/render.rs` | rendering sources into the frozen prompt |
| `src/features/sources/source/types.rs` | source types and their order |
| `src/features/sources/source/watch.rs` | watching source files for changes |

## `src/ipc/` — driving a live session

| file | owns |
|---|---|
| `src/ipc/mod.rs` | the session socket: newline-delimited JSON (a named pipe on Windows) |
| `src/ipc/ctl.rs` | `kelir ctl`: send one verb to a running session |
| `src/ipc/peer.rs` | `kelir peer`: list live sessions and message one with attribution |
| `src/ipc/attach.rs` | replay the event log through the TUI's row model |
| `src/ipc/tail.rs` | bounded tail reader for `kelir attach` |
| `src/ipc/observe.rs` | `kelir observe`: the next request, human- or `--raw`-readable |
| `src/ipc/doctor.rs` | `kelir doctor`: provider, key and path diagnosis |
| `src/ipc/models.rs` | `kelir models`: the providers' model lists with filters |
| `src/ipc/replay.rs` | `kelir replay`: recorded sessions under other context policies |

## `src/tools/` — the native tool calls

| file | owns |
|---|---|
| `src/tools/mod.rs` | the tool list, JSON schemas, dispatch and disable/enable |
| `src/tools/bash.rs` | the `bash` call: shell, output tee, promotion |
| `src/tools/edit.rs` | the `edit` call: exact replacement, line endings, create |

## `src/tui/` — the full-screen face

| file | owns |
|---|---|
| `src/tui/mod.rs` | the TUI module: alternate screen, transcript viewport |
| `src/tui/app/mod.rs` | the app state: every row comes from the events |
| `src/tui/app/entry.rs` | app methods: entry |
| `src/tui/app/events.rs` | app methods: events |
| `src/tui/app/input.rs` | app methods: input |
| `src/tui/app/layout.rs` | app methods: layout |
| `src/tui/view.rs` | status/format helpers, the layout and painting |
| `src/tui/keys.rs` | keyboard translation and the kitty keyboard handshake |
| `src/tui/commands.rs` | `/` commands: one line in, one verb out |
| `src/tui/complete.rs` | the `/` popup: catalogue, score, context |
| `src/tui/editor.rs` | the input editor: a buffer, cursor and history |
| `src/tui/editor_impl.rs` | the editor's line and cursor helpers (split for the 800-line cap) |
| `src/tui/terminal.rs` | terminal setup, teardown and restore |
| `src/tui/chrome.rs` | persistent controls, shortcut sheet and panel chrome |
| `src/tui/panels.rs` | Transcript search, tool output and send-option panels |
| `src/tui/app/panels.rs` | Keyboard interaction scoped to each panel |
| `src/tui/activity.rs` | the state row's activity machine |
| `src/tui/theme.rs` | every style and glyph, with `NO_COLOR` and ASCII fallbacks |
| `src/tui/markdown/mod.rs` | the agent's markdown renderer |
| `src/tui/markdown/render.rs` | markdown blocks to styled rows |
| `src/tui/markdown/stream.rs` | streamed markdown |
| `src/tui/markdown/stream/policy.rs` | proved fence boundary |
| `src/tui/markdown/table.rs` | markdown tables |
| `src/tui/markdown/wrap.rs` | wrapping and display width |
| `src/tui/scrollback.rs` | text into terminal rows |
| `src/tui/tools_view.rs` | one dim line per tool call and its append-only expansion |

## `src/docs/` — the embedded reference

| file | owns |
|---|---|
| `src/docs/mod.rs` | `kelir docs`: topics, `--list`, `--search`, the embedded text |
| `src/docs/tests.rs` | the drift test: code names against `docs/reference/` |

## Around the code

| path | owns |
|---|---|
| `docs/reference/` | the reference itself (these files) |
| `tests/support/` | the mock provider and the binary harness every e2e test uses |
| `tests/it/` | integration/e2e tests, filed by feature |
| `scripts/gate.sh` | the gate: shape, fmt, clippy, nextest, doc tests, optionally Linux |
| `scripts/shape.sh` | the shape rules; `--self-test` seeds a violation for each rule |
| `scripts/source-map-check.sh` | the drift check: one row per `src/` file in this map |
