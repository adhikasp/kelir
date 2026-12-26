#!/usr/bin/env python3
"""turn_end gate: keep the agent working until the time it was given is used.

"You have 30 minutes" in a prompt starts a clock. When the agent tries to stop
early, the gate denies the stop and says what to do with the time left; when
the clock has run out, or the work is finished, the turn ends normally.

    [[gates.turn_end]]
    command = "python /path/to/timebox.py"

Options go on the command line:

    --duration 20m        a clock for turns whose prompt names none
    --max-denies 10       how often one turn may be kept open
    --steering TEXT       the message; {elapsed} {target} {left} {move} are filled in
    --move KEY=TEXT       a next step to choose from (repeat; replaces the defaults)
    --model NAME          ask a decision model which message sets the clock, whether
                          the work is done, and which next step helps most
    --url URL             its endpoint, or the base URL of the provider
    --key-cmd COMMAND     prints the API key (or set TIMEBOX_API_KEY in `env`)
    --timeout-ms 4000     how long the model may take

Without --model, or when the call fails, the clock is read from the prompt's
own words.
"""
import argparse
import json
import math
import mmap
import os
import re
import subprocess
import sys
import time
import urllib.request
from datetime import datetime, timezone

PEOPLE = {"tui", "ctl", "cli", "channel"}
MAX_TEXT = 2000
MAX_MESSAGES = 8
STEERING = (
    "You stopped after {elapsed} of a {target} timebox. That is not the answer yet. "
    "Next: {move} You have {left} left."
)
MOVES = {
    "source": "Read the source of the thing you are describing, rather than a summary or the docs about it.",
    "check": "Re-run the check this answer depends on most, from scratch.",
    "angle": "Search a different angle, phrase or synonym the first pass did not try.",
    "live": "Fetch live data (an API, a page, a command's output) instead of reasoning from memory.",
    "undone": "Cover the part of the question this answer did not touch at all.",
    "numbers": "Compute the numbers explicitly, showing the arithmetic, instead of reasoning about them.",
}
BUCKETS = {
    "n2": ("1 to 2 minutes.", 120),
    "n3": ("3 minutes.", 180),
    "n5": ("5 minutes.", 300),
    "n8": ("8 minutes.", 480),
    "n10": ("10 minutes.", 600),
    "n15": ("15 minutes.", 900),
    "n20": ("20 minutes.", 1200),
    "n30": ("30 minutes.", 1800),
    "n45": ("45 minutes.", 2700),
    "n60": ("1 hour.", 3600),
    "n90": ("1 hour 30 minutes.", 5400),
    "n120": ("2 hours.", 7200),
    "n180": ("3 hours.", 10800),
    "n240": ("4 hours.", 14400),
    "n360": ("6 hours.", 21600),
    "n480": ("8 hours.", 28800),
    "n720": ("12 hours or more.", 43200),
}
# A pick below this is a guess; a "done" above DONE_AT ends a turn early, but
# only once a quarter of the time is used.
SURE = 0.5
DONE_AT = 0.85
DONE_AFTER = 0.25

UNITS = {
    1: ("s", "sec", "secs", "second", "seconds"),
    60: ("m", "min", "mins", "minute", "minutes"),
    3600: ("h", "hr", "hrs", "hour", "hours"),
}
SECONDS = {word: size for size, words in UNITS.items() for word in words}
QUANTITY = re.compile(r"([0-9]{1,18}) *([A-Za-z]*)")
CUES = ("you have", "you've got", "you\u2019ve got", "youve got", "timebox", "within")


# ----------------------------------------------------------- reading the words


def quantities(text):
    """(start, end, number, unit as written) for every number in `text`."""
    return [(m.start(), m.end(), int(m[1]), m[2]) for m in QUANTITY.finditer(text)]


def budget_in(text):
    """The time budget a prompt states, in seconds, or None.

    A phrase counts when a cue comes before it ("you have 30 minutes"), or when
    the prompt is nothing but durations ("1h30m"). "Explain the 5 minute rule" is
    a topic, and "the last 24h" is the past. Several phrases add up.
    """
    spans = quantities(text)
    rest, at = "", 0
    for start, end, _, _ in spans:
        rest, at = rest + text[at:start], end
    bare = not any(char.isalnum() for char in rest + text[at:])
    total = 0
    for start, end, number, unit in spans:
        before, after = text[:start].lower(), text[end:].lower()
        if re.search(r"\b(?:last|past|previous|prev)\s*$", before) or re.match(r"\s*ago", after):
            continue
        cued = any(cue in before for cue in CUES)
        if not cued and not bare:
            continue
        # A single upper-case letter is a magnitude (115M) unless a cue says it is a clock.
        if not cued and len(unit) == 1 and unit.isupper():
            continue
        total += number * SECONDS.get(unit.lower(), 0)
    return total or None


