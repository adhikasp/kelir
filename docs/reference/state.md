# Session state: `kelir state`

**Summary:** one JSON line per session that says what it is doing now: its state, turn, last
answer, jobs, title and process. `--follow` prints a new line each time something changes.
**Read this when:** a program (an app, a bot, a dashboard) has to know whether a session is busy,
what it last answered or which jobs it left; do not parse `events.jsonl` for that.
**Source:** `src/features/state/`, `src/cli/state.rs:run`.

```text
kelir state [SESSION…] [--all] [--follow]
```

- Without `SESSION`: every session with a live process or a running job. `--all` adds the rest.
- `SESSION` is a name, an id, a unique part of an id, or `latest`; it is printed whatever its state.
  An unknown one exits 1.
- It reads files and asks the system about processes. It never talks to the session, so a busy or
  stuck one answers as fast as any other, and no config or key is needed.

## The line

```json
{"v":1,"id":"ses_…","name":"nightly","parent":null,"depth":0,"kind":"session","cwd":"/work",
 "provider":"openrouter","model":"m","title":"Fix the tests","task":"fix the failing tests",
 "started":"…","updated":"…","state":"running","outcome":null,"pid":4242,
 "turn":{"n":3,"origin":"channel","text":"and the docs","started":"…","steps":2},
 "last":{"n":2,"outcome":"done","reason":null,"final_text":"All green.","ended":"…"},
 "jobs":[{"id":"b7","cmd":"cargo watch","started":"…","pid":4300,"left_behind":false}],
 "error":null,"steps":19,"tokens":81234,"context":40210,"cache_hit_ratio":0.93}
```

| field | meaning |
|---|---|
| `v` | version of this format; it goes up when a field changes its meaning or goes away, not when one is added |
| `id`, `name`, `parent`, `depth`, `kind` | who it is; `kind` is `session` or `child`, `name` comes from `--name` |
| `cwd`, `provider`, `model` | where it works and what it last asked |
| `title`, `task` | the last title it was given; the first line of its first message |
| `started`, `updated` | time of the first and of the last event |
| `state` | `running`, `idle`, `ended` or `crashed`, see below |
| `outcome` | how it came out: that of the last turn, or for a child that is gone what its parent recorded (`null` until the parent has its answer); `null` while `running` or `crashed` |
| `pid` | its process, `null` when it has none |
| `turn` | the turn under way: number, `origin` (the `from` of its message), text, start, steps; else `null` |
| `last` | the last finished turn; `final_text` is a string, or `{path, preview}` when it was too long for the log |
| `jobs` | background jobs still running; `left_behind` when the session they belong to is gone |
| `error` | the last error since the current turn began: `where`, `message` |
| `steps`, `tokens`, `context`, `cache_hit_ratio` | model steps, tokens used in all, tokens in the last request, share read from the cache |

| state | process | turn |
|---|---|---|
| `running` | alive | under way |
| `idle` | alive | none; it waits for a message |
| `ended` | gone | none, or its parent recorded how it ended |
| `crashed` | gone | was under way, and nothing says why |

## `--follow`

The first lines are those the command prints without it. After that a session is printed again, whole,
whenever its line changes, a new session as soon as its log exists. Changes are looked for twice a
second. The command ends when its reader closes the pipe. Keep the last line per `id`: it is
the whole state.

```sh
kelir state --follow | jq --unbuffered -r 'select(.state=="idle") | "\(.id) \(.last.outcome)"'
```

What it learned from a log is kept beside it in `state.json`, so that a long log is not read twice.
That file is a cache with no promised form; delete it freely.
