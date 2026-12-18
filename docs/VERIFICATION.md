# Verifying production policies

`log::resume::unsettled` classifies the tool calls in a readable session log.
It interns provider ids by string equality and uses the planner in
`src/log/resume/policy.rs` for each request, start and settlement. The planner
is regular Rust in the application. Its Verus specifications are in marked
comments. The verification script enables those annotations around the same
executable body; there is no second copy of the planner or runtime Verus
dependency.

## What is proved

For any finite pending slice and id, without a bound on the number of entries:

- A request appends a new unstarted occurrence.
- A start marks the earliest matching unstarted occurrence, or appends a
  started occurrence if there is none.
- A settlement removes the earliest matching occurrence or does nothing if
  none is pending. It cannot create a pending occurrence.
- An index selected by the planner is in bounds, and the search terminates.

This preserves the existing semantics when provider ids repeat; it does not
assume ids are globally unique. The adapter test covers reused ids with
interleaved calls, an unmatched settlement, and the empty pending list after
the remaining settlements.

## Where the proof stops

The proof covers the planner, not parsing, interning, applying the actions,
filesystem durability, the shell, or a provider's response. The application
uses the pending list to decide which calls get an unknown-outcome record on
resume. The existing binary-level crash tests in
`tests/it/resume_crash.rs` exercise that wiring; they are still needed. No
exactly-once claim is made for an external side effect or for a newly requested
call, and a record lost before it becomes durable is not recoverable by proof.

## Retry jitter

The production code in `src/provider/retry/timing.rs` is verified over all
`u64` samples and ceilings. The result is in the inclusive range from zero to
the ceiling and equals the mathematical remainder modulo ceiling plus one. When the ceiling is
`u64::MAX`, every sample already fits; calculating `ceiling + 1` would
overflow. Verus rejected the old modulo expression, and an actual Kelir run
against a local mock 503 reproduced the panic using a large allowed backoff
configuration. The fixed arithmetic does not change normal schedules, budget
handling, or `Retry-After` policy.

## Findings and coverage

The following regressions were reproduced in Kelir before their fixes. The
contracts check the same Rust helpers the application builds; regression tests
check the adapters and the user-visible behavior. The full parser/TUI and Rust
standard library are not verified.

| Finding | Coverage |
| --- | --- |
| 1. A saturated retry ceiling could overflow on the first unhinted 503. | Verus rejected the old addition; real-binary retry regression. |
| 2. HTTP dates could silently wrap an impossible day to a valid one. | Day validation is proved; parser regression. |
| 3. Provider usage accumulation could panic or wrap instead of saturating. | Exact saturating sum is proved; tally regression. |
| 4. Truncated WebP headers could panic while reading dimensions. | Complete-field guard is proved; both truncated variants are tested. |
| 5. Help showed an inverted `1–0` line range in a one-row pane. | Valid display range or no range is proved; terminal-buffer regression. |
| 6. Narrow Markdown tables dropped entire columns. | Contiguous, progressing group bounds are proved; rendered-table regression. |
| 7. Tool output discarded a whole line when the byte window already started on a newline boundary. | Tail bound and preservation of an aligned start are proved; output regression. |
| 8. A clipped styled prefix skipped a wide glyph and drew text from a later span. | No skipping past the first glyph outside the width budget is proved; styled-prefix regression. |
| 9. A huge Go-style reset duration could panic before the cap was applied. | Regression-tested; floating-point conversion is outside the proof. |
| 10. Unicode lowercasing could shift byte offsets and hide an English timebox cue. | ASCII-only fold contract; Unicode prompt regression. |
| 11. Go durations rejected the two Unicode microsecond spellings. | Exact bounded UTF-8 unit match is proved; parser regressions. |

## Running the checks

CI uses the same verification workflow for PRs, main builds and release
builds. A proof failure stops those builds. For local work on Linux x86-64:

```sh
verus="$(bash scripts/install-verus.sh /path/to/new-verus-directory)"
bash scripts/verify-policies.sh "$verus"
cargo test --lib verus_hunt
cargo test --test it tui_render::
cargo test --test it providers_retry::
```

The lock file `scripts/verus.lock` pins the official archive and checksum.
`rust-toolchain.toml` pins the same stable compiler for Kelir and Verus. The
installer leaves the developer's default compiler alone.
Verus uses `--no-cheating`; it checks the marked contracts and ordinary Rust in
the real source files. The verification gate runs on Linux before the CI and release matrices start;
macOS and Windows builds do not install Verus.
