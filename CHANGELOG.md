# Changelog

All notable changes to kelir are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
semantic versioning.

## [Unreleased]

## [1.0.0] - 2026-12-27

The inside of kelir is rebuilt: every layer imports only from those below it (checked by
`scripts/shape.sh`), each provider protocol is one implementation of one interface, and one module
starts and stops every process. Logs of older versions resume as they are.

### Added

- `kelir state [SESSION…] [--all] [--follow]`: what each session is doing, as one JSON line: turn,
  last answer, jobs, title, process. With `--follow` a line is printed again when it changes. Programs
  that read `events.jsonl` to learn whether a session is busy can use this (`kelir docs state`).
- `instructions` in the config: files read into the system prompt after the machine's `AGENTS.md`.
- `examples/gates/timebox.py`: the time budget for a turn, as a gate of its own.

### Changed

- A config key or table that kelir does not know is a warning, on stderr, in `kelir doctor` and in the
  session's log, and no longer stops the session. A known key with a wrong value still does.
- A gate is logged when it denies, rewrites or fails. A gate that allows leaves no event.
- `kelir ls`: `state` is `running`, `idle`, `ended` or `crashed`; how a session came out moved to the new
  field `outcome`.

### Removed

- `kelir observe`, `kelir replay`, `kelir brief` and `kelir peer`. `kelir ctl <session> say` and `kelir ls`
  do what `peer` did; `kelir run --child` starts a child with a brief.
- Gates compiled into kelir: `builtin = "timebox"` in a `[gates]` table. Declare
  `examples/gates/timebox.py` as the gate's `command`.

### Fixed

- With `--json`, a program that stopped reading the output stopped the session too: it answered no verb
  until the reader went on. Told to end, it now leaves after 3 seconds of that instead of staying forever.
- `kelir ctl <session> end` could say that the session was not running although it had just ended it.
- `kelir channel --max-messages` could stop its server before that had read the last `turn_done`.

## [0.9.0] - 2026-12-25

### Changed

- kelir's own work around the model takes less time and memory. Measured against 0.8.0 on one
  machine with a provider that answers at once (`scripts/live/perf10x_bench.py OLD NEW`):

  | | 0.8.0 | 0.9.0 |
  |---|---|---|
  | resume a 27 MB log, to the first request | 579 ms | 90 ms |
  | the next step on that context | 230 ms | 14 ms |
  | peak memory of that run | 323 MB | 48 MB |
  | bash call: model's answer to the next request | 38.6 ms | 7.1 ms |
  | edit call: model's answer to the next request | 11.0 ms | 4.1 ms |
  | `kelir run` to its first request | 10.5 ms | 3.2 ms |
  | TUI to its first frame | 18.3 ms | 9.7 ms |

  Idle memory does not go down (8.7 MB with the TUI open, 8.0 MB before), and the binary is
  0.8 MB larger.
- The log is read in chunks, long strings stay in the file and are referred to by position, and a
  request is streamed from there instead of being built in memory.
- Only a batch that something outside the log depends on waits for its fsync: before a tool
  starts, a turn ends or a verb is acknowledged. Others are synced about 20 ms later, so a power
  cut (not a crash of kelir) can lose the last tool result.
- Linux: the shim and the systemd scope of a bash call start when the model names the tool.
- `step_started.request_hash` is a fingerprint of the request's content instead of a hash of its
  bytes, so its values differ from those in older logs.

## [0.8.0] - 2026-12-24

### Added

- `kelir replay [SESSION]... [--policy POLICY]...`: what recorded sessions would have cost had
  the context been compacted or collapsed at other moments (by size, by new tokens, or after a
  write), next to what they really used.
- Events carry their size: `tok` (estimated tokens) on every event that adds to the context, and
  `ctx` (the context in prompt tokens) on every event with usage. Older logs still read and replay.

## [0.7.0] - 2026-12-20

### Added

- Background compaction: at `[compaction] background_at` (0.9) of the token trigger the summary
  starts while the turn goes on, and the next boundary after it lands applies it
  (`compacted.by = "background"`). A boundary at the threshold waits for that summary instead of
  asking twice; a failed one leaves the threshold to the foreground compaction. With 0.4 s steps
  and a 3 s summary, the 3.4 s pause at each compaction is gone.

### Fixed

