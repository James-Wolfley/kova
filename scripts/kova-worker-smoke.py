#!/usr/bin/env python3
"""python3 kova-worker-smoke.py /path/to/kova [--probe]

Linux, Python 3.11+, Bubblewrap. --probe stops after isolated daemon startup.
Exit 77 means skipped. No host Kova socket, XDG tree or network is mounted.
"""
import argparse
import contextlib
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import threading
import time
import tomllib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit, parse_qs


def skip(reason):
    print("SKIP:", reason, file=sys.stderr)
    raise SystemExit(77)


def check(value, detail):
    if not value:
        raise AssertionError(detail)


def launch():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--probe", action="store_true")
    parser.add_argument("--managed", type=Path, help="Also test a pinned OpenCode executable offline")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error("expected an executable Kova binary")
    if os.geteuid() == 0 or not Path("/usr/bin/bwrap").is_file():
        skip("requires unprivileged Bubblewrap")
    cmd = ["/usr/bin/bwrap", "--unshare-all", "--die-with-parent", "--new-session",
           "--cap-drop", "ALL", "--clearenv", "--ro-bind", "/usr", "/usr",
           "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
           "--dir", "/run", "--dir", "/etc", "--dir", "/home",
           "--ro-bind", str(binary), "/kova",
           "--ro-bind", str(Path(__file__).resolve()), "/smoke.py",
           "--chdir", "/tmp"]
    if args.managed:
        cmd += ["--ro-bind", str(args.managed.resolve(strict=True)), "/opencode"]
    for name in ("lib", "lib64", "bin"):
        source = Path("/") / name
        if source.exists():
            cmd += ["--ro-bind", str(source.resolve()), str(source)]
    cmd += ["/usr/bin/python3", "-IB", "/smoke.py",
            os.readlink("/proc/self/ns/net"), "probe" if args.probe else "test"]
    result = subprocess.run(cmd, stdin=subprocess.DEVNULL, env={"PATH": "/usr/bin"},
                            stderr=subprocess.PIPE, text=True, timeout=90)
    if result.stderr.startswith("bwrap:"):
        skip(result.stderr.strip())
    sys.stderr.write(result.stderr)
    return result.returncode


ROOT = Path("/tmp/worker")
SOCK = ROOT / "runtime/kova/control.sock"
PROJECT = "/tmp/worker/project"
SID = "ses_shared"
TITLE = "Overlay margin"
WRITES = []
ENTRIES = f"/api/experimental/session/{SID}/instructions/entries"
notes = {}
review_started = threading.Event()
resume = threading.Event()
PROMPT = "Which tests passed?"


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, data, code=200, bare=False, **extra):
        body = json.dumps(data if bare else dict(data=data, **extra)).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        srv = self.server
        url = urlsplit(self.path)
        q = parse_qs(url.query)
        path = url.path
        if path == "/api/event":
            generation = srv.inventory
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            try:
                while not srv.done.wait(.35) and generation is srv.inventory:
                    if getattr(srv, "complete", False):
                        srv.complete = False
                        event = dict(type="session.execution.succeeded", data=dict(sessionID=SID))
                        self.wfile.write(b"data: " + json.dumps(event).encode() + b"\n\n")
                    self.wfile.write(b": fixture\n\n")
                    self.wfile.flush()
            except OSError:
                pass
            return
        if path == "/api/info":
            return self.reply({"version": "2.6.0"}, bare=True)
        if path == "/api/project":
            return self.reply([dict(id="prj_smoke", worktree=PROJECT)], bare=True)
        if path == "/api/model":
            srv.inventory.set()
            return self.reply([dict(id="mock", providerID="fixture", variants=[])])
        if path == "/api/session/active":
            return self.reply({SID: {"type": "running"}} if srv.busy else {})
        if path == ENTRIES:
            return self.reply([dict(key=k, value=v) for k, v in notes.items()])
        if path in ("/api/agent", "/api/form", "/api/permission/request"):
            return self.reply([])
        stamp = dict(created=1700000000000, updated=1700000000100,
                     busy=1700000000050, idle=1700000000020 if srv.busy else 1700000000090)
        row = dict(id=SID, title=TITLE, projectID="prj_smoke", agent="build",
                   model=dict(providerID="fixture", modelID="mock", variant="high"),
                   location=dict(directory=srv.directory), time=stamp)
        cursor = {"previous": None, "next": None}
        if path == "/api/session":
            rows = [row] if (q.get("directory", [srv.directory])[0] == srv.directory
                             and q.get("search", [""])[0].lower() in TITLE.lower()) else []
            return self.reply(rows, cursor=cursor)
        prefix = "/api/session/" + SID
        if path == prefix:
            srv.inspections += 1
            return self.reply(row)
        if path == prefix + "/message":
            return self.reply([dict(id="msg_latest", type="idle")], cursor=cursor)
        if path in [prefix + "/" + part for part in ("form", "permission", "inbox")]:
            return self.reply([])
        self.reply(None, 404)

    def write_request(self):
        path = urlsplit(self.path).path
        raw = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        record = (self.server.label, self.command, path, raw.decode(errors="replace"))
        WRITES.append(record)
        if path.startswith(ENTRIES + "/"):
            key = path.split("/")[-1]
            if self.command == "PUT":
                notes[key] = json.loads(raw)["value"]
            elif self.command == "DELETE":
                notes.pop(key)
            return self.reply({})
        if path == f"/api/session/{SID}/generate":
            if getattr(self.server, "pause", False):
                review_started.set()
                resume.wait(10)
                return self.reply(dict(text=json.dumps([dict(key="test", previous="keep exact",
                    value="stale edit", reason="must be discarded")])))
            return self.reply(dict(text=json.dumps([dict(key="test", previous=None,
                value="keep exact", reason="before compaction")])))
        if path == f"/api/session/{SID}/compact":
            return self.reply({})
        if self.command == "POST" and path == f"/api/session/{SID}/prompt":
            return self.reply(dict(id="inbox_smoke"))
        self.reply(None, 405)

    do_POST = do_PUT = do_PATCH = do_DELETE = write_request


