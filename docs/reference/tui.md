# The TUI (keys, commands, states)

**Summary:** the interactive session (`kelir`, no subcommand) owns the
terminal's alternate screen: a full-screen workspace with an owned transcript, status, a composer and
context-sensitive key hints. Finished turns stay in the
app, every prompt and answer is reachable by scrolling, and the terminal's own
scrollback is left untouched.
**Read this when:** you are driving kelir by hand, or changing
`src/tui/`.

Code: `src/tui/mod.rs` (the loop), `src/tui/{app,view,keys,terminal}.rs` (the
owned transcript, painting, key translation and terminal setup),
`activity.rs` (the state machine), `theme.rs` (colours and glyphs),
`markdown/` (the renderer), `tools_view.rs` (tool lines and groups),
`attachments.rs` (images), `commands.rs` (`/` commands), `editor.rs` (the
buffer and its image chips).

## Areas

| area | what it holds |
|---|---|
| header (when space allows) | identifies the session or open panel |
| transcript (remaining rows) | the owned, reflowed transcript with speaker labels and low-emphasis tool rows; `PageUp`/`PageDown` and `Home`/`End` move through it, and a `N new lines` marker appears when output lands while the reader is away from the tail |
| state (1) | `● idle · ready`, `⠹ thinking 12s · waiting for the provider · esc stops`, … |
| editor (1+) | `› your message` with a cyan prompt marker; the text uses the terminal's normal reading colour. Long prompts wrap onto the next editor row (prompt only on the first row) and the editor **grows** with the wrapped text (up to a cap) so the whole message is visible; the window scrolls to keep the cursor visible |
| facts (1) | the session title (from the first prompt), `model · 1.5k tok` — steps and cache are not ambient |
| key hints (when space allows) | shows what Enter, Tab, Esc or End will do in the current context |
| completion (0–8) | the `/` popup, above the editor, taking its rows from the transcript |

The workspace is centered in very wide terminals to keep long lines readable.
The view reflows from its source entries on resize and keeps the same transcript
entry in view; no finished turn is written into the terminal's scrollback.
The kitty keyboard protocol, bracketed paste and raw mode are pushed on entry
and popped on exit.

## Leaving

The TUI enters the alternate buffer before its first frame and leaves it on
every exit (`/quit`, a double Ctrl-C, an error, a panic), so what it painted
never lands on the shell's own screen. Then the visible rows are cleared and one
line is printed: `resume: kelir tui --resume <id>`. `2J`, never `3J`: what was
on screen before the TUI is not ours to erase.

The session title (a short summary of the first prompt, a `session_title`
event) fills the facts row and is the terminal/OSC title, so a Herdr pane is
named after the session; before a first prompt, facts shows only model + tokens.

## The banner

The banner identifies the provider and working directory, followed by the step
cap when set and a `resumed …` line after a resume. An unused session quietly
invites the first message; the welcome is not part of the transcript. It carries **no** window line — that is not
ambient — and `state` reports `window`, `window_source` and `window_note` for
whoever asks. The one exception is a window that is **not** the provider's,
because that silently changes when the session compacts: a fallback (an offline
endpoint, a 401, a list that never landed) adds one dim line under `cwd`,
`window 128000 tokens (default) · the model list: offline`, or says it once as
`» window …` when it lands later or a `/model` swap changes it.

While the session waits to retry the provider (a retryable HTTP status) or for
a governor slot, the facts row shows the wait instead of the summary: `kelir
working · rate limited (429): retrying in 34 s, attempt 5, esc stops · 33 s
left`. The countdown is read from the wall clock on each tick, so it moves; a
slot wait has no deadline and shows its words only. A retry also turns the state
row `rate limited` (below); a slot wait leaves it on the work it was doing. The
wait is one dim line in the scrollback (`» rate limited (429): …`, same hint) and
an `error` event. Only the pane names the key: typed text is a `say` the model
receives, while Esc and Ctrl-C stop the turn and `/stop` ends it at a boundary.

## States (the state row)

