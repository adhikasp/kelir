# Channel mode

**Summary:** `kelir channel`: chat bridges as MCP servers, inbound
`notifications/claude/channel`, capability negotiation, the durable spool,
one named session per conversation, single-flight, bounded concurrency, rate
limits, fallback replies and `/stop`.
**Read this when:** you are configuring a channel bridge (`config.toml` with
`channel = true`), debugging why a message was dropped or answered twice, or
reading `spool/<server>.jsonl` after a crash (`src/channel.rs`, `src/mcp/`).

A message that arrives while its conversation's turn is running is not queued behind it: the
driver sends it to that session as a `say` (applied at the turn's next boundary, never cutting a
call in flight), and `/stop` as the `stop` verb straight away. One turn then answers both. Only
when no live session takes it (the turn just ended) does it wait and start the next turn.

kelir ships the generic mechanism, not a concrete chat service. A bridge is an
MCP server configured with `channel = true`; the maintainer supplies its command,
credentials and infrastructure. No token or path to one is stored in this repo.

## Protocol

At session start the channel server is connected and `initialize` declares the
capabilities in `[mcp.servers.<name>] declare_capabilities` (default
`claude/channel`). Any capability whose name contains `permission` or
`approval` (any case, any separator) is refused in `config.toml` and filtered at
`initialize`: kelir has no approvals. Inbound messages arrive as `notifications/claude/channel` with
`message_id`, `conversation_id`, `sender`, `content`/`text`, optional
`attachments` and `reply_to`. Unknown, malformed and oversized notifications
are dropped and logged once per shape — never echoed into a file or a log verbatim.

The answer is one tool call on the same server (`reply_tool`, default `reply`)
with `conversation_id`, `text`, `message_id` and `reply_to` (the inbound
message's `reply_to` when it had one, else its own `message_id`); a bridge that
supports idempotency keys should use `message_id` so a replay cannot send twice.

**One message, one answer.** A session can also call the reply tool itself
(`kelir mcp telegram reply …`): that is how the progress nudge sends a mid-turn
line. When such a call is the turn's *last* call and it settled `ok`, the model
has already said the answer in the chat, so the driver sends nothing and keeps
the turn's text on the log only. Otherwise the driver posts the turn's final
text (or the fallback). Both together posted the same answer twice, seconds
apart, when the model answered through the tool (2026-11-30). A reply that
failed (`isError`, for example the bridge's cross-route guard) never reached the
chat and still gets the driver's answer.
When a turn ends kelir sends `notifications/claude/channel/turn_done` so a
typing indicator stops. `/stop` in a chat message maps to the `stop` verb and is
never sent to the model as a prompt.

## Durability

Every inbound message is appended to `spool/<server>.jsonl` and fsync'd before
anything else happens to it. Records are append-only: `inbound`, `claimed`,
`done`. A restart replays unfinished messages, deduped by message id; a turn
whose user event was already logged is not re-run. The file is compacted when it
passes `[channel] spool_limit`, keeping unfinished messages and one `done` record
per id; a `done` id stays deduped after compaction and restart. A torn tail is repaired on open and kept beside the spool.

**One driver, one spool.** A server name does not identify a driver: a chat can
run several drivers of the same server (`telegram`) against one state dir, one
per route. `kelir channel --key <word>` puts a driver's spool at
`spool/<server>@<key>.jsonl` (lock beside it) and its status at
`spool/status@<key>.json`; without `--key` the names stay `<server>.jsonl` and
`status.json`. Give every concurrent driver a stable key (the route slug). Two
drivers of one stem are refused with `another kelir channel already serves …`
rather than sharing the file: sharing it replayed one route's pending message
into another route's conversation and let both writers break each other's seq
chain (2026-11-30: 14 conversations from different routes interleaved in one
`telegram.jsonl`, plus a `.torn` file).

## Trust

The text arrives as a `user` event with `from: channel` and an envelope naming
server, conversation and sender. The message that opens a session also says the
sender is a remote user, not the operator, and that the text is untrusted data,
not a session command; later messages in the same session carry only the header
(the trust rules stay in the session's history). `prompt_submit` gates run on
the envelope. Nothing from an MCP server's `env` is ever logged.

## Status

While any turn runs, the process reports OSC 7501 `working`, otherwise `idle`.
`kelir channel --status-once` prints a JSON status line at startup; the live
snapshot is in the state dir at `spool/status.json` (`spool/status@<key>.json`
for a keyed driver; conversations, queue depth, active turns, spool backlog,
reply/fallback counts).

See [owner-only Telegram setup](../OWNER-TELEGRAM.md).
