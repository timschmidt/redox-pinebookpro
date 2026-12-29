"""Small synchronous QMP client for local keyboard and display checks."""
import json


class Monitor:
    def __init__(self, stream):
        self.stream = stream

    def negotiate(self):
        if "QMP" not in json.loads(self.stream.readline()):
            raise ValueError("Expected a QMP greeting")
        self.request("qmp_capabilities")

    def request(self, command, **args):
        msg = json.dumps({"execute": command, "arguments": args})
        self.stream.write(msg.encode() + b"\n")
        self.stream.flush()
        while True:
            reply = json.loads(self.stream.readline())
            if "error" in reply:
                raise ValueError(f"QMP {command}: {reply['error']}")
            if "return" in reply:
                return reply["return"]

    def key(self, code):
        self.request("send-key", keys=[{"type": "qcode", "data": code}], **{"hold-time": 40})