| state | glyph | looks like |
|---|---|---|
| idle | `●` | `● idle · ready` — nothing animates, no wakeups |
| thinking | spinner | `⠹ thinking 12s · waiting for the provider · esc stops` |
| writing | spinner | `⠹ writing 7s · ~214 tok · esc stops` |
| running a tool | spinner | `⠹ running bash 12s · sleep 45 && echo done` |
| several tools | spinner | `⠹ running 3 tools 12s · bash: cargo test` |
| rate limited | spinner | `⠹ rate limited · 429 · retrying in 34 s · attempt 5 · esc stops` |
| paused | `⏸` | `⏸ paused · step cap 50 reached · say continue` |
| error | `✗` | `✗ error · provider 401 · say to retry` |

A turn that ends **paused** or **in error** keeps its row (with the step cap or
the provider's reason and the next action) and writes one outcome line
(`⏸ paused · 3 steps · 4.8k tok`, no timing); `done` ends on its prose and
`stopped` writes one line, both back to `● idle · ready`. The phase word lives
in the state row; the facts row names the title.

Spinner and elapsed time exist only while working. Herdr's OSC 7501 word comes
from the same state: thinking/writing/running/rate limited → `working`,
paused → `blocked`, error → `error`, done → `done`, idle → `idle`.

## Keys

| key | does |
|---|---|
| Enter | send; during a run it delivers at the next step |
| Alt-Enter, Shift-Enter, Ctrl-J | newline (the kitty protocol makes Shift-Enter survive nested terminals such as Herdr) |
| Esc | dismiss the command list or close the active panel before it can stop the turn |
| F1 | open/close the shortcut sheet without sending or clearing your draft |
| F2 | choose how to send while working; continue a paused run or review input after an error |
| Ctrl-C once | stop the turn; twice within 1 s quits (an open panel closes first) |
| Ctrl-F | find visible text in this session (case insensitive); Up/Down selects a result, Enter jumps, Esc cancels |
| Ctrl-O | inspect completed calls; Left/Right switch calls, Up/Down and PageUp/PageDown scroll, Esc closes |
| Ctrl-L | redraw |
| Ctrl-A / Ctrl-E | move to the start/end of the editor row |
| Ctrl-K / Ctrl-U | cut to end of line / clear |
| Ctrl-Backspace | delete the word before the cursor (a chip is one element) |
| Ctrl-Delete, Alt-Backspace | delete the word after the cursor |
| Alt-← / Alt-→ | move by one word |
| Ctrl-← / Ctrl-→ | move by one word (as Alt-←/→) |
| Alt-b / Alt-f | move by one word back/forward |
| Home / End | jump to the start/end of the transcript |
| PageUp / PageDown | scroll the transcript one viewport |
| wheel | scroll the transcript, 3 rows a notch |
| Ctrl-Y | copy the last answer (OSC 52) |
| Ctrl-Shift-Y | dump the whole transcript to `transcript.txt` in the session dir |
| Ctrl-V | paste the image on the clipboard as an `[image N]` chip (Wayland `wl-paste`, X11 `xclip`, macOS `pngpaste`) |
| Tab | accept the highlighted completion row |
| ↑ / ↓ | history (first line ↑, last line ↓); while the popup is open they walk it, and `Esc` closes it |
| Backspace on an image chip | removes the whole chip and deletes its file (a plain Backspace on text still deletes one character) |

## Using a session

- To steer a run, write a follow-up and press **F2**. Send it at the next step
  (the safe default), queue it until the current turn ends, or explicitly stop
  the running calls before sending it. The picker never sends when it opens;
  Enter confirms. If work ends while you choose, the draft stays in the composer.
- **Ctrl-F** searches the rows of the current transcript, including styled Markdown.
  It starts on the newest matching row. Enter jumps there and closes the search;
  Esc returns to the previous reading position. The prompt is never used as the
  search field. Use End after a jump to follow fresh output again.
- **Ctrl-O** opens the newest completed call. Browse earlier calls without putting
  their output in the transcript. The inspector reads only the saved tail and
  displays retained inline output when there is no output file.
- When paused, **F2** lets you send `continue` without consuming a draft.
  After an error, **F2** brings back the previous plain-text input if the composer is empty.
  Review or edit it; nothing is resent automatically.

## `/` commands

| command | does |
|---|---|
| `/stop [reason]` | stop the turn now |
| `/say-now <text>` (`/say_now`, `/now`) | stop the running calls, then send the message |
| `/later <text>` | queue a message for the end of the turn |
| `/model <p/m>` | swap provider/model for the rest of the session (Tab completes to any model the providers list). A bare `<model>` moves to the provider whose cached list names it: `/model tinsel-alpha` from a Go session runs `stealth/tinsel-alpha` on `openrouter`, and one `»` line says so |
| `/tools off\|on <name>` | disable or enable `bash`/`edit` |
| `/compact [focus]` | summarise the earlier context |
| `/expand n\|last` | append call `n`'s output here |
| `/new` | end this session cleanly and start a fresh one in the same place |
| `/skill <name> [path]` | load a skill's instructions into the context now (a discovered name, or a file the discovery missed) |
| `/help` (`/?`) | open the same scrollable shortcut sheet as F1; Esc returns to the composer |
| `/quit` (`/exit`) | end the session |

A call always prints one line, so there is no `/collapse`. A command with an invalid name or missing required argument stays in the composer so it can be corrected.

## Completion

A `/` in the first column opens a list above the editor: every command, then
every discovered skill, with its description; up to eight rows (fewer in a short pane), windowed
around the highlight (`▸`). `/skill ` narrows it to skills and `/model ` to the
provider's models, and Tab types just the name (for `/model`, the whole
`provider/model` target); any other argument (`/stop `) opens nothing. A model
row is `provider/model` with the metadata the provider published beside it —
`1M ctx · vision · tools · reasoning`, from the same `GET /models` answer the
context window comes from, cached on disk per endpoint, so the list is there
before a fetch answers. The match is a greedy
subsequence over the name (`/cmp` → `/compact`, `/mfc` → `monthly-finance-close`,
`/model sonnet` → the Sonnet rows), scored for a first character, a word start, a
camel hump, adjacency, and an exact name over a prefix over the initials; ties
keep catalogue order. Tab
accepts (the name and a space, never the usage's placeholder), ↑/↓ walk it
wrapping, Esc closes it and leaves the line, further typing re-searches, and
with no list open the keys are their usual ones. Same discovery as the prompt's
skill list: `src/tui/complete.rs`; the model rows come from
`src/features/models.rs` (`model_catalogue` in `src/core/session/util.rs`).

Tab types a target the session can run, not the characters typed: a bare model
name resolves the way a `model` verb does (the provider whose cached list names
it). When the current provider's list has never been fetched the swap does not
guess, and the one `»` line names the fully qualified `/model` to type.

## Spacing

A prompt echo, a run of tool lines, prose and the outcome line are separate
blocks with **one** blank row between them, never two; a reasoning-only step (an
empty assistant text between calls) is not prose and splits nothing. The human's
own words are cyan (ANSI 6) so a long session scans by what was asked — a palette
that remaps it light loses contrast, which is a reason to change the palette.

## Tool lines

A settled call is one dim line with a right-aligned verdict:
`  $ cargo test            ✗ exit 101 · 4.1 KB` (no duration: the transcript
is not a profiler). A failure is red, keeps its line and gains one dim tail
line with the last output line. A stopped call reads `⏹ cancelled`. A clean
call shows only its output size — no `ok` word: the line and its dim weight
already say it ran.

```
  $ cargo test                    ✗ exit 101 · 4.1 KB
    error[E0432]: unresolved import `foo`
  $ sleep 20                      ⏹ cancelled
  edit src/lib.rs                   1.2 KB
```

Every native tool call (`bash`, `edit`, `compact`) requires a short
`description` (one line, <= 120 chars): it is the head in every view — the
settled line, the live `⠹ …` row and headless output — instead of raw
arguments. The full arguments stay in the log. Otherwise `$ <command>`,
`edit <path>` or `compact <focus>`. Prose is the only default-weight text.

## Markdown

Assistant text is rendered: headings (no `#`), bold/italic/strike, inline code,
fenced code (dim gutter, language label, clipped not wrapped), nested and
ordered lists, task boxes, block quotes (bar on every wrapped row), tables
(boxed when they fit, `a | b | c` below 30 columns), links (text underlined,
` (url)` when different), rules, and raw HTML as literal text. Colours are the
16 ANSI ones; `NO_COLOR` keeps the attributes and the glyphs; `KELIR_ASCII=1`
or `TERM=dumb` uses ASCII for the glyphs the design note names (the spinner,
`●`, `⏸`, `✗`, `✓`, the bullets, the code gutter, the quote bar and the table
borders). The banner, the prompt `›`, the `»` of a verb reply and the ` · `
separators stay Unicode in both sets: they are decoration, not state, and
`NO_COLOR`/`KELIR_ASCII` exist to keep the *state* readable rather than to make
every byte ASCII.

A table cell **wraps** inside its column instead of being cut: a long
`description` fills the column over several rows and the record's other cells
are blank beside it, so nothing the model wrote is lost and the borders of
every column still line up. A glyph wider than the whole column (two columns
of CJK in a one-column cell) is the only thing clipped, because no wrap can
fit it. Below eight columns the row's text is wrapped as a paragraph.

Markdown is rendered **block by block as it streams**, and within a block **row
by row** wherever a row is already final: a fence commits each ended line and a
top-level list each ended item, keeping three lines live (a fence *inside* an item
is held with it — its indent is the item's), so a long block fills the scrollback
instead of ticking in three rows. A paragraph and a table wait for the block to
close: a paragraph's wrap depends on all of it, a boxed table's widths on every
row. A closed block is rendered once and its rows cached, so the work per delta
does not grow with the message. Nothing shown ever vanishes, and a loose item's
continuation paragraph keeps its indent with one blank row between paragraphs.

## Images

Paste or drag a path to an image file, or press `Ctrl-V` with an image on the
clipboard: it becomes a chip
`[image 1]` in the editor and the prompt carries
`[image: attachments/1-shot.png, 1280x720, 312 KB — run: kelir view attachments/1-shot.png]`.
The bytes are copied to `<session>/attachments/<n>-<name>.<ext>` (numbered in
the order they arrive); the model looks with the `kelir view` the pointer names
(see `docs/reference/cli.md`), which queues a `source` event (kind
`attachment`) at the tail of the conversation. Nothing earlier is edited, so the
provider's cached prefix stays byte-identical. The `user` event's
`attachments[]` lists the paths the pointers name.

Four ingresses, one result:

1. **A bracketed paste** of a path (`Event::Paste`, Unix): the chip appears as
   the paste arrives.
2. **A path typed as keystrokes** (a Windows terminal, where bracketed paste
   arrives as key events; also a drag and drop): the moment the text that ends
   at the cursor is a real image file, the same chip replaces it — so the chip,
   its reversed label and its one-Backspace removal behave the same on every
   platform. A partial path stays text until it is a file.
3. **`Ctrl-V`** for a clipboard that holds bytes rather than a path (a
   screenshot): the image is read through `wl-paste`, `xclip` or `pngpaste` off
   the UI thread, bounded at 2 s, and saved as `<n>-clipboard.<ext>`. The reader
   is an ordinary helper of `src/sys/runner.rs`: the scrubbed environment plus
   only the display variables a clipboard tool needs (`DISPLAY`,
   `WAYLAND_DISPLAY`, `XAUTHORITY`), stdout capped at the 10 MB paste limit, its
   tree killed at the bound. A clipboard with no image leaves the state row
   saying so. Not on Windows yet.
4. **`kelir view <path>`** from any shell for an image the prompt did not name.

The format is read from the bytes, not the name (`png`, `jpg`, `gif`, `webp`),
so a text file named `fake.png` makes no chip — nothing promises an image the
tool would refuse. Also, when the image is sent, its `data:` media type is the
sniffed format, never the extension.

Backspace on a chip removes the chip and its saved file; a chip that was sent is
the model's pointer and its file stays. `kelir view` refuses a file whose bytes
are not an image (signature and header are read, not the extension) and refuses
a model the provider marks as text-only, in both cases without touching the
conversation.
