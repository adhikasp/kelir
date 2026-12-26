# Gates: allow, deny or rewrite at six events

**Summary:** a gate is an executable kelir runs at a named event; it reads the
event as JSON on stdin and may answer `allow`, `deny` or `rewrite` as JSON on
stdout. How to declare
one, what each event sends and accepts, the fail-open rule, the environment a
gate gets, and the six example gates.
**Read this when:** you want a veto, a nudge or a side effect (pull, commit,
check a file) around a session, or a `gate` event in a log needs explaining
(`src/features/gates/`; the core calls it from `src/core/features/gates.rs`).

Nothing is enabled by default. Opinions live in gates, not in the core.

**Trust.** A gate is code that runs as you. Gates from your own machine config
(and `--config`/`KELIR_CONFIG`) always run. Gates a *project* brings (its
`.kelir/config.toml` `[gates]`, and a skill under `.kelir/skills` or
`.claude/skills` that binds one with `kelir-gate`) run only in a **trusted
project**: list its directory in the machine config's `trusted_projects` (a
directory covers everything under it), or set `KELIR_TRUST_PROJECT=1` for one
run. Otherwise they are skipped, each with an `error` event (`where` `gate`,
"not started: this project is not trusted"). A project config cannot trust itself (`trusted_projects` there
is ignored with a warning).

## Declaring a gate

1. **`[gates]` in `config.toml`** (the machine config's gates and the project's
   are both kept, in that order; the project's need trust, see above). Each key is an event name; the value is
   a command string, a table, or a list of either:

   ```toml
   [gates]
   turn_end = "python /path/to/verify_before_claim.py"
   session_end = ["sh /path/commit.sh", "sh /path/push.sh"]
   before_tool = [
     { name = "no-rm", command = "python /path/no_rm.py", tools = ["bash"] },
   ]
   after_tool = { command = "python /path/note_check.py", tools = ["edit"], env = { CHECKER = "mdl" } }
   ```

   Table keys: `command` (required), `name` (letters, digits, `-_.`; default is
   the stem of the command's last path), `tools` (also `tool`; `before_tool` and
   `after_tool` only; names, `mcp:<server>` for every tool of a server, or a
   trailing `*` prefix), `env` (extra variables, strings). A repeated name gets
   `-2`, `-3`. The command runs through the configured `shell`, so `.cmd` and
   `.ps1` gates work with a `cmd.exe` or PowerShell shell.

2. **A skill's `scripts/` file**, bound by the skill's front matter:

   ```yaml
   ---
   name: verify
   description: block unverified claims
   metadata: {kelir-gate: turn_end}
   ---
   ```

   `kelir-gate: <event>` binds `scripts/<event>.*`, else `scripts/gate.*`, else
   the only file in `scripts/`. `kelir-gate: turn_end=scripts/check.py;
   after_tool=scripts/note.py` names the files (they must stay inside the skill
   directory). The interpreter follows the extension (`.py` python, `.sh` bash,
   `.js` node, `.ps1` PowerShell, `.cmd`/`.bat` cmd). The gate is named
   `<skill>.<event>`. A project skill's gate needs the project to be trusted.

3. **An inline command string**: the string form of (1).

## The six events

| event | stdin carries (besides the session fields) | `deny` means | `rewrite` replaces (`input`) |
|---|---|---|---|
| `session_start` | `provider`, `model`, `resumed` | nothing (side effects only) | nothing |
| `prompt_submit` | `text`, `from` (`tui`, `ctl`, `cli`, `channel`) | the prompt is dropped, with the reason shown to the person | `{"text": …}` the prompt |
| `before_tool` | `tool`, `call_id`, `input` | the call returns `denied by gate <name>: <reason>` (outcome `denied`) | the call's input object |
| `after_tool` | `tool`, `call_id`, `input`, `result`, `outcome`, `exit_code`, `out_path` | nothing | `{"result": …}` replaces what the model reads; `{"note": …}` appends `[gate <name>] …` |
| `turn_end` | `final_text`, `tool_calls`, `steps`, `blocked`, `blocked_gates` | the turn continues with the reason as a message from `gate`; **blocks at most once per turn** unless the gate raised its own budget (`max_denies`), which is per gate | `{"text": …}` the final text |
| `session_end` | `reason` | nothing | nothing |

`tool` is the native name (`bash`, `edit`, `compact`) or `mcp:<server>.<tool>`
for a call made through `kelir mcp`. `after_tool` runs only for a call that ran
and finished (`ok`/`error`), and a rewritten result is cut to `spill_limit`.
`prompt_submit` sees human prompts (the command-line task, the TUI, `ctl say`),
never a job wake-up or a gate's own message. A command-line task a gate drops
ends a one-shot run with exit 1 (session ended `denied`); a TUI waits for the
next message.

Every stdin document also carries `event`, `session`, `session_dir`, `log` (the
path of `events.jsonl`), `cwd` and `turn`.

## The answer

One JSON object on stdout: `{"decision": "allow|deny|rewrite", "reason": "…",
"input": {…}, "context": "…", "kind": "…"}`. Empty output is `allow` (a
side-effect gate prints nothing). `reason` is kept to 2000 characters. Several
gates at one event run in declaration order; each sees the previous rewrite;
the first `deny` (where deny means something) ends the chain.

`context` (optional, at most 32 KiB) is extra text the gate contributes: kelir
appends it as a `source` event of kind `kind` (default `gate`) **after** the
user message at `prompt_submit`, and at the tail otherwise, so the cached
prefix is unchanged. `usage` (optional object with `prompt_tokens`,
`completion_tokens`, `cached_tokens`, `cache_write_tokens`) is recorded as a
`usage` event of the gate's name, for a gate that made its own provider call.

## Fail open

A gate that cannot start, exits non-zero, runs past **30 s**, prints something
that is not one decision object, prints more than 1 MiB, or rewrites with the
wrong shape is **allowed**, with the cause in the run's `error`. A timed-out
gate's whole tree is killed (Windows: its Job Object; Unix: its process group
and descendants, re-swept with every process still carrying the run's
`KELIR_GATE_RUN` token, which finds one that detached, until none is left);
none leaves a process behind or opens a console window. If
kelir is killed mid-gate, the `kelir gate-guard` started beside the gate notices
within about 0.2 s and kills its tree (Unix): a hard kill runs no cleanup in the
dead process, which is why `gate-guard` is a hidden subcommand. The token sweep
reads `/proc` on Linux and `ps` on macOS; a gate that clears its environment
before detaching escapes it, and one that crosses `ssh` or a container boundary
is out of reach. While a gate runs the session waits, so a `stop` is read when
the gate ends (at most 30 s).