- A TUI whose terminal hung up without a `SIGHUP` (kelir not the pty's session leader) spun a
  core at 100% for ever: crossterm's default reader loops on the tty's end-of-file. kelir now uses
  crossterm's level-triggered `use-dev-tty` reader and ends the session on a hang-up within
  0.25 s, and ratatui's teardown no longer aborts the process by `eprintln!`-ing into the dead
  terminal.

### Changed

- Resume reads and decodes the event log once instead of twice and moves the events instead of
  cloning them: a 27 MB, 3,000-step log resumes in 127 ms instead of 312 ms, at 68 MB instead of
  103 MB.
- The background-job watcher skips calls it has seen settle instead of rereading every call's
  status 4 times a second: an idle 3,000-call session uses 0.07 s of CPU per 10 s instead of
  0.83 s, and 51 MB instead of 110 MB.
- The compaction triggers no longer fold and serialise the whole log before every step when the
  last step already measured it, and the compaction preview no longer copies the log.

## [0.6.4] - 2026-12-20

### Added

- Use `providers.local` with hosted or local OpenAI-compatible Chat Completions endpoints.
  Configure the API key header and prefix, extra request headers, and whether to request
  streaming usage. Model discovery shares the same headers, and endpoint query parameters
  are preserved.

### Fixed

- Keep custom credentials on their configured endpoint, refuse redirects with custom
  headers, and redact reflected header values from provider errors.

## [0.6.3] - 2026-12-20

### Changed

- `kelir ls` reads a per-session `ls-summary.json` (keyed on the log's size and
  mtime) instead of every event log: 1.26 s to 11 ms over 541 sessions.
  Selecting sessions is linear instead of quadratic.

## [0.6.2] - 2026-12-19

### Fixed

- Handle extreme retry delays, malformed dates, large duration hints and both
  Unicode microsecond spellings without losing valid retry information.
- Preserve token totals, complete tool output lines, columns in narrow tables,
  styled prefixes, valid terminal ranges, and timebox cues in Unicode prompts.
- Reject incomplete WebP dimensions without crashing.

### Changed

- Build Kelir and verify its recovery, retry and bounds policies using the same
  pinned stable Rust version. Verus checks run before CI and release builds.

## [0.6.1] - 2026-12-18

### Added

- `--model provider/model` on `run` and `tui` picks the provider and the model in one
  flag, and both `--model` and `--provider` now apply to a `--resume` too (they
  override the log's target for that process; the log keeps its history). A bare
  `--model` id resolves exactly as the `model` verb resolves it: from the
  providers' cached model lists, the current provider preferred, moving to the
  provider that lists the model when the current one does not.

## [0.6.0] - 2026-12-18

### Added

- Sign in with ChatGPT as Kelir to use your plan on eligible models. The
  opt-in `chatgpt` provider uses the public Responses API, your account's
  model list, and Kelir's existing local tools. Existing providers and
  defaults stay unchanged.
- `kelir auth login`, `auth status` and `auth logout` manage Kelir's own
  account registration and protected credentials. Codex credentials are not
  imported, and the provider never falls back to another billing path.

### Changed

- CI runs one test job per OS instead of four shards each: every shard rebuilt the
  whole crate and restored the same caches, so the matrix paid four compiles per OS
  for a test stage shorter than the slowest compile. The suite runs at the gate's
  four nextest threads instead of 8-16, and a newer push to the same ref cancels
  the older run's matrix.
- Tests waste less time and compute at the same four threads: process-liveness polls
  call kelir's native `process_alive` instead of spawning `ps`/`tasklist` on every
  poll, support polling intervals are tighter, fixed sleeps were replaced with event
  gates or status round-trip barriers where the condition exists, and the PTY
  driver no longer burns its 3 s text-echo fallback on lines that are rewritten as
  chips or submitted with Enter. Local gate: 78 s to 67–69 s wall, 302 s to 260–270 s
  summed test time.

## [0.5.5] - 2026-12-18

### Changed

- An MCP tool call has no timeout by default. It runs inside the bash tool like any
  long command: when it passes `promote_after` (default 600 s) the bash call is promoted
  to a background job and the model polls it with `kelir bg`, instead of the call being
  cancelled at a fixed deadline. `timeout` in `[mcp.servers.*]` remains an optional
  explicit cap (`0` is still refused). `kelir mcp` no longer gives up on a broker call
  after 30 minutes, and a tool list still uses the 60 s startup bound.

## [0.5.4] - 2026-12-18

### Changed

- An MCP server's call timeout now defaults to 120 s (was 60; still set per server with
  `timeout`). The browse bridge's own 30 s limit plus browser work regularly ran past 60 s.
- `edit` treats a call with `new` and no `old` (or an empty `old`) and no `edits` as a
  whole-file write: it creates the file, or replaces an existing one, exactly like
  `overwrite: true` with `new`. Before, `new` alone failed with "missing `old`" and then the
  suggested `old: ""` failed with "already exists", two round trips per file. `overwrite: true`
  stays the explicit form.
- An unknown tool call now names the available tools in its error.

### Fixed

- The timebox gate no longer invents a clock out of a task-content duration: the
  Decisions API question now says that a clip length or timestamp ("truncate the
  first 1 minute 30s"), rule name or price is not a time limit on the work, and a
  choice answer below 0.5 probability is treated as no answer (the decider always
  names a bucket, so a flat spread over the buckets became a random 4h/90m/12h
  window after a cancelled turn). The text-parser fallback follows the same rule:
  a duration counts only after "you have"/"timebox"/"within" or when the prompt
  is only a duration like `1h30m`, so a bare `30s` in task text is not a budget.

## [0.5.3] - 2026-12-17

### Fixed

- `kelir bg ls` now exits quietly when a downstream reader closes stdout early.
  Normal output is unchanged, and other output errors still produce an error.

## [0.5.2] - 2026-12-16

### Added

- Cross-session peers: `kelir peer ls [--json]` lists every live kelir session on the
  machine with its state, task, name and Herdr pane, and `kelir peer send <session> <text>`
  messages one by id, unique prefix, name, or Herdr pane. The message arrives naming the
  sender and the reply command, with `from` set to `peer:<session id>`. A session records
  its Herdr pane in `<session dir>/pane` when it owns its terminal.

## [0.5.1] - 2026-12-16

### Added

- On Linux under a user systemd manager, every bash/bg command tree runs in its own transient
  memory-limited scope (`MemoryHigh=4G`, `MemoryMax=6G`, `MemorySwapMax=2G` by default;
  `KELIR_TOOL_MEMORY_HIGH`/`_MAX`/`_SWAP_MAX` override or set `off`). A runaway command or
  `systemd-oomd` now kills only that call's scope, not the whole slice that holds every Herdr pane,
  while the bg shim survives to report the failed call. Without a reachable user manager the
  command runs directly, as on macOS and Windows.
- Every release is also published to crates.io by `.github/workflows/crates-io.yaml`
  through a crates.io Trusted Publisher (no stored token), right after the release
  workflow finishes.

### Fixed

- A command killed by a signal is recorded with exit code 128+signal instead of a missing exit
  code that the bash tool mistook for the shim's own success.

## [0.5.0] - 2026-12-15

### Changed

- The terminal UI reads like a conversation. Your messages, Kelir's replies, and
  tool activity are clearly attributed, even while streaming or in a split pane.
- The model picker shows the active model and searches names, versions, and
  providers in any word order. Choose with Enter or fill the exact ID with Tab.
  Kelir confirms the switch when it actually takes effect.
- Search keeps your draft intact, queued follow-ups stay under your name, and
  successful tool calls show what they did instead of output sizes. Failures
  keep their useful diagnostics, and full tool output remains available.

## [0.4.1] - 2026-12-15

### Fixed

- Commands that name `pkill` or `pgrep` take the script-file route even when short, so the
  pattern is not in the shim's or `bash -c`'s argv and cannot signal its own supervising shell.
- `edit` accepts `overwrite: true` with `new` to replace or create a whole file without matching
  `old`; a missing file with a non-empty `old` says how to create it, and an `old` that misses
  names the closest line. The tool schema documents `overwrite`.
- A shell `unexpected EOF while looking for matching` quoting/backtick error gets its own notice
  instead of the cut-heredoc hint, and a truncation marker in a successful command's output or
  source text no longer triggers a false "cut short" notice.
- The timebox prompt parser ignores retrospective phrases (`last 24h`, `past 30m`, `24h ago`)
  instead of starting a timebox from them.

## [0.4.0] - 2026-12-15

### Added

- **A `compact` tool call can hand the session to another provider/model after summarising.**
  `compact` takes optional `provider` and `model`: the current model writes the summary (reusing
  its cached prefix), then the next step runs on the target, so a planner can hand implementation
  to a cheaper model and hand back for review. The target is validated when the call arrives (a
  provider needs a model; an unknown provider or whitespace in the model is refused on the call and
  nothing is queued), the `compacted` event records the handoff `provider`/`model`, and a resumed
  session starts on the new model even if it crashed before the next step.
- **`kelir models [TEXT]... [--provider NAME]... [--filter TEXT]... [--vision] [--tools]
  [--refresh] [--json]`** lists every configured provider's models with the context window and
  vision, tool, parallel-call and effort metadata the provider states. Providers are queried in
  parallel; a fresh on-disk list cache answers without the network, `--refresh` forces a fetch, a
  failed fetch falls back to the stale cache with a note, and positional words / `--filter` match
  ids case-insensitively (all terms must match). Exit 0 when a selected provider answered, 1 when
  none did, 2 on a bad provider or config.

## [0.3.0] - 2026-12-14

### Added

- The opt-in `task_budget` gate gives the agent a planning target and the active step cap for
  self-contained file tasks. It encourages early implementation, checks on saved output and
  keeping temporary files in scratch. It adds no model call. The target is advisory. Use
  `--timeout` on named single-flight jobs to enforce a deadline. See `kelir docs gates`. (#22)

### Changed

- Shell calls wake when the command and its supervising process exit, avoiding two polling
  delays on short commands. Background promotion and cleanup still use periodic checks. (#21)

### Fixed

- Separate declarations of the same built-in gate now retain their own settings. (#22)

## [0.2.0] - 2026-12-13

### Changed

- **Past reasoning goes back to the model, on every provider.** kelir dropped each assistant turn's
  reasoning from the history it resends. Templates that keep earlier thinking (Qwen's) then showed
  every past turn as an empty think block, and the model copied it: on a local Qwen 35B-A3B, 407 of
  532 Terminal-Bench replies had no reasoning. Past turns now carry it as `reasoning_content`
  (or the configured `reasoning_field`). DeepSeek's thinking mode requires it on tool-calling
  requests, and OpenRouter reads it as `reasoning`. `[providers.X] send_reasoning = false` turns it
  off for a provider.

### Fixed

- **An effort the model doesn't take moves to the nearest one it does.** opencode-go's glm-5.4
  takes `low`, `high` or `max` and answered the default `medium` with http 400 ("does not support
  disabling thinking"). The Go provider's model list publishes each model's efforts, and kelir now
  sends the nearest listed one (`medium` → `high`).
- Two integration tests no longer depend on the host: the TUI provider-swap test set no Go key and
  needed opencode installed, and the pid-recycle cancel test needed `ping`.

## [0.1.0] - 2026-12-13

### Added

- **Prebuilt, checksummed releases.** A version bump merged to `main` publishes a GitHub
  Release with binaries for Linux x86_64 and aarch64, macOS arm64 and Windows x86_64, a
  `SHA256SUMS` file and build-provenance attestations. `scripts/install.sh` (Linux, macOS, Git
  Bash) and `scripts/install.ps1` (Windows) download a release, refuse it unless its SHA-256
  matches `SHA256SUMS`, and install it without a Rust toolchain. `scripts/bump-version.sh X.Y.Z`
  prepares the bump; CONTRIBUTING.md has the steps.
- **A local llama.cpp server's metadata is read like a provider's.** `GET /v1/models` on
  `llama-server` answers one entry whose id is a path on the server's disk and whose window sits in
  `meta.n_ctx`; kelir read neither, so a local model silently fell back to the 128000-token default
  and the first large prompt was refused by the server (`exceeds the available context size`).
  `meta.n_ctx` (the context *per slot*, so `--parallel 4` reports a quarter of `-c`) is now the
  window, and an endpoint that reports exactly one model with `owned_by: "llamacpp"` answers any
  configured id — the server runs the file it loaded and discards the id in the request, so
  `model = "lfm3-1.7b"` finds the entry. `meta.n_ctx_train` is deliberately not used: it is the
  checkpoint's 256K ceiling, and treating it as the window would let kelir send up to 8x what the
  server accepts.
- **Ctrl-V pastes an image from the clipboard.** A screenshot copied to the clipboard becomes
  the same `[image N]` chip a dragged path makes: `wl-paste --type image/png` on Wayland, `xclip
  -selection clipboard -t image/png -o` on X11, `pngpaste -` on macOS, read off the UI thread and
  bounded at 2 s. The bytes are checked by their header, saved as
  `<session>/attachments/<n>-clipboard.<ext>` and deduplicated by content, exactly like a path
  paste. Copying an image is not supported on Windows yet; pasting or dropping its *path* works
  there. A clipboard with no image says `no image on the clipboard (or no wl-paste/xclip)` in the
  state row.
- **A session's own scratch directory, named in the prompt.** Every session gets
  `<state>/sessions/<id>/scratch/` (made at start and again on a resume), and the frozen system's
  `# Session` block ends with `scratch: <path> (throwaway scripts and notes; never the tree)`, so a
  model that needs a throwaway script or a note has a place of its own instead of the working tree
  it was asked to change. The block already carried the session id and the resume command; the
  base prompt is unchanged (still 1 KB), so a prompt that replaces it still gets the directive.

### Changed

- **A `/model` swap to a bare id now picks the provider that actually lists the model.** `model
  tinsel-alpha` from an `opencode-go` session used to keep `opencode-go` and send it an id the plan
  does not include, which the provider answered `400 Model tinsel isn't included in OpenCode Go`.
  A bare id is a model, not "the same provider": the swap reads the providers' cached `GET /models`
  lists, keeps the current provider only when its own list names the id (spelling it the list's way
  when typed short), and otherwise moves to the provider that lists it — `/model tinsel-alpha` →
  `stealth/tinsel-alpha` on `openrouter` — with one `»` line saying what moved. A list that was
  never fetched never moves it (the line names the `/model provider/model` that would); an id no
  list names stays where it was typed, because the provider is the authority and the list is a
  cache. A swap across providers also forgets a body field the old one refused with a 400
  (`reasoning_effort`, `parallel_tool_calls`): the new provider gets an untouched body, where
  before the field stayed stripped for the rest of the session.
- **`kelir docs | head` ends quietly instead of aborting.** The read-only report commands (`docs`, `doctor`, `observe`, `ls`) now restore the default SIGPIPE, so a reader that closes the pipe early ends them like any filter, not with a `failed printing to stdout: Broken pipe` panic and a core dump. Sessions, bg jobs and channels still ignore SIGPIPE.
- **A request that got too big for the provider compacts and re-sends instead of dead-ending the
  turn.** A provider replays every image in the context on every step, so a long session with
  screenshots grows a request body the token count never reflects: one playtest sent 107
  screenshots (166 MB of base64) and the gateway answered `http 400 … decoded body exceeds 50331648
  bytes` on three separate steps, each ending the turn with the same body for the next message —
  from a chat, every failure read "Sorry — I couldn't finish that. Please try again." Three fixes:
  the fold now carries at most 24 MB of image per request, folding the *oldest* as a one-line
  pointer the model can reopen with `kelir view` (so the images a turn is about stay as pixels);
  compaction gains a request-body trigger, `[compaction] at_bytes` (24 MiB, `0` disables), because
  an image is cheap in tokens and expensive in bytes; and a 4xx that refuses the body for its size
  compacts once (`compacted` with `by: "size"`) and sends the request again, with a second refusal
  taken as the answer. `at_bytes` and the byte trigger keep their own floor, since dropping old
  images moves the body size without moving the token count.
- **A channel fallback names the cause.** When a turn fails, the chat's one fallback line now ends
  with what the log already knew (a request too big for the provider, the provider's own refusal),
  instead of asking the user to send the same message into the same refusal. The old "that request
  timed out" branch matched a prefix nothing produced, so every failure got the same generic line.
- **A channel message that arrives mid-turn steers that turn** instead of waiting for a second one:
  the driver sends it to the running session as a `say` (applied at the next boundary, the call in
  flight is not cut) and `/stop` as the `stop` verb at once. If no live session can take it (the turn
  just ended) it is queued as before.
### Added

- **`/` completion popup**: typing `/` in the prompt opens a list above the editor with every command
  and every skill this session discovered, each with its description, and a fuzzy match over the name
  (`/cmp` → `/compact`, `/mfc` → `monthly-finance-close`). Tab accepts the highlighted row, ↑/↓ walk it,
  Esc closes it and leaves the line. A command inserts its name and a space (never the usage's
  placeholder), so the accepted line always parses.
- **`/skill <name>`**: loads that skill's instructions into the context now, through the `skills` verb —
  a name the session's own discovery resolved, or a `<path>` for a skill discovery missed, and a
  builtin's text for one compiled into the binary. It waits for the next boundary while a turn runs and
  applies immediately when idle; the frozen system prompt (and the provider's cache prefix) is not
  touched.
- **Word keys in the prompt editor**: `Ctrl-W` and `Ctrl-Backspace` delete a whole word (a pasted
  image or file path deletes as one chip, not as scattered characters), and `Alt-b` / `Alt-f` join
  `Ctrl-Left` / `Ctrl-Right` and `Alt-h` / `Alt-l` as word motion. Several spellings are bound
  because terminals differ in what they send for the same key.
- **`/new`**: ends the current session cleanly and starts a fresh one in the same directory, with
  the same model, provider and config, and no `--resume`. The finished session keeps its log and
  its resume line; the new process `exec`s the binary in place on Unix, so no parent is left
  holding the terminal.
- **Built-in `timebox` gate**: `[gates.timebox] duration = "30m"` makes a turn that says "you have
  30 minutes" keep working until the window closes. The gate fires at the end of a turn and denies
  with steering (`{elapsed}`, `{target}` and `{left}` are filled in), up to `max_denies` times
  (default 10), so an agent that wants to stop five minutes in is pushed to go deeper instead. A
  deny budget is now per gate, not one per turn: `max_denies = 1` is the old behaviour.
- `[providers.opencode-go] refresh_cmd`: when opencode's stored credential is expired or inside
  its two-minute margin, kelir runs this command once (a command that makes opencode refresh
  *itself*) and reads the store again, so a host that rarely uses opencode no longer needs a
  manual `opencode` run, an env copy or a second refresher (#61).

### Fixed

- **An assistant message is drawn once, not twice.** A step whose text ended on a blank line had
  every block committed while it streamed; the `assistant` event then found an empty stream tail
  and fell back to the log's whole text, drawing the message a second time (seen live as the same
  paragraph twice, "Wiring it up:"). The TUI now falls back to the log text only when the step
  never streamed, and a fence or list that handed rows out early is continued from its exact
  offset instead of being re-rendered from the start.
- A tool call can no longer hang on a terminal prompt. A call ran in its own process group but kept
  the pane's *controlling terminal*, so a tool that opens `/dev/tty` — `ssh` asking for a host key or
  a password, `sudo`, `git`'s https credential prompt — was stopped by `SIGTTIN` as a background group
  and the call never returned: no output, no timeout of its own, the turn stuck until `stop`. Calls are
  now `setsid` (`src/sys/proc/ctty.rs`): the group is unchanged, so every tree kill still reaches the
  same descendants, and the missing terminal makes the open fail at once with
  `No such device or address`, which the model can read and act on (use a key, `BatchMode=yes`, a
  credential helper).
- Leaving the TUI gives the terminal back clean: the run used to paint its frames onto the
  caller's screen (raw mode only — the alternate buffer was never entered, though the teardown
  left it) and then printed the resume line underneath, so the finished conversation stayed in the
  shell and a resumed pane inherited it. The buffer is entered before the first frame, and the
  exit now clears the visible rows and prints nothing but `resume: kelir tui --resume <id>`. The
  person's own scrollback is left alone (`2J`, never `3J`).
- The TUI's mouse wheel now scrolls the transcript, three rows a notch, in both directions
  (reaching the bottom resumes following). It reports the wheel only — never motion — and
  releases the terminal on every exit path, so the pane keeps its own drag-selection and Herdr
  keeps the wheel outside `kelir tui`. `specs/005-tui` FR-003 said "no mouse capture"; the
  wheel is a documented deviation.
- A prompt submitted in the TUI is shown once. The local echo remembered its *rendered* row
  (`› hello there`) while the log carries the plain text (`hello there`), so the log copy
  never matched the echo and the prompt was appended a second time as a bare line.
- `/say-now` gets the same single row, and its `(now)` marker no longer duplicates it either.

### Breaking — the rewrite

- Event log v1, the state layout, the CLI, the config file and the wire format all
  change with the rewrite (#22). Sessions, logs and configs from `0.1.0` do not
  carry over: start fresh.

### Removed — the rewrite

- `[prices]`, `warn_cost`, and cost in `ls` / `status` / STATUS are gone: cost was
  display-only and never had a value in practice.
- `[hint]` is gone; use `[gates.hint] builtin = "hint"` instead.
- `jobs.toml` and `kelir job …` are gone; use
  `kelir run --name --single-flight --timeout --fresh`.
- `kelir docs --generate` is gone: the reference is served as written.
- Signed background status files and per-child links are gone; the per-session
  token and owner-only directories remain.

### Added — the rewrite

- Built-in gates, behind the same interface as external gates.
- The gate `context` answer.
- `run --single-flight`, `run --timeout` and `run --fresh`.

### Changed — the rewrite

- Every resumed session gets a date-change source: a source file edited on disk
  lands as a `source` event at the tail, without rewriting the frozen system
  prompt.
- Windows resolves `shell = "bash"` to a Git for Windows `bash.exe`, never the
  System32 WSL stub. The background shim gives the child writable stdout and
  stderr handles, so a command that prints to either stream no longer settles
  with exit 1 and no output. An external `kelir kill` signals a session that
  cannot answer its socket because a gate is still running: the fallback walks
  the registered process tree by pid and start time and reports failure if the
  process is still alive when the grace period ends, so a non-leader session
  is really killed and an unrelated process group is never signalled.

### Fixed — rewrite P6 live drive

- The hint scorer now sends the provider session header, so scoring uses the
  same session as the live request (#64, found by the Linux live drive).
- On a Windows PC, the background shim writes `bash` tool output to writable
  stdout/stderr handles, `bg` sessions settle correctly, and `kelir kill` during
  a running gate terminates a busy session without signalling an unrelated
  process group (#65, found by the mock-provider drive).

### Breaking — rewrite P4B CLI surface

- Three redundant subcommands are gone: `kelir ask` is `kelir run --ask`,
  `kelir resume <id> [task]` is `kelir run --resume <id> [task]`, and
  `kelir sessions ls|rename|forget` is `kelir ls sessions|rename|forget`. No
  alias or compatibility subcommand is kept. Scripts and the builtin skills use
  the new spellings.

### Breaking — rewrite P4B config and environment

- `config.toml` is grouped by feature: `[compaction]`, `[retry]`, `[children]`,
  `[channel]`, `[notify]` and `[mcp]` replace the flat `auto_compact_at`,
  `compact_at_tokens`, `compact_prompt`, `compact_keep`, `retry_*`,
  `channel_*`, `max_child_*`, `max_children`, `max_live_descendants` and
  notification-hook keys. Every typed table, including `[providers.<name>]` and
  `[mcp.servers.<name>]`, has `deny_unknown_fields`: an unread key is now an
  ordinary unknown-key error, with no tailored "was removed" message. `[notify]`
  is the one exception: its dynamic hook names are validated by the reader with
  the same ordinary error wording. A literal `key` is refused rather than
  warned about. Bad values are reported without echoing the offending value, so
  a secret in `env` never reaches the model or the log.
- MCP servers are configured under `[mcp.servers.<name>]` in `config.toml`.
  `mcp.toml` and `KELIR_MCP_CONFIG` are gone; the machine/project layer rule
  still applies. `--config` or `KELIR_CONFIG` selects the file used by both the
  session and its MCP broker; one-shot `kelir mcp` has no `--config` flag and
  reads `KELIR_CONFIG` or the machine/project search.
- The session socket's JSON envelopes (`Request`, `Response`) reject unknown
  fields; an extra key is an ordinary deserialisation error, not a silent
  no-op. The envelope is documented once, in `docs/reference/verbs.md`.
- Test-only switches are now namespaced: `KELIR_TEST_CRASH_AT`,
  `KELIR_TEST_NOTIFY_TIMEOUT_MS`, `KELIR_TEST_TODAY`,
  `KELIR_TEST_GATE_TIMEOUT_MS`, `KELIR_TEST_SHELL_RAW` and
  `KELIR_TEST_IPC_LOCK_PROBE`. No other `KELIR_*` variable was removed.
### Breaking — rewrite P4B config and environment
### Breaking — rewrite P4B state layout

- A background job now owns exactly one directory: session jobs live under
  `<session>/calls/<id>/` (status, output, markers), jobs started outside a session
  `<state>/calls/<id>/`. There is no second location, no dual-dir reader and no
  compatibility path; direct readers must use the new location.

- Tool and MCP call output directories moved from `<session>/commands/` to
  `<session>/calls/`. Direct readers of the old path must switch; existing sessions
  are not migrated (no compatibility readers).

- Global call artefacts follow the same one-directory-per-call rule: session-less
  background jobs moved from `<state>/bg/<id>/` to `<state>/calls/<id>/`, one-shot
  MCP output from `<state>/mcp/<id>/` to `<state>/calls/mcp_<id>/`. The channel
  status snapshot moved from `<state>/channel-status/status.json` to
  `<state>/spool/status.json`, beside the spool it describes. No old path is read.

### Breaking

- The TUI now owns the terminal's alternate screen instead of writing finished
  turns into the terminal scrollback. Prompts and answers stay in an in-app
  transcript reachable with PageUp/PageDown/Home/End; resize reflows it and
  keeps the reader's scroll position. `Ctrl-Shift-Y` writes the whole
  transcript to `transcript.txt` in the session directory. On exit the
  alternate screen, kitty keyboard handshake, bracketed paste and raw mode are
  restored; the user's own scrollback is untouched.

- The event log is format 1. `session_started` carries `format: 1` and a reader
  refuses a log written in another format ("written by a different kelir format;
  start a new session"); there is no compatibility reader. The 16-type vocabulary
  (down from 24): `usage` folds into `assistant.usage` (with `step_usage` for
  requests that have no assistant event, such as compaction and gate scoring);
  `tool_started`, `tool_settled`, `mcp_started`, `mcp_settled`, `bg_started`,
  `bg_settled`, `child_started` and `child_settled` become `call_started` and
  `call_settled` with `kind: tool|mcp|bg|child` and kind-specific fields under
  `info`; `warning` and `notify` become `note` with `note.kind` (`error` stays its own type); the
  write-only `resumed` event is gone. Consumers of `events.jsonl` must update.

- `kelir docs --find` is now `kelir docs --search`; it prints `topic:line: text` hits,
  best-matching topic first. `kelir docs --generate` and `kelir docs --check` are removed:
  `docs/reference/` is hand-maintained markdown and `cargo test --lib docs` is the one
  drift check (code names must appear in the reference). `KELIR_DOCS_ROOT` is no longer read.

- `[hint]` is gone; the pushed hint is now the built-in `hint` gate declared with
  `[gates.hint] builtin = "hint"` and a `model`. A config that still has `[hint]`
  gets the ordinary unread-key treatment.
- Gates may answer with `context` (and `kind`): built-in and external gates
  share the append path into a `source` event at the tail. A built-in's own
  provider spend is a `usage` event named after the gate (`kind: "hint"`).
  A failed built-in's note is an `error` event with `where: "gate"` (the old
  core hint used `where: "source"`).

### Added (milestones M0 – M11, in landed order)

- **M0** — the harness skeleton: the event log (`events.jsonl`), the `bash`
  tool with bounded output and spill to `blobs/`, the fold/read-back path, the
  first provider integration and the review harness.
- **M1** — process handling: Job Object assignment before spawn on Windows,
  tree kill on failure, and the no-visible-window guarantee.
- **M2** — model defaults and provider model metadata, model lists and retries.
- **M3 / M4** — IPC and session locking, named jobs and `bg` background calls,
  the concurrency governor, crash-injection tests and the shared gate lock.
- **M5-A / M5-B** — sources and skills (the harness reads its own `AGENTS.md`
  and skill directories), the `source` event, the `skills` verb; then
  improvements to shell command shaping and short-vs-long command parity.
- **M6** — TUI v2: a redrawn interactive session with facts, scrollback and
  countdown displays for retries and waits.
- **M7** — review channels, prompt-submit gates and the bridge protocol for
  driving sessions from another process.
- **M8** — MCP support: `mcp.toml`, `kelir mcp`, the session broker and channel
  servers, with an allow-list trust model.
- **M9** — two providers with credential-store reads, key-source logging,
  expiry handling and a per-provider concurrency cap.
- **M10** — TUI v3 and attach-viewer work, plus MCP and gate hardening.
- **M11** — attachments and notifications: file/attachment handling and
  notify hooks under the scrubbed environment.
- **STEER-9** — de-flaked the e2e suite; three consecutive loaded gates with
  zero retries.

### Breaking

- Cost tracking is gone: the `[prices]` table, `warn_cost`, the `cost` and
  `cost_source` fields of `usage` events, the cost column of `kelir ls` and
  `sessions ls`, cost in `status` and job STATUS, and the TUI's cost state.
  Token counts, `warn_prompt_tokens` and the cache-hit ratio stay. A config
  with `prices` or `warn_cost` gets the ordinary unread-key treatment (no
  special "removed" message); old logs are not read by the rewritten binary.

### Rewrite (issue #16)

- Cut `jobs.toml` and `kelir job run|status|history`; scheduled runs are
  `kelir run --name --single-flight` with `--timeout`, `--task-file` and
  `--fresh`. STATUS is one `names/<name>.status.json` per name, no history.
- Removed module-static run state: the deadline watcher and finalize path
  share a per-run `Arc<RunState>`.

### Changed

- The gate now caps itself at four build jobs and four test threads, takes a
  single machine-wide lock, and names any test that needed a retry.
- Crash-injection runs disable core dumps on every gate path.
- Repo hygiene: the published tree contains no private names, hosts or paths.

### Security

- Session directories and tokens are owner-only; key values are never logged,
  only their source; child environments are scrubbed before spawn.
- Signed bg status, per-job capabilities, per-child links and permission
  read-back are gone. A session token, owned-job checks and settle-once keep
  other users and duplicate reports out. `bg_started` no longer carries
  `pubkey`; status files are plain JSON.

## 0.1.0 development history

The first published version.
