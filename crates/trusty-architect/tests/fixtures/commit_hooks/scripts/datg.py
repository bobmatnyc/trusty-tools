import json, sys
with open("datg-calls.jsonl", "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")
