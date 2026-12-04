"""Local-provider support for e2e_assistants_recovery.sh (#12453)."""

import json
import os
import sys


def launch(arguments):
    # Everything before the absolute binary path is a harness-owned setting.
    env = {}
    while arguments and not arguments[0].startswith("/"):
        key, value = arguments.pop(0).split("=", 1)
        env[key] = value
    for key in ("OLLAMA_HOST", "TRUSTY_LOCAL_API_KEY"):
        if key in os.environ:
            env[key] = os.environ[key]
    os.execve(arguments[0], arguments, env)


def verify(surface, path, expected):
    with open(path, encoding="utf-8") as stream:
        if surface == "http":
            answer = json.load(stream)["answer"]
        else:
            replies = [json.loads(line) for line in stream if line.strip()]
            reply, = [r["result"] for r in replies if r.get("id") == 2]
            if reply.get("isError") is not False:
                return False
            answer = "\n".join(item["text"] for item in reply["content"]
                               if item.get("type") == "text")
    return isinstance(answer, str) and answer.strip() == expected


if __name__ == "__main__":
    if sys.argv[1] == "launch":
        launch(sys.argv[2:])
    try:
        passed = verify(*sys.argv[1:])
    except (KeyError, TypeError, ValueError, OSError):
        passed = False
    sys.exit(0 if passed else 1)