def request(req):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(45)
        client.connect(str(SOCK))
        client.sendall(json.dumps(req).encode() + b"\n")
        with client.makefile("rb") as stream:
            line = stream.readline(2**20)
        check(line, f"{req['op']}: no IPC response")
        return json.loads(line)


def ipc(action, reject=False, **args):
    response = request(dict(op="worker_session", action=action, args=args))
    check(response.get("kind") == ("error" if reject else "ok"), (action, response))
    if reject:
        check(reject in response["message"].lower(), (action, response))
        return response
    return json.loads(response["message"])


@contextlib.contextmanager
def daemon(env, servers):
    config = tomllib.loads((ROOT / "config/kova/config.toml").read_text())
    check(config["connections"] == [s.config for s in servers], "unexpected connections")
    check(config["brain"]["mcp_bind"] == "127.0.0.1:0", "unexpected MCP bind")
    for srv in servers:
        srv.inventory = threading.Event()
    SOCK.unlink(missing_ok=True)
    log = ROOT / "daemon.log"
    with log.open("wb") as out:
        proc = subprocess.Popen(["/kova", "daemon"], env=env, cwd=ROOT,
                                stdout=out, stderr=out, stdin=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 15
            while not SOCK.is_socket() or not all(s.inventory.is_set() for s in servers):
                check(proc.poll() is None and time.monotonic() < deadline,
                      f"daemon status={proc.poll()} socket={SOCK.is_socket()} inventory={[s.inventory.is_set() for s in servers]}")
                time.sleep(.04)
            yield
        except Exception:
            print(log.read_text(errors="replace")[-2000:], file=sys.stderr)
            raise
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=4)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def managed_smoke(env, servers):
    def manage(action, source=None):
        result = request(dict(op="managed_brain", action=action, source=source))
        check(result["kind"] == "ok", result.get("message"))
        return json.loads(result["message"])

    def view():
        return request(dict(op="memory", action=dict(action="history")))["view"]["entries"]

    with daemon(env, servers):
        previous = view()
        check(previous and not manage("status")["selected"], "unexpected initial mode")
        bad = request(dict(op="managed_brain", action="install", source="/kova"))
        check(bad["kind"] == "error" and not manage("status")["selected"], "accepted wrong binary")
        status = manage("install", "/opencode")
        check(status["installed"] and status["running"] and status["selected"], status)
        check(not view(), "managed notebook inherited paired notes")
        check(Path(status["project"], ".opencode/agents/kova.md").is_file(), status)
        result = request(dict(op="provider", request_id=1, action="Discover",
                              target=dict(connection_id="@managed", directory=status["project"])))
        check(result["kind"] == "provider", result.get("message"))
        catalog = result["reply"]["Catalog"]
        check(catalog["accounts"] == [], "expected no inherited accounts")
        check(isinstance(catalog["integrations"], list), "invalid provider catalog")
        print("PASS: managed provider discovery with no inherited accounts")
        check(not ipc("search_sessions", search=TITLE)["sessions"], "paired Brain leaked as worker")
        # Only processes in this disposable PID namespace are visible.
        def children():
            return {int(p.parent.name) for p in Path("/proc").glob("[0-9]*/exe")
                    if p.is_symlink() and p.resolve().name == "opencode"}
        original = children()
        check(len(original) == 1, original)
        os.kill(next(iter(original)), 9)
        deadline = time.monotonic() + 25
        while not children().difference(original):
            check(time.monotonic() < deadline, "no replacement after child exit")
            time.sleep(.25)
        check(manage("status")["running"], "replacement failed readiness")
        print("PASS: managed server recovered after a forced exit")
    with daemon(env, servers):
        deadline = time.monotonic() + 25
        while not (status := manage("status"))["running"]:
            check(time.monotonic() < deadline, status)
            time.sleep(.25)
        check(status["selected"] and not view(), status)
        status = manage("stop")
        check(not status["running"] and not status["selected"] and view() == previous, status)
        cfg = tomllib.loads((ROOT / "config/kova/config.toml").read_text())
        check(cfg["brain"]["connection_id"] == "alpha" and cfg["brain"]["session_id"] == SID,
              "paired conversation changed")
        print("PASS: managed install, isolated notes, restart and paired conversation restore")


