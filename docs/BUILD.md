# BUILD — build and gate speed

What a build and a gate cost on this box, what was changed to make them cheaper, and which changes were
measured in and which were rejected. Every number below was taken on the dev box (Windows 11, 12 cores, 32 GB,
`rustc 1.99.1`, `cargo 1.99.1`) with a `target/` of this checkout unless it says *cold* (no `target/` at all).
The box is shared: two or three kelir workers build at the same time, so single runs are noisy and each table
below says how many runs it averages.

## The short version

- **Gate**: run `bash scripts/gate.sh --linux=<machine>`. It takes the one machine-wide lock, caps itself at
  4 jobs and 4 test threads, runs fmt, clippy, the full suite through nextest and the doctests, then Linux,
  and prints one line per stage plus a `gate: PASS`/`gate: FAIL`. Do not assemble the pieces by hand. The
  Linux machine is named on the command line (or in `KELIR_LINUX`); it is never a default in the repo.
- **Fast loop**: `cargo test --lib <module>` for one module; `bash scripts/gate.sh --quick` for fmt + clippy
  before a commit.
- `cargo nextest run` instead of `cargo test` for the full suite: about 20 % faster and one process per test.
  `cargo test` still works; the gate just does not use it.
- `target/` is 1.4 GB for a full test build (was 3.9 GB) after the debug-info change; on Linux after the
  integration-test consolidation (Diet D1) a full test build is 1.2 GB, see *What a target costs*.
- **Disk**: a finished worktree's `target/` is worth 1-3 GB and nothing removes it. `scripts/target-sweep.sh`
  deletes it under guards (git-listed worktrees only, never the caller's or the script's, `locked`/`prunable`
  skipped, a cargo `CACHEDIR.TAG` required, nothing written in the last `--older-than` hours); dry run by
  default. On the dev box it reclaimed 41.8 GB in one run at `--older-than 48`.
