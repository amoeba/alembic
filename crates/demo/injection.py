"""Puts Alembic's DLL into a running client and takes it out, over and over. See the README.

Usage: injection.py [rounds]
"""

import json
import os
import socket
import subprocess
import sys
import threading
import time
from collections import Counter
from pathlib import Path

BUILD = Path(__file__).parents[2] / "target/i686-pc-windows-gnu/debug"
WINE = os.environ.get("WINE", "wine")
WM_CLOSE = 0x10
HOOK_TOO = 0x8000


class Launcher:
    """What a launcher does: listens for reports, and runs a relay."""

    def __init__(self):
        self.listener = socket.create_server(("127.0.0.1", 0))
        self.reports = Counter()
        self.typed = []
        self.drew = ""
        self.shown = None
        self.tells = []
        self.links = 0
        self.open_links = 0
        self.lines = []
        self.sockets = []
        threading.Thread(target=self.accept, daemon=True).start()
        port = self.listener.getsockname()[1]
        self.relay = subprocess.Popen(
            [WINE, BUILD / "cork.exe", "relay"],
            env=os.environ | {"ALEMBIC_LINK": f"127.0.0.1:{port}"},
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        )
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.relay.stdout:
            self.lines.append(line.strip())

    def accept(self):
        while True:
            try:
                client, _ = self.listener.accept()
            except OSError:
                return
            self.sockets.append(client)
            threading.Thread(target=self.listen, args=(client,), daemon=True).start()

    def listen(self, client):
        lines = client.makefile()
        # Other programs can try the port too.
        if not next(lines, "").startswith('{"hello"'):
            return
        self.links += 1
        self.open_links += 1
        for line in lines:
            kind, report = next(iter(json.loads(line).items()))
            self.reports[kind] += 1
            if kind == "chat" and "yped" in report["text"]:
                self.typed.append(report["text"])
            if kind == "chat" and report["text"].startswith("Frame"):
                self.drew = report["text"].split(": ")[1]
            if kind == "shown":
                self.shown = report
            if kind == "message":
                self.tells.append(bytes(report))
        self.open_links -= 1

    def send(self, line):
        self.relay.stdin.write(f"{line}\n")
        self.relay.stdin.flush()

    def type(self, *lines):
        commands = "".join(json.dumps({"type": line}) + "\n" for line in lines)
        # In two parts, as the DLL can get them.
        self.sockets[-1].sendall(commands[:5].encode())
        time.sleep(0.3)
        self.sockets[-1].sendall(commands[5:].encode())

    def show(self, part, on):
        command = json.dumps({"show": {"part": part, "on": on}}) + "\n"
        self.sockets[-1].sendall(command.encode())

    def close(self):
        self.relay.stdin.close()
        self.listener.close()
        for link in self.sockets:
            try:
                link.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def said(self, start):
        return [line for line in self.lines if line.startswith(start)]

    def inject(self, pid):
        links, chat = self.links, self.reports["chat"]
        self.send(f"inject {pid}")
        wait(lambda: self.links > links and self.reports["chat"] > chat + 3, "injecting")

    def eject(self, pid):
        self.send(f"eject {pid}")
        wait(lambda: self.open_links == 0, "ejecting")


def wait(done, what):
    deadline = time.time() + 20
    while not done():
        if time.time() > deadline:
            sys.exit(f"FAILED: {what} took too long")
        time.sleep(0.02)


rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 30
subprocess.Popen([WINE, BUILD / "examples/hooked.exe"])
first = Launcher()
wait(lambda: first.said("client"), "starting")
pid = first.said("client")[0].split()[1]

first.send(f"{pid} {HOOK_TOO} 1 0")
first.send(f"inject {pid}")
wait(lambda: first.said("failed"), "failing to hook")
first.send(f"{pid} {HOOK_TOO} 0 0")
# The DLL has left by itself, so the next try works.
first.lines.clear()
print("Survived a function that can't be hooked")

for _ in range(rounds):
    first.inject(pid)
    first.eject(pid)
first.inject(pid)
wait(lambda: first.reports["mouse_look"] > 0, "mouse look")
assert not first.said("failed") and not first.said("gone"), first.lines
print(f"Injected and ejected {rounds} times")

lines = ["@lifestone", "/tell Bob, hi"]
first.sockets[-1].sendall(b'{"dance":1}\n')
first.type("lifestone", lines[0], "@a\n@b", lines[1])
wait(lambda: len(first.typed) >= 2 and len(first.tells) >= 2, "typing")
time.sleep(0.5)
assert first.typed == [f"Typed {line}" for line in lines], first.typed
assert len(first.tells) == 2 and lines[1].encode() in first.tells[1], first.tells
print("Typed commands, and nothing else, and got tells")

for part, ui, world in ("ui", 0, 1), ("world", 0, 0):
    first.show(part, False)
    wait(lambda: first.drew == f"ui {ui}, world {world}, alone 1", f"hiding the {part}")
    assert first.shown == {"ui": bool(ui), "world": bool(world)}, first.shown
first.show("ui", True)
wait(lambda: first.drew == "ui 1, world 0, alone 1", "showing the ui")
first.show("ui", False)
wait(lambda: first.drew == "ui 0, world 0, alone 1", "hiding the ui again")
# Ejecting brings everything back. The UI was drawn while it was alone, which only
# another try can tell.
first.eject(pid)
first.inject(pid)
wait(lambda: first.drew == "ui 1, world 1, alone 1", "showing everything after ejecting")
print("Hid the UI and the world, and got them back")

first.send(f"{pid} {HOOK_TOO} 1 0")
first.send(f"eject {pid}")
wait(lambda: first.said("failed"), "refusing to eject")
chat = first.reports["chat"]
wait(lambda: first.reports["chat"] > chat, "chat after refusing")
first.send(f"{pid} {HOOK_TOO} 0 0")
print("Wasn't ejected from under another hook")

# A launcher doesn't take another's clients by itself.
second = Launcher()
wait(lambda: second.said("scanned"), "a second relay")
time.sleep(1)
assert second.links == 0 and first.open_links == 1
second.inject(pid)
wait(lambda: first.open_links == 0, "leaving the first launcher")
print("Moved to another launcher when asked")

second.close()
wait(lambda: first.open_links == 1, "going back to the first launcher")
first.close()
second = Launcher()
wait(lambda: second.reports["chat"] > 3, "a new launcher")
print("Found a new launcher when its own closed")

second.eject(pid)
time.sleep(1)
assert not second.said("failed") and not second.said("gone"), second.lines
second.send(f"{pid} {WM_CLOSE} 0 0")
wait(lambda: second.said(f"gone {pid}"), "closing")
second.close()
print("Closed")