def duration(text):
    """An option's duration: seconds, or words such as `1h 30m`."""
    total = int(text) if text.strip().isdigit() else budget_in(f"you have {text}")
    if not total:
        raise argparse.ArgumentTypeError(f"`{text}` is not a duration (20m, 1h 30m, 900)")
    return total


def human(seconds):
    seconds = int(seconds)
    if seconds and seconds % 3600 == 0:
        return f"{seconds // 3600}h"
    if seconds >= 60:
        return f"{math.ceil(seconds / 60)}m"
    return f"{seconds}s"


# ------------------------------------------------------------ reading the turn


def turn_events(log):
    """The log's events after the last finished turn, without parsing the rest."""
    if not os.path.getsize(log):
        return []
    with open(log, "rb") as handle, mmap.mmap(handle.fileno(), 0, access=mmap.ACCESS_READ) as data:
        at = data.rfind(b'"type":"turn_ended"')
        start = data.find(b"\n", at) + 1 if at >= 0 else 0
        lines = data[start:].splitlines() if at < 0 or start else []
    events = []
    for line in lines:
        try:
            events.append(json.loads(line))
        except ValueError:  # the line being written now
            continue
    return events


def when(ts):
    match = re.match(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+)?", ts or "")
    if not match:
        return None
    whole = datetime.strptime(match.group(1), "%Y-%m-%dT%H:%M:%S").replace(tzinfo=timezone.utc)
    return whole.timestamp() + float(match.group(2) or 0)


def body(value, session_dir):
    """A payload's text; a large one is stored beside the log."""
    if not isinstance(value, dict):
        return value or ""
    try:
        with open(os.path.join(session_dir, value["path"]), encoding="utf-8") as handle:
            return handle.read(MAX_TEXT)
    except (OSError, KeyError, ValueError):
        return value.get("preview") or ""


def read_turn(event):
    messages, tools = [], []
    for entry in turn_events(event["log"]):
        if entry.get("type") == "user" and entry.get("from") in PEOPLE:
            at = when(entry.get("ts"))
            if at is not None:
                messages.append((at, body(entry.get("text"), event["session_dir"])[:MAX_TEXT]))
        elif entry.get("type") == "call_started":
            name = (entry.get("info") or {}).get("name")
            if name and name not in tools:
                tools.append(name)
    return messages[-MAX_MESSAGES:], tools


# ---------------------------------------------------------- the decision model


def endpoint(url):
    url = url.rstrip("/")
    if url.endswith("/decisions"):
        return url
    for tail in ("/chat/completions", "/v1", "/api"):
        url = url.removesuffix(tail)
    return url + "/api/alpha/decisions"


def question(messages, tools, answer, moves):
    state = "".join(f"[message {n}] {text}\n" for n, (_, text) in enumerate(messages, 1))
    if tools:
        state += f"[tools run] {', '.join(tools)}\n"
    state += f"[answer just given] {answer.strip()[:MAX_TEXT]}\n"
    governs = {"none": "No message tells the agent how long it may work."}
    for n in range(1, len(messages) + 1):
        governs[f"m{n}"] = f"Message {n} tells the agent how long it may work."
    questions = {
        "governs": {
            "type": "choice",
            "instructions": (
                "A time budget is the person telling the agent how long it may keep working "
                '(for example "you have 30 minutes" or "timebox 1 hour"). Which message, if any, '
                "states the budget that governs now? A duration that is part of the task's subject "
                "(a video timestamp, a clip or excerpt length such as \"truncate the first 1 minute "
                '30s", a rule name, a price, a count, "the last 24h") is NOT a time budget on the '
                "work. A later message that states its own budget replaces an earlier one; a later "
                "message that only steers, corrects or adds context keeps the earlier budget running."
            ),
            "criteria": governs,
        },
        "budget": {
            "type": "choice",
            "instructions": (
                "How long is the time budget that governs? Choose the bucket for the stated budget "
                "only. Money amounts, counts, versions, product names and durations that are part of "
                "the task's subject are not durations of the work."
            ),
            "criteria": {key: text for key, (text, _) in BUCKETS.items()},
        },
        "done": {
            "type": "noul",
            "instructions": (
                "The agent has just tried to stop and deliver this answer. Is stopping now a "
                "reasonable end to the work the person asked for?"
            ),
            "criteria": {
                "true": "The answer covers what was asked and the person is likely satisfied.",
                "false": (
                    "A part of the question is untouched, or the answer is a summary where the work "
                    "was to read, inspect or verify something."
                ),
            },
        },
    }
    if moves:
        questions["move"] = {
            "type": "choice",
            "instructions": (
                "The agent must keep working. Which move would most improve the answer next? Pick the "
                "one that addresses what is actually missing."
            ),
            "criteria": moves,
        }
    return state, questions