- **Several worktrees on one machine**: with [mise](https://mise.jdx.dev) installed, plain `cargo` goes through
  mbx and a new worktree reuses what the others compiled: 19 s instead of 46 s. See *One cache for every worktree*.

## Measurements

### Windows

Cold means `rm -rf target` first; the numbers below are the ones a shared, loaded box could still resolve
(see *How these were measured*). Warm means the build after touching `src/lib.rs`, or a run with nothing
changed.

| what | before | after | how |
|---|---|---|---|
| cold `cargo build --tests` | **77.5 s** (median of 3: 69.0 / 77.5 / 91.8) | **57.5 s** (median of 3: 57.5 / 51.1 / 59.9) | `debug = "line-tables-only"` — 26 % |
| same, `target/` on disk | 3.2 GB (PDBs 1.4 GB, 86 files) | **1.4 GB** (PDBs 426 MB) | same |
| incremental test build after touching `src/lib.rs` | 12.4 s (median, n=3) | 8.9 s (median, n=12) | rust-lld (below) |
| cold `cargo build --release` (fat LTO) | 111.0 s | unchanged | untouched on purpose: shipped binaries keep fat LTO and one codegen unit |
| cold `cargo build --profile review` | n/a | 62.8 s (94.2 s under load) | `[profile.review]`: thin LTO, 16 codegen units |
| full suite, `cargo test` | 87.0 s | 84.5 s | — |
| full suite, `cargo nextest run -j 4` | n/a | 66-70 s ungrouped, **87-92 s as shipped** | nextest; the shipped config is the grouped one below, so 87-92 s is the number a gate pays |

The `release` binary is 6.4 MB and the `review` one 7.9 MB; both are inside the 20 MB footprint budget.

### How these were measured

The dev box runs two or three kelir workers at once, so a single run proves nothing: an early A/B of the
debug-info change showed *no* difference between the arms and no difference in `target/` size either, which
is impossible — the arms had been swapped under a concurrent build. The numbers above come from an
interleaved A/B (`default`, `line-tables`, three rounds) that re-verifies after every arm that the config
it wrote is the one that was built and that `rm -rf target` actually removed the directory, and records the
resulting `target/` and PDB bytes. When you re-measure, check the size column: if both arms report the same
`target/` size, the measurement is wrong.

### The linker A/B

`rust-lld` against the default `link.exe`, measured in blocks so config swaps do not pollute the numbers
(swapping `.cargo/config.toml` invalidates every fingerprint, so each block starts with a settle build):

| linker | incremental test build, n=12 |
|---|---|
| `link.exe` | median **9.5 s** (min 8.4, max 38.8) |
| `rust-lld` | median **8.4 s** (min 7.7, max 11.8) |

About 11 % on the link plus a much tighter spread — the 38.8 s outlier is `link.exe` under load. It also
removes the Visual Studio Build Tools requirement (rust-lld ships in the toolchain), which is why it is worth
keeping even though the win is small on this box. Linux keeps its default linker: there `lld` is a separate
package, not part of the toolchain, so opting in would add an install step for no measured win.

### Linux: what a target costs, and reclaiming it

Measured on the Linux dev box (12 cores, `rustc`/`cargo` 1.100.0 nightly-2026-11-21, on `66c1a85`, Diet
D1's merge; that history is now the rewrite squash `2b19518` on `main`), so it is the number to expect from
`cargo build --tests` here rather than the Windows table above. Cold means no `target/` at all, `-j 4` as
the gate runs it.

| what | cost | where it goes |
|---|---|---|
| cold `cargo build --tests` | **116 s**, `target/` **1.2 GB** | — |
| incremental rebuild after touching `src/lib.rs` | **6 s** | — |
| `target/debug/incremental/` | **669 MB** | `dep-graph.bin` + `query-cache.bin` per crate (265 + 220 MB of it for `kelir`'s two crate hashes, 177 MB for the `it` binary): the compiler's notebook, not code |
| dependency `*.rlib` | 175 MB over 172 crates | tokio, reqwest, rustls, ring, ratatui, clap… statically linked into every test binary |
| dependency `*.rmeta` | 99 MB over 172 crates | type metadata, so the next compile does not re-parse deps |
| `it` test binary | 59 MB | one binary now (Diet D1), still the whole graph plus line tables |
| `kelir` dev binary + its test-env twin | 56 MB + 59 MB | `cargo build --tests` builds both; `CARGO_BIN_EXE_kelir` needs the second |

So the 1.2 GB is 56 % compiler notebook and 44 % artifacts, and none of it is the 4.8 MB shipped binary. Two
things were tried and **not** taken:

- **`CARGO_INCREMENTAL=0` as a default.** It removes the 669 MB, but the next edit pays a full 76-81 s instead
  of 6 s (13x). Worse, flipping it does not free the old notebook: the variable is part of every fingerprint,
  so the tree rebuilds beside the old `incremental/` and measured **1.5 GB** until a `cargo clean`. Worth it
  only for a tree that will never be edited again — which is what the sweep below decides.
- **`-Z share-generics=y`** (historical nightly test): 131 s and 1.2 GB, i.e. no change at all. The default
  already shares what it can at `opt-level=0`.

**`scripts/target-sweep.sh`** is the answer for the rest: a worktree's `target/` is a cache, so it can be
deleted without losing source, a branch or a commit. The script's candidate set is
`git worktree list --porcelain`, so only real worktrees of this repo are considered and only their `target/`;
a target is skipped when it belongs to the worktree the script runs from or the caller's cwd, when git
reports the worktree `locked` or `prunable`, when `target` is a symlink or has no cargo `CACHEDIR.TAG`, when it
is under `--min-mb` (100), or when anything in it was written in the last `--older-than` hours (24). Nothing
happens without `--yes`.

On the dev box (2026-11-24), `--older-than 24` offered **150 GB** of the farm's 167 GB; at `--older-than 48`
(the run actually made) 8 trees were stale and **41.8 GB** was reclaimed, taking `~/Workspace/kelir-wt` from
167 GB to 135 GB with no worktree removed and every tree touched in the last two days left warm. Run it when
the farm is idle: a build that starts inside the age window is skipped, but one that starts between the check
and the `rm` loses its cache (that build fails and says so; nothing else is affected).

### One cache for every worktree (mbx)

`mise.toml` runs cargo through [mbx](https://mr-boxington.jdx.dev), a build cache that all worktrees on a machine
share. It is optional: without mise the file is not read and cargo behaves as before, CI included.

- **Set up once:** mise 2026.9.2 or newer, then `mise trust && mise install` in the checkout. mise refuses to run
  `cargo` in a folder whose `mise.toml` is not trusted, so list the parent folder of your worktrees in mise's
  `trusted_config_paths` setting to cover new ones.
- **Use:** plain `cargo`, `scripts/gate.sh` included, when mise is activated or its shims are on `PATH`. Calling
  `~/.cargo/bin/cargo` directly skips mbx, and `scripts/remote-check.sh` can do that on the far side.
- **Compiler version:** `mise.toml` tells mise to read `rust-toolchain.toml`, so that file stays the only pin.
- **`target` becomes a symlink** into mbx's cache, so `target/debug/kelir` still works. An existing `target/` is
  moved there by the first build. clippy and check write to `target/check/`.
- **Cleanup is mbx's own**, with a size budget (`mbx gc --dry-run` shows what it would remove).
  `scripts/target-sweep.sh` skips symlinks, so it only handles worktrees that do not use mbx.

Measured on Linux (12 threads, btrfs, v1.0.0, mbx 2.6.1, one run each), building all tests in a new worktree:

| what | time | disk per extra worktree |
|---|---|---|
| plain cargo | 46 s | 1.3 GB |
| sccache (`CARGO_INCREMENTAL=0`) | 33 s | 0.8 GB |
| mbx, another worktree already built | **19 s**, only `kelir` compiled | about 0.4 GB (files are cloned, not copied) |
| mbx, first edit in that worktree | 16 s | — |
| mbx, later edits | 5.5 s, same as plain cargo | — |

Not measured on Windows, where mbx needs Developer Mode to create the symlink.

### Linux (the far box, 12 cores)

| what | before | after | how |
|---|---|---|---|
| `scripts/remote-check.sh`, cold work dir | 116.9 s | — | first run in a new work dir |
| `scripts/remote-check.sh`, reused work dir | 62 s build + 29 s clippy + suite (~150 s) | **45 s**, of which 42 s is the suite | fetch + `checkout -f` into a kept clone, kept `target/` |

The suite itself dominates once the build is incremental, so the remote gate's remaining win is in the
suite: nextest took it from a serial run to `-j 4`.

## Installing what the gate needs

The gate needs `cargo-nextest` on both boxes; without it, `scripts/gate.sh` fails the run and says so. Install
it with cargo (versions in use when this was written: `cargo-nextest 0.9.152`, `rustc 1.99.1`):

```bash
cargo install cargo-nextest --locked
cargo nextest --version          # 0.9.x or newer: `leak-timeout result = "fail"` needs >= 0.9.9x
```

On the Linux box the same command works (a login shell has `~/.cargo/bin` on `PATH`; `remote-check.sh` adds it
when it does not). `cargo test` still works without nextest, but the gate will not: nextest is what runs each
test in its own process, names a retry and enforces the leak rule. Nothing else in the gate needs installing
(`rust-lld` ships with the toolchain).

## What is in the tree

| file | what it sets |
|---|---|
| `mise.toml` | optional, for mise users: runs cargo through mbx, and has mise read the pin in `rust-toolchain.toml` |
| `Cargo.toml` | `[profile.dev]`/`[profile.test]` `debug = "line-tables-only"` (the project default; ships with the source); `[profile.review]` (inherits release, thin LTO, 16 codegen units) |
| `.cargo/config.toml` | `rust-lld` for `x86_64-pc-windows-msvc` only; no `[profile]` overrides (those would shadow the manifest default above) |
| `.config/nextest.toml` | gate profile: `retries = 2`, `fail-fast = false`, `test-threads = 4`, `slow-timeout`, and `leak-timeout` with `result = "fail"` so a leaked process is a failure |
| `scripts/gate.sh` | the gate itself: lock, fmt, clippy, nextest, doctests, optional Linux, optional load |
| `scripts/gate-lock.sh` | one gate at a time across every worktree of this clone (atomic publish; waits on an outside driver's lock) |
| `scripts/gate-load.sh` | the STEER-9 stress run: the suite once under N busy loops |
| `scripts/remote-check.sh` | the Linux gate into a reused work dir (with `ulimit -c 0`), plus marker-guarded, per-job `prune` |
| `scripts/target-sweep.sh` | delete `target/` of worktrees nobody is building in (git-listed, guarded, dry run by default) |

`tests/buildinfra.rs` holds these as tests: the profiles cargo resolves, the nextest numbers, the lock's
behaviour (serializes, takes over a dead holder, gives up with 75, never removes a holder's lock, never takes
over a lock it did not write), and the rules the scripts must keep (nextest not `cargo test`, `--no-fail-fast`,
doctests, kill by pid only). `tests/buildinfra_review.rs` is the permanent proof of the review's findings:
prune removes only dirs it created (decoys: a user project with the same name, a bare `mkdir`, a symlink, a
dir with a foreign file, a nested dir), keeps per job, is a dry run without `--yes`; five gates at once run
strictly one at a time; a wrapper killed with `-9` does not hand the lock over while its command runs; a
reused pid is stale and a live one is not; an outside driver's `mkdir` lock is respected; a leak fails the
gate and a failing run names its tests. The core-dump rule is held by tests too: the far side
that actually runs is printed by `scripts/remote-check.sh far-env` (and is the top of `far-runner`), and a
test executes that exact text and asserts a child of it prints `ulimit -c = 0` — so the prologue cannot be
dropped, moved below the first test binary, or split into two copies that disagree.

## Knobs these scripts read

None of these is read by the `kelir` binary; they only tune the gate. They are environment variables, not
config keys, so they do not appear in `docs/reference/config.md` (STEER-11) when it lands.

| variable | default | effect |
|---|---|---|
| `KELIR_GATE_JOBS` | `4` | `CARGO_BUILD_JOBS` and nextest test threads |
| `KELIR_GATE_STRICT_RETRIES` | unset | `1` fails the gate when a test needed a retry (it is named either way) |
| `KELIR_GATE_LOCK` | `<git-common-dir>/kelir-gate.lock` | the lock path, for a driver outside the repo |
| `KELIR_GATE_TIMEOUT` | `1800` | seconds a gate waits for the lock before exiting 75 |
| `KELIR_SCRATCH` | `$HOME/kelir-scratch` | where the gate's log directories go |
| `KELIR_LINUX` | unset | the machine `--linux` sends `remote-check.sh` to; with neither the flag nor this, the gate says how to set it and exits 2 |
| `KELIR_GATE_INNER` / `KELIR_GATE_OUT` | set by `gate.sh` | internal: marks the run inside the lock and reuses its log dir |

## The rules, and why

1. **One gate at a time, machine-wide.** `scripts/gate.sh` takes `scripts/gate-lock.sh` itself, so two
   workers cannot both be in a gate by accident. The lock lives in the clone's common git dir
   (`git rev-parse --git-common-dir`), which every worktree shares — so it is one queue for every worktree on
   this machine. `KELIR_GATE_LOCK` overrides the path for a shared driver outside the repo; it must point at
   the same file so both serialize.
   The lock is a *file* whose content is the holder's record (token, pid, start time, command line), published
   with `ln -T` so it is create-or-fail: a lock always names its owner and two gates can never both publish.
   The gate runs its command in a process group of its own and the command's side records that group, so a
   wrapper killed with `-9` does not free the lock while its command is still running; the next gate waits for
   the group. A holder is taken over only when its pid is provably gone (or a *different* process has the pid:
   the start time is part of the record) and its group is empty, re-checked after the lock has been moved aside
   atomically. A holder only removes a lock that still carries its own token.
   A lock this script did not write is **not** taken over: an outside driver that locks with a plain `mkdir`
   is waited on (the script says so, and says how to clear it by hand), because the cost of a wrong "stale"
   verdict is two gates at once. A waiter that gives up exits 75 and leaves the lock alone.
2. **4 build jobs, 4 test threads.** Three workers on 12 cores: 12 jobs each is 3x oversubscription, and
   that is where the e2e flakes came from (STEER-9). The suites are green serially; at `-j 4` they stay
   green while three workers run.
3. **nextest, never as a way to hide a flake.** The gate runs `--retries 2` because a loaded box needs it, but
   it *names* every test that needed a retry, and `KELIR_GATE_STRICT_RETRIES=1` makes a retry fatal. By
   default it does not fail on one, because the flakes that remain are STEER-9's (three of them, all
   reproducible outside nextest) and a gate that is red every third run is the flake STEER-9 warns about. A
   retry is a flake to fix, not a pass — it is printed, never silent. `--no-fail-fast` so one bad suite does
   not hide the other 18.
4. **`cargo test --lib` stays the fast loop.** nextest builds the same binaries for a full run; for one module
   `cargo test --lib module::name` is still the quickest path and needs no nextest.
5. **Do not delete a work dir to make a gate pass.** `remote-check.sh prune` is how Linux work dirs are
   retired, and it is deliberately paranoid: it deletes only directories *it created*, proven by an on-disk
   marker written when the dir is made; the name must be exactly `kelir-verify-<plain job name>`; the dir must
   not be a symlink and its real path must be directly under `$HOME`; it must contain nothing but what a work
   dir contains; it must not be a live run (`lock` names a running pid) and not have been written to in the
   last hour. Everything else is reported as `skip` with the reason and left alone. Keeping is the newest
   `--keep` (default 3) **per job**, so an idle job keeps its warm `target/` no matter how many other jobs ran
   after it. Nothing is removed without `--yes`: the first call is always a dry run.
6. **No core dumps: `ulimit -c 0` is deliberate — do not drop it.** The suite contains tests that abort a
   `kelir` on purpose (M3's `KELIR_TEST_CRASH_AT` crash injection, and the reviews that re-run it). On a stock
   Linux box each one wrote a core into the system store: on 2026-11-20 the gate machine held **2,660 cores,
   904 MB, ~290 KB each**, every one a `.../target/debug/kelir` SIGABRT from the Linux gate. Whether a core is
   written is the host's decision (`kernel.core_pattern` here is `systemd-coredump`, plus `fs.suid_dumpable`),
   not the repo's, so the limit is set where the tests are started and inherited by every child: `gate.sh`
   sets it in its Unix branch before the first stage, `scripts/gate-load.sh` sets it again for a direct run,
   and `remote-check.sh` sets it in the far-side runner **before the first test binary starts**, printing the
   live `ulimit -c` so the gate log says it is 0. It is in the scripts, not on the host, on purpose: no sudo,
   no system configuration touched, and the same source file governs every box the gate runs on. A core from
   an intentional abort is pure waste, and 904 MB of it is waste that fills the disk.

## Flakes seen from the gate

`scripts/gate.sh --load` runs the suite three times under artificial CPU load (`scripts/gate-load.sh`, N
busy loops it starts and kills itself). That is STEER-9's stress mode, and it works: 2 of 3 rounds green,
one round red.

| test | runner | how it failed |
|---|---|---|
| `e2e_m4::a_client_cannot_fabricate_a_background_job` | nextest under load | "end was refused": `LiveSession::end` got a non-zero exit from `kelir ctl <id> end` with empty stdout/stderr |
| `e2e_tui::a_ctrl_c_before_the_first_message_does_not_stop_the_turn` | nextest, four suites at once | retried: the PTY screen did not show the turn finishing in time |
| `review_steer1::a_failing_model_list_does_not_fail_the_session` | nextest on Linux | `TRY 2 PASS`, 0.07 s |
| `review_m4::r12_a_graceful_exit_leaves_a_promoted_job_running` | `cargo test`, previously | "end was refused" |

**This is not nextest.** Reproduced with the old runner too: five runs of `cargo test --test e2e_m4` under
six busy loops gave one "end was refused" (runs 1-4 passed, run 5 failed). `a_client_cannot_fabricate_a_background_job`
passed 8/8 under the same load in isolation and 5/5 with `cargo test`. The failure is the known `ctl end`
race on a loaded box (STEER-9), not the per-process test model. Nextest only makes it
easier to *see*, because it names the retry.

**Two test groups.** `cargo test` runs one test *binary* at a time, so the PTY tests and the
process-heavy ones never used to run beside the mock-server e2e suites; nextest `-j 4` runs four at once, and
those suites are the ones that feel it. `.config/nextest.toml` caps them:

| group | filter | cap | why |
|---|---|---|---|
| `pty` | `test(/^tui::/)` | 2 | the tests driving a real terminal |
| `process-heavy` | `test(/^bg::/)` and the process-heavy gate/review modules | 2 | tests that kill a session and scan for surviving pids |

Measured over repeated full runs at `-j 4`:

| config | full suite | failures |
|---|---|---|
| no groups | 66-70 s | 1 red in ~4 runs (a different test each time) |
| both groups at 2 | 87-92 s | 0 in 6 runs |
| `process-heavy` at 3 | 75-156 s | 2 of 5 runs red |
| every suite but the lib at 2 | 122-126 s | 0, but 56 s slower than needed |

The 22 s is the price of a gate that is green: the brief's point is that load flakes cost more than
compiles because they force 2-4x re-runs, and four red-in-four runs cost more wall time than 22 s each.
The underlying flakes still exist (see the table above; `review_m4b` fails 1-in-8 alone), which is STEER-9's
to fix — the groups only stop a known flake from turning a different job's gate red.

Three different tests retried in three consecutive full runs, each one reproduced outside nextest, and every
one of them is STEER-9's property, not this change's. So the gate names a retry and stays green
(`nextest: ok, but N retried test(s) above are STEER-9's to fix`), and `KELIR_GATE_STRICT_RETRIES=1` turns a
retry into a failure for a job that has fixed its own flakes. The alternative — a gate that is red every third
run because of somebody else's known flake — is exactly the harm STEER-9 describes: "a flaky gate trains
everyone to ignore failures, which hides real ones".

## Rejected or not taken

- **sccache** (compiler cache): replaced by mbx (*One cache for every worktree*), which is faster in a new
  worktree and keeps incremental builds. The wrapper is still here as an opt-in; do not combine the two. It cannot cache incremental
  builds, so it only pays when `CARGO_INCREMENTAL=0`; with a warm `target/` that trade is a loss,
  but across fresh worktrees it avoids recompiling unchanged dependencies. Measured on this box
  (Linux, 12 threads): a cold test build with the wrapper took 43 s; touching `src/lib.rs` and
  rebuilding took 41 s without sccache and 16-37 s with it (one cache hit for the crate that
  changed, its dependents rebuilt). The wrapper is `scripts/rustc-wrapper.sh`:
  `export RUSTC_WRAPPER="$(pwd)/scripts/rustc-wrapper.sh" CARGO_INCREMENTAL=0` before a build.
  It forwards to rustc when sccache is not installed, so enabling it by accident is harmless.
  Not wired into `.cargo/config.toml` on purpose: a relative path there breaks clones whose
  absolute path differs, and CI installs sccache separately if it wants it.
- **`.cargo/config.toml` `target-dir` shared across worktrees**: rejected. Two workers building into one
  directory contend on the same lock and invalidate each other's fingerprints; separate target dirs are
  faster in the parallel case and the only cost is disk.
- **Moving `tests/support` into a dev-dependency crate**: not done. It is 1.3 kLOC of test harness that every
  test binary compiles. A helper crate would make it compile once, but it would also mean a second crate in
  the workspace and a change to all 19 test files, which is more churn than the few seconds it saves.
- **`debug = 0` (no debug info at all)**: would be marginally faster but makes a panic backtrace useless; the
  whole point of the tests is that a failure is diagnosable.
- **`CARGO_INCREMENTAL=0` as a project default**: 13x slower on the next edit (6 s → 76-81 s) and it doubles
  the tree until a clean, because the flag is part of every fingerprint. Numbers in *What a target costs*.
- **`-Z share-generics=y`**: measured 1.2 GB and 131 s at `opt-level=0`, i.e. no change; the default already
  shares what it can.

## Defender exclusions

The maintainer already excluded the repo, the worktrees, scratch, `.cargo` and `.rustup` from Defender
real-time scanning; real-time protection stays on. Verified as far as an unprivileged shell can:
`(Get-MpPreference).ExclusionPath` needs administrator, so this was confirmed with the maintainer rather than
re-read. No exclusion was added or widened by this work.
