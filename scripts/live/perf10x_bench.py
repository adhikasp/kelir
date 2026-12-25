"""Before/after benchmark of kelir's own work: startup, step overhead, resume, TUI, memory.

Usage: python3 perf10x_bench.py OLD_BINARY NEW_BINARY [--rounds N] [--only a,b] [--json FILE] [--dir DIR]

Linux only, standard library only, no network and no keys. A canned provider runs inside this
process and answers at once, so what is left between two requests is kelir itself. The two
binaries take turns inside every round; each number is the median over the rounds. All data is
synthetic and lives in a temporary directory.
"""
import argparse, fcntl, json, os, pty, select, shutil, signal, socket, statistics, struct
import sys, tempfile, termios, threading, time

LONG_STEPS = 3000


def sse(chunks):
    return ("".join(f"data: {json.dumps(c)}\n\n" for c in chunks) + "data: [DONE]\n\n").encode()


def usage(prompt=10):
    return {"choices": [], "usage": {"prompt_tokens": prompt, "completion_tokens": 5, "cost": 0}}


def say(text):
    return sse([{"choices": [{"delta": {"content": text}}]},
                {"choices": [{"delta": {}, "finish_reason": "stop"}]}, usage()])


def call(k, name, args):
    return sse([{"choices": [{"delta": {"tool_calls": [{"index": 0, "id": f"call_{k}", "type": "function",
                 "function": {"name": name, "arguments": json.dumps(args)}}]}}]},
                {"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}, usage()])


def paced_call(k, name, args):
    """The same call the way a model writes it: the tool's name first, its arguments 60 ms later."""
    head, tail = ([{"choices": [{"delta": {"tool_calls": [{"index": 0, **part}]}}]}] for part in (
        {"id": f"call_{k}", "type": "function", "function": {"name": name, "arguments": ""}},
        {"function": {"arguments": json.dumps(args)}}))
    end = [{"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}, usage()]
    return "".join(f"data: {json.dumps(c)}\n\n" for c in head).encode(), sse(tail + end)


class Provider:
    """Answers POST k with answers[k]; records when a request arrived and when its answer left."""

    def __init__(self):
        self.sock = socket.create_server(("127.0.0.1", 0), backlog=64)
        self.port = self.sock.getsockname()[1]
        self.reset([])
        threading.Thread(target=self.accept, daemon=True).start()

    def reset(self, answers, stream=None):
        self.answers, self.stream = answers, stream
        self.arrived, self.answered, self.sizes = [], [], []
        self.pid, self.peak = 0, 0
        self.first = threading.Event()

    def accept(self):
        while True:
            conn, _ = self.sock.accept()
            conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            threading.Thread(target=self.serve, args=(conn,), daemon=True).start()

    def serve(self, conn):
        buf = b""
        try:
            while True:
                stamp = None
                while b"\r\n\r\n" not in buf:
                    data = conn.recv(1 << 16)
                    if not data:
                        return
                    stamp = stamp or time.perf_counter()
                    buf += data
                head, body = buf.split(b"\r\n\r\n", 1)
                size = 0
                for line in head.split(b"\r\n")[1:]:
                    if line.lower().startswith(b"content-length:"):
                        size = int(line.split(b":")[1])
                got = len(body)
                while got < size:
                    got += len(conn.recv(1 << 20))
                buf = b""
                if not head.startswith(b"POST"):
                    body = b'{"data":[]}'
                    conn.sendall(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n"
                                 b"content-length: %d\r\n\r\n%s" % (len(body), body))
                    continue
                k = len(self.arrived)
                self.arrived.append(stamp or time.perf_counter())
                self.sizes.append(size)
                if self.pid:
                    self.peak = max(self.peak, memory(self.pid)["VmHWM"] / 1024)
                self.first.set()
                if self.stream and k == 0:
                    conn.sendall(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")
                    self.stream(conn)
                    self.answered.append(time.perf_counter())
                    conn.close()
                    return
                answer = self.answers[k] if k < len(self.answers) else say("all done")
                parts = answer if isinstance(answer, tuple) else (answer,)
                head = (b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n"
                        b"content-length: %d\r\n\r\n" % sum(map(len, parts)))
                conn.sendall(head + parts[0])
                for part in parts[1:]:
                    time.sleep(0.06)
                    conn.sendall(part)
                self.answered.append(time.perf_counter())
        except OSError:
            return


class Bench:
    def __init__(self, root, provider):
        self.root, self.provider = root, provider
        for name in ("cfg", "home", "work"):
            os.makedirs(f"{root}/{name}", exist_ok=True)
        with open(f"{root}/cfg/config.toml", "w") as f:
            f.write('provider = "openrouter"\nmodel = "test/model"\n')

    def env(self, state):
        keep = ("PATH", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS", "LANG")
        env = {k: os.environ[k] for k in keep if k in os.environ}
        env.update(HOME=f"{self.root}/home", TERM="xterm-256color", KELIR_HOME=f"{self.root}/home",
                   KELIR_CONFIG=f"{self.root}/cfg/config.toml", KELIR_CONFIG_DIR=f"{self.root}/cfg",
                   KELIR_STATE_DIR=state, KELIR_BASE_URL=f"http://127.0.0.1:{self.provider.port}",
                   OPENROUTER_API_KEY="test-openrouter-key")
        return env

    def state(self, name):
        path = f"{self.root}/{name}"
        shutil.rmtree(path, ignore_errors=True)
        os.makedirs(path)
        return path

    def run(self, exe, args, state):
        """Run to the end: (wall ms, cpu ms, peak RSS MB at the last request, start time).

        `ru_maxrss` is no use here: a spawned child inherits this script's own high-water mark."""
        null = os.open(os.devnull, os.O_RDWR)
        os.chdir(f"{self.root}/work")
        start = time.perf_counter()
        pid = os.posix_spawn(exe, [exe, *args], self.env(state),
                             file_actions=[(os.POSIX_SPAWN_DUP2, null, fd) for fd in (0, 1, 2)])
        self.provider.pid = pid
        _, status, ru = os.wait4(pid, 0)
        wall = (time.perf_counter() - start) * 1e3
        os.close(null)
        if status != 0:
            raise SystemExit(f"{exe} {args} failed: {status}")
        return wall, (ru.ru_utime + ru.ru_stime) * 1e3, self.provider.peak, start

    def tty(self, exe, args, state):
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(f"{self.root}/work")
            os.execve(exe, [exe, *args], self.env(state))
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
        return pid, fd


def pump(fd, seconds, until=None):
    """Drain a terminal, answering cursor and colour queries the way a terminal does."""
    end, seen = time.perf_counter() + seconds, b""
    while (left := end - time.perf_counter()) > 0:
        if not select.select([fd], [], [], left)[0]:
            break
        try:
            data = os.read(fd, 1 << 16)
        except OSError:
            break
        seen += data
        if b"\x1b[6n" in data:
            os.write(fd, b"\x1b[1;1R")
        if b"\x1b[c" in data:
            os.write(fd, b"\x1b[?62c")
        if until and until in seen:
            break
    return seen


def stop(pid, fd):
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
    os.close(fd)


def memory(pid):
    out = {}
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            if line.startswith(("VmRSS", "RssAnon", "VmHWM", "Threads")):
                key, value = line.split(":")
                out[key] = int(value.split()[0])
    return out


# ---------------------------------------------------------------- synthetic data

def long_log(root, src, name, steps):
    """A finished session of `steps` steps, about 9 KB each, from a one-step template."""
    lines = [json.loads(x) for x in open(src)]
    sid = name
    out, seq = [], 0

    def push(event):
        nonlocal seq
        seq += 1
        out.append(json.dumps({"seq": seq, **{k: v for k, v in event.items() if k != "seq"}},
                              ensure_ascii=False, separators=(",", ":")))

    by = {}
    for event in lines:
        by.setdefault(event["type"], event)
    push({**by["session_started"], "id": sid})
    push(by["user"])
    filler = ("fn main() { println!(\"hello, world\"); } // line of source\n" * 140)
    for k in range(1, steps + 1):
        push({**by["step_started"], "step": k})
        push({**by["assistant"], "step": k, "text": f"Step {k}: reading the next file.", "tool_calls": [
            {"id": f"c{k}", "name": "bash", "args": {"command": f"sed -n '{k},{k + 120}p' src/file_{k}.rs"}}]})
        push({**by["call_started"], "id": f"c{k}", "info": {"name": "bash", "input": {
            "command": f"sed -n '{k},{k + 120}p' src/file_{k}.rs"}, "dir": f"{seq}-1-1"}})
        push({**by["call_settled"], "id": f"c{k}", "outcome": "ok", "exit_code": 0, "tok": 2300,
              "bytes": len(filler), "lines": 140, "out_path": f"/nonexistent/{k}/out", "result": filler})
    push({**by["assistant"], "step": steps + 1})
    push(by["turn_ended"])
    push(by["session_ended"])
    path = f"{root}/{sid}"
    os.makedirs(f"{path}/calls", exist_ok=True)
    with open(f"{path}/events.jsonl", "w") as f:
        f.write("\n".join(out) + "\n")


# ---------------------------------------------------------------- scenarios: each returns {metric: value}

def startup(b, exe, tag):
    out = {}
    b.provider.reset([])
    empty = b.state(f"st-{tag}")
    for name, args in (("version", ["--version"]), ("docs", ["docs"])):
        runs = [b.run(exe, args, empty) for _ in range(10)]
        out[f"start: {name}, wall ms"] = statistics.median(r[0] for r in runs)
    runs = [b.run(exe, ["ls"], f"{b.root}/many") for _ in range(5)]
    out["start: ls over 200 sessions, wall ms"] = statistics.median(r[0] for r in runs)
    firsts, walls, cpu, rss = [], [], [], []
    for _ in range(5):
        b.provider.reset([])
        r = b.run(exe, ["run", "hi"], b.state(f"st-{tag}"))
        firsts.append((b.provider.arrived[0] - r[3]) * 1e3)
        walls.append(r[0]); cpu.append(r[1]); rss.append(r[2])
    out["run: start to first request, ms"] = statistics.median(firsts)
    out["run: whole one-shot, wall ms"] = statistics.median(walls)
    out["run: whole one-shot, CPU ms"] = statistics.median(cpu)
    out["run: whole one-shot, peak RSS MB"] = statistics.median(rss)
    return out


def steps(b, exe, tag):
    out = {}
    n = 40
    target = f"{b.root}/work/{tag}.txt"
    plans = {
        "bash": [paced_call(k, "bash", {"command": "true"}) for k in range(n)],
        "bash, all at once": [call(k, "bash", {"command": "true"}) for k in range(n)],
        "edit": [call(k, "edit", {"path": target, "old": f"value {k}\n", "new": f"value {k + 1}\n"}) for k in range(n)],
    }
    for name, answers in plans.items():
        with open(target, "w") as f:
            f.write("value 0\n")
        b.provider.reset(answers)
        r = b.run(exe, ["run", "go"], b.state(f"st-{tag}"))
        p = b.provider
        gaps = [(p.arrived[k + 1] - p.answered[k]) * 1e3 for k in range(n)]
        out[f"step: {name} call, answer to next request, ms"] = statistics.median(gaps)
        out[f"step: {name} call, session CPU ms per step"] = r[1] / n
        if name == "edit" and open(target).read() != f"value {n}\n":
            raise SystemExit("the edits did not apply")
    return out


def resume(b, exe, tag):
    state = f"{b.root}/long-{tag}"
    shutil.rmtree(state, ignore_errors=True)
    shutil.copytree(f"{b.root}/long", state)
    n = 5
    b.provider.reset([call(f"r{k}", "edit", {"path": f"{b.root}/work/{tag}.txt", "old": "a", "new": "a"})
                      for k in range(n)])
    r = b.run(exe, ["run", "--resume", "ses_00000000000000000000000001", "go"], state)
    p = b.provider
    return {
        "long: resume 27 MB log to first request, ms": (p.arrived[0] - r[3]) * 1e3,
        "long: next step on that context, ms": statistics.median(
            (p.arrived[k + 1] - p.answered[k]) * 1e3 for k in range(n)),
        "long: whole run, CPU ms": r[1],
        "long: peak RSS MB": r[2],
        "long: request MB": p.sizes[0] / 1e6,
    }


def tui(b, exe, tag):
    b.provider.reset([])
    state = b.state(f"st-{tag}")
    start = time.perf_counter()
    pid, fd = b.tty(exe, [], state)
    first = pump(fd, 5, until="test/model".encode())
    if b"test/model" not in first:
        raise SystemExit(f"no first frame: {first[-300:]!r}")
    frame = (time.perf_counter() - start) * 1e3
    pump(fd, 0.7)
    idle = memory(pid)
    ticks = lambda: sum(int(x) for x in open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()[11:13])
    text = "Some **bold** words, `code` and a [link](https://example.com) in a line.\n\n- item one\n- item two\n\n"
    piece = 24
    total = (text * 1200)[: 100_000]
    chunks = [b"data: " + json.dumps({"choices": [{"delta": {"content": total[i:i + piece]}}]}).encode() + b"\n\n"
              for i in range(0, len(total), piece)]

    def stream(conn):
        for i in range(0, len(chunks), 20):
            conn.sendall(b"".join(chunks[i:i + 20]))
            time.sleep(0.005)
        conn.sendall(sse([{"choices": [{"delta": {"content": "\n\nTHE-END"}}]},
                          {"choices": [{"delta": {}, "finish_reason": "stop"}]}, usage()]))

    b.provider.reset([], stream)
    before = ticks()
    os.write(fd, b"go\r")
    pump(fd, 30, until=b"THE-END")
    pump(fd, 0.3)
    used = (ticks() - before) * 1000 / os.sysconf("SC_CLK_TCK")
    after = memory(pid)
    stop(pid, fd)
    return {
        "tui: start to first frame, ms": frame,
        "tui: idle RSS MB": idle["VmRSS"] / 1024,
        "tui: idle private memory MB": idle["RssAnon"] / 1024,
        "tui: idle threads": idle["Threads"],
        "tui: CPU ms to stream a 100 KB answer": used,
        "tui: private memory after it, MB": after["RssAnon"] / 1024,
    }


def shim(b, exe, tag):
    """What one running command costs beside itself."""
    b.provider.reset([call(0, "bash", {"command": "sleep 0.6"})])
    null = os.open(os.devnull, os.O_RDWR)
    os.chdir(f"{b.root}/work")
    pid = os.posix_spawn(exe, [exe, "run", "go"], b.env(b.state(f"st-{tag}")),
                         file_actions=[(os.POSIX_SPAWN_DUP2, null, fd) for fd in (0, 1, 2)])
    time.sleep(0.4)
    kids = []
    for name in os.listdir("/proc"):
        try:
            if name.isdigit() and int(open(f"/proc/{name}/stat").read().rsplit(")", 1)[1].split()[1]) == pid:
                kids.append(int(name))
        except OSError:
            pass
    shims = [memory(k) for k in kids if any(name in open(f"/proc/{k}/cmdline", "rb").read() for name in (b"bg-shim", b"bg-warm"))]
    os.waitpid(pid, 0)
    os.close(null)
    if not shims:
        raise SystemExit("no shim found")
    return {"shim: RSS MB": shims[0]["VmRSS"] / 1024, "shim: private memory MB": shims[0]["RssAnon"] / 1024}


SCENARIOS = {"startup": startup, "steps": steps, "resume": resume, "tui": tui, "shim": shim}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("old"); ap.add_argument("new")
    ap.add_argument("--rounds", type=int, default=5)
    ap.add_argument("--only", default=",".join(SCENARIOS))
    ap.add_argument("--json")
    ap.add_argument("--dir", help="where the state goes; /dev/shm takes the disk out of the numbers")
    a = ap.parse_args()
    exes = {"old": os.path.abspath(a.old), "new": os.path.abspath(a.new)}
    root = tempfile.mkdtemp(prefix="kelir-perf-", dir=a.dir)
    try:
        b = Bench(root, Provider())
        b.provider.reset([call(0, "bash", {"command": "echo hi"})])
        seed = b.state("seed")
        b.run(exes["old"], ["run", "hi"], seed)
        src = next(f"{d}/events.jsonl" for d, _, files in os.walk(seed) if "events.jsonl" in files)
        long_log(f"{root}/long/sessions", src, "ses_00000000000000000000000001", LONG_STEPS)
        for k in range(200):
            long_log(f"{root}/many/sessions", src, f"ses_{k:026d}", 20)
        results = {tag: {} for tag in exes}
        for round_ in range(a.rounds):
            for tag in (("old", "new") if round_ % 2 == 0 else ("new", "old")):
                for name in a.only.split(","):
                    for metric, value in SCENARIOS[name](b, exes[tag], tag).items():
                        results[tag].setdefault(metric, []).append(value)
        print(f"{'':58}{'before':>10}{'after':>10}{'ratio':>8}")
        for metric, old in results["old"].items():
            x, y = statistics.median(old), statistics.median(results["new"][metric])
            print(f"{metric:58}{x:10.2f}{y:10.2f}{(f'{x / y:.1f}x' if y else '-'):>8}")
        if a.json:
            with open(a.json, "w") as f:
                json.dump(results, f, indent=1)
    finally:
        os.chdir("/")
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    main()
