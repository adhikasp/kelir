# Source map

**Summary:** source files and their responsibilities.
**Read this when:** you know the feature and need to find its implementation.

A file may use its own layer and the layers below it, never one above:
`scripts/shape.sh` fails the build on an upward import. Exactly one row for
every Rust file under src.

## Entry points

| file | owns |
|---|---|
| `src/docs/mod.rs` | `kelir docs`: topics, `--list`, `--search`, the embedded text |
| `src/docs/tests.rs` | the drift test: code names against `docs/reference/` |
| `src/lib.rs` | module declarations |
| `src/main.rs` | CLI entry point and dispatch |

## 8. Command line

One file per subcommand. Uses everything below it.

| file | owns |
|---|---|
| `src/cli/args.rs` | run arguments and CLI helpers |
| `src/cli/attach.rs` | replay the event log through the TUI's row model |
| `src/cli/bg.rs` | the `kelir bg` command line |
| `src/cli/channel.rs` | running a channel round trip |
| `src/cli/children.rs` | `kelir run --child`, `kelir kill`, `kelir ls` |
| `src/cli/ctl.rs` | `kelir ctl`: send one verb to a running session |
| `src/cli/doctor.rs` | `kelir doctor`: provider, key and path diagnosis |
| `src/cli/ls_index.rs` | `ls-summary.json` row cache |
| `src/cli/mcp.rs` | the `kelir mcp` client side |
| `src/cli/mod.rs` | the subcommands |
| `src/cli/models.rs` | `kelir models`: the providers' model lists with filters |
| `src/cli/named_run.rs` | `run --name --single-flight`: scheduler flags |
| `src/cli/run.rs` | `kelir run`: options, front end choice, exit code |
| `src/cli/sessions.rs` | `kelir ls`, `kelir kill` and session lookup |
| `src/cli/tui.rs` | `kelir tui`: starts a session with the terminal UI in front |

## 7. Terminal UI

A client of the session: it receives events and sends verbs.

| file | owns |
|---|---|
| `src/tui/activity.rs` | the state row's activity machine |
| `src/tui/app/entry.rs` | app methods: entry |
| `src/tui/app/events.rs` | app methods: events |
| `src/tui/app/input.rs` | app methods: input |
| `src/tui/app/layout.rs` | app methods: layout |
| `src/tui/app/mod.rs` | the app state: every row comes from the events |
| `src/tui/app/panels.rs` | Keyboard interaction scoped to each panel |
| `src/tui/chrome.rs` | persistent controls, shortcut sheet and panel chrome |
| `src/tui/commands.rs` | `/` commands: one line in, one verb out |
| `src/tui/complete.rs` | the `/` popup: catalogue, score, context |
| `src/tui/editor.rs` | the input editor: a buffer, cursor and history |
| `src/tui/editor_impl.rs` | the editor's line and cursor helpers (split for the 800-line cap) |
| `src/tui/keys.rs` | keyboard translation and the kitty keyboard handshake |
| `src/tui/markdown/mod.rs` | the agent's markdown renderer |
| `src/tui/markdown/render.rs` | markdown blocks to styled rows |
| `src/tui/markdown/stream.rs` | streamed markdown |
| `src/tui/markdown/stream/policy.rs` | proved fence boundary |
| `src/tui/markdown/table.rs` | markdown tables |
| `src/tui/markdown/wrap.rs` | wrapping and display width |
| `src/tui/mod.rs` | the TUI module: alternate screen, transcript viewport |
| `src/tui/panels.rs` | Transcript search, tool output and send-option panels |
| `src/tui/scrollback.rs` | text into terminal rows |
| `src/tui/terminal.rs` | terminal setup, teardown and restore |
| `src/tui/theme.rs` | every style and glyph, with `NO_COLOR` and ASCII fallbacks |
| `src/tui/tools_view.rs` | one dim line per tool call and its append-only expansion |
| `src/tui/view.rs` | status/format helpers, the layout and painting |

## 6. Session core

The loop, the features plugged into its boundary, and the context rebuilt from the log.

