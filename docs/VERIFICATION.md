# Verifying crash recovery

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

## Running the checks

The GitHub Actions job **Verus recovery policy** runs on PRs and pushes to
`main`. Its pinned verifier distribution, SHA-256 and Verus-specific Rust
version are in `.github/workflows/verus.yml`. Use that Linux x86-64 distribution
and run:

```sh
bash scripts/verify-resume.sh /path/to/verus
cargo test --lib log::resume
cargo test --test it resume_crash::
```

The proof uses `--no-cheating`; no application or Cargo toolchain changes are
needed on macOS or Windows to compile or run Kelir.
