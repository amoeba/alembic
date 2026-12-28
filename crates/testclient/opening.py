"""Checks that clients opened by `cork launch --inactive` don't take the keyboard until
they're clicked. See the README. Needs an X11 desktop of its own, with a window manager.
"""

import ctypes
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

BUILD = Path(__file__).parents[2] / "target/i686-pc-windows-gnu/debug"
WINE = os.environ.get("WINE", "wine")
OPENING = BUILD / "opening.exe"
KEY_A = 38  # Its X11 keycode.
F2 = (0x71, 0x003C0001)


class Program:
    """A program in Wine, and the lines it has printed."""

    def __init__(self, *command, **environment):
        self.lines = []
        self.process = subprocess.Popen(
            [WINE, *command],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            encoding="utf-8",
            env=os.environ | environment,
        )
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.process.stdout:
            self.lines.append(line.strip())

    def has(self, text):
        return any(text in line for line in list(self.lines))


class Client:
    """A stand-in for the game, started by cork."""

    def __init__(self, folder, name):
        self.log = Path(folder, name)
        arguments = ["--hostname", "h", "--port", "1", "--account", name, "--password", "p"]
        self.cork = Program(
            BUILD / "cork.exe",
            *["launch", "--multi", "--inactive", "--client", OPENING, *arguments],
            OPENING_LOG=f"Z:{self.log}".replace("/", "\\"),
        )
        wait(lambda: self.cork.has("PID ") and "fps " in self.read(), "opening a client")
        if self.cork.has("Warning"):
            sys.exit(f"FAILED: {self.cork.lines}")
        self.pid = next(x.split()[1] for x in self.cork.lines if x.startswith("PID "))

    def read(self):
        return self.log.read_text() if self.log.exists() else ""


def wait(done, what):
    deadline = time.time() + 30
    while not done():
        if time.time() > deadline:
            sys.exit(f"FAILED: {what} took too long")
        time.sleep(0.02)


x11, xtst = ctypes.CDLL("libX11.so.6"), ctypes.CDLL("libXtst.so.6")
x11.XOpenDisplay.restype = ctypes.c_void_p
display = ctypes.c_void_p(x11.XOpenDisplay(None))
if not display:
    sys.exit("FAILED: there's no X11 display")


def press(fake, code):
    for down in (1, 0):
        fake(display, code, down, 0)
        x11.XFlush(display)
        time.sleep(0.03)


def check_typing(what):
    """Type for a while, which only the first window should get."""
    time.sleep(0.5)
    before = sum("key down 0x41" in x for x in list(typing.lines))
    for _ in range(20):
        press(xtst.XTestFakeKeyEvent, KEY_A)
        time.sleep(0.1)
    time.sleep(0.5)
    got = sum("key down 0x41" in x for x in list(typing.lines)) - before
    if got != 20:
        sys.exit(f"FAILED: after {what}, only {got} of 20 keys went where they should")


relay = Program(BUILD / "cork.exe", "relay")
wait(lambda: relay.has("scanned"), "starting the relay")
typing = Program(BUILD / "testclient.exe", "-a", "opening.py", "-size", "200x150")
wait(lambda: typing.has(" active"), "opening the window to type in")
check_typing("opening nothing")

with tempfile.TemporaryDirectory() as folder:
    clients = []
    for name in ("first", "second"):
        clients.append(Client(folder, name))
        check_typing(f"opening the {name} client")
    # By now its window is enabled, which mustn't change anything.
    time.sleep(2)
    check_typing("enabling the clients")

    # What the launcher sends when it's clicked there, and what changes its size.
    pid = clients[0].pid
    wait(lambda: relay.has(f"client {pid}"), "finding the client")
    for message, wparam, lparam in ((0x201, 1, 0), (0x202, 0, 0), (0x100, *F2)):
        relay.process.stdin.write(f"{pid} {message} {wparam} {lparam}\n")
    relay.process.stdin.flush()
    wait(lambda: "resized" in clients[0].read(), "resizing the client")
    check_typing("clicking the client in the launcher")

    # They're on top of each other, so either could get this.
    title = f"Asheron's Call #{clients[1].pid}"
    command = ["xwininfo", "-name", title]
    window = subprocess.run(command, capture_output=True, check=True, text=True).stdout
    left, top, height = (
        int(re.search(rf"{name}: +(-?\d+)", window)[1])
        for name in ("Absolute upper-left X", "Absolute upper-left Y", "Height")
    )
    xtst.XTestFakeMotionEvent(display, -1, left + 30, top + height - 30, 0)
    press(xtst.XTestFakeButtonEvent, 1)
    wait(lambda: any(" active" in x.read() for x in clients), "activating a client")
    time.sleep(2.5)
    press(xtst.XTestFakeKeyEvent, KEY_A)
    time.sleep(0.5)
    active = [x.read() for x in clients if " active" in x.read()]
    if len(active) != 1 or "key down 0x41" not in active[0]:
        sys.exit("FAILED: the client that was clicked didn't get the key after it")
    rate = int(re.findall(r"^fps \d+ (\d+)", active[0], re.MULTILINE)[-1])
    if rate < 30:
        sys.exit(f"FAILED: the client that was clicked draws only {rate} frames a second")

    for client in clients:
        relay.process.stdin.write(f"{client.pid} 16 0 0\n")
    typing_pid = next(x.split()[1] for x in typing.lines if x.startswith("input "))
    relay.process.stdin.write(f"{typing_pid} 16 0 0\n")
    relay.process.stdin.close()
    typing.process.wait(10)
print("The clients left the keyboard alone until one was clicked, and then it got it")