## Limits: a gate cannot multiply

At most **8** gate processes are alive in one kelir process at any moment; a run
past that is skipped and logged (`error: 8 gates are already running; this run was
skipped`), never queued or retried. A spawn failure is one `gate` event with `error`,
never a retry. A kelir started by a gate (it inherits `KELIR_GATE_EVENT`) runs **no
gates**: a gate never triggers gates. An empty command is a config error at load.

**Child sessions** (`kelir run --child`) run the same gates with their
own session directory, their own `gate` events, and the same scrubbed environment. The
cap is per process, so a child is limited to **2** live gate processes (the root keeps
8): 8 + 16 x 2 = **40** for a whole tree. A prompt a parent hands to a child (`from`
`parent`) is not a human prompt and meets no `prompt_submit` gate.

## What a gate's environment holds

An allow-list, not a copy: `PATH`, the home/temp/system variables, locale,
proxy and CA variables (the same list an MCP server gets) and `SSH_AUTH_SOCK`,
then `KELIR_SESSION_DIR`, `KELIR_GATE_EVENT`, `KELIR_GATE_NAME`, `KELIR_GATE_RUN`
(a per-run token kelir uses to find leftovers; leave it alone), then the
gate's own `env` table. **No** `KELIR_TOKEN`, **no** `KELIR_SOCK`, no provider
key, no `key_env` variable. A gate that needs a secret is given it in its own
`env` table, explicitly.

## What is logged

A `gate` event (`gate`, `event`, `decision`, `reason`, `ms`, `rewritten?`,
`error?`) for each run that changed something: a `deny`, a `rewrite`, or a gate
that failed and was let through. A gate that ran and allowed leaves nothing in
the log. A rewritten input is in the `call_started`/`call_settled`, `user` or
`turn_ended` event that used it. `kelir ctl <session> status` carries
`declared`, `denied`, `rewritten`, `failed_open` and the `last` one.

