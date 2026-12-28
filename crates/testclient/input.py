"""Sends a test client every kind of input through cork's relay, and checks that it arrives.
See the README. Keep the mouse off the client's window meanwhile, as it prints that too.
"""

import os
import subprocess
import sys
import threading
import time
from pathlib import Path

BUILD = Path(__file__).parents[2] / "target/i686-pc-windows-gnu/debug"
WINE = os.environ.get("WINE", "wine")


def at(x, y):
    # The relay takes LPARAM as a signed number.
    value = (y & 0xFFFF) << 16 | (x & 0xFFFF)
    return value - (1 << 32) if value >> 31 else value


# Message, WPARAM, LPARAM, and what the client should say about it.
STEPS = [
    (0x006, 1, 0, "active"),
    (0x007, 0, 0, "focus"),
    (0x200, 0, at(0, 0), "move 0,0"),
    (0x201, 0x01, at(0, 0), "left down 0,0"),
    (0x202, 0, at(0, 0), "left up 0,0"),
    (0x201, 0x01, at(799, 599), "left down 799,599"),
    (0x202, 0, at(799, 599), "left up 799,599"),
    (0x204, 0x02, at(400, 300), "right down 400,300"),
    (0x200, 0x02, at(-5, -7), "move -5,-7"),
    (0x205, 0, at(-5, -7), "right up -5,-7"),
    (0x207, 0x10, at(10, 20), "middle down 10,20"),
    (0x208, 0, at(10, 20), "middle up 10,20"),
    (0x20B, 1 << 16 | 0x20, at(30, 40), "back down 30,40"),
    (0x20C, 1 << 16, at(30, 40), "back up 30,40"),
    (0x20B, 2 << 16 | 0x40, at(50, 60), "forward down 50,60"),
    (0x20C, 2 << 16, at(50, 60), "forward up 50,60"),
    (0x20A, 120 << 16, at(400, 300), "wheel 120 400,300"),
    (0x20A, (-120 & 0xFFFF) << 16, at(400, 300), "wheel -120 400,300"),
    # Mouse look, which is how far it moved: MOUSE_MOVED in libalembic's link.rs.
    (0xA1EB, 0, at(1, -3), "turn 1,-3"),
    (0xA1EB, 0, at(-200, 150), "turn -200,150"),
    (0x100, 0x57, 0x00110001, "key down 0x57 scan 0x11"),
    (0x102, ord("w"), 1, "typed 'w'"),
    (0x101, 0x57, 0xC0110001 - (1 << 32), "key up 0x57 scan 0x11"),
    (0x100, 0x26, 0x01480001, "key down 0x26 scan 0x148"),
    (0x101, 0x26, 0xC1480001 - (1 << 32), "key up 0x26 scan 0x148"),
    (0x102, ord("é"), 1, "typed 'é'"),
    (0x008, 0, 0, "lost focus"),
    (0x006, 0, 0, "inactive"),
    (0x010, 0, 0, "close"),
]


class Program:
    """A program in Wine, and the lines it has printed."""

    def __init__(self, *command):
        self.lines = []
        self.process = subprocess.Popen(
            [WINE, *command],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            encoding="utf-8",
        )
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.process.stdout:
            self.lines.append(line.strip())


def wait(done, what):
    deadline = time.time() + 30
    while not done():
        if time.time() > deadline:
            sys.exit(f"FAILED: {what} took too long")
        time.sleep(0.02)


relay = Program(BUILD / "cork.exe", "relay")
wait(lambda: "scanned" in relay.lines, "starting the relay")
others = {line for line in relay.lines if line.startswith("client ")}
client = Program(BUILD / "testclient.exe", "-a", "input.py", "-size", "320x240")


def new():
    return [x for x in relay.lines if x.startswith("client ") and x not in others]


wait(new, "finding the client")
pid = new()[0].split()[1]


def size(lines, start):
    """The last size in these lines, from the client itself or the relay."""
    sizes = [x[len(start) :] for x in list(lines) if x.startswith(start)]
    return sizes[-1] if sizes else None


def sizes_match(but=None):
    own = size(client.lines, "size ")
    return own not in (None, but) and size(relay.lines, f"size {pid} ") == own


# The relay says its size in its own pixels, even if Wine enlarges its window. That can be
# less than asked for, to fit the screen.
wait(sizes_match, "hearing its size")
before = size(client.lines, "size ")
# F2 changes it.
relay.process.stdin.write(f"{pid} 256 113 {0x003C0001}\n")
relay.process.stdin.write(f"{pid} 257 113 {0xC03C0001 - (1 << 32)}\n")
relay.process.stdin.flush()
wait(lambda: sizes_match(before), "hearing its new size")
# Opening its window can give it some of its own.
time.sleep(1)
client.lines.clear()

for message, wparam, lparam, _ in STEPS:
    relay.process.stdin.write(f"{pid} {message} {wparam} {lparam}\n")
relay.process.stdin.flush()
wait(lambda: f"gone {pid}" in relay.lines, "closing")
relay.process.stdin.close()
client.process.wait(10)

def is_focus(line):
    # Windows sends it these itself too, such as when another window is clicked.
    return line.endswith(("active", "focus"))


close = f"input {pid} close"
if close not in client.lines:
    sys.exit("FAILED: it didn't get 'close'")
# Closing its window can take its focus too, after everything we sent.
got = client.lines[: client.lines.index(close) + 1]
expected = [f"input {pid} {words}" for *_, words in STEPS]
for line in got:
    if expected and line == expected[0]:
        expected.pop(0)
    elif line.startswith("input ") and not is_focus(line):
        sent = expected[0] if expected else "nothing"
        sys.exit(f"FAILED: sent {sent!r}, but it got {line!r}")
if expected:
    sys.exit(f"FAILED: sent {expected[0]!r}, but it didn't arrive")
print(f"All {len(STEPS)} messages arrived as they were sent, and its size was right")