def exercise(env, servers, probe):
    idle, busy = servers
    with daemon(env, servers):
        check(not WRITES, WRITES)
        if probe:
            print("PASS: isolated daemon startup and private socket only")
            return
        result = ipc("search_sessions", search=TITLE, directory=PROJECT)
        rows = result["sessions"]
        check(not result["errors"] and len(rows) == 2, result)
        check({(r["connection"], r["id"], r["title"], r["directory"], r["busy"])
               for r in rows} == {(s.label, SID, TITLE, PROJECT, s.busy) for s in servers}, rows)
        for srv in servers:
            inspected = ipc("inspect_session", connection=srv.label, session_id=SID)
            check(inspected["session"]["busy"] is srv.busy, inspected)
        handles = [ipc("attach_session", connection=s.label, session_id=SID)
                   ["attachment"]["handle"] for s in servers]
        h, b = handles
        check(h and b and h != b, handles)
        check(ipc("focus_session", handle=h)["focus"] == h, "focus did not change")
        ipc("pin_session", handle=h, pinned=True)
        result = ipc("send_to_session", handle=b, prompt=PROMPT)
        check(result["queued"] is True, result)
        check(len(WRITES) == 1 and WRITES[0][:3] == (busy.label, "POST", f"/api/session/{SID}/prompt")
              and json.loads(WRITES[0][3]) == {"text": PROMPT, "delivery": "queue"}, WRITES)
        WRITES.clear()
        ipc("detach_session", handle=b)
        check(not WRITES, WRITES)
        print("PASS: duplicate titles and IDs, inspect, attach, queued busy update, detach")
    with daemon(env, servers):
        state = ipc("worker_status")
        check([a["handle"] for a in state["attachments"]] == [h], state)
        check(state["attachments"][0]["pinned"] is True, state)
        print("PASS: pinned handle and detach survived restart")
        check(not WRITES, WRITES)
        check(ipc("send_to_session", handle=h, prompt=PROMPT)["queued"] is False, "idle chat")
        check(len(WRITES) == 1 and WRITES[0][:3] == (idle.label, "POST", f"/api/session/{SID}/prompt")
              and json.loads(WRITES[0][3]) == {"text": PROMPT, "delivery": "queue"}, WRITES)
        print("PASS: one exact plain-text prompt on idle server")
        idle.directory = PROJECT + "-moved"
        before = idle.inspections
        ipc("send_to_session", handle=h, prompt="Must not arrive", reject="moved")
        check(idle.inspections > before, "moved rejection without fresh session GET")
        ipc("detach_session", handle=h)
        state = ipc("worker_status")
        check(not state["attachments"] and state["focus"] is None, state)
    check(len(WRITES) == 1, WRITES)
    print("PASS: moved session rejected, no extra writes, detached")
    idle.directory = PROJECT
    path = ROOT / "config/kova/config.toml"
    path.write_text(path.read_text().replace("[brain]", f'[brain]\nconnection_id="alpha"\nsession_id="{SID}"'))
    with daemon(env, servers):
        def policy(enabled):
            res = request(dict(op="memory", action=dict(action="policy",
                policy=dict(enabled=enabled, housekeeping=enabled, turns=1, quiet_seconds=10))))
            check(res["kind"] == "ok", res.get("message"))
        policy(True)
        WRITES.clear()
        result = request(dict(op="compact_brain"))
        check(result["kind"] == "ok", result.get("message"))
        posts = [r[2] for r in WRITES if r[1] == "POST"]
        check(posts == [f"/api/session/{SID}/{op}" for op in ("generate", "compact")], posts)
        check(any(v.get("value") == "keep exact" for v in notes.values()), notes)
        idle.pause = True
        start = time.monotonic()
        result = request(dict(op="send_text_turn", text="Answer in text only."))
        check(result["kind"] == "ok", result.get("message"))
        idle.complete = True
        check(review_started.wait(18) and time.monotonic() - start >= 10, "idle timing")
        result = request(dict(op="memory", action=dict(action="set", key="other",
            value="panel edit", reason="invalidate review")))
        check(result["kind"] == "ok", result.get("message"))
        idle.pause = False
        resume.set()
        # The manual compaction waits on the review lock. Skip its own generation.
        result = request(dict(op="memory", action=dict(action="policy",
            policy=dict(enabled=True, housekeeping=True, before_compaction=False))))
        check(result["kind"] == "ok", result.get("message"))
        check(request(dict(op="compact_brain"))["kind"] == "ok", "compact failed")
        check(sum(r[2].endswith("/generate") for r in WRITES) == 2, WRITES)
        check(sum(r[2].endswith("/prompt") for r in WRITES) == 1, WRITES)
        print("PASS: quiet review after completed user turn, no extra chat prompts")
        policy(False)
        check(not notes, notes)
        view = request(dict(op="memory", action=dict(action="history")))["view"]
        check(view["entries"] == {"test":"keep exact", "other":"panel edit"}
              and view["history"][1]["source"] == "housekeeping", view)
        WRITES.clear()
        check(request(dict(op="compact_brain"))["kind"] == "ok", "compact failed")
        check(len(WRITES) == 1 and WRITES[0][2].endswith("/compact"), WRITES)
        print("PASS: review before compaction, saved revision, disabled projection and generation")


