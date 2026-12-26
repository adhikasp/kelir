# Deviations from `docs/SPEC.md`

Small, deliberate differences, with the reason. Everything else tracks the spec.

## Only what something outside depends on waits for an fsync (2026-12-25)

The spec says "fsync per batch; a crash loses at most the in-flight step". The
second half still holds for a crash of the process: every event is written to
the file before anything acts on it, and the kernel keeps a write whose process
died. The fsync is for a power cut or a kernel crash. It takes about 3 ms on an
SSD, longer than everything else in a step together.

So a batch waits for its fsync only where something outside the log depends on
it: before the tools of a step start, before a turn is announced as ended,
before a verb is acknowledged, and around children, gates and MCP servers. The
other batches (a tool's result, a retry note, `session_ended`) are
synced by a short-lived thread about 20 ms later (`src/log/event/journal.rs`).
A power cut in that window can lose them; the resume then reports the tool
calls it finds no result for as unknown, as it does after any crash. A failed
background fsync is reported by the next one that waits.

`names/<name>/` owner files are written atomically without an fsync: what they
say is only true while the process that wrote them runs.

## A call's processes may exist before the call (2026-12-25)

On Linux with a user systemd, the shim and the scope of a bash call are started
when the model names the tool, before it has written the arguments
(`src/features/bg/warm.rs`). They wait on a pipe the session holds and leave
when it closes, at the end of the turn at the latest. Nothing of the command
runs before the call is logged and synced. Whatever does not fit (no scope,
another working directory, a client's own environment) starts the ordinary way.

## A tool child has no controlling terminal (2026-11-29)

The spec says a call runs in its own process group. It does, and since
2026-11-29 that grouping is `setsid` (`src/sys/proc/ctty.rs`), which keeps the
group *and* drops the controlling terminal. The spec does not say this; it is a
fix for a hang.

Before, a call kept the pane's controlling terminal. A tool that opens
`/dev/tty` — `ssh` asking for a host key or a password, `sudo`, `git`'s https
credential prompt — was stopped by `SIGTTIN`, because it is a background group
of a terminal some other group owns, and the call never returned: no output, no
timeout of its own, the turn stuck until `stop`. With no controlling terminal
the open fails immediately (`No such device or address`) and the tool exits with
an error the model can read and act on.

Nothing else moves: the child still leads its own group, so `killpg`, the
timeout kill, `stop --tree` and the gate's group kill reach exactly the same
descendants. What a call loses is interactivity, which it never had a way to
use. The Windows side is unchanged (`CREATE_NO_WINDOW` already means no console).

## Session-socket hardening (STEER-7, 2026-11-19)

The trust boundary lives in `src/trust.rs`, the
permissions in `src/perm.rs`, and the two are wired in `src/ipc.rs` (the socket) and
`src/session.rs` (where a refusal becomes an event). Where the code had to choose:

- **The token is checked at the listener, and a refusal is not logged.** An unauthenticated
  request is answered with a clear error and its connection closed *before* it reaches the
  session's channel, so it cannot write a `verb` event (the brief asks for a `verb` event on a
  refusal, which is the right record for a caller that *is* this session's — a foreign or
  missing job id — and the wrong thing to give a stranger: it would be a log-write primitive for
  anyone who finds the pipe). Both kinds of refusal look the same to the caller: an error, no
  state change.
- **The token rides in an environment variable, never in an argv.** The brief suggests
  `KELIR_TOKEN` for tool children, which is what happens; the bg shim also needs it to report
  itself, and an argv is world-readable (`ps`, `wmic process`) while an environment is not, so
  the shim is started with `Command::env` and the `--token` flag was removed rather than kept for
  symmetry. The Windows pipe and the Unix socket are also the client's route to `KELIR_TOKEN`
  for a process that only inherited `KELIR_SOCK`: `ipc::request_value` fills it in.
- **`<session dir>/token` is owner-only, and the session checks it again at start.** On Unix
  that is `0600`; on Windows a *protected* DACL with one `FILE_ALL_ACCESS` ACE for this user,
  written with `SetNamedSecurityInfoW` **by name** (opening the file with `WRITE_DAC` and passing
  the handle gave `ERROR_ACCESS_DENIED` for a file this process had just created — the handle has
  to be opened with `WRITE_DAC`, which is not what a plain create returns). `trust::owner_only`
  reads the result back (`stat` mode on Unix, `GetNamedSecurityInfoW` on Windows) and the session
  refuses to start on a token file others can read; `perm.rs` has a Windows test that an
  inherited-ACL file reads as too wide and a restricted one as owner-only.
- **`cancel` is a verb with its own row, not a `bg` report.** `kelir ctl <session> cancel <id>`
  sent `{"id": id}` before it parsed (there was no `cancel` arm in `verbs::cli_args`, so the
  positional id was dropped and the request refused) — it is now a first-class verb, applied at
  once, and it is an *action*: `Scheduler::take_where` leaves actions in the queue where
  `take_turn_messages` used to take everything, and the idle loop applies a pending `cancel`
  itself, so a `cancel` against an idle `--keep` session kills the job instead of waiting for a
  boundary that never comes.
- **A job id is `owns`-checked against the in-memory registry** (what this process started).
  A file is never registration on its own; the historical `bg/<id>.status` and `commands/<id>/`
  checks were removed (see the trust boundary note below). Session jobs now live in
  `calls/<id>/`, session-less jobs in `<state>/bg/<id>/`; the `calls/` directory is created at
  session start, so an empty session has an empty registry rather than a missing directory.
- **Reachability, not identity, is what the token proves.** Documented rather than defended
  against (see `docs/SPEC.md`, *Who may drive a session*): a process that can read this session's
  environment or token file runs as the user, in the session, and is trusted. The token stops a
  different session's child, a stray script and a pipe found by name.
- **`cancel` writes `bg/<id>.cancel` while it works, and readers honour it for 30 s.** A cancel
  kills the shim first and writes the `cancelled` status last (up to `CANCEL_WAIT`, 2 s), so in
  between the status file says `running` and the shim behind it is dead — which every reader is
  built to report as `lost`, and which the session's own watcher did: the e2e test that cancels a
  job got a `bg_settled` of `lost` roughly half the time, and so would a real session. Two
  changes close it: the marker file (`bg::observed_in`) tells readers a cancel is in flight, and
  `Session::note_bg` re-reads the status file when it records a report instead of trusting the
  watcher's snapshot, which may predate the cancel. The marker expires
  (`CANCEL_MARKER_TTL`), because a cancel killed mid-flight would otherwise leave a dead job
  `running` for ever, and is removed on every way out of `cancel_at`, including refusals.

## Retrying provider errors (STEER-5, 2026-11-19)

The policy lives in `src/retry.rs` and the
wait itself in `session::stream`. Where this differs from the brief:

- **Attempts are bounded by a waiting budget, plus a finite stand-in for
  "unlimited".** The brief says attempts are unlimited inside `retry_max_wait`.
  A provider that answers instantly with 429 would then spin: the budget is
  spent in time, and a zero-wait loop never spends any. So `retry::MAX_ATTEMPTS`
  (60) caps the count regardless, `retry_max_attempts` in `config.toml` caps it
  further, and `retry_max_wait = 0` (unlimited waiting) does **not** mean
  unlimited attempts. `retry_max_attempts = 0` is read as unset, not as "never
  retry" (a person who wants no retries sets `retry_max_attempts = 1`). With the
  default schedule the waits reach the 120 s cap after seven attempts, so the
  budget — not the count — is what ends a normal outage.
- **A provider hint can never shorten a retry below a floor.** `Retry-After: 0`,
  a reset header of `0s` and a date already past are all well-formed answers that
  mean "now"; taken literally, a gateway that answers that way for ever got a
  request every few milliseconds (the review measured 309/s). The floor is
  `min(250 ms, retry_base_ms)`, so a person who configured a fast test schedule
  keeps it and the default schedule never waits less than a quarter second
  (STEER-5 review S2). An absurd *large* hint is still honoured, and still
  pauses the turn when it does not fit the budget.
- **A `Retry-After` longer than what the budget has left pauses at once.** The
  brief says to honour the header; waiting 4 s of a 1 s budget and *then* failing
  would honour neither. The provider's hint is clamped to the budget, and a hint
  that does not fit pauses the turn immediately.
- **There is one `paused` outcome with a `reason`.** STEER-4's step cap and
  STEER-5's exhausted retry budget are the same event with two causes: the
  event carries the shared `final_text` payload with the message "provider
  unavailable after N attempts / M: <reason>; say `continue` to retry" and a
  `reason` of `provider`; the step cap's `reason` is `steps` and its message is
  "turn paused after N steps; say continue to resume". A one-shot `run` exits 0
  for either, a `--keep` session stays up with a fresh step count and a fresh
  budget, Herdr gets `blocked` for both (the one word this Herdr shows for
  "waiting for a human" — the STEER-4 rule, now the rule for every pause), and
  the TUI's status word is `paused`. `resume::interrupted` treats `paused` like
  `stopped`, so a resume (or a later `say`) retries from the same fold.
- **A queued `before_step` verb applies between two attempts; a `now` verb cuts
  the wait short.** The brief asks that `model` during a wait "uses the new
  model", and a retry is a fresh request: so an ordinary wait that runs out
  applies the `before_step` boundary before re-sending, which also lets a queued
  `say` join the fold and `end` take effect. A verb whose answer is `applies:
  "now"` (`say --now`, `model`) does not wait for that boundary: it is applied
  the moment it arrives, the wait ends, and the request goes out at once —
  rebuilt from the new fold or the new model, with a fresh budget and the new
  provider's governor. A person's correction must not sit out a `Retry-After`
  that can be a week long (STEER-5 review B2). The `verb` event still records
  which boundary it applied at. The ack is answered *after* the verb lands, so
  `say --now` and `model` during a wait answer `applies: "now"` with the state
  the next request really carries — for `model`, `state.model` is the new one
  (STEER-5 review N1).
- **`later` keeps its boundary even during a wait.** The brief lists `later`
  among the verbs that "take effect immediately", and it does — as a *delivery*:
  it is accepted, logged and queued the moment it arrives. What it does not do
  is cut the wait: `later` asks for the turn end, its ack says `applies:
  "turn_end"`, and the text joins the next turn from the fold, which is what
  SPEC and the `verb` boundary have said since M1. Cutting a `Retry-After` for
  a message that must not be sent mid-turn would put the message into a request
  the sender asked it to stay out of (STEER-5 review N3).
- **A signal is a `stop`, but only while a wait is running.** Ctrl-C (and
  SIGTERM on Unix, Ctrl-Break on Windows) during a retry or slot wait ends the
  turn `stopped` with the reason `interrupted (Ctrl-C)` and leaves a `--keep`
  session up, instead of killing a process whose log says nothing. The listener
  is installed **once per process**, before the session is announced
  (`signals::install` at the top of `session::drive`), because Tokio never
  restores a signal's default disposition once a `Signal` exists; a Ctrl-C
  during a request in flight or while a tool runs therefore also reaches the
  listener, which keeps it pending rather than killing the process. A **second**
  interrupt within two seconds exits (`exit 130`), which is the way out of a
  wedged session — the rule the TUI states. The pending state is a
  **level-triggered flag**, not an edge-triggered wakeup: it stays set until a
  wait acts on it and is cleared there, so a signal that arrives before the wait
  begins is not lost (STEER-5 fixes round 2; the first version compared a
  `watch` baseline, and `watch::Sender::send` drops its value when nothing is
  subscribed — the interrupt vanished in the gap between the `error` event and
  the wait's first poll, which failed about two runs in six under load).
  Test coverage: `src/signals.rs` has unit tests of the state machine, including
  200 rounds of "signal, then wait"; the Unix half is driven end to end by real
  `SIGINT`s to real sessions
  (`tests/e2e_steer5.rs::an_interrupt_during_a_wait_ends_the_turn_stopped`,
  which signals a running wait, and `::an_interrupt_before_the_wait_begins_is_not_lost`,
  which signals *before* the wait exists — it fails on the old mechanism with
  "the interrupt was lost; the turn never ended"). The Windows half is those
  unit tests only: no test may *send* a console event, because
  `GenerateConsoleCtrlEvent` addresses a whole console and not one process
  (AGENTS.md hard rule). This is the one remaining honest gap: no automated test
  presses Ctrl-C on a Windows console.
- **A retryable provider error's message is the status and its class, never the
  body.** For an outage the `error` event's `message` is `http 503: provider
  error` or `http 429: rate limited`: it is a wait, nothing in the body helps a
  person or a script decide anything, and a gateway that quotes the request (or
  a 4xx that prints the key) would otherwise write a credential into
  `events.jsonl` and into NDJSON stdout (STEER-5 review S3; this file used to
  accept the body because it "never leaves the machine", which is not true of
  stdout). A *refusal* (400/401/403/404/422) still carries its body — "unknown
  model" is the answer that lets a human fix the invocation — bounded to 500
  characters and with the session's own key replaced by `[redacted]`.
- **NDJSON carries the wait as the `error` event, not as a separate line.** The
  visible line ("rate limited (429): retrying in 34 s, attempt 5, say stop to
  cancel") goes to the TUI's scrollback and status line and to stderr in human
  mode; under `--json` stdout stays one event per line, and the wait *is* the
  `error` event with `retryable`, `status`, `attempt` and `retry_in_ms`.
- **The concurrency governor counts what is in flight, not what is configured.**
  A slot is held for exactly one request: `[providers.<name>]
  max_concurrent_requests = N` takes an advisory OS lock on
  `<state root>/locks/<base-url-host>-<slot>` for the duration of one
  `POST /chat/completions`, polling every 100 ms, with the status line saying
  "waiting for a provider slot (N)". Two config names pointing at one endpoint
  share the endpoint's slots, because that is what the provider's limit is per.
  `0`/unset is off. Linux and macOS use `flock`, Windows `LockFileEx` (not
  `File::try_lock`, which needs Rust 1.89 and the MSRV is 1.88); both are
  released by the kernel when the holder dies, which is the property a pid file
  does not have.
- **The governor's slot wait is not an `error` event.** It is kelir waiting for
  its own sibling, not a provider failure, so it is a visible line and a status
  line only. It is interruptible like a retry wait: `stop`, `end` and a signal
  end the turn, `say --now` and `model` apply at once and simply look for the
  slot again.
- **The governor follows the provider a request goes to.**
  `max_concurrent_requests` is read from the config entry the `model` verb
  resolved to, every time, so a swap to a governed provider starts taking its
  slots and a swap away stops being held to the old limit (STEER-5 review S1).
  A compaction's summary is a provider request on the same account and takes a
  slot like any step.
- **A retry hint prefers the `Date` header and the tightest reset window.**
  Absolute hints (an HTTP-date, an epoch, an RFC 3339 stamp) are measured from
  the response's own `Date` when it has one, so a skewed local clock cannot turn
  a 90 s hint into none at all (review N1). When a response carries several
  reset headers (`x-ratelimit-reset-requests` and friends) the *shortest* still
  closed window wins: a provider reports every window it counts, and the one
  that fired is the tight one, not the daily one (review N2).
- **A compaction summary is tried once, never retried.** A 429 on the
  summarising request skips that compaction — the context stays as it was and
  the next step runs, with a `where: "compact"` error in the log — rather than
  spending the turn's waiting budget on a summary nobody asked for. A step
  always gets the budget (review N3; M3 review N4 made the same call).

## STEER-6: the retro's loop changes (2026-11-19)

- **On Windows a command always runs from a file; on Unix a long one does.** The spec's shell
  row is `bash -c` (or `cmd.exe /C`), i.e. the command as the last argument. Two things break
  that on Windows:
  - a command line past ~8,191 characters is silently **cut** by Git for Windows' `bash.exe`,
    and a cut heredoc usually exits 0 (three M5-A calls, one STEER-4 call, each with a
    half-written file);
  - every run of backslashes is **halved** on the way to the shell (the Win32 command line, then
    msys' argv rewriting), at any length: `printf 'a\nb'` prints a newline, a regex or a Windows
    path means something else by the time the shell sees it (STEER-6 review S1, reproduced on the
    baseline binary). A length threshold cannot fix that one, because the mangling happens below
    it.

  So the rule is one route per platform: on Windows every command is written to
  `<call dir>/cmd.sh` (`cmd.bat` for `cmd.exe`, `cmd.ps1` for PowerShell) and the shell is handed
  the path; on Unix a short command keeps `-c` (no msys layer, one fewer write) and a command
  over `SHELL_CMD_MAX = 6000` bytes goes through the same file route. The Windows route is not a
  length threshold, so a command's meaning cannot change at a boundary; the file lives in the
  call's own directory, not a temp dir, so the exact bytes that ran stay readable, which is what
  makes a cut diagnosable. `kelir bg run` writes `bg/<id>.sh` for the same reason (one directory
  holds every job, so the name carries the id).
- **The shell keeps the switch that makes it read a file.** `cmd.exe` gets `/C <path>` and
  PowerShell `-File <path>`, because `cmd.exe <path>` starts an interactive shell on a null stdin
  that runs nothing and exits 0 (STEER-6 review B1: a long command reported success and never
  ran), and `-Command <path>` would run the path as PowerShell source. A POSIX shell reads the
  script from its own argv, so its `-c` goes — and a login-shell spelling (`bash -lc`, `-ic`,
  `-ec`) keeps the flags before the `c` and drops the `c` (`bash -l cmd.sh`), so that common config
  takes the file route instead of silently keeping the halving argument route (STEER-6 review N5).
  Any argument before the switch (`cmd.exe /D /C`) is kept. A shell kelir does not know (`--eval`)
  is left exactly as configured on Unix; on Windows a command for such a shell is an **error**
  naming the argv and the spellings that work, because the only route left there is the one that
  halves backslashes.
  Verified with the inbox `powershell.exe` in an e2e test (`-File cmd.ps1`, output written by the
  script). A Store-installed `pwsh` cannot be used as a call shell at all on Windows: it is an
  AppX execution alias, and Windows refuses to put the process an alias starts into a Job Object
  (`cannot assign it to the job: Access is denied`, os error 5). That is the app-packaging model,
  not a kelir bug (the STEER-6 reviewer hit the same wall probing `pwsh`); use the inbox
  `powershell.exe`, or `bash`, as `shell`.
- **A script's line endings are normalised, and only those.** A POSIX shell gets LF: a CRLF
  `cmd.sh` puts a `\r` at the end of every line and breaks a heredoc terminator outright.
  `cmd.exe` and PowerShell get CRLF. The normalisation follows the **shell family, not the route**:
  a short POSIX command on the argument route is normalised the same way, because otherwise the
  same text would mean two things at the 6,000-byte boundary (`echo a > f<CR>` created `f<CR>`
  below it and `f` above it — STEER-6 review N10). A lone `\r` inside a payload (how a heredoc
  writes a literal CR to a file) is untouched. `KELIR_TEST_SHELL_RAW=cr` sends the bytes exactly as
  written on both POSIX routes, for a caller that needs the raw bytes. A `.bat` also starts with
  `@echo off`: without it `cmd.exe` echoes the prompt and the command line into the result, so a
  20 KB command came back as 20 KB of echo (STEER-6 review N6).
- **A long command also stays off the shim's own command line.** `kelir bg-shim` used to take
  the command as `--cmd <text>`, and Windows refuses to *start* a process whose command line is
  past ~32 KB (`os error 206`) — so a 40 KB heredoc failed before the shim existed. It travels
  as `--cmd-file <path>` instead. `kelir bg run <cmd>` still takes the command as an argument,
  so a job command past ~32 KB cannot be started through the CLI at all; the model writes the
  script with `edit` and runs that. This is a process-argv ceiling, not a kelir choice.
- **`edit` takes `edits: [{old, new, replace_all?}, …]` as well as `old`/`new`.** The spec's
  tool row names `{path, old, new, replace_all?}`. `edits` is the same operation repeated: it is
  atomic (all hunks checked before anything is written, one write at the end) and applied in
  order against the evolving text, because the dogfood model used `python -` patch scripts for
  multi-hunk changes and those fail with exit 0. `old`/`new` are unchanged and the tool list is
  the same, so the frozen request prefix only moves at a release.
- **`session_started.reasoning_effort` is a field the spec's table does not list.** The spec's
  provider section leaves the effort field unverified and has no way to record it. The value
  kelir sends is recorded (and absent when the config says `none`) so the log and the request
  agree and a cache-key question can be answered from the log alone. Measured on the OpenCode Go
  gateway: the flat `reasoning_effort` field is honoured (the reasoning tokens move with it, ×2
  between `low` and `high` on a reasoning-heavy prompt); the OpenRouter-style
  `{"reasoning": {"effort": …}}` object is accepted but added latency with no reason-token
  effect, so kelir sends the flat field on both providers. A model with a long thinking phase
  may still spend its budget before the answer (one probe returned an empty `content` with
  `finish_reason: length`); the knob is a request, not a guarantee.
- **`compact_at_tokens` is a third auto-compaction input.** The spec says 80 % of the window
  (configurable). A 1M-token window at 80 % is 800K, and a real session passes 150K with 76 % of
  the context being old file reads. Compaction now fires at
  `min(window * auto_compact_at, compact_at_tokens)`; the default target is 150,000 and `0`
  disables the cap, so the window fraction alone decides, exactly as before.
- **`parallel_tool_calls` is asked for when the model is known to take it — and the answer does
  not depend on a warm cache.** The spec says parallel calls are allowed; the request said
  nothing. OpenRouter's `supported_parameters` states the capability per model, and that wins when
  the list has an entry. But the list is metadata fetched with a bound, so it can be missing
  (first session on a machine, an unreachable endpoint) or stale; the loop then fell back to *not*
  asking, which made F4's benefit silently depend on machine state (STEER-6 review S2: live, a
  480-model list through a proxy took > 1.5 s, the cache was stored empty, and the request had no
  field although the model advertises it). The rule now:
  - the provider's list entry, when there is one (both directions: `false` is believed);
  - else a conservative built-in family table (`deepseek/`, `anthropic/`, `openai/`, `gpt-4`,
    `gpt-5`, `google/`, `gemini-`, `qwen/`, `kimi`, …);
  - else `false`: an unknown model on an unknown gateway is not asked.
  A slow `/models` fetch is also no longer recorded as a failure (only a real error is), so a
  proxy that answers in 2 s does not leave the cache empty for an hour. `parallel_tool_calls` is
  still only sent to OpenRouter: Go's list states no such capability, and a family name is not
  evidence about *that* gateway's acceptance.
- **`reasoning_effort` is gated on what the provider advertises, with one retry on a 400.** The
  field used to go to every model on every provider; a model or gateway that refuses it turned
  every step into a hard error until the person found the config key (STEER-6 review S3). Now:
  - listed and advertising `reasoning_effort` (or the `reasoning` object form it is shorthand
    for) -> sent;
  - listed without it -> not sent, even when the config names one: the provider said no;
  - the list has the model but no capability list at all (OpenCode Go) -> unknown, so the
    default still goes (measured as honoured on Go, see above);
  - the list has no entry for the model -> only when the person set `reasoning_effort`
    explicitly. The default `medium` is kelir's own choice and does not go to a model nobody
    vouched for.
  An HTTP 400 whose body names the field is retried **once** without it, logged as an `error`
  note, and remembered: no later request in the session carries it. The retry does not spend the
  provider-attempt budget (a 400 is not transient). `session_started.reasoning_effort` records
  what is actually sent, so the log and the request agree.
- **The "your command may have been cut" notice needs evidence.** The spill notice fired on any
  output that contained one of the shell's truncation markers, including a command that merely
  printed them: `git grep "unexpected EOF" src` matched `spill.rs` itself, and the model was told
  a command that ran fine may have been cut (STEER-6 review N1). It now fires when a marker is in
  a shell's own diagnostic line (`bash: warning: here-document at line 1 delimited by
  end-of-file …`, printed *before* the body it did read), or the command failed, or (for a
  successful command) the marker is in the last three lines. A successful search that quotes the
  markers in its middle stays quiet.
- **The base prompt is pinned byte-for-byte.** It is embedded at build time and is the head of
  every request's frozen prefix, so a changed byte moves the cache for every session.
  `tests/fixtures/prompt.md.snapshot` holds the released bytes and a unit test compares them;
  rewording the prompt means updating the snapshot deliberately in the same commit (the rule
  list in `sources.rs` still pins the lines a retro put there).

## Sources and skills (M5-A, 2026-11-19)

- **A source edited mid-session is found by a per-boundary content hash, not a watcher.**
  The brief allows either ("a watcher or a per-turn mtime/hash check", "say why in
  `DEVIATIONS.md` if you deviate"). kelir re-reads the recorded sources at each
  `before_step` and compares a hash of the body. A watcher would be a thread, an OS
  notification subscription or an open handle on a process that is already hosting
  someone's desktop, and the recorded set is a handful of small files — one base prompt,
  a few instruction files, one file per skill. The hash is also *exact*: an `mtime` that
  changed while the body did not is not news. `src/sources.rs::Watch` holds that state
  and a resumed session rebuilds it from the log's `sources[]` **and** its `source`
  events, so it reports exactly the edits a live session would have and no repeats
  (M5-A fixes F8).
- **The watcher remembers one hash per source: the one the context currently carries.**
  Not "every hash it ever carried" (M5-A fixes F1). A source edited A→B→A is announced
  as A again, because the model's latest word on the file before that is B, and a rule
  that is "no longer on disk" must not be the last thing the model was told. The same
  holds after a `compact` folds the B message into a summary: the folded message is no
  longer in the context, so the next boundary says what the file holds now even when its
  bytes did not change. The `skills` verb follows the same rule against the last
  `source` event of that name (F1b).
- **One hashing rule for every reader: the whole file.** The render, the watcher and the
  `skills` verb all read a source through `sources::read_source` — UTF-8 BOM dropped,
  invalid UTF-8 decoded lossily and noted, size capped with a visible truncation notice —
  and hash exactly those bytes. A skill's `source` message therefore carries its front
  matter too (so its `description` arrives) and a skill added by `skills --path` is not
  announced a second time by the watcher (F3, N5).
- **`sources[]` gains a `kind`.** The spec's `{name, path, hash}` cannot tell a skill
  directory called `notes.md` from an instruction file, so the log records what the
  source was *where it was found*: `prompt`, `instruction` or `skill`. A resume reads it
  back instead of guessing from the name (F9); a log written before this fix has no
  `kind` and is read back from the name as before.
- **The embedded base prompt records an empty `path`, not the string `embedded`.** A
  sentinel is a path a reader (or the watcher) will try to open: any file named
  `embedded` in the cwd became a bogus `source` message. `SourcePath` is a typed
  `Embedded | File(PathBuf)` in the code, the log's empty string says the same, and a
  config `prompt = "file"` records that file's real path (F2, F2b). The base prompt's
  own `sources[]` entry also carries `kind: "prompt"`; its `source` events keep the kind
  `instruction` (the spec's list has no `prompt`).
- **Skills are recorded in `session_started.sources[]`.** The spec says `sources[]`
  carries `{name, path, hash}` "for everything that went in", and a skill does go in — as
  a *pull* target. Recording it is what lets a skill edited mid-session arrive as a
  `source` message, and its hash is of the `SKILL.md` as read from disk (front matter
  included). No skill body is rendered into the system prompt: the prompt names the
  directories and nothing else, exactly as the pull rule requires.
- **The base prompt's own edit arrives as `kind: "instruction"`.** The spec's `source`
  kinds (`hint`, `skill`, `instruction`, `memory`, `attachment`, `channel`) have no
  `prompt`, so the base prompt uses `instruction` and is told apart by its name,
  `prompt.md`.
- **`KELIR_HOME` overrides the home directory** (`paths::home`, after which `HOME` and
  `%USERPROFILE%` follow as before). Sources are discovered in `~/.claude/skills`, so a
  test run on a developer's machine would otherwise depend on that machine's skills; the
  test harness points `KELIR_HOME` at its own temp dir. It is the same kind of environment
  override as `KELIR_STATE_DIR`/`KELIR_CONFIG_DIR`, and nothing else reads it.
- **The test harness scrubs every `KELIR_*` variable before every spawn** (and
  `TERM_PROGRAM`/`HC_TERMINAL_ID`, the pane markers), *before* the test's own environment
  goes on. kelir dogfoods itself, so a suite run from inside a kelir session inherited
  that session's own job directory and socket: `bg out` read the *session's* jobs, and a
  test could report (or cancel) a job in the session running it. `KELIR_PROMOTE_AFTER`,
  `KELIR_HERDR`, `KELIR_TEST_CRASH_AT` and `KELIR_TEST_PANIC` were the same hazard: an
  ambient value in a developer shell silently changed what the suite exercised (M5-A
  fixes N2). This is test infrastructure, not shipped behaviour, but it is recorded here
  because it changes what the suite proves about process isolation.
- **Instruction discovery walks up until the repository root or the home directory.**
  The spec says "walking up from the cwd"; the brief for M5-A says "stops at the repo root
  or home" (N3). Every `AGENTS.md`/`CLAUDE.md` found on the way is kept, nearest first —
  a monorepo's root rules and a subdirectory's rules are both in the prompt (F4) — but a
  file planted in `/tmp` or above the home directory is not.
- **Sources are capped and every cap is stated.** One instruction file or skill body is
  read up to 64 KiB, all instruction files together up to 256 KiB; going over cuts the
  text on a char boundary and appends `[kelir: truncated; N bytes on disk, the first M
  shown]`, and the log gets one `error` with `where: "source"` per file (F7). A file is
  skipped rather than half-read when it does not fit the *total* budget, so the watcher
  re-reads it the same way and cannot announce it again. A non-UTF-8 file is read lossily
  with the same kind of note (F5), a `SKILL.md` without valid front matter is skipped
  with its reason (F6), and a tracked source deleted mid-session is one note, not a
  `source` event and not silence (N4).

## Models metadata comes from the provider (2026-11-19, revised by STEER-1 fixes)

The built-in window table is gone. It assumed 128k for every `deepseek` model, so the 1M-token
model kelir now defaults to would have been compacted at a tenth of its real window (the maintainer,
2026-11-19). `src/models.rs` parses `GET {base}/models` from both providers into one normalised
list (`context`, `tools`, `parallel_calls`, `reasoning_effort`), caches it for 24 hours, and backs
off for an hour after a failed fetch so an offline box does not pay the timeout on every start.

The STEER-1 review found three should-fix defects and five nits
in that first version; the fixes and their reasons:

- **The cache belongs to an endpoint, not a provider name (S1/S5/N5).** The file is
  `models-<endpoint>.json`, where the endpoint is a slug of the provider name plus a hash of the
  normalised base URL (`http://h/v1`, `http://H/v1/` and `http://h/v1/chat/completions` are one
  endpoint). A proxy, a gateway or a `KELIR_BASE_URL` stand-in therefore never inherits another
  server's numbers, an unreachable endpoint falls back to `default` even on a warm box, and a config
  provider key (`..\x`) never reaches a path — the slug keeps ASCII alphanumerics only.
- **The fetch is off the critical path (S2).** It is spawned at session start and its answer
  arrives through a channel. The start waits at most `START_GRACE` (250 ms) for it, so a local list
  still gives the first request its capability data; a slower one is applied at the first
  `before_step` (the only place the *window* is read, after the first step) or while the session is
  idle. The background fetch's own bound is `FETCH_TIMEOUT` (30 s) instead of a per-request 5 s, and
  a timeout inside it is not remembered as a failure. Until a list arrives the capability gates use
  the built-in family table and the configured effort, which is what STEER-6 already does for a cold
  start.
- **The write is atomic (S3).** Temp file in the same directory, then a rename; no fsync, because
  losing a cache write only costs one refetch.
- **N1**: `/models` is derived from the same base as the completion URL (`provider::models_url`), so
  a full-path `base_url` does not produce `/v1/chat/completions/models`.
- **N2**: `is_fresh`/`in_backoff` require `stamp <= now`, so a clock that was once ahead cannot lock
  the refresh out for the length of the skew.
- **N3**: the last-segment lookup fallback stays inside the vendor: `deepseek/x` never matches
  `fireworks/x`. An unqualified query (the Go shape) may match either.
- **N4**: every failure records a short reason (`http 401`, `offline`, `timeout`, `malformed`,
  `fetching`) on the cache and in the session, so `state.window_note` and the TUI banner say why a
  start is not on the provider's window instead of a silent `default`. The provider's own message is
  never carried: it can hold a URL or a body fragment.

`[model_windows]` and `window` still win over the provider; a model the list does not name uses
`DEFAULT_WINDOW` (128 000). Every verb's `state` carries `window`, `window_source`
(`config`, `api`, `cache`, `default`), `window_note` and `models_fetching`; the TUI banner shows the
window, its source and the note, so which source answered is visible without reading the code. The
test mock serves `/models` (canned, never recorded, never consuming a scripted reply) so a session
can start in a test.

## Two providers, and OpenCode Go's key from opencode itself (STEER-2, 2026-11-19)

The code is `src/credentials.rs` and `src/doctor.rs`. Where
this differs from the spec text, or needed a call the brief left open:

- **`kind` is gone from the provider tables.** The brief says a `[providers.<name>]` table only
  overrides settings of the two providers, and the name decides the provider. A `kind = "…"` key in
  one of those tables is therefore ignored rather than honoured: `[providers.opencode-go] kind =
  "openrouter"` still configures `opencode-go`. It is the same rule as a literal `key` — a config
  that names a provider a second way is a config that can disagree with itself.
- **A literal `key` is warned about, not fatal.** A config file with `key = "…"` (top level or in a
  provider table) loads, prints one warning to stderr naming the two supported sources, and never
  uses the value. Failing the load would make an existing config unusable for the sake of a warning
  it does not need, and a maintainer's old config must keep starting.
- **`key_env` is a fallback, not a replacement.** SPEC's first-match list is `OPENROUTER_API_KEY`,
  then `key_env`, then `key_cmd`; the code briefly let `key_env` replace the default name, which a
  migrated config with `key_env = "KELIR_OPENROUTER_API_KEY"` would have turned into "missing API
  key" on a machine where only `OPENROUTER_API_KEY` is set. Fixed for both providers: the default
  variable is tried first, the named one second (Go's default is `KELIR_GO_API_KEY`, which keeps the
  override semantics above).
- **An expired store entry is read twice, not refused on the first read.** `parse_auth_export` now
  parses a stale entry and `store_credential` decides: expired-or-inside-the-margin means one quiet
  250 ms pause and one re-read (opencode rotates its token as a side effect of running, so the first
  read can race that write); if it is still expired, that is the usage error naming the expiry and
  `REFRESH_FIX`. Never a third read, never a request with a token that cannot work.
- **The `[providers.<name>]` migration error names the table and the file.** `config::load` records
  the files it merged and reports `` `[providers.kelir]` in <path>: … rename the table to
  `[providers.openrouter]` or `[providers.opencode-go]` (`kind = …` is no longer used)``. The
  `provider = "<name>"` / `--provider` error stays the short one that names the pair.
- **`kelir doctor` exits 1 only for a provider that matters.** The selected provider failing, or any
  provider whose credential is *expired*, is a failure; a provider with no key that this session does
  not use is reported as information (`JSON ok` is true). A machine that runs Go deliberately has no
  `OPENROUTER_API_KEY`, and `doctor` should not call that a broken install.
- **A helper's stdout is read up to 64 MiB.** Past the bound the read stops, the child is killed
  (it is blocked on a pipe nobody drains) and the error says the helper printed more than the bound.
  64 MiB rather than 1 MiB because a real opencode export on the dev box was measured at 30 MB with
  padding, and the bound is a memory guard, not a size expectation.
- **The store read is synchronous, and it cannot overlap the model-list fetch.** The brief asks for
  the read to run concurrently with other startup work. It cannot run beside `GET {base}/models`:
  that fetch authenticates with the *same* key (Go's list wants it), so the key has to exist first.
  What could overlap is the config load, the cwd check and the system render, which together cost
  microseconds. So `credentials::resolve` blocks for at most `AUTH_TIMEOUT` (5 s), called from
  `prepare`/`reopen` and from a `model` verb that swaps provider, before the first request is built
  (a background task holding the key would put the secret in another place). Measured on the dev
  box: `opencode auth export opencode` 1221 ms cold, 289/308/296 ms after; the whole `kelir run --ask` on
  `opencode-go` 1964/2063 ms through the store vs 1661/1483 ms with `KELIR_GO_API_KEY` set, i.e.
  the read costs ~0.4 s of a cold start that is dominated by the first network round trip.
- **`opencode auth export opencode` is run twice at most, and never in a loop.** When the store's
  entry is expired or inside the two-minute margin the read is repeated once, because the CLI
  refreshes a token as a side effect of running; if the second read is no fresher, an expired entry
  is the usage error naming its expiry and a nearly-expired one is used (the 401 path is then one
  more read and one retry). There is no third read and no polling.
- **The 401/403 re-read is one per request, not one per turn.** `reread` is reset when the request
  is rebuilt for a new reason (a `model` swap, a `say --now`), so a turn cannot loop on it: the
  second 401 in a row is the answer and ends the step as a refusal.
- **An expired store credential is a usage error (exit 2) before any request.** The brief says to
  fail with the expiry time and the fix; failing *before* the request, rather than after a 401, is
  what keeps a token that cannot work off the wire at all.
- **`key_cmd` is named by its file name in messages and in `key_origin`.** A `key_cmd =
  ["C:/Users/someone/bin/getkey"]` would otherwise put a private path into `session_started` and
  into `kelir doctor`'s output; the repo's public-log rule and the brief's "no private paths" both
  apply. Only the program's own name is recorded.
- **The Go provider's `key_env` stays `KELIR_GO_API_KEY` in the config entry.** It is what the
  precedence list starts with *when set*; the store is the default that answers when it is not.
  `config::load` therefore stays pure (no process read, so `kelir doctor` and a unit test can load a
  config without starting a helper) and the resolution happens exactly once, at session start.
- **The session socket's trust boundary is the token, a per-job capability, and a signature on
  every status record.** SPEC said a request must carry the session token and that the session
  answers `bg`/`cancel`/`bg-spawn` only for jobs "it started or registered", where a
  `calls/<id>/<id>.status` file or a `commands/<id>/` directory counted as registration. That is not a
  boundary: every bash child holds the token by design (`KELIR_TOKEN`), and it can create either
  path itself (M5-A retro F8, STEER-7 review B1). Round 1 closed the socket (random ids, an
  in-memory registry, a capability per job); round 2 (steer7b review B1') found that the
  session's own `calls/` watcher still folded any `calls/<id>/<id>.status` for a registered id into the log,
  so a child could forge `bg_started`/`bg_settled` and a wake message from `job`, and could name
  any file in `out`. The earlier claims "files are never evidence" and "the model's own tools
  cannot impersonate a shim" were false and are withdrawn. Now **a status file is believed only if
  it carries an Ed25519 signature that verifies under the job's public key**: the session mints a
  key pair per job and per bash call, gives the private half to that job's shim over an inherited
  pipe (the capability and key are no longer in the shim's environment, which a same-user process
  reads: steer7b S-A), and records the public half in `bg_started.pubkey`. A bash call's id is
  `<seq>-<step>-<n>`, not a random id (steer7b S-B2): two sessions share those names, which is
  harmless because each session has its own `calls/`, registry and keys.
- **No secret ever leaves the session or the job's own shim (steer7fix3, steer7c review B1/B2).**
  Round 2 handed the per-job capability and signing key to the process that claimed the job, and
  `bg-spawn` for an existing id answered any token holder with them; both let a tool child sign
  records the session believed. Now the session starts every job's shim itself (`bg-spawn`, with
  the client's environment, cwd and command), gives it the key and capability on its stdin pipe
  and answers with the id only; `bg-spawn` naming an id is refused, `bg-claim` returns an
  acknowledgement, and `out` must be inside this session's own `calls/` directory. Costs: a job started by `kelir bg run` is
  parented to the session (not the tool child), and the shim reports itself (it holds the
  capability). Signed records carry a monotonic sequence number and a final copy in
  `calls/<id>/<id>.final`, which beats a replayed older record. The Windows shim also closes its process to
  same-user memory reads (Owner Rights DACL) and clears the key on exit; an elevated administrator
  with `SeDebugPrivilege`, or root, is still outside the boundary. Per-id refusal budgets
  (review nit) are not done: the budget stays shared (32 events per session).
- **No verb logs request args wholesale; the session pins what a spawn may choose (steer7fix4,
  steer7d review B1/S1/S2).** A refused `bg-spawn` wrote the caller's whole environment and the
  session token into `events.jsonl`. Now every verb logs a per-verb whitelist of fields
  (`verbs::loggable_args`) and a `bg-spawn` logs `dir`, `cwd` and a count of environment
  variables only. The session takes only `cmd`, `shell`, `cwd` and a filtered `env` from a spawn
  and sets the kind, the socket, the token and the job name itself, so a child cannot redirect the
  shim's report or ask for an unhardened shim; every shim that holds a key is hardened. The
  session process is hardened too (Windows Owner Rights DACL keeping terminate/set-quota/query/synchronize, because `taskkill` is refused without query;
  Linux `PR_SET_DUMPABLE=0`), which closes the same-user read of all job keys on Windows; on
  Linux it matters only where Yama is off. Still outside the boundary: SeDebugPrivilege, root,
  kernel debuggers, and rewriting `events.jsonl`. Tool children no longer inherit
  `OPENROUTER_API_KEY`/`KELIR_GO_API_KEY` (so a nested `kelir run` started from a bash call needs
  the key given on its command line; git, cargo and `kelir bg/ctl/view` are unaffected); a custom
  `key_env` variable is not scrubbed. `bg-claim` stays as a retired acknowledgement with its own
  budget (16) so it cannot starve `bg-spawn`. Deviation from the committed test
  `a_spawn_cannot_send_the_jobs_capability_to_an_address_the_caller_chose`: its "something must
  connect to the caller's listener" guard could only hold on the unfixed code, so it now asks
  that the spawned job really started and that nothing leaked.
- **What the boundary is, honestly.** It is other users, other sessions, stray processes and the
  model's own tools acting through the files and the socket kelir exposes. It is not same-user
  code that reads another process's memory (a debugger, `ReadProcessMemory`) or rewrites
  `events.jsonl`/the session directory on purpose: the session directory is the user's, the log
  is a plain file, and a forged `bg_started.pubkey` would be adopted by a resume. The token file
  is still written (`kelir ctl` needs it) and removed when the session ends.
- **`kelir bg ls|out|wait|cancel` do not verify.** They run in a terminal or a tool child, hold
  no key, and read files as a view; they never write the log, so a forged file can only mislead a
  reader that already had the rights to forge it. `kelir bg cancel` from a terminal writes an
  unsigned `cancelled`, which the session ignores; the cancelled job is then reported `lost` (the
  `cancel` verb through the session writes a signed status).
- **A resume adopts jobs from the log only, and an adopted job has no capability and no
  secret.** The registry is memory, so a resumed session rebuilds it from `bg_started` (which now
  carries the job's public key) and from the optional `tool_started.dir` (the call's `commands/`
  name). An adopted job answers `cancel` but never a `bg` report, and its status is verified under
  the logged public key, so a shim that outlived its session still settles with its real exit
  code. A job the log holds no key for (an older log, or a call that was never promoted) is
  reported `lost` once its file says it stopped. A status file left behind by a job nobody logged
  is still listed by `kelir bg ls` but never becomes an event.
- **`tool_started` grew an optional `dir`, and request lines are bounded.** A `tool_started` written
  by an older kelir has no `dir` and is read as a call whose job id a resume does not adopt (its
  `commands/` dir is still there; a `cancel` for it is refused after a resume, which is the safe
  side). The listener reads at most 64 KB and waits at most 10 s for a request line, so an
  unauthenticated peer cannot make the session hold a megabyte or a connection for as long as it
  likes (STEER-7 review N3).

## Provider-reported cost (2026-12-14)

P2C (2026-11-21) removed price-table estimates because the saved sessions had no
usable provider costs. Keep that rule for estimates, but record exact reported
cost when available:

- OpenRouter requests ask for `usage.include`; OpenCode Go and other compatible
  providers are read opportunistically when their usage response contains
  `cost`.
- Events store that amount as optional `cost_usd`. A resumed tally sums only
  reported values and exposes the number of requests that supplied one. Missing
  amounts stay unknown; old logs remain valid and are not repriced.
- `[prices]` and `warn_cost` remain removed. No model price table or inferred
  cost is used.

## Signed status and child links removed (P2A, 2026-11-21)

The rewrite drops the STEER-7 Ed25519 status signatures, per-job capabilities, per-child link
secrets and socket/pipe permission read-back (#12). Same-user processes cannot be kept out of a
harness that gives the model a real shell as that user, so those checks added complexity and keys
without holding a real boundary. What remains: a 256-bit per-session token required on every
socket request, owner-only state directories and socket/pipe creation, an owned-job check on
`bg`/`cancel`/`bg-spawn`, subtree checks in the child registry, and settle-once for each job id
(the bound on the original forged-report flood). Status files are plain JSON written atomically;
`bg_started` no longer carries `pubkey`, and a resume does not verify signatures.

`SystemRng::fill_bytes` panics when the OS has no entropy. The rewrite catches that panic and
returns an empty token/id: `Trust::create` and `Trust::mint_for` then refuse cleanly, so no
predictable fallback is ever used and an entropy-less platform fails to start instead of
minting a session. The emptiness guards in `src/trust.rs` are live on that path.
## The mouse wheel scrolls the transcript (FR-003, 2026-11-28)

FR-003 said "MUST NOT capture the mouse", and `docs/design/TUI-v2.md` §9 lists mouse capture
under "do not copy". The rule's reason still holds: a pane that captures all motion takes
drag-selection away from the terminal and turns every hover into an event. What it did not
account for is that a reader in a full-screen transcript reaches for the wheel, and with no
reporting at all the wheel went to the terminal, which does nothing inside the alternate
screen — so the most natural scroll gesture in the app was inert.

- **Only the wheel is reported.** The TUI asks for normal tracking (`?1000h`) plus SGR
  coordinates (`?1006h`), never `?1002`/`?1003` (drag and any-motion tracking). A terminal
  reports the wheel as a button event, which is why `?1000` is the minimum; motion is still
  never sent, and drag-selection stays the terminal's. Clicks that do arrive are ignored, and
  `keys::translate_mouse` returns `None` for everything but the two scroll directions.
- **It is released on every exit path**, next to bracketed paste and the kitty keyboard flag
  (`?1006l`/`?1000l` first, so a half-run teardown cannot leave the terminal reporting into
  the shell).
- **Herdr's own scrolling now yields to the pane while the app runs.** Herdr routes the wheel
  to its host scroll only while the pane reports no mouse modes; once the TUI asks for them,
  the pane gets the wheel — which is the point, and why the release on exit matters: outside
  `kelir tui`, the wheel belongs to Herdr and the terminal again.

A notch moves `WHEEL_ROWS` (3) rows, not a viewport: the wheel is a nudge, PageUp/PageDown
remain the page-sized step, and reaching the bottom resumes following.

## Built-in gates (rewrite P2B)

- The pushed hint moved out of `Session` into `src/gates/builtin/hint.rs`; the
  core keeps only the generic gate `context` path. `hint` is a Rust built-in
  behind the same `GateInput`/`GateAnswer` interface external gates use, with
  one instance per session held in the gate runner (state: the scored prompt
  seq and the resolved scorer).
- `prompt_submit` gates run before the human message is recorded, so the built-in
  takes its prompt from the gate input rather than the event log; the answer is
  held until that message exists and then appended through the same `source`
  append function as an external gate's `context`. Seq-based dedupe applies only
  when a matching user event exists (a gate run has no seq yet).
- A built-in's non-streaming scorer call uses its own `reqwest::Client` (the
  session client's stream future is `!Send`). `endpoint` overrides the base URL
  before the scorer is built; a foreign origin drops the key, as before.
- The hint catalogue scores skills only. MCP servers are named in the base
  prompt for the model to pull with `kelir mcp`; they are not candidates for
  the built-in scorer (this narrows the issue #13 wording "skills + MCP").