| file | owns |
|---|---|
| `src/core/boundary.rs` | feature hook interface |
| `src/core/compact.rs` | conversation summarization |
| `src/core/compact/policy.rs` | compaction cuts and human pins |
| `src/core/compact/policy_tests.rs` | compaction policy tests |
| `src/core/features/child_ops.rs` | root registry operations and child settling |
| `src/core/features/children.rs` | the session side of the `child` verbs |
| `src/core/features/gates.rs` | the gates feature: builds the runner from config and skills |
| `src/core/features/mcp.rs` | the MCP feature: broker lifecycle and internal verbs |
| `src/core/features/mod.rs` | the feature set a session owns |
| `src/core/features/models.rs` | the models/window feature: metadata, window size, model swaps |
| `src/core/features/sources.rs` | the sources feature and its on-disk watcher |
| `src/core/fold.rs` | build context from the event log |
| `src/core/fold/policy.rs` | summary supersession and image budgets |
| `src/core/fold/policy_tests.rs` | summary and image budget tests |
| `src/core/mod.rs` | loop boundary order |
| `src/core/models.rs` | resolve model targets for startup and the model verb |
| `src/core/session.rs` | fold → request → stream → log → tools → boundaries |
| `src/core/session/boot.rs` | startup options and session preparation |
| `src/core/session/compactbg.rs` | background compaction: the summary asked for ahead of the threshold |
| `src/core/session/compactloop.rs` | compaction in the session loop |
| `src/core/session/lifecycle.rs` | session creation and log reopen |
| `src/core/session/mainloop.rs` | run, idle, and boundary helpers |
| `src/core/session/mainloop/policy.rs` | resume, exit, and retry rules |
| `src/core/session/model.rs` | model capabilities and request shaping |
| `src/core/session/options.rs` | what a session is started with, and the front end it reports to |
| `src/core/session/report.rs` | turn reporting and final state answers |
| `src/core/session/tests.rs` | session loop unit tests |
| `src/core/session/toolloop.rs` | tool batches and process cancellation |
| `src/core/session/toolloop/policy.rs` | cancellation and one result per call |
| `src/core/session/toolloop/policy_tests.rs` | cancellation and late-result tests |
| `src/core/session/turnloop.rs` | provider attempts and retries |
| `src/core/session/turnloop/policy.rs` | stop, end, follow-up, and pause ordering at turn boundaries |
| `src/core/session/types.rs` | Session and its local types |
| `src/core/session/util.rs` | result events, prompts, and tasks |
| `src/core/session/verbloop.rs` | the verb half: accept, parse, log and apply verbs |
| `src/core/session/view.rs` | message folding, attachment import and view checks |
| `src/core/ui.rs` | the events a front end receives and the handle that sends them |
| `src/core/verbs.rs` | verb parsing and scheduling |
| `src/core/verbs/partition.rs` | stable command queue extraction |

## 5. Configuration

Assembles each feature's typed settings, so it sits above them.

| file | owns |
|---|---|
| `src/config/defaults.rs` | the compaction defaults a config overrides |
| `src/config/load.rs` | config discovery, file loading and merge |
| `src/config/mod.rs` | machine and project configuration |
| `src/config/raw.rs` | raw TOML shapes, defaults and provider constants |
| `src/config/resolve.rs` | typed configuration resolution |
| `src/config/types.rs` | public config types and the accepted-key list |

## 4. Features and tools

What a session can do. None of them knows the core.

