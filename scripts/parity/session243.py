"""opencode 2.4.3 session and tool changes (batch S1): Plan mode as agent instructions, `read`'s whole lines and
oversized-line excerpt, grep's match window and note, a patch's whole `+` lines, "Allow always" saving a web site,
a Markdown agent's `name`, and the project ID and branch list of git repositories."""
import os
import subprocess

from parity.loop import run_prompt
from parity.registry import scenario
from parity.sessions import boot


def call(name, args, id):
    return {"name": name, "args": args, "id": id}


def git(cwd, *args):
    # A fixed date gives both binaries the same root commit, so the same project ID.
    env = {**os.environ, "GIT_AUTHOR_DATE": "2026-11-29T00:00:00Z", "GIT_COMMITTER_DATE": "2026-11-29T00:00:00Z"}
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", *args],
                   cwd=cwd, check=True, capture_output=True, env=env)


def _instruction_texts(ctx, marker):
    """Per model request: where the agent instructions appear. The system prompt is cut to the part from `marker`
    (the rest of it, such as the Code Mode catalog, belongs to other batches), and every other message is kept."""
    out = []
    for r in ctx.mock.main_requests():
        body = r["body"]
        if not isinstance(body, dict):
            continue
        messages = body.get("messages", [])
        system = messages[0].get("content", "") if messages and messages[0].get("role") == "system" else ""
        if isinstance(system, list):
            system = "".join(p.get("text", "") for p in system)
        at = system.find(marker)
        out.append({"system": system[at:at + 400] if at >= 0 else None,
                    "messages": [m for m in messages[1:]]})
    ctx.rec("requests", out)


@scenario("session243", hold_for_title=0)
def s243_plan_instructions(ctx):
    """Plan mode as agent instructions: a session started in plan has them in its system prompt; switching to plan
    adds them before the next prompt, switching away withdraws them, and switching away and back sends nothing.
    The agent list shows Plan's `instructions`, and no synthetic reminders are stored."""
    boot(ctx, [{"text": "One."}, {"text": "Two."}, {"text": "Three."}, {"text": "Four."}, {"text": "Five."}])
    started = ctx.create_session("create.plan", title="Started in plan", agent="plan")
    ctx.call("agents", "GET", "/api/agent")
    ctx.prompt(started, "First")
    sid = ctx.create_session(title="Switches")
    ctx.prompt(sid, "First")
    ctx.call("agent.plan", "POST", f"/api/session/{sid}/agent", {"agent": "plan"})
    ctx.prompt(sid, "Second")
    ctx.call("agent.build", "POST", f"/api/session/{sid}/agent", {"agent": "build"})
    ctx.prompt(sid, "Third")
    ctx.call("agent.plan.again", "POST", f"/api/session/{sid}/agent", {"agent": "plan"})
    ctx.call("agent.build.again", "POST", f"/api/session/{sid}/agent", {"agent": "build"})
    ctx.prompt(sid, "Fourth")
    ctx.call("messages.started", "GET", f"/api/session/{started}/message")
    ctx.call("messages", "GET", f"/api/session/{sid}/message")
    _instruction_texts(ctx, "You are in Plan mode")


@scenario("session243")
def s243_read_grep_patch(ctx):
    """read returns whole lines and a line over 50 KB alone, as an excerpt; grep shows a long line around its first
    match and says it hides more; a patch's final empty `+` line is a blank last line."""
    long_line = "a" * 3000
    files = {
        "big.txt": "one\n" + "z" * (60 * 1024) + "\nthree\n",
        "wide.txt": (long_line + "\n") * 3,
        "gen.txt": "y" * (35 * 1024) + "needle" + "y" * (35 * 1024) + "needle\n",
    }
    run_prompt(ctx, [
        {"tools": [call("read", {"path": "wide.txt"}, "call_whole")]},
        {"tools": [call("read", {"path": "big.txt"}, "call_before")]},
        {"tools": [call("read", {"path": "big.txt", "offset": 2}, "call_oversized")]},
        {"tools": [call("read", {"path": "big.txt", "offset": 9}, "call_past_end")]},
        {"tools": [call("grep", {"pattern": "needle"}, "call_grep")]},
        {"tools": [call("patch", {"patchText": "*** Begin Patch\n*** Add File: notes.md\n+# Title\n+\n*** End Patch"},
                        "call_patch")]},
        {"tools": [call("read", {"path": "notes.md"}, "call_notes")]},
        {"text": "Done."},
    ], text="look", files=files, config_extra={"permission": {"*": "allow"}})


@scenario("session243", hold_for_title=0)
def s243_webfetch_always(ctx):
    """"Allow always" on a webfetch ask saves the site (`origin` and `origin/*`), so another page of the site is
    fetched without asking."""
    base = f"http://127.0.0.1:{ctx.mock.port}"
    ctx.mock.routes["/a"] = (200, "page a\n")
    ctx.mock.routes["/b"] = (200, "page b\n")
    boot(ctx, [
        {"tools": [call("webfetch", {"url": f"{base}/a", "format": "text"}, "call_a")]},
        {"tools": [call("webfetch", {"url": f"{base}/b", "format": "text"}, "call_b")]},
        {"text": "Done."},
    ], config_extra={"permission": {"webfetch": "ask"}})
    sid = ctx.create_session()
    mark = len(ctx.server.events)
    ctx.prompt(sid, "fetch", wait=False)
    ev = ctx.wait_for("permission.asked", start=mark, timeout=30)
    if ev:
        ctx.rec("asked.save", ev["data"].get("save"))
        ctx.call("permission.reply", "POST", f"/api/session/{sid}/permission/{ev['data']['id']}/reply",
                 {"decision": "always"})
    ctx.wait_idle(sid, start=mark)
    ctx.call("permission.saved", "GET", "/api/permission/saved")
    ctx.call("messages", "GET", f"/api/session/{sid}/message")


@scenario("session243", hold_for_title=0)
def s243_agents_and_git(ctx):
    """A Markdown agent's `name` frontmatter names it; a git repository without commits gets its directory's project
    ID (not `global`); after a commit, branches ending in `/HEAD` are listed and symbolic refs are not."""
    ctx.set_script([])
    ctx.make_project(files={".opencode/agents/reviewer.md": "---\nname: named\ndescription: Named reviewer\n"
                                                            "mode: subagent\n---\nReview only.\n"})
    git(ctx.project, "init", "-q")
    git(ctx.project, "branch", "-M", "main")
    ctx.start()
    ctx.booted()
    agents = ctx.data("agents", "GET", "/api/agent", record=False)
    ctx.rec("agents.ids", sorted(a.get("id") for a in agents) if isinstance(agents, list) else agents)
    ctx.call("location.unborn", "GET", "/api/location")
    ctx.call("projects.unborn", "GET", "/api/project")
    git(ctx.project, "commit", "-q", "--allow-empty", "-m", "initial")
    git(ctx.project, "branch", "topic/HEAD")
    git(ctx.project, "update-ref", "refs/remotes/origin/main", "HEAD")
    git(ctx.project, "update-ref", "refs/remotes/origin/topic/HEAD", "HEAD")
    git(ctx.project, "symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main")
    ctx.call("branches", "GET", "/api/vcs/branch")
    ctx.call("branches.search", "GET", "/api/vcs/branch?search=HEAD")
    ctx.call("location.reload", "POST", "/api/location/reload")
    ctx.call("location.born", "GET", "/api/location")
    ctx.call("projects.born", "GET", "/api/project")
