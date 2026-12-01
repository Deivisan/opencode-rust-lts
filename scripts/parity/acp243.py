"""`opencode acp` over stdio, 2.4.3 (#66631): model options named `<provider name> / <model name>`, skills offered as
slash commands (unless a command claims the name) and attached to a `/skill` prompt, a session's new title pushed as
`session_info_update`, a usage cost that adds the subagent sessions' cost, `session/list` linking a subagent session
to its parent, and `session/load` from another directory of the session's project (a worktree) or, outside it, an
error naming the session's directory."""
import json
import os

from parity.acp227 import Acp, CHILD_UPDATES, child_update, launch
from parity.registry import scenario
from parity.session243 import git

MODEL = {"name": "Mock One", "limit": {"context": 100000, "output": 4096}, "cost": {"input": 3, "output": 15}}
SKILL = "---\nname: {name}\ndescription: {description}\n---\nSKILL-{upper}: follow the {name} checklist.\n"


def config(ctx):
    return {"model": "mock/m1", "providers": {"mock": {
        "name": "Mock Provider", "package": "@opencode/ai/providers/openai-compatible",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"},
        "models": {"m1": MODEL, "m2": dict(MODEL, name="Mock Two")}}},
        "command": {"review": {"template": "Review $ARGUMENTS", "description": "Review changes"}}}


def skills():
    return {f".opencode/skill/{name}/SKILL.md": SKILL.format(name=name, description=description, upper=name.upper())
            for name, description in (("notes", "Keep notes"), ("review", "A skill the command shadows"))}


def update_kind(kind):
    return lambda m: ((m.get("params") or {}).get("update") or {}).get("sessionUpdate") == kind


def updates(acp, kind):
    return [m["params"]["update"] for m in acp.messages if update_kind(kind)(m)]


def start(ctx, files=None, git_repo=False):
    ctx.make_project(files={**skills(), **(files or {}), "opencode.json": json.dumps(config(ctx), indent=2)},
                     git_repo=False)
    if git_repo:
        git(ctx.project, "init", "-q")
        git(ctx.project, "add", "-A")
        git(ctx.project, "commit", "-q", "-m", "initial")
    acp = Acp(ctx)
    acp.request("initialize", {"protocolVersion": 1, "clientCapabilities": CHILD_UPDATES})
    return acp


@scenario("acp")
def acp_243_catalog_and_skills(ctx):
    """the model options carry the provider's display name; the commands list the config's command, the built-in
    `compact` and the skills no command shadows; a `/notes` prompt runs with the skill attached; the generated title
    reaches the client; a failing `/goal` reports the command's own message."""
    ctx.set_script([{"match": "check the logs", "text": "Checked the logs."}])
    acp = start(ctx)
    created = acp.request("session/new", {"cwd": ctx.project, "mcpServers": []})
    sid = created["result"]["sessionId"]
    ctx.rec("new.configOptions", created["result"]["configOptions"])
    acp.wait(update_kind("available_commands_update"))
    ctx.rec("commands", updates(acp, "available_commands_update"))
    rid = acp.start("session/prompt", {"sessionId": sid, "prompt": [{"type": "text", "text": "/notes check the logs"}]})
    ctx.rec("prompt.response", (acp.response(rid) or {}).get("result"))
    ctx.rec("title.arrived", acp.wait(lambda m: update_kind("session_info_update")(m)
                                      and "title" in m["params"]["update"], timeout=15) is not None)
    acp.quiet(gap=1.5)
    ctx.rec("titles", [u for u in updates(acp, "session_info_update") if "title" in u])
    ctx.rec("usage", updates(acp, "usage_update"))
    ctx.rec("llm", [[m for m in r["body"].get("messages", []) if m.get("role") != "system"]
                    for r in ctx.mock.main_requests()])
    # A command's own failure message (its usage) reaches the client.
    for text in ("/goal", "/goal pause"):
        ctx.rec(f"command.{text}", acp.request("session/prompt", {"sessionId": sid,
                                                                "prompt": [{"type": "text", "text": text}]}))
    ctx.rec("acp.exit", acp.close())


@scenario("acp")
def acp_243_subagent_cost_and_list(ctx):
    """after a subagent finished, the next prompt's usage cost adds the subagent session's cost, and `session/list`
    links the subagent session to its parent."""
    ctx.set_script([
        launch("CHILD-A: summarize the notes"),
        {"match": "working in the background", "text": "Launched the research."},
        {"match": "CHILD-A: summarize", "text": "Child report: three notes.",
         "usage": {"prompt_tokens": 2000, "completion_tokens": 1000, "total_tokens": 3000}},
        {"match": "Child report: three notes", "text": "The research is done."},
        {"match": "follow up", "text": "Following up.",
         "usage": {"prompt_tokens": 100, "completion_tokens": 10, "total_tokens": 110}},
    ])
    acp = start(ctx)
    sid = acp.request("session/new", {"cwd": ctx.project, "mcpServers": []})["result"]["sessionId"]
    acp.wait(update_kind("available_commands_update"))
    acp.request("session/prompt", {"sessionId": sid, "prompt": [{"type": "text", "text": "start the research"}]})
    acp.wait(child_update("completed"), timeout=30)
    acp.wait(lambda m: update_kind("agent_message_chunk")(m)
             and "research is done" in str(m["params"]["update"].get("content")), timeout=30)
    acp.quiet(gap=2.0)
    before = len(updates(acp, "usage_update"))
    rid = acp.start("session/prompt", {"sessionId": sid, "prompt": [{"type": "text", "text": "follow up"}]})
    ctx.rec("follow_up.response", (acp.response(rid) or {}).get("result"))
    acp.quiet(gap=1.0)
    ctx.rec("follow_up.usage", updates(acp, "usage_update")[before:])
    listed = acp.request("session/list", {"cwd": ctx.project})
    sessions = (listed.get("result") or {}).get("sessions") or []
    ctx.rec("list", sorted(({k: v for k, v in s.items() if k != "updatedAt"} for s in sessions),
                           key=lambda s: "_meta" in s))
    ctx.rec("acp.exit", acp.close())


@scenario("acp")
def acp_243_load_from_project_directory(ctx):
    """`session/load` from a subdirectory of the session's git project (as a worktree would be) attaches it;
    from a directory outside the project it fails, naming the session's directory."""
    acp = start(ctx, files={"sub/keep.txt": "keep\n"}, git_repo=True)
    sid = acp.request("session/new", {"cwd": ctx.project, "mcpServers": []})["result"]["sessionId"]
    acp.wait(update_kind("available_commands_update"))
    sub = os.path.join(ctx.project, "sub")
    loaded = acp.request("session/load", {"sessionId": sid, "cwd": sub, "mcpServers": []})
    ctx.rec("load.sub", {k: v for k, v in loaded.items() if k != "result"}
            | {"configOptions": [o.get("id") for o in (loaded.get("result") or {}).get("configOptions") or []]})
    outside = os.path.join(os.path.dirname(ctx.project), "outside-243")
    os.makedirs(outside, exist_ok=True)
    ctx.rec("load.outside", acp.request("session/load", {"sessionId": sid, "cwd": outside, "mcpServers": []}))
    ctx.rec("acp.exit", acp.close())
    os.rmdir(outside)
