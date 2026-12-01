"""opencode 2.4.3 CLI changes (batch S5): an invalid `service.json` is an error the command exits 1 with, and nothing
writes over it, while `service status` and `service stop` read only the registration file (#66687); `run` works in
the process's directory, not `$PWD` (#67047)."""
import os
import re
import socket
import subprocess

from parity.harness import _s
from parity.registry import scenario


BUN_FRAME = re.compile(r"(?m)^ {4}at .*\(/\$bunfs/root/[^)]*\)\n?")


def _free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def _run(ctx, label, args, config_text, cwd=None, pwd=None, timeout=30):
    """One CLI run with `config_text` as the service config (the harness writes a disabled one before every
    command, so it is written here after the environment is built) and `PWD` set to `pwd`."""
    env = ctx.env()
    path = os.path.join(ctx.state, "config", "opencode", "service.json")
    with open(path, "w") as f:
        f.write(config_text)
    env["PWD"] = pwd or cwd or ctx.project
    try:
        p = subprocess.run([ctx.binary, *args], cwd=cwd or ctx.project, env=env, capture_output=True, text=True,
                           timeout=timeout)
        # Bun prints the stack frames of the inspected error (`    at … (/$bunfs/root/chunk-….js:…)`); ocd prints the
        # error the same way without them.
        res = {"exit": p.returncode, "stdout": p.stdout, "stderr": BUN_FRAME.sub("", p.stderr)}
    except subprocess.TimeoutExpired as e:
        res = {"exit": "TIMEOUT", "stdout": _s(e.stdout), "stderr": _s(e.stderr)}
    with open(path) as f:
        res["config after"] = f.read()
    res["registered"] = os.path.exists(os.path.join(ctx.state, "state", "opencode", "service.json"))
    ctx.rec(label, res)
    return res


@scenario("cli243", hold_for_title=0)
def cli243_service_invalid(ctx):
    """An invalid service config (bad JSON, a wrong type, every issue at once, a legacy boolean `remote` with a bad
    port) fails `service get/set/unset`, `serve --service` (on a free port, should it get past the config) and a
    command that resolves the service (`models`), and is left as it was; `service status`, `service stop` and
    `debug heap-dump` find no service without reading it. A legacy boolean `remote` alone is still repaired."""
    ctx.set_script([])
    ctx.make_project(files={"hello.txt": "hi\n"})
    port = str(_free_port())
    configs = {
        "not json": '{"port": 4096,',
        "wrong type": '{"hostname":"127.0.0.1","port":"4096","password":"keep-me","env":{"KEEP":"1"}}\n',
        "every issue": '{"disabled":1,"remote":5,"remoteAccepted":1,"hostname":1,"port":0.5,"password":1,'
                       '"cors":[1,"a"],"env":{"A":null}}',
        "remote route": '{"remote":{},"port":99999}',
        "legacy remote, bad port": '{"remote":true,"port":"4096"}',
        "not an object": "[]",
    }
    for name, text in configs.items():
        _run(ctx, f"{name}: service get", ["service", "get"], text)
        if name in ("not json", "wrong type"):
            _run(ctx, f"{name}: service get port", ["service", "get", "port"], text)
            _run(ctx, f"{name}: service set port", ["service", "set", "port", "4097"], text)
            _run(ctx, f"{name}: service unset port", ["service", "unset", "port"], text)
            _run(ctx, f"{name}: service set remote", ["service", "set", "remote", "false"], text)
            _run(ctx, f"{name}: models", ["models"], text)
            _run(ctx, f"{name}: serve --service", ["serve", "--service", "--port", port], text, timeout=15)
            _run(ctx, f"{name}: service status", ["service", "status"], text)
            _run(ctx, f"{name}: service stop", ["service", "stop"], text)
            _run(ctx, f"{name}: debug heap-dump", ["debug", "heap-dump"], text)
    # Still read: a missing file is an empty config, and a legacy boolean `remote` is repaired (off here, so no
    # route is made).
    _run(ctx, "legacy remote false: service get", ["service", "get"], '{"remote":false,"disabled":true}')


@scenario("cli243", hold_for_title=0)
def cli243_run_directory(ctx):
    """`run` takes the process's directory even when `PWD` names another one, and resolves a relative `--file`
    there: the project's config (the mock provider) and file are found, a file only beside `PWD` is not."""
    ctx.set_script([{"text": "Read it."}, {"text": "Again."}])
    ctx.make_project(files={"note.txt": "in the project\n"})
    elsewhere = os.path.join(ctx.work, "elsewhere")
    os.makedirs(elsewhere, exist_ok=True)
    with open(os.path.join(elsewhere, "beside-pwd.txt"), "w") as f:
        f.write("only beside PWD\n")
    disabled = '{"disabled": true}\n'
    _run(ctx, "run --file note.txt (PWD elsewhere)",
         ["run", "--standalone", "-m", "mock/m1", "--file", "note.txt", "what is in it?"], disabled, pwd=elsewhere,
         timeout=90)
    _run(ctx, "run --file beside-pwd.txt (PWD elsewhere)",
         ["run", "--standalone", "-m", "mock/m1", "--file", "beside-pwd.txt", "hi"], disabled, pwd=elsewhere,
         timeout=60)
    _run(ctx, "run (PWD elsewhere)", ["run", "--standalone", "-m", "mock/m1", "hi"], disabled, pwd=elsewhere,
         timeout=90)
    ctx.rec("files sent", [m for r in ctx.mock.main_requests() for m in (r["body"] or {}).get("messages", [])
                           if m.get("role") == "user"])
