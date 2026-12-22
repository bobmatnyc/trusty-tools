"""Non-owner TA chat client."""

import http.client
import json
import re
from urllib.parse import urlsplit


def identifier(value):
    if not isinstance(value, str) or not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", value):
        raise ValueError("Invalid identifier")
    return value


class Chat:
    def __init__(self, assistant, port=47617, link=None):
        self.assistant = identifier(assistant)
        self.prefix = "/api/assistants/" + assistant
        self.port = port
        self.link = link
        if link:
            url = urlsplit(link)
            if (
                url.scheme != "https"
                or not url.hostname
                or url.username
                or url.password
                or url.query
                or url.fragment
            ):
                raise ValueError("Expected trusted TA HTTPS base URL")

    def request(self, path, body=None, stream=False):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=190)
        try:
            conn.request(
                "GET" if body is None else "POST",
                path,
                None if body is None else json.dumps(body),
                {
                    "Content-Type": "application/json",
                    "Origin": f"http://127.0.0.1:{self.port}",
                },
            )
            resp = conn.getresponse()
            if resp.status != 200:
                raise RuntimeError("TA request failed")
            if not stream:
                return json.load(resp)
            parts, event = [], ""
            for line in resp:
                if line.startswith(b"event: "):
                    event = line[7:].strip().decode()
                elif line.startswith(b"data: "):
                    if event == "chunk":
                        parts.append(json.loads(line[6:])["text"])
                    elif event == "done":
                        return "".join(parts)
                    elif event in ("error", "failed"):
                        break
            raise RuntimeError("Incomplete TA answer")
        finally:
            conn.close()

    def thread(self, tid):
        return self.request(self.prefix + "/threads/" + identifier(tid))

    def waiting(self):
        data = self.request("/api/threads?assistant=" + self.assistant)
        for item in data["threads"]:
            if item["assistant"] == self.assistant and item.get("waiting"):
                for turn in self.thread(item["id"])["turns"]:
                    req = turn.get("request") or {}
                    if req.get("status") == "open":
                        yield [item["id"], turn["turn_id"], req]

    def ask(self, text, tid=None, decision=None):
        if decision:
            turn, req, value = decision
            current = self.thread(tid)["turns"]
            if not any(
                t["turn_id"] == turn and t.get("request") == req for t in current
            ):
                raise ValueError("Stale decision")
            path = f"/threads/{identifier(tid)}/turns/{identifier(turn)}/request/answer"
            body = {"id": req["id"], "values": {req["fields"][0]["name"]: value}}
        else:
            path, body = "/chat/turn", {"text": text, "attachments": []}
            if tid:
                body["thread_id"] = identifier(tid)
        start = self.request(self.prefix + path, body)
        thread = identifier(start["thread"]["id"])
        answer = self.request(
            self.prefix + "/chat/stream/" + identifier(start["turn_id"]), stream=True
        )
        return thread, answer
