<h1 align="center">Kelir</h1>

<p align="center"><strong>A small coding-agent harness built for the next model, not the last one.</strong></p>

<p align="center">
  <a href="https://github.com/adhikasp/kelir/releases/latest">Download Kelir</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/reference/">Documentation</a>
</p>

Give a capable model a task, your project context, and a real shell. Let it decide
how to do the work.

Kelir is a small Rust harness for terminal coding agents. The model gets three
built-in tools: `bash`, `edit`, and `compact`. It can read a file with the shell,
follow a lead with `rg`, or run the project's tests without being handed a
separate tool for every move. There's no required planning phase. The base
prompt, project instructions, and skills are text you can change as models
improve.

<p align="center">
  <img src="docs/assets/session.svg" width="816" alt="A Kelir terminal session. Given one prompt, Kelir reads the retry helper and tests, reproduces the bug, edits the helper, and reruns the tests.">
  <br>
  <sub>The prompt sets the goal, not the steps. Captured in Kelir v0.5.3 with scripted model replies and real shell commands, an edit, and three passing tests.</sub>
</p>

## What the harness does

- **Give the model useful context without stuffing the prompt.** Keep a stable
  tool list and discover skills, CLIs, and MCP tools as needed. New inputs can
  arrive at the end of the conversation so compatible providers can reuse the
  cached prefix. Large tool outputs stay on disk instead of taking over the
  context window. [Instructions and skills](docs/reference/sources-and-skills.md)
- **Keep work recoverable.** Sessions live in append-only JSONL logs. Resume
  from the log, inspect full tool output. An interrupted command with an unknown outcome isn't
  silently rerun. [How sessions work](docs/reference/files.md)
- **Handle long jobs and coordination.** Long shell commands can become
  background jobs rather than getting killed at the time limit. Kelir can run
  child sessions, and live sessions on the same machine can message each other
  with `kelir ctl <session> say`. [Background jobs](docs/reference/verbs.md) ·
  [Child sessions](docs/reference/children.md)
- **Put policy in your hands.** Optional gates enforce the rules you choose.
  They aren't an OS sandbox, and Kelir has no built-in approval prompts.
  [Gates](docs/reference/gates.md) · [Security model](SECURITY.md)

> In Javanese shadow puppetry (*wayang kulit*), the *kelir* is the screen the
> shadows fall on. That's the harness: it makes the work visible without
> deciding how the performance goes.

## Quick start

Already have a ChatGPT plan? [Sign in from Kelir](docs/reference/providers.md#use-your-chatgpt-plan)
and use an eligible model without managing a separate API key. Kelir still runs the agent;
ChatGPT provides the model.

Get a prebuilt binary from the [latest release](https://github.com/adhikasp/kelir/releases/latest),
or use an installer. It checks the download against the release's SHA-256 checksum.
On Windows, install Git for Windows for Bash.

**Linux (x86-64 and ARM64) or macOS (Apple silicon)**

```sh
curl -fsSL https://raw.githubusercontent.com/adhikasp/kelir/main/scripts/install.sh | sh
```

**Windows (x86-64, PowerShell)**

```powershell
irm https://raw.githubusercontent.com/adhikasp/kelir/main/scripts/install.ps1 | iex
```

Building from source? In a checkout, run `cargo install --path . --locked`.
The stable compiler is pinned in [`rust-toolchain.toml`](rust-toolchain.toml).
Use the installers above for the latest published binary.
To verify a downloaded archive's build provenance, run
`gh attestation verify <archive> -R adhikasp/kelir`.

In a project directory, choose a provider:

| Provider | Start with |
| --- | --- |
| **OpenRouter** (default) | Set `OPENROUTER_API_KEY` in your environment, then run `kelir`. |
| **OpenCode Go** | If you're signed in to OpenCode Go, run `kelir --provider opencode-go --model <model-id>`. Kelir can reuse that credential. |
| **Local model** | Point `[providers.local].base_url` at an OpenAI-compatible endpoint, then run `kelir --provider local --model <model-id>`. |

See [provider setup](docs/reference/providers.md) for endpoints, model selection,
and credential commands. `kelir doctor` tells you where credentials come from
without printing them.

> [!IMPORTANT]
> Kelir runs commands and edits files with your permissions. It is not a
> sandbox and does not prompt for approval. Start in a workspace you trust,
> and use a container or a restricted account when you need isolation.
> See the [security model](SECURITY.md).

## Use it in the terminal or from scripts

Run `kelir` in your project to start an interactive session. Use the searchable
`/model` picker to switch models, or open a second shell to observe and steer a run:

```sh
kelir ls
kelir ctl latest say "Keep the public API unchanged."
kelir attach latest --follow
kelir state --follow          # what every session is doing, as JSON lines for your own tools
```

Use the session ID instead of `latest` when several sessions are open.
Press **F1** in the TUI for shortcuts, **Ctrl+F** to find a message, or
**Ctrl+O** to inspect tool output. To run without the TUI, use
`kelir run "make the flaky test deterministic"`; add `--json` to stream events
to another program. To reopen a session, use `kelir --resume <session>`.

## Go deeper

| I want to… | Start here |
| --- | --- |
| Use my own instructions and skills | [`AGENTS.md`, skills, and memory](docs/reference/sources-and-skills.md) |
| Connect tools or enforce a project rule | [MCP](docs/reference/mcp.md) · [Gates](docs/reference/gates.md) · [Gate examples](examples/gates/) |
| Run longer jobs without babysitting a terminal | [Background jobs and steering](docs/reference/verbs.md) · [Child sessions](docs/reference/children.md) · [Scheduled jobs](docs/reference/jobs.md) |
| Connect an external chat interface | [Channel bridges](docs/reference/channels.md) |
| Understand the design | [Specification](docs/SPEC.md) · [Deviations from it](docs/DEVIATIONS.md) |

The reference also ships in the binary: try `kelir docs` or `kelir docs tui`.
For recent changes, see the [changelog](CHANGELOG.md). To help build it, see
[Contributing](CONTRIBUTING.md).

[MIT license](LICENSE-MIT).