## The example gates (`examples/gates/`)

Generic scripts to copy; none is enabled by default. Python 3, standard
library only.

| file | event | what it does |
|---|---|---|
| `verify_before_claim.py` | `turn_end` | denies a final answer that hedges ("probably", "I think", "from memory") when no tool ran that turn; asks for one check, once |
| `note_check.py` | `after_tool` on `edit` | runs the checker named in the gate's `env` table (`NOTE_CHECK_CMD`) over the edited file and appends its output as a note |
| `git_sync.py` | `session_start`, `session_end` | `git pull --ff-only` at start; at end commits **tracked** changes only (`git add -u`) and pushes. `GIT_SYNC_ADD_NEW = "1"` also stages new files; a secret-like name (`.env*`, `*.pem`, `*.key`, `id_rsa*`, `credentials*`, `*secret*`) refuses the whole commit; `GIT_SYNC_DRY_RUN = "1"` only prints what it would do; `GIT_SYNC_PUSH = "0"` turns the push off; never forces. All in the gate's `env` table |
| `numbered_answers.py` | `prompt_submit` | turns "do 1,4" into the text of items 1 and 4 of the last numbered list in the log |
| `load_project_agents.py` | `before_tool` on `edit`/`bash` | first call touching a repo whose `AGENTS.md` wasn't loaded is denied with a read instruction; `PROJECT_ROOT` (or `KELIR_AGENTS_REPO`) in the gate's `env` names it; once per session |
| `timebox.py` | `turn_end` | keeps a turn going until the time the prompt gave it is used; see below |

### A turn with a clock does not end early

"You have 30 minutes" in a prompt starts a clock. While it runs, `timebox.py`
denies the end of the turn and says what to do with the time left; when it has
run out, or the work is finished, the turn ends.

```toml
[gates]
turn_end = [
  { name = "timebox",
    command = "python3 /path/to/timebox.py --model perplexity/pplx-decider-flash-v1.3:free --key-cmd 'cat ~/.config/openrouter.key'" },
]
```

- **`--max-denies`** (10) is how often one turn may be kept open. The script sends
  it as `max_denies`; without that a gate blocks a turn's end once.
- **The clock** comes from the turn's human messages (`from` `tui`, `ctl`,
  `cli` or `channel`, after the last `turn_ended`) and starts at the message
  that set it, so a later "also check X" does not restart it.
- **With `--model`** one call to a decision model says which message sets the
  clock, how long it is, whether stopping now is reasonable, and which `--move`
  helps most. Without it, or when the call fails, the clock is read from the
  words: "you have 30 minutes" counts, "the first 1 minute 30s" does not.
- **A finished job ends early** once a quarter of the time has run and the model
  is confident the work is done.

`--help` lists every option.

### Reading a repo's instructions when the session starts elsewhere

kelir walks up from the session cwd for `AGENTS.md`/`CLAUDE.md`; it does not
re-scan when a tool targets another repo. `load_project_agents.py` checks the
session log (`session_started` `sources[]` plus its own deny marker): the first
`edit`/`bash` touching `PROJECT_ROOT` is denied with a `cat` instruction, later
calls pass; read-only bash (`cat`, `rg`, `head`, ...) is never denied.

```toml
[gates]
before_tool = [
  { name = "load-project-agents", tools = ["edit", "bash"],
    command = "python3 /path/to/load_project_agents.py",
    env = { PROJECT_ROOT = "/path/to/the/code/repo" } },
]
```

`PROJECT_ROOT` must be in the gate's `env`: gates get a scrubbed environment.
Sessions started in the repo already load its instructions and are left alone.

## A gate that talks to its own session

A gate that runs `kelir ctl <this session> say ...` stalls: the session reads verbs
only after the gate ends, so the call waits out the gate's 30 s timeout, and the
message is then delivered (and gated) as a human prompt. Write to a file, or
return `rewrite`, instead.

## Testing a gate by hand

```sh
echo '{"event":"turn_end","final_text":"probably fine","tool_calls":0}' \
  | python examples/gates/verify_before_claim.py
```