| file | owns |
|---|---|
| `src/features/attachments.rs` | pasted images as session files plus a pointer in the prompt |
| `src/features/bg/argv.rs` | the shim's argument list, written and parsed in one place |
| `src/features/bg/cancel.rs` | cancelling a job by id |
| `src/features/bg/launch.rs` | launching a bg job |
| `src/features/bg/mod.rs` | background jobs: shim, status files and `bg` verbs |
| `src/features/bg/shim.rs` | the detached bg process itself |
| `src/features/bg/text.rs` | bg job text and notices |
| `src/features/bg/warm.rs` | a call's shim and scope, started before the call is complete |
| `src/features/channel/driver.rs` | the channel driver and its durable spool |
| `src/features/channel/message.rs` | channel message shapes |
| `src/features/channel/mod.rs` | channel mode: chat bridges through MCP |
| `src/features/channel/queue.rs` | the channel's durable message queue |
| `src/features/children/mod.rs` | children: registry, caps and the hand-off to a child process |
| `src/features/gates/builtin/hint.rs` | `builtin = "hint"`: "might be relevant: name - description" |
| `src/features/gates/builtin/mod.rs` | built-in gates behind the external gate interface |
| `src/features/gates/builtin/task_budget.rs` | opt-in guidance for a bounded task |
| `src/features/gates/builtin/timebox.rs` | `builtin = "timebox"`: a turn with a clock does not end before it runs out, and the steering it sends |
| `src/features/gates/builtin/timebox/judge.rs` | the timebox's one Decisions API call: the questions, reading an answer, and the provider request |
| `src/features/gates/config.rs` | gate declarations and `[gates]` configuration |
| `src/features/gates/decision.rs` | gate decision parsing |
| `src/features/gates/limits.rs` | the cap on gates running at once |
| `src/features/gates/mod.rs` | gates: the only way a veto or nudge enters the core |
| `src/features/gates/runner.rs` | running external gates at their boundaries |
| `src/features/herdr/ctx.rs` | the one frozen herdr line in the system sources |
| `src/features/herdr/mod.rs` | herdr agent status: one OSC 7501 record per change |
| `src/features/mcp/args.rs` | `k=v` arguments and schema checks |
| `src/features/mcp/broker.rs` | the session-side MCP broker |
| `src/features/mcp/config.rs` | `[mcp.servers.<name>]` parsing |
| `src/features/mcp/mod.rs` | MCP as a CLI |
| `src/features/mcp/render.rs` | a `tools/call` result as CLI text and exit code |
| `src/features/mcp/rpc.rs` | the small stdio JSON-RPC client |
| `src/features/memory.rs` | a configured notes directory, loaded as sources |
| `src/features/mod.rs` | feature registry and boundary hooks |
| `src/features/names/mod.rs` | named sessions: `names/<name>` to a session id |
| `src/features/notify.rs` | `[notify]` hooks and event notifications |
| `src/features/sources/mod.rs` | sources: instruction files, skills and memory in the prompt |
| `src/features/sources/source/discover.rs` | discovering source files and skills directories |
| `src/features/sources/source/mod.rs` | the source tree: base prompt, instructions, skills |
| `src/features/sources/source/render.rs` | rendering sources into the frozen prompt |
| `src/features/sources/source/types.rs` | source types and their order |
| `src/features/sources/source/watch.rs` | watching source files for changes |
| `src/tools/bash.rs` | the `bash` call: shell, output tee, promotion |
| `src/tools/edit.rs` | the `edit` call: exact replacement, line endings, create |
| `src/tools/mod.rs` | the tool list, JSON schemas, dispatch and disable/enable |

## 3. Providers and session socket

| file | owns |
|---|---|
| `src/ipc/job.rs` | reading and writing bg status files |
| `src/ipc/mod.rs` | the session socket: newline-delimited JSON (a named pipe on Windows) |
| `src/ipc/tail.rs` | bounded tail reader for `kelir attach` |
| `src/ipc/trust.rs` | socket token and job ownership |
| `src/provider/body.rs` | a request body streamed from the log |
| `src/provider/body/tests.rs` | tests of the request body |
| `src/provider/chat.rs` | chat messages in the Chat Completions shape |
| `src/provider/client.rs` | send a step and assemble its stream, whatever the protocol |
| `src/provider/completions.rs` | the Chat Completions protocol: OpenRouter, OpenCode Go, local servers |
| `src/provider/error.rs` | what a failed provider call means |
| `src/provider/governor.rs` | the client-side per-provider concurrency cap |
| `src/provider/keys.rs` | key sources and their precedence |
| `src/provider/mod.rs` | the provider layer's public names and request constants |
| `src/provider/models.rs` | fetch provider model metadata |
| `src/provider/plan.rs` | the ChatGPT plan: signed-in Responses calls and their refusals |
| `src/provider/responses.rs` | ChatGPT plan Responses request and streaming adapter |
| `src/provider/responses/policy.rs` | proved completion order |
| `src/provider/retry.rs` | what to retry, backoff and the provider's own `Retry-After` |
| `src/provider/retry/timing.rs` | jitter, retry budgets, and duration spans |
| `src/provider/settings.rs` | provider names, endpoints and the lookup of one by name |
| `src/provider/siwc.rs` | ChatGPT authentication lifecycle |
| `src/provider/siwc/exchange.rs` | OAuth token exchange and machine-readable refresh errors |
| `src/provider/siwc/store.rs` | private, atomically written account vault and refresh lock |
| `src/provider/siwc/tests.rs` | loopback, token rotation, and OIDC verification fixtures |
| `src/provider/sse.rs` | the incremental SSE parser (bytes to events) |
| `src/provider/sse/fields.rs` | SSE field and payload parsing |
| `src/provider/sse/framing.rs` | SSE frame boundaries and consumption |
| `src/provider/stream.rs` | assembling a stream into one assistant turn |
| `src/provider/stream/policy.rs` | tool fragment routing |
| `src/provider/tests/chatgpt_transport.rs` | authenticated Responses HTTP fixtures |
| `src/provider/usage.rs` | the token tally and the status it answers |
| `src/provider/wire.rs` | the interface each provider protocol implements |

