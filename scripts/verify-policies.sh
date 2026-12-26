#!/usr/bin/env bash
# Usage: scripts/verify-policies.sh /path/to/verus
set -euo pipefail
cd "$(dirname "$0")/.."
verus=$(realpath "${1:?pass the Verus executable}")
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
# Normal Rust sees comments; Verus sees the same executable tokens plus the
# ghost annotations. Never verify a second copy of the production code.
{
    printf 'use vstd::prelude::verus;\nverus! {\n'
    for entry in \
        recovery:src/log/resume/policy.rs \
        retry_timing:src/provider/retry/timing.rs \
        sse_framing:src/provider/sse/framing.rs \
        sse_fields:src/provider/sse/fields.rs \
        compaction:src/core/compact/policy.rs \
        jsonl_framing:src/log/event/log/framing.rs \
        journal_sequence:src/log/event/log/sequence.rs \
        fold:src/core/fold/policy.rs \
        turn_exit:src/core/session/mainloop/policy.rs \
        turn_boundaries:src/core/session/turnloop/policy.rs \
        tool_batch:src/core/session/toolloop/policy.rs \
        pending_verbs:src/core/verbs/partition.rs \
        stream_slots:src/provider/stream/policy.rs \
        responses:src/provider/responses/policy.rs \
        display_cut:src/tui/markdown/stream/policy.rs \
        bounds:src/util/bounds.rs
    do
        printf 'mod %s {\nuse vstd::prelude::*;\n' "${entry%%:*}"
        sed -e 's@/\* verus@@g' -e 's@verus \*/@@g' "${entry#*:}"
        printf '\n}\n'
    done
    printf '}\n'
} > "$scratch/kelir_policies.rs"
"$verus" --no-cheating --crate-type lib "$scratch/kelir_policies.rs"
