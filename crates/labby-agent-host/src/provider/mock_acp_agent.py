"""A scripted ACP v1 agent for the host's client-conformance tests.

It speaks newline-delimited JSON-RPC 2.0 on stdio like claude-agent-acp and
codex-acp, records every line it receives, raw, in MOCK_ACP_TRANSCRIPT (one
JSON string per line), and behaves as the JSON profile in MOCK_ACP_PROFILE
says:

- "initialize": the initialize result (default: ACP v1, no capabilities);
- "only_v1": what any other protocol version gets: true for an error, "exit"
  for none because the agent stops, "silent" for none ever;
- "prompt_requests": agent-to-client requests sent during session/prompt,
  each {"method", "params"}; their ids are strings, so the host must echo a
  non-integer id;
- "prompt_notifications": notifications sent during session/prompt;
- "hold_turn": when true, the turn ends only on session/cancel;
- "session": more members of the session/new result, such as "modes" and
  "configOptions"; the agent keeps those options, and each
  session/set_config_option changes one and answers with all of them.

Every answer the host sends to an agent request is recorded too. Standard
library only.
"""

import json
import os
import sys

profile = json.loads(os.environ.get("MOCK_ACP_PROFILE", "{}"))
transcript = open(os.environ["MOCK_ACP_TRANSCRIPT"], "a", encoding="utf-8")
session = profile.get("session", {})
sessions = 0


def record(line):
    transcript.write(json.dumps(line) + "\n")
    transcript.flush()


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def ok(request_id, result):
    send({"jsonrpc": "2.0", "id": request_id, "result": result})


def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    record(line)
    try:
        return json.loads(line)
    except ValueError:
        return {}


def prompt(turn_id, session_id):
    waiting = set()
    for index, request in enumerate(profile.get("prompt_requests", [])):
        request_id = f"agent-{index}"
        params = dict(request.get("params", {}))
        params.setdefault("sessionId", session_id)
        send({"jsonrpc": "2.0", "id": request_id, "method": request["method"], "params": params})
        waiting.add(request_id)
    for notification in profile.get("prompt_notifications", []):
        params = dict(notification.get("params", {}))
        params.setdefault("sessionId", session_id)
        send({"jsonrpc": "2.0", "method": notification["method"], "params": params})
    hold = profile.get("hold_turn", False)
    cancelled = False
    while waiting or (hold and not cancelled):
        message = read()
        if "method" not in message:
            waiting.discard(message.get("id"))
        elif message["method"] == "session/cancel":
            cancelled = True
        elif "id" in message:
            handle(message)
    ok(turn_id, {"stopReason": "cancelled" if cancelled else "end_turn"})


def handle(message):
    global sessions
    method = message.get("method")
    request_id = message.get("id")
    params = message.get("params") or {}
    if request_id is None:
        return  # A notification: never answered.
    if method in profile.get("on", {}):
        # {"updates": [...], "result": {...}} or {"error": {...}}, for any method,
        # or a list with one for each call.
        script = profile["on"][method]
        if isinstance(script, list):
            script = script.pop(0)
        for update in script.get("updates", []):
            send({"jsonrpc": "2.0", "method": "session/update",
                  "params": {"sessionId": params.get("sessionId"), "update": update}})
        answer = {"error": script["error"]} if "error" in script else {"result": script["result"]}
        send({"jsonrpc": "2.0", "id": request_id, **answer})
    elif method == "initialize" and profile.get("only_v1") and params.get("protocolVersion") != 1:
        if profile["only_v1"] == "exit":
            sys.exit(1)
        if profile["only_v1"] == "silent":
            print("not a protocol message", flush=True)
            return
        send({"jsonrpc": "2.0", "id": request_id,
              "error": {"code": -32022, "message": "Unsupported protocol version"}})
    elif method == "initialize":
        ok(request_id, profile.get("initialize", {"protocolVersion": 1, "agentCapabilities": {}}))
    elif method == "session/new":
        sessions += 1
        ok(request_id, {**session, "sessionId": f"s-{sessions}"})
    elif method == "session/set_mode" and params.get("modeId") in profile.get("refuse_modes", []):
        send({"jsonrpc": "2.0", "id": request_id, "error": {"code": -32000, "message": "not now"}})
    elif method in ("session/load", "session/resume", "session/close", "session/set_mode"):
        ok(request_id, {})
    elif method == "session/set_config_option" and "configOptions" in session:
        for option in session["configOptions"]:
            if option["id"] == params.get("configId"):
                value = params.get("value")
                # An agent can settle on another value than the one asked for.
                option["currentValue"] = profile.get("settles_on", {}).get(str(value), value)
        ok(request_id, {"configOptions": session["configOptions"]})
    elif method == "session/list":
        ok(request_id, {"sessions": []})
    elif method == "session/prompt":
        prompt(request_id, params.get("sessionId"))
    else:
        send({"jsonrpc": "2.0", "id": request_id,
              "error": {"code": -32601, "message": "Method not found"}})


while True:
    handle(read())
