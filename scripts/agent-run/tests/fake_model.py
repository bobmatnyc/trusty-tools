"""A model on a unix socket that answers with a fixed list of bash commands, then ends (#14589).

Usage: fake_model.py SOCKET COMMANDS.json. It keeps no state: the length of the history picks the command. The command
`ERROR` makes the agent report a failure. No provider is contacted and nothing costs money.
Test: `tests.test_flow`.
"""

import json
import socketserver
import sys
from http.server import BaseHTTPRequestHandler


def main(path: str, commands: list[str]) -> None:
    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            turn = len(json.loads(self.rfile.read(int(self.headers["Content-Length"])))["messages"]) - 1
            command = commands[turn] if turn < len(commands) else ""
            answer = {"usage": {"input_tokens": 100, "output_tokens": 10}, "error": command == "ERROR"}
            if command not in ("", "ERROR"):
                answer["command"] = command
            data = json.dumps(answer).encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def address_string(self) -> str:
            return "socket"

        def log_message(self, *args: object) -> None:
            pass

    class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
        daemon_threads = True

    with Server(path, Handler) as server:
        server.serve_forever()


if __name__ == "__main__":
    with open(sys.argv[2], encoding="utf-8") as f:
        main(sys.argv[1], json.load(f))
