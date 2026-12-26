# Files: state, config, session dirs

**Summary:** where kelir keeps everything on disk — the state root, a session's
directory and event log, spilled payloads, tool output, background jobs,
attachments, locks, model caches — per OS, plus the config search order and the
environment variables that move each of them.
**Read this when:** you are reading a session's log by hand, cleaning a state
dir up, or writing a test that must not touch the machine's own files
(`src/paths.rs`, `src/log/event/mod.rs`, `src/features/bg/mod.rs`, `src/provider/models.rs`, `src/provider/governor.rs`,
`src/ipc/mod.rs`).

## Roots, per OS

| | Linux | macOS | Windows |
|---|---|---|---|
| state | `$XDG_STATE_HOME/kelir`, else `~/.local/state/kelir` | `~/Library/Application Support/kelir` | `%LOCALAPPDATA%\kelir` |
| config | `$XDG_CONFIG_HOME/kelir`, else `~/.config/kelir` | `~/Library/Application Support/kelir` | `%APPDATA%\kelir` |

`KELIR_STATE_DIR` and `KELIR_CONFIG_DIR` replace them outright. `KELIR_HOME`
does not: it only replaces `$HOME`/`USERPROFILE` (user skills), and the platform
variables above still win when set. Isolate a run with the two `*_DIR` variables.

## A session directory

```text
<state>/sessions/<ses_ulid>/
  events.jsonl            # append-only, monotonic seq: the only source of truth
  state.json              # what `kelir ls` and `kelir state` read from the log so far; safe to delete
  events.jsonl.torn       # the fragment of a torn last line, kept when it was cut off
  sock                    # the session socket (a pipe name on Windows)
  token                   # 64-hex per-session socket token, owner-only; read by kelir ctl
  calls/<call-id>/out     # a tool call's whole output, from the first byte
  calls/mcp_<ulid>/        # one `kelir mcp` call: `out` (its text) and any decoded image/blob files
  calls/<bg-id>/<bg-id>.status  # a session job: one dir per job, JSON written atomically (tmp + rename)
  calls/<bg-id>/<bg-id>.out     # that job's output
  gates/g<n>.sh|.bat|.ps1 # the command text of gate number n, written for the shell (`gates`)
  blobs/<seq>-<field>     # a payload over 10 KB, referenced from its event
  attachments/<n>-<name>  # an image `kelir view` queued
  scratch/                # the model's own throwaway scripts and notes: named in the system prompt
  owner                   # {"pid","start"} of the process that owns the session (who holds a name)
  pane                    # Herdr pane id this session owns (only when started with a terminal stdout)
  transcript.txt          # written on demand by Ctrl-Shift-Y in the TUI: the whole owned transcript
  host.err                # a child session only: its progress lines and errors (its stdout is its answer)
```

`token` is 32 random bytes as 64 lowercase hex characters, written with owner-only permissions
(`0600` on Unix, a protected DACL on Windows) and removed when the session ends. Every socket
request must carry it; `kelir ctl` reads the file itself and a tool child inherits it as
`KELIR_TOKEN`. A `calls/<bg-id>/<bg-id>.status` record is plain JSON (id, state, start/finish times, command,
output path and, when settled, exit code); there are no signature, capability or sequence fields.
The shim writes it to a temp file and renames it into place so a reader never sees a partial
record, and keeps the final settled record in `calls/<bg-id>/<bg-id>.final` so a later `running` record cannot
un-settle the job.

Session ids are ULIDs, so the directory names sort into creation order and
`ctl latest` can pick the newest; `kelir ls` shows them as a tree (a child's
`session_started` names its `parent`). The id is also the provider's prompt-cache key.
A child is a session of its own and lives in the same
`sessions/` directory as its parent.

## State root, outside a session

