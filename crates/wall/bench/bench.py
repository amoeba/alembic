#!/usr/bin/env python3
"""Measures what showing clients in Wall costs on Linux. See README.md beside this.

Everything runs in a headless GNOME of its own, with its own X display, settings and Wine
prefix, so it can't see or change the desktop or any other client.
"""

import argparse, glob, json, os, re, shutil, signal, statistics, subprocess, sys, tempfile, threading, time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
EXE = ROOT / "target/i686-pc-windows-gnu/debug"
WALL = ROOT / "target/release/Alembic"
TICK = os.sysconf("SC_CLK_TCK")

parser = argparse.ArgumentParser()
parser.add_argument("--prefix", required=True, help="a Wine prefix only for this")
parser.add_argument("--wine", default="wine")
parser.add_argument("--clients", type=int, nargs="+", default=[1, 5, 10])
parser.add_argument("--fps", type=int, default=60)
parser.add_argument("--size", default="1024x768")
parser.add_argument("--seconds", type=int, default=15)
parser.add_argument("--repeat", type=int, default=3)
parser.add_argument("--cases", nargs="+", default=["none", "plain", "handoff", "fence"])
parser.add_argument("--uncovered", action="store_true", help="don't cover the clients")
parser.add_argument("--vsync", action="store_true", help="have clients wait for the display, with Mesa's OpenGL")
parser.add_argument("--check", action="store_true", help="count copies of unfinished frames instead")
parser.add_argument("--load", type=int, default=0, help="also run this many glxgears, to keep the GPU busy")
parser.add_argument("--hide-gpu", help="hide this device from GNOME only, like /dev/dri/renderD128, "
                    "so that the desktop uses another GPU than the fastest")
parser.add_argument("--xvfb", action="store_true", help="put clients on an X server that can't share "
                    "windows, which should fail with a message")
parser.add_argument("--play", action="store_true", help="play the first client")
parser.add_argument("--screenshot", help="save a picture of the desktop in each case here")
parser.add_argument("--out", help="add each result to this file, as a line of JSON")
options = parser.parse_args()

children = []


class Program:
    """A program in its own process group, and what it has printed."""

    def __init__(self, name, command, env, **more):
        self.name, self.lines = name, []
        self.process = subprocess.Popen(
            command, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True, errors="replace", start_new_session=True, **more)
        children.append(self)
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.process.stdout:
            self.lines.append(line.rstrip())

    def find(self, pattern, start=0):
        return [m for line in self.lines[start:] if (m := re.search(pattern, line))]

    def wait(self, pattern, seconds=60):
        deadline = time.time() + seconds
        while not (found := self.find(pattern)):
            if time.time() > deadline or self.process.poll() is not None:
                raise RuntimeError(f"{self.name} never said {pattern!r}:\n" + "\n".join(self.lines[-30:]))
            time.sleep(0.05)
        return found[0]

    def stop(self):
        if self.process.poll() is None:
            os.killpg(self.process.pid, signal.SIGTERM)
            try:
                self.process.wait(5)
            except subprocess.TimeoutExpired:
                os.killpg(self.process.pid, signal.SIGKILL)


def cpu(pid):
    try:
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        return (int(fields[11]) + int(fields[12])) / TICK
    except OSError:
        return 0


def gpu(pid):
    """Seconds of GPU time, by engine. Several files can be the same DRM client."""
    seen = {}
    for path in glob.glob(f"/proc/{pid}/fdinfo/*"):
        try:
            text = Path(path).read_text()
        except OSError:
            continue
        if client := re.search(r"^drm-client-id:\s*(\d+)", text, re.M):
            engines = re.findall(r"^drm-engine-(\w+):\s*(\d+) ns", text, re.M)
            seen[client[1]] = sum(int(ns) for _, ns in engines) / 1e9
    return sum(seen.values())


def environment(pid):
    try:
        return dict(x.split("=", 1) for x in Path(f"/proc/{pid}/environ").read_text().split("\0") if "=" in x)
    except OSError:
        return {}