def inside():
    if (os.readlink("/proc/self/ns/net") == sys.argv[1]
            or socket.if_nameindex() != [(1, "lo")] or Path("/dev/snd").exists()
            or any(any(Path(d).iterdir()) for d in ("/run", "/home", "/tmp"))
            or os.getpid() > 2):
        skip("sandbox isolation checks failed")
    os.umask(0o077)
    ROOT.mkdir()
    Path(PROJECT).mkdir()
    env = dict(HOME=str(ROOT), TMPDIR="/tmp", PATH="/nonexistent", RUST_LOG="warn,kova::daemon=info",
               PIPEWIRE_REMOTE="missing", PULSE_SERVER="unix:/tmp/absent",
               DBUS_SESSION_BUS_ADDRESS="unix:path=/tmp/absent", TOKIO_WORKER_THREADS="3")
    for name in ("config", "data", "cache", "state", "runtime"):
        path = ROOT / name
        (path / "kova").mkdir(parents=True)
        env["XDG_" + name.upper() + ("_DIR" if name == "runtime" else "_HOME")] = str(path)
        env["KOVA_" + name.upper() + "_DIR"] = str(path / "kova")
    with contextlib.ExitStack() as stack:
        servers = []
        config = '[dictation]\nmode="Assistant"\n[brain]\nmcp_bind = "127.0.0.1:0"\n'
        for label in ("alpha", "beta"):
            srv = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Handler))
            srv.label, srv.busy, srv.directory = label, label == "beta", PROJECT
            srv.inspections, srv.done = 0, threading.Event()
            srv.config = dict(id=label, name=label, base_url=f"http://127.0.0.1:{srv.server_port}")
            config += "\n[[connections]]\n" + "".join(f'{k} = "{v}"\n' for k, v in srv.config.items())
            threading.Thread(target=srv.serve_forever, daemon=True).start()
            stack.callback(srv.shutdown)
            stack.callback(srv.done.set)
            servers.append(srv)
        (ROOT / "config/kova/config.toml").write_text(config)
        try:
            exercise(env, servers, sys.argv[2] == "probe")
            if Path("/opencode").is_file() and sys.argv[2] != "probe":
                managed_smoke(env, servers)
        finally:
            print("Mock server writes:", [r[:3] for r in WRITES])


if __name__ == "__main__":
    if __file__ == "/smoke.py" and len(sys.argv) == 3 and sys.argv[1].startswith("net:["):
        inside()
    else:
        sys.exit(launch())
