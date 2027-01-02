#!/usr/bin/env python3
"""Stand-in for Claude Code with the Bash tool: asks the model for commands and runs them (#14589).

It takes the real command line and prints stream-json; the model is reached only through $ANTHROPIC_BEDROCK_BASE_URL.
Test: `tests.test_flow`.
"""

import json
import os
import subprocess
import sys
import urllib.request


def say(**item):
    print(json.dumps(item), flush=True)


def main():
    words = sys.argv[1:]
    if words[words.index("--tools") + 1] != "Bash":
        sys.exit("only the Bash tool is expected")
    say(type="system", environment=sorted(os.environ))
    url = f"{os.environ['ANTHROPIC_BEDROCK_BASE_URL']}/model/{words[words.index('--model') + 1]}/invoke"
    history = [words[words.index("-p") + 1]]
    used = {"input_tokens": 0, "output_tokens": 0}
    while True:
        request = urllib.request.Request(url, json.dumps({"messages": history}).encode())
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request, timeout=20) as reply:
            answer = json.load(reply)
        used = {k: used[k] + answer["usage"][k] for k in used}
        if "command" not in answer:
            break
        if answer["command"] == "RAW":              # a log that is made to break its reader
            print("[" * 200000 + '\n{"type": "result", "is_error": false, "usage": {}, "total_cost_usd": 1e999}')
            return 0
        if answer["command"] == "BURST":            # far more output than any limit, as fast as it can
            os.write(1, b"x" * (180 << 20) + b"\n")       # one call: the kill does not come in between
            say(type="result", is_error=False, usage={"input_tokens": 7, "output_tokens": 1}, total_cost_usd=0.5)
            return 0
        done = subprocess.run(["/bin/bash", "-c", answer["command"]], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT)
        history.append(done.stdout.decode(errors="replace"))
        say(type="tool", output=history[-1], code=done.returncode)
    say(type="result", is_error=answer["error"], usage=used, total_cost_usd=0.25, result="finished")
    return 1 if answer["error"] else 0


sys.exit(main())