## 2. Event log

| file | owns |
|---|---|
| `src/log/event/decode.rs` | one log line straight into its event |
| `src/log/event/journal.rs` | when a log's bytes reach the disk: at once or in the background |
| `src/log/event/log.rs` | the append-only JSONL writer and reader |
| `src/log/event/log/framing.rs` | proven JSONL record boundaries and last-record repair policy |
| `src/log/event/log/sequence.rs` | proven journal sequence validation and cursor reservation |
| `src/log/event/log/tests.rs` | tests of reading a log in chunks |
| `src/log/event/mod.rs` | the event log and its append contract |
| `src/log/event/payload.rs` | payload representation, blobs and call helpers |
| `src/log/event/pointers.rs` | image pointers in a saved prompt |
| `src/log/event/size.rs` | how much context an event is: `tok` and `ctx` |
| `src/log/event/slice.rs` | a long string left in the log file, by position |
| `src/log/event/spill.rs` | large-payload spilling to the blob directory |
| `src/log/event/types.rs` | event bodies: usage, calls, notes and the event enum |
| `src/log/mod.rs` | event v1, fold, resume, and spill |
| `src/log/resume.rs` | continuing a session from its log |
| `src/log/resume/policy.rs` | verified recovery decisions |
| `src/log/spill.rs` | excerpts of oversized output |

## 1. Operating system

| file | owns |
|---|---|
| `src/sys/atomic.rs` | atomic file updates |
| `src/sys/joblock.rs` | single-flight: one lock per named job |
| `src/sys/mod.rs` | the process boundary: the only way `src/` starts a process |
| `src/sys/perm.rs` | owner-only creation of the socket, pipe and token file |
| `src/sys/proc/core.rs` | process groups and tree probes |
| `src/sys/proc/ctty.rs` | tool child terminal isolation |
| `src/sys/proc/live.rs` | is a recorded process still that process |
| `src/sys/proc/mac.rs` | macOS process start time |
| `src/sys/proc/mod.rs` | tool-child process grouping, so a stop kills the whole tree |
| `src/sys/proc/win.rs` | the Windows Job Object shim and handle helpers |
| `src/sys/runner.rs` | child process runner |
| `src/sys/scope.rs` | Linux per-command systemd scope with memory limits |
| `src/sys/shell.rs` | shell arguments and script files |
| `src/sys/sweep.rs` | cleaning up what a finished or killed run left behind |
| `src/sys/signals.rs` | Ctrl-C / SIGTERM as the session's own `stop` |

## 0. Shared helpers

| file | owns |
|---|---|
| `src/envs.rs` | environment variables |
| `src/paths.rs` | per-OS state and config directories |
| `src/util.rs` | small shared helpers: hashing, truncation, redaction, path strings |
| `src/util/bounds.rs` | verified bounds |
| `src/util/lines.rs` | stdout as a queue, so a slow `--json` reader never stalls the session |