def processes():
    """Ours, by what they are. Known by a variable that everything we start inherits."""
    groups = {"wall": [], "clients": [], "compositor": [], "xwayland": [], "wine": []}
    for path in glob.glob("/proc/[0-9]*"):
        pid = path.rsplit("/", 1)[1]
        if environment(pid).get("WALL_BENCH_RUN") != RUN:
            continue
        try:
            command = Path(path, "cmdline").read_text().replace("\0", " ")
        except OSError:
            continue
        kind = (
            "wall" if "Alembic --bench" in command
            else "clients" if "testclient.exe" in command
            else "compositor" if command.startswith("gnome-shell")
            else "xwayland" if "Xwayland" in command
            else "wine" if "wineserver" in command or ".exe" in command
            else None)
        if kind:
            groups[kind].append(pid)
    return groups


def measure(seconds, body=lambda: None):
    groups = processes()
    before = {k: (sum(map(cpu, v)), sum(map(gpu, v))) for k, v in groups.items()}
    started = time.time()
    body() or time.sleep(max(0, seconds - (time.time() - started)))
    elapsed = time.time() - started
    result = {}
    for kind, pids in groups.items():
        result[kind + "_cpu"] = 100 * (sum(map(cpu, pids)) - before[kind][0]) / elapsed
        result[kind + "_gpu"] = 100 * (sum(map(gpu, pids)) - before[kind][1]) / elapsed
    return result