```text
<state>/
  sessions/<id>/…         # above
  names/<name>            # a named session: {"session","created","updated"} (owner-only dir)
  spool/<server>.jsonl     # channel mode's fsync'd, append-only inbound queue (src/features/channel/mod.rs)
  spool/status.json       # live channel driver status snapshot, beside its spool
  models-<endpoint>.json  # one endpoint's model list, cached for a day, written temp-then-rename
  locks/<provider>-<slot> # the concurrency governor's advisory locks
  calls/<bg-id>/<bg-id>.* # jobs started outside a session (kelir bg run from a plain shell)
  calls/mcp_<ulid>/       # one-shot `kelir mcp` call's decoded files outside a session
```

`locks/` holds OS file locks, not pid files: a kelir that crashes leaks nothing
because the kernel releases the lock. Each `bg/<id>/<id>.status` is one JSON
object (`src/ipc/job.rs:Status`): `id`, `kind`, `state`, `cmd`, `out` and the pids,
written temp-then-rename. `models-<endpoint>.json` is named after the
*endpoint* (provider name plus a hash of the normalised base URL), so a proxy or
a second gateway sharing a state dir never inherits another server's numbers.

On Unix the socket lives in the session dir, or in `$XDG_RUNTIME_DIR` when a
process has no session dir yet; it is created 0700, and so is every directory
kelir creates.

## Config search order

1. `--config <path>` or `KELIR_CONFIG`: exactly that file.
2. Otherwise `<config>/config.toml`, then the nearest `.kelir/config.toml`
   walking up from the cwd (the project's, merged per key over the machine's).

`config.toml` follows the same two layers, in its own file: `<config>/config.toml`
(or `KELIR_CONFIG`), then the nearest `.kelir/config.toml`, merged per server
name (`docs/reference/mcp.md`).

## The pieces, and the file that owns each

| path | owner | what it is |
|---|---|---|
| `events.jsonl` | `src/log/event/mod.rs` | the log (`docs/reference/events.md`) |
| `blobs/` | `src/log/event/mod.rs` | a payload too big to be inline |
| `calls/<call-id>/out` | `src/tools/bash.rs`, `src/log/spill.rs` | a tool call's whole output |
| `calls/mcp_<ulid>/` | `src/features/mcp/broker.rs`, `src/features/mcp/mod.rs` | a `kelir mcp` call's text and decoded blobs |
| `gates/` | `src/features/gates/mod.rs` | the script each gate's command string is run from |
| `calls/<id>/` | `src/features/bg/mod.rs`, `src/tools/bash.rs` | one session job: status, output, markers (they outlive the session on purpose) |
| `host.err` | `src/features/children/mod.rs` | a child session's stderr (written by its parent's spawn) |
| `attachments/` | `src/features/attachments.rs` | images `kelir view` queued |
| `scratch/` | `src/paths.rs` | the model's own throwaway scripts and notes, named in the system prompt's session block (kelir only makes the directory) |
| `sock` | `src/ipc/mod.rs` | verbs in, status out |
| `models-*.json` | `src/provider/models.rs` | the provider's model metadata |
| `locks/` | `src/provider/governor.rs` | at most N requests in flight per provider |
| `names/` | `src/features/names/mod.rs` | named sessions; the session `owner` file |
| `owner` | `src/features/names/mod.rs` | the process that owns the session (pid, start) |
| `spool/` | `src/features/channel/mod.rs` | channel mode's inbound queue and the live `kelir channel` status snapshot (`spool/status.json`) |
| `names/<name>.*` | `src/cli/named_run.rs`, `src/features/names/mod.rs` | name binding, single-flight lock, STATUS |

## Cleaning up, safely

A finished session is a directory; delete it when you no longer need its log.
Do not delete a session's directory while a `kelir` owns it: the socket, the log
and a job's status files are all live. `kelir run --resume <id>` is how a stopped
session is picked up, and it is also what folds in a job that settled while
nothing was running — a job's `calls/<id>/<id>.status` is the only record until then.
`scratch/` is the model's, not kelir's: nothing reads it, so it holds whatever a
session left there until the directory goes with the rest of the session.
