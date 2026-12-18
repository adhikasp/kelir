#!/usr/bin/env bash
# Usage: scripts/verify-resume.sh /path/to/verus
set -euo pipefail
cd "$(dirname "$0")/.."
verus=$(realpath "${1:?pass the Verus executable}")
source_file=src/log/resume/policy.rs
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
# Normal Rust sees comments; Verus sees the same executable tokens plus the
# ghost annotations. Never verify a second copy of the recovery planner.
{
    printf 'use vstd::prelude::verus;\nverus! {\nmod policy {\nuse vstd::prelude::*;\n'
    sed -e 's@/\* verus@@g' -e 's@verus \*/@@g' "$source_file"
    printf '\n}\n}\n'
} > "$scratch/resume_policy.rs"
"$verus" --no-cheating --crate-type lib "$scratch/resume_policy.rs"