RUN = str(os.getpid())
runtime = Path(tempfile.mkdtemp(prefix="wall-bench-"))
env = {k: v for k, v in os.environ.items() if k not in ("DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "DBUS_SESSION_BUS_ADDRESS")}
env |= {
    "WALL_BENCH_RUN": RUN, "XDG_RUNTIME_DIR": str(runtime), "GSETTINGS_BACKEND": "memory",
    "XDG_CONFIG_HOME": str(runtime / "config"), "XDG_DATA_HOME": str(runtime / "data"),
    "XDG_CACHE_HOME": str(runtime / "cache"), "XDG_STATE_HOME": str(runtime / "state"),
    "WINEPREFIX": options.prefix, "WINEDEBUG": "-all",
}


def shell(script):
    """Run JavaScript in GNOME Shell."""
    out = subprocess.run(
        ["gdbus", "call", "--session", "-d", "org.gnome.Shell", "-o", "/org/gnome/Shell",
         "-m", "org.gnome.Shell.Eval", script],
        env=env, capture_output=True, text=True)
    if not out.stdout.startswith("(true"):
        raise RuntimeError(f"GNOME Shell refused: {out.stdout}{out.stderr}")
    return out.stdout.strip()


WINDOWS = """JSON.stringify(global.get_window_actors().map(a => { const w = a.meta_window,
 r = w.get_frame_rect(); return [w.get_title(), r.x, r.y, r.width, r.height, w.is_fullscreen()]; }))"""


def run(count, case):
    clients, wall = [], None
    try:
        for i in range(count):
            clients.append(Program("client", [
                options.wine, str(EXE / "testclient.exe"), "-a", f"bench{i}", "-size", options.size,
                "-fps", str(options.fps), "-idle-fps", str(options.fps), "-log-fps"],
                env | ({"vblank_mode": "3"} if options.vsync else {})))
        for client in clients:
            client.wait(r"^fps ")
        time.sleep(2)
        if options.uncovered:
            # Beside where Wall goes, and beside each other.
            shell("""{ let i = 0; for (const a of global.get_window_actors()) { const w = a.meta_window;
              if (w.get_title()?.startsWith("Asheron")) w.move_frame(true, 1940 + 1080 * (i++), 40); } }""")
        marks = lambda: [len(c.lines) for c in clients]
        if case == "none":
            time.sleep(5)
            start = marks()
            result = measure(options.seconds)
        else:
            more = {
                "WALL_BENCH_CLIENTS": str(count), "WALL_BENCH_SECONDS": str(options.seconds),
                "WALL_BENCH_PLAY": str(int(options.play)),
                "WALL_BENCH_FULLSCREEN": str(int(not options.uncovered)),
            }
            if options.check:
                more["WALL_BENCH_CHECK"] = "1"
            if case != "fence":
                more["WALL_BENCH_FINISHED"] = "unchecked" if case == "unchecked" else "settle"
            if case == "plain":
                more["WALL_BENCH_PLAIN_DEVICE"] = "1"
            wall = Program("wall", [str(WALL), "--bench"], env | more)
            wall.wait("^start")
            start = marks()
            result = measure(options.seconds, lambda: wall.wait("^result ", options.seconds + 20))
            result |= json.loads(wall.find("^result ")[-1].string[7:])
            result["gpu"] = wall.wait("capturing with (.*)")[1]
            result["handoff"] = wall.wait("GPU-side handoff: ").string.endswith("true")
            if errors := wall.find("(?i)fail|unsupported|panick"):
                result["errors"] = [e.string for e in errors[:5]]
        rates = [[float(m[1]) for m in c.find(r"^fps \d+ ([\d.]+)", at)] for c, at in zip(clients, start)]
        result["client_fps"] = [round(statistics.mean(r), 1) if r else 0 for r in rates]
        result["windows"] = shell(WINDOWS)
        if options.screenshot:
            name = f"{options.screenshot}/{case}-{count}{'-uncovered' if options.uncovered else ''}.png"
            shell(f"""{{ const s = new imports.gi.Shell.Screenshot(); const f = imports.gi.Gio.File
              .new_for_path("{name}").replace(null, false, 0, null);
              s.screenshot(false, f, () => f.close(null)); }}""")
            time.sleep(1)
        return result
    finally:
        for program in [wall, *clients]:
            if program:
                program.stop()
        time.sleep(1)


try:
    for folder in ("config", "data", "cache", "state"):
        (runtime / folder).mkdir()
    bus = Program("dbus", ["dbus-daemon", "--session", "--nofork", "--print-address"], env)
    env["DBUS_SESSION_BUS_ADDRESS"] = bus.wait("^unix:").string
    width = 1920 + (1080 * max(options.clients) if options.uncovered else 0)
    # PulseAudio looks for its settings on the X display, which GNOME is itself the one to
    # serve, so without this it can wait for itself forever.
    shim = runtime / "nopulse.so"
    subprocess.run(["gcc", "-shared", "-fPIC", "-xc", "-", "-o", shim], check=True, text=True,
                   input="int pa_client_conf_from_x11(void *conf) { return 0; }")
    hide = ["bwrap", "--dev-bind", "/", "/", "--dev-bind", "/dev/null", options.hide_gpu] if options.hide_gpu else []
    gnome = Program("gnome-shell", [
        *hide, "gnome-shell", "--headless", "--wayland", "--unsafe-mode",
        "--virtual-monitor", f"{width}x1080@60", "--wayland-display", "wall-bench"], env | {"LD_PRELOAD": str(shim)})
    env["DISPLAY"] = gnome.wait(r"X11 display (:\d+)")[1]
    time.sleep(4)
    env["WAYLAND_DISPLAY"] = "wall-bench"
    if auth := glob.glob(str(runtime / ".mutter-Xwaylandauth*")):
        env["XAUTHORITY"] = auth[0]
    shell("Main.welcomeDialog?.close(); Main.overview.hide()")
    if options.xvfb:
        xvfb = Program("xvfb", ["Xvfb", "-displayfd", "1", "-screen", "0", "1920x1080x24"], env)
        env["DISPLAY"] = ":" + xvfb.wait(r"^(\d+)$")[1]
        env.pop("XAUTHORITY", None)
    relay = Program("relay", [options.wine, str(EXE / "cork.exe"), "relay"], env)
    relay.wait("scanned", 120)
    for _ in range(options.load):
        Program("load", ["glxgears", "-geometry", "1900x1000"], env | {"vblank_mode": "0"})
    for repeat in range(options.repeat):
        for count in options.clients:
            for case in options.cases[repeat % len(options.cases):] + options.cases[:repeat % len(options.cases)]:
                result = {"case": case, "clients_n": count, "repeat": repeat, "covered": not options.uncovered,
                          "play": options.play, "vsync": options.vsync, "fps": options.fps, "load": os.getloadavg()[0]} | run(count, case)
                print(json.dumps(result), flush=True)
                if options.out:
                    with open(options.out, "a") as out:
                        out.write(json.dumps(result) + "\n")
except Exception:
    for child in children:
        if child.name in ("gnome-shell", "relay"):
            print(child.name, "said:", *child.lines[-40:], sep="\n  ", file=sys.stderr)
    raise
finally:
    try:
        subprocess.run([options.wine + "server", "-k"], env=env, stderr=subprocess.DEVNULL)
    except OSError:
        pass  # Everything of ours is killed below anyway.
    for child in reversed(children):
        child.stop()
    # Services that the session bus started, and anything else of ours.
    for path in glob.glob("/proc/[0-9]*"):
        pid = int(path.rsplit("/", 1)[1])
        if environment(pid).get("WALL_BENCH_RUN") == RUN:
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
    time.sleep(1)
    shutil.rmtree(runtime, ignore_errors=True)
