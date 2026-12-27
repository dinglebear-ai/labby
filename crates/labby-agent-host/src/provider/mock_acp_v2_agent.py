"""A scripted ACP v2 agent for the host's tests.

Like mock_acp_agent.py it speaks newline-delimited JSON-RPC 2.0 on stdio,
records every line it receives in MOCK_ACP_TRANSCRIPT and follows the JSON
profile in MOCK_ACP_PROFILE. It speaks version 2 only:

- "capabilities": the `initialize` capabilities (default: a bare session);
- "setup": more members of the session/new and session/resume results; its
  "configOptions" are what session/set_config_option changes and answers;
- "started", "resumed", "prompt": the steps it takes after it answered
  session/new, before it answers session/resume, and for each session/prompt;
- "prompts": a list of such steps per prompt, used up before "prompt".
  This and "resumed" can also be an object with one such list per session id;
- "on": for any method, {"steps": [...], "result": {...}} or with "error".

A step is a list whose first item names it:

- ["update", {...}]: a session/update;
- ["notify", method, params]: another notification;
- ["ask", id, method, params]: a request of its own;
- ["answer", messageId]: answer the prompt;
- ["refuse", error]: answer it with an error;
- ["wait", id]: read until the host answered that request;
- ["wait_for", method]: read until the host sent that method;
- ["wait_file", path]: read nothing until the test has made that file;
- ["once", path, steps]: take these steps, but only the first time any agent
  gets here, for which it makes that file;
- ["sleep", seconds]: do nothing for a while;
- ["exit"]: end the process.

Standard library only.
"""

import json
import os
import sys
import time

profile = json.loads(os.environ.get("MOCK_ACP_PROFILE", "{}"))
transcript = open(os.environ["MOCK_ACP_TRANSCRIPT"], "a", encoding="utf-8")
setup = profile.get("setup", {})
answered = set()
seen = set()
sessions = 0


def send(message):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
    sys.stdout.flush()


def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    transcript.write(json.dumps(line) + "\n")
    transcript.flush()
    message = json.loads(line)
    if "method" in message:
        seen.add(message["method"])
    else:
        answered.add(message["id"])
    return message


def of(script, session_id):
    return script.get(session_id, []) if isinstance(script, dict) else script


def take(steps, session_id, prompt_id=None):
    for name, *args in steps:
        if name == "update":
            send({"method": "session/update", "params": {"sessionId": session_id, "update": args[0]}})
        elif name == "notify":
            send({"method": args[0], "params": args[1]})
        elif name == "ask":
            send({"id": args[0], "method": args[1], "params": {"sessionId": session_id, **args[2]}})
        elif name == "answer":
            send({"id": prompt_id, "result": {"messageId": args[0]}})
        elif name == "refuse":
            send({"id": prompt_id, "error": args[0]})
        elif name == "wait":
            while args[0] not in answered:
                handle(read())
        elif name == "wait_for":
            while args[0] not in seen:
                handle(read())
        elif name == "wait_file":
            while not os.path.exists(args[0]):
                time.sleep(0.01)
        elif name == "once":
            if not os.path.exists(args[0]):
                open(args[0], "w", encoding="utf-8").close()
                take(args[1], session_id, prompt_id)
        elif name == "sleep":
            time.sleep(args[0])
        elif name == "exit":
            sys.exit(1)


def handle(message):
    global sessions
    method = message.get("method")
    request_id = message.get("id")
    params = message.get("params") or {}
    if method is None or request_id is None:
        return
    if method in profile.get("on", {}):
        script = profile["on"][method]
        take(script.get("steps", []), params.get("sessionId"))
        send({"id": request_id, **({"error": script["error"]} if "error" in script
                                   else {"result": script.get("result", {})})})
    elif method == "initialize":
        if params.get("protocolVersion") != 2:
            send({"id": request_id, "error": {"code": -32022, "message": "Unsupported protocol version"}})
            return
        send({"id": request_id, "result": {
            "protocolVersion": 2,
            "info": {"name": "mock", "version": "1.0.0"},
            "capabilities": profile.get("capabilities", {"session": {}}),
            "authMethods": [],
        }})
    elif method == "session/new":
        sessions += 1
        send({"id": request_id, "result": {**setup, "sessionId": f"s-{sessions}"}})
        take(profile.get("started", []), f"s-{sessions}")
    elif method == "session/resume":
        take(of(profile.get("resumed", []), params["sessionId"]), params["sessionId"])
        send({"id": request_id, "result": setup})
    elif method == "session/set_config_option":
        for option in setup["configOptions"]:
            if option["configId"] == params["configId"]:
                option["currentValue"] = params["value"]
        send({"id": request_id, "result": {"configOptions": setup["configOptions"]}})
    elif method == "session/prompt":
        scripts = of(profile.get("prompts"), params["sessionId"])
        take(scripts.pop(0) if scripts else profile.get("prompt", []), params["sessionId"], request_id)
    elif method == "session/close":
        send({"id": request_id, "result": {}})
    else:
        send({"id": request_id, "error": {"code": -32601, "message": "Method not found"}})


while True:
    handle(read())
