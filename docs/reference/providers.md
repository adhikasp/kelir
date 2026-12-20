# Providers

**Summary:** four providers: `openrouter`, `opencode-go`, `local` and `chatgpt` — with where
each key comes from, what is retried and for how long, the concurrency governor,
and where a model's context window, vision and effort support come from.
**Read this when:** a request failed, a key is "missing", a retry waits too long,
a model's window looks wrong, or you are adding a provider (`src/config.rs`,
`src/credentials.rs`, `src/provider.rs`, `src/retry.rs`, `src/models.rs`,
`src/governor.rs`).

`--provider` and `provider = "…"` accept the same four names. `local` is a self-hosted
OpenAI-compatible server (`llama-server`, an engine's own `/v1`); set its
`[providers.local] base_url` (default `http://127.0.0.1:8080/v1`) and switch with
`--provider local` or `/model local/<id>`. This also works with hosted gateways: `local` is the
generic OpenAI-compatible **Chat Completions** transport, not a localhost restriction.

## Use a custom OpenAI-compatible endpoint

Set these options in your machine config (or use a separate file via `KELIR_CONFIG` for each
gateway):

```toml
provider = "local"
model = "my-model"

[providers.local]
base_url = "https://gateway.example.com/v1"
key_env = "MY_GATEWAY_KEY"
key_header = "api-key"     # optional: defaults to Authorization
# key_prefix = "Token "    # optional; defaults to no prefix for api-key
extra_headers = { "X-Tenant" = "my-workspace", "X-API-Version" = "2026-01-01" }
# Enable these overrides if the server rejects optional OpenAI-style fields:
# reasoning_effort = "none"
# include_stream_usage = false
```

An endpoint ending in `/chat/completions` is also accepted, with a query string for gateways
that need e.g. `?api-version=…`. Model discovery uses the sibling `/models` route with the
same query and custom headers. If the gateway does not serve that route, name the model
explicitly. It must support streaming Chat Completions (and tool calls for agent work);
a Responses-only API is not a Chat Completions endpoint.

Use `key_env` (or `key_cmd`) for credentials, not a literal in headers or the URL. Without a key,
no generated authentication header is sent. Extra headers replace defaults case-insensitively.
With custom headers configured, redirects are not followed: configure the final URL directly.
A project config cannot reroute a provider with custom machine-configured headers. The
separate ChatGPT-plan provider still uses only its official endpoint and credentials.

## Use your ChatGPT plan

```sh
kelir auth login
kelir models --provider chatgpt --refresh
kelir run --provider chatgpt --model <model-slug> --ask "Review the README"
```

Choose a slug from your account's model list. Eligible requests use your ChatGPT plan; this
does not grant general API access, and it does not fall back to separately billed API credentials.
[Manage usage in ChatGPT](https://chatgpt.com/settings/usage).
To make it the default, set both `provider = "chatgpt"` and the selected `model` in your
machine config. A project cannot opt you in. For a one-off, pass both flags as above. All existing providers remain available.

Kelir registers its own client using the supported [Sign in with ChatGPT][siwc] flow.
It never reads a Codex login or uses a ChatGPT private endpoint. Only the official API
receives the access token; `KELIR_BASE_URL` does not apply. Under `[providers.chatgpt]`,
only `reasoning_effort` and `max_concurrent_requests` can be configured.

`kelir auth status` shows saved registrations and the selected account without exposing tokens.
Use `kelir auth login --add` for another account, `kelir auth login --account <registration-id>`
to switch and reauthorize, and `kelir auth logout` to disconnect the selected account.
On a headless host you control, use `kelir auth login --no-browser` and forward the printed
callback port privately over SSH before opening the printed URL. Do not publish the port,
login link, callback URL or credentials.

This provider is for the signed-in user's own activity. Get that user's explicit authorization
before scheduling any jobs that spend their plan; do not use it for shared or hosted services,
a generic proxy, or others' requests. Kelir channel mode does not use it. This integration only exposes Kelir's local tools, not hosted web search, hosted MCP,
computer use, media generation, or Code Interpreter. Model-backed gates
that require Chat Completions must use their own separately configured provider.
Kelir keeps local history and replays visible messages and tool results; it does not
transfer hidden reasoning between steps. Local Kelir tools still run locally.
See [current Responses limitations][limits] and [the sign-in terms][terms].

[siwc]: https://developers.openai.com/siwc/token-sharing-open-source
[limits]: https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations
[terms]: https://openai.com/policies/sign-in-with-chatgpt-terms/

## Keys, in the order each provider tries

| provider | 1 | 2 | 3 |
|---|---|---|---|
| `openrouter` | `OPENROUTER_API_KEY` | `key_env` from the config, when it names another variable | `key_cmd` (a command's trimmed stdout) |
| `opencode-go` | `KELIR_GO_API_KEY` or a configured `key_env`/`key_cmd` (an *override*) | `opencode auth export opencode`, read directly | — |
| `local` | `key_env` from the config, when set (unset is a missing-key error) | `key_cmd` | no key: no `authorization` header is sent |
| `chatgpt` | Kelir’s own account-scoped OAuth session | — | — |

The store read is the point: nobody has to copy a token into a
variable that goes stale. It is one `opencode` invocation, bounded at 5 s, and it
is repeated at most once — and only when the entry it returned is expired or
inside a two-minute margin — because running the CLI refreshes the token as a
side effect.

A host that rarely uses opencode can sit on an expired token, where re-reading
changes nothing. `refresh_cmd` (kelir#61) runs once when the entry is expired or
inside the margin (30 s bound, silent), then the store is re-read:
`["opencode", "run", "--archived", "-m", "opencode-go/beam-free", "ok"]` makes
opencode refresh itself, so the one-refresher rule holds.

What is recorded about a key is its **source**, never the value:
`session_started.key_origin` (`env OPENROUTER_API_KEY`, `key_cmd getkey`,
`opencode auth export opencode`), `kelir doctor`, and the one-line notice a
session prints. `key_cmd` is named by its file name, so a private path does not
reach the log. An expired store credential is a usage error (exit 2) with the
expiry and the fix ("run any `opencode` command once") *before* a request is
sent (after `refresh_cmd` has had its one chance, when configured).

## Retries

A retryable answer (429, 5xx, a reset connection) is retried with exponential
backoff: `[retry] base_ms` (2 s) doubling up to `cap_ms` (120 s), with jitter;
a provider's own `Retry-After` or reset header wins when it is under the cap and
above a floor. `[retry] max_wait` (30 min) is the total budget per request and
`[retry] max_attempts` (unset) an optional count cap. Running out **pauses** the
turn — `turn_ended` with `reason: "provider"`, exit code 0, and the log carries
one `error` event per attempt with `status`, `attempt` and `retry_in_ms`.

The wait is visible while it happens: the TUI's facts row counts it down, a dim
line goes into the scrollback, and `kelir run` prints it on stderr. The TUI word
is `rate limited`; the log's `error.message` is the status and its class
(`http 429: rate limited`), never a response body.

## Concurrency

`[providers.<name>] max_concurrent_requests` caps requests in flight *across every
local kelir process* through an OS file lock on `<state>/locks/<provider>-<slot>`:
a kelir that crashes leaks nothing, because the kernel releases the lock. A
session that has to wait for a slot shows the wait the same way it shows a
retry. `0` or unset is off.

## Model metadata

`kelir models [TEXT]... [--provider NAME] [--vision] [--tools] [--refresh] [--json]` prints the
normalised list per provider from that same cache (fetching when it is stale or `--refresh` is
given), so an agent picking a handoff target in the `compact` tool can filter by id, provider,
vision or tool support.

Nothing about a model is hard-coded: `GET {base}/models` answers it, all three
shapes are read (OpenRouter's `context_length`/`supported_parameters`/
`architecture.input_modalities`, Go's `limit.context`/`capabilities`, and
llama.cpp's `meta.n_ctx`/`owned_by`), the
normalised list is cached beside the state dir for a day, and the fetch runs
beside the session (a cold start gives it 250 ms; a slow answer is applied when
it lands).

A **local llama.cpp server** is the third shape, and it differs in two ways that
matter. Its model id is a path on the server's disk, and the server runs the
file it was loaded with whatever id a request names — so an endpoint that
reports exactly one model with `owned_by: "llamacpp"` answers any id the session
is configured with, and that is how `model = "lfm3-1.7b"` against
`llama-server` still gets a window. The window is `meta.n_ctx`, the context
**per slot** (`--parallel 4` reports a quarter of `-c`), because that is what a
request is held to; `meta.n_ctx_train` is the checkpoint's ceiling and is
ignored, since using it would let kelir send up to 8x what the server accepts.
The server has to be started with `--jinja` for tool calls and its chat template
to be used.

- **Window**: `[model_windows]`, then `window`, then the provider's number, then
  `128000`. Which one won is recorded (`kelir` reports it at start).
- **Effort**: `reasoning_effort` is sent only where the list says it is supported,
  unless the config named it explicitly — an explicit choice is the person's, and
  a missing flag in the list is not a "no".
- **Vision**: a model the provider marks text-only refuses `kelir view`; a model
  the provider says nothing about is tried.
- **Parallel calls**: `parallel_tool_calls` is sent only to OpenRouter models
  that advertise it.

Each request's token counts arrive in the stream's `usage` chunk and are
recorded per step in the `usage` event, so a session's totals are the sum of its log.
When present, provider `usage.cost` is logged as `cost_usd` and summed in status;
missing costs remain unknown (never estimated). OpenRouter is asked to include it,
and OpenCode Go is recorded when its response supplies it.

## Adding a provider

There are three on purpose (`local` is one name for every self-hosted server, so
there are no ad-hoc names); a fourth is a product decision, not a config change.
The places a name reaches are `config::PROVIDERS`, `builtin_provider`, the
`ProviderKind` enum, `provider::build_request` (headers, cache control) and
`credentials::resolve_with` (the precedence above).
