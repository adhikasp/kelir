"""Report source-line coverage of directly contracted Verus functions.

Counts physical Rust lines, not behavior coverage. The numerator uses only
function bodies with explicit postconditions in the CI proof inputs.
"""
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
REF = sys.argv[1] if len(sys.argv) > 1 else "HEAD"


def git(*args: str) -> bytes:
    return subprocess.check_output(["git", "-C", str(ROOT), *args])


def code_lines(source: str) -> list[str]:
    # Kelir's source convention places inline test modules after production.
    source = re.split(r"(?m)^[ \t]*#\[cfg\(test\)\]", source, maxsplit=1)[0]
    # Strip whole-line block comments and the explicit inline Verus overlays.
    source = re.sub(r"(?ms)^[ \t]*/\*.*?\*/|/\* verus.*?verus \*/", "", source)
    return [
        line for row in source.splitlines()
        if (line := row.strip())
        and not line.startswith(("//", "#[", "#!["))
        and not re.fullmatch(r"[{}()[\],;]+", line)
    ]


# A batch git reader avoids one Git process per Rust file and reads a single
# committed revision even while a development working tree is being edited.
paths = git("ls-tree", "-r", "--name-only", "-z", REF, "--", "src").decode().split("\0")
inputs = [
    path for path in paths
    if path.endswith(".rs")
    and "tests" not in Path(path).parts
    and Path(path).name != "tests.rs"
    and not path.endswith("_tests.rs")
]
batch = subprocess.run(
    ["git", "-C", str(ROOT), "cat-file", "--batch"],
    input="".join(f"{REF}:{path}\n" for path in inputs).encode(),
    stdout=subprocess.PIPE,
    check=True,
).stdout
sources = {}
offset = 0
for path in inputs:
    newline = batch.index(b"\n", offset)
    _, kind, size = batch[offset:newline].split()
    assert kind == b"blob", path
    end = newline + 1 + int(size)
    sources[path] = batch[newline + 1:end].decode()
    assert batch[end:end + 1] == b"\n", path
    offset = end + 1
assert offset == len(batch)

script = git("show", f"{REF}:scripts/verify-policies.sh").decode()
proof_paths = re.findall(r"(?m)^\s*\w+:(src/\S+\.rs)\s*\\?$", script)
assert proof_paths and len(proof_paths) == len(set(proof_paths))
# Contracted functions in these modules are top-level, and the verifier's
# annotations carry an explicit result name before their outer body braces.
contracted = re.compile(
    r"(?ms)^(?:pub(?:\([^)\n]+\))? )?fn (\w+)[^{]*?"
    r"/\* verus (?:-> )?\(\w+:[^\n]*verus \*/[^\n]*\n"
    r"/\* verus(?:(?!verus \*/).)*?\bensures\b(?:(?!verus \*/).)*?verus \*/\n"
    r"\{\n(.*?)^\}"
)
numerator = 0
functions = 0
for path in proof_paths:
    for function, body in contracted.findall(sources[path]):
        count = len(code_lines(body))
        print(f"{count:4}  {path}::{function}")
        numerator += count
        functions += 1
denominator = sum(len(code_lines(source)) for source in sources.values())
print(f"{numerator} / {denominator} production Rust lines "
      f"({100 * numerator / denominator:.3f}%; {functions} contracted functions)")