def ask(options, state, questions):
    key = os.environ.get("TIMEBOX_API_KEY", "")
    if options.key_cmd:
        key = subprocess.run(
            options.key_cmd, shell=True, check=True, capture_output=True, text=True, timeout=5
        ).stdout.strip()
    request = urllib.request.Request(
        endpoint(options.url),
        json.dumps({"model": options.model, "state": state, "questions": questions}).encode(),
        {"Content-Type": "application/json", **({"Authorization": f"Bearer {key}"} if key else {})},
    )
    with urllib.request.urlopen(request, timeout=options.timeout_ms / 1000) as reply:
        return json.load(reply)


def pick(answers, name, least=0.0):
    """The choice made for one question, unless it was refused or a guess."""
    answer = answers.get(name) or {}
    choice = answer.get("choice")
    if answer.get("type") == "refusal" or not isinstance(choice, str):
        return None
    sure = (answer.get("probabilities") or {}).get(choice, answer.get("confidence")) or 0
    return choice if sure >= least else None


# --------------------------------------------------------------------- the gate


def decide(options, event, now):
    messages, tools = read_turn(event)
    if not messages:
        return {"decision": "allow"}
    moves = dict(options.move) if options.move else MOVES
    moves = moves if "{move}" in options.steering else {}
    target, start, done, move, usage = None, messages[0][0], 0.0, None, None
    if options.model:
        try:
            state, questions = question(messages, tools, event.get("final_text") or "", moves)
            reply = ask(options, state, questions)
            usage, answers = reply.get("usage"), reply.get("answers") or {}
            source = pick(answers, "governs", SURE) or "none"
            bucket = BUCKETS.get(pick(answers, "budget", SURE))
            number = int(source[1:]) if re.fullmatch(r"m\d+", source) else 0
            if bucket and 1 <= number <= len(messages):
                target, start = bucket[1], messages[number - 1][0]
            noul = (answers.get("done") or {}).get("noul")
            done = noul if isinstance(noul, (int, float)) else 0.0
            move = pick(answers, "move")
        except Exception as error:  # the clock still works without the model
            print(f"timebox: no decision ({error}); reading the prompt instead", file=sys.stderr)
    if target is None:
        for at, text in reversed(messages):
            target = budget_in(text)
            if target:
                start = at
                break
    target = target or options.duration
    extra = {"usage": usage} if isinstance(usage, dict) else {}
    if not target:
        return {"decision": "allow", **extra}
    elapsed = max(0.0, now - start)
    if elapsed >= target or (done >= DONE_AT and elapsed / target >= DONE_AFTER):
        return {"decision": "allow", **extra}
    if move not in moves:
        move = next(iter(moves), None)
    text = options.steering
    for name, value in {
        "elapsed": human(elapsed),
        "target": human(target),
        "left": human(target - elapsed),
        "move": moves.get(move, ""),
    }.items():
        text = text.replace("{" + name + "}", value)
    return {
        "decision": "deny",
        "reason": " ".join(text.split()),
        "max_denies": options.max_denies,
        **extra,
    }


def key_value(text):
    key, separator, value = text.partition("=")
    if not separator or not re.fullmatch(r"[A-Za-z0-9_]+", key) or not value.strip():
        raise argparse.ArgumentTypeError("a move is KEY=TEXT")
    return key, value.strip()


def main():
    parser = argparse.ArgumentParser(description="a turn_end gate that holds a turn to its time budget")
    parser.add_argument("--duration", type=duration)
    parser.add_argument("--max-denies", type=int, default=10)
    parser.add_argument("--steering", default=STEERING)
    parser.add_argument("--move", type=key_value, action="append")
    parser.add_argument("--model")
    parser.add_argument("--url", default="https://openrouter.ai/api/v1")
    parser.add_argument("--key-cmd")
    parser.add_argument("--timeout-ms", type=int, default=4000)
    options = parser.parse_args()
    print(json.dumps(decide(options, json.load(sys.stdin), time.time())))


if __name__ == "__main__":
    main()
