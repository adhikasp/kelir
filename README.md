<h1 align="center">Kelir</h1>

<p align="center"><strong>Let the agent work. Steer it without starting over.</strong></p>

<p align="center">
  <a href="https://github.com/adhikasp/kelir/releases/latest">Download Kelir</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/reference/">Documentation</a>
</p>

Kelir is a terminal coding agent you can steer from another shell. Let it work on a fix,
send a correction while the tests are running, and come back to the same session later.
It ships as a single Rust binary for Linux, macOS, and Windows.

<p align="center">
  <img src="docs/assets/session.svg" width="816" alt="The Kelir terminal: the user asks for a retry bug fix, then sends a follow-up while Kelir works. Kelir reproduces the failure, edits the helper, and verifies all three tests pass.">
  <br>
  <sub>Kelir v0.5.3 in a real terminal. The model replies are scripted; the edit, steering, and tests actually ran.</sub>
</p>

## What makes it different?

- **Change course mid-run.** Type a follow-up without stopping the work, or use
  `kelir ctl` from another terminal. Watch with `kelir attach`, stop a turn without
  ending the session, or switch models with the searchable `/model` picker.
  Other Kelir sessions on the same machine can message it through `kelir peer`.
- **Pick up where you left off.** The session is an append-only JSONL log, not
  just the text on screen. Resume from it, inspect full tool output, or use
  `kelir observe` to see the model's next request. If Kelir can't tell whether an
  interrupted command finished, it marks the outcome unknown instead of silently
  running it again. [How sessions work](docs/reference/files.md)
- **Give the model a real shell, not a menu of shell commands.** Kelir exposes
  just three built-in tools: `bash`, `edit`, and `compact`. The model finds CLIs
  and MCP tools when it needs them. Instructions, skills, and optional policy
  gates are files or scripts you control.

> In Javanese shadow puppetry (*wayang kulit*), the *kelir* is the screen the
> shadows fall on. The harness has the same job: make the work visible and stay
> out of the way.

## Quick start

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

Already on Rust? `cargo +nightly install kelir --locked` installs from
[crates.io](https://crates.io/crates/kelir). For the repository's exact toolchain,
see [`rust-toolchain.toml`](rust-toolchain.toml).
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

## Try it from two terminals

Start `kelir` and give it a task. While it's working, run this in another shell:

```sh
kelir ls
kelir ctl latest say "Keep the public API unchanged."
kelir attach latest --follow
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
| Understand the design | [Specification](docs/SPEC.md) · [Development notes](docs/retros/) |

The reference also ships in the binary: try `kelir docs` or `kelir docs tui`.
For recent changes, see the [changelog](CHANGELOG.md). To help build it, see
[Contributing](CONTRIBUTING.md).

[MIT license](LICENSE-MIT).
