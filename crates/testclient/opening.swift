// Checks that clients opened by `cork launch --inactive-on-mac` don't take the keyboard or
// come to the front until they're clicked. See the README. Stops rather than type or click in
// anything but its own window and the clients it opened.

import AppKit

let build = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
    .appendingPathComponent("../../target/i686-pc-windows-gnu/debug").standardized.path
let environment = ProcessInfo.processInfo.environment
let folder = NSTemporaryDirectory() + "opening-\(getpid())"
let keyA: CGKeyCode = 0
var programs: [Process] = []

func fail(_ why: String) -> Never {
    print("FAILED: \(why)")
    programs.forEach { $0.terminate() }
    exit(1)
}

class TypingView: NSView {
    var keys = 0
    override var acceptsFirstResponder: Bool { true }
    override func keyDown(with event: NSEvent) { keys += 1 }
}

/// A program in Wine, whose output goes to a file.
class Program {
    let input = Pipe()
    let path: String

    init(_ arguments: [String], _ extra: [String: String] = [:]) {
        path = folder + "/\(programs.count).txt"
        FileManager.default.createFile(atPath: path, contents: nil)
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        process.arguments = [environment["WINE"] ?? "wine"] + arguments
        process.environment = environment.merging(extra) { $1 }
        process.standardInput = input
        process.standardOutput = FileHandle(forWritingAtPath: path)
        do { try process.run() } catch { fail("can't start Wine: \(error)") }
        programs.append(process)
    }

    var output: String { read(path) }

    func send(_ line: String) {
        input.fileHandleForWriting.write((line + "\n").data(using: .utf8)!)
    }
}

func read(_ path: String) -> String {
    let text = (try? String(contentsOfFile: path, encoding: .utf8)) ?? ""
    return text.replacingOccurrences(of: "\r", with: "")
}

/// A stand-in for the game, started by cork.
class Client {
    let log: String
    let pid: String

    init(_ name: String) {
        let log = folder + "/\(name).log"
        self.log = log
        let cork = Program(
            [
                build + "/cork.exe", "launch", "--multi", "--inactive-on-mac",
                "--client", build + "/opening.exe", "--hostname", "h", "--port", "1",
                "--account", name, "--password", "p",
            ],
            ["OPENING_LOG": "Z:" + log.replacingOccurrences(of: "/", with: "\\")])
        // What it does as it opens matters most, so type all along.
        let before = view.keys
        var typed = 0
        while !(cork.output.contains("PID ") && read(log).contains("fps ")) || typed < 40 {
            type("opening the \(name) client")
            typed += 1
            if typed > 300 { fail("opening the \(name) client took too long") }
        }
        if cork.output.contains("Warning") { fail(cork.output) }
        let line = cork.output.split(separator: "\n").first { $0.hasPrefix("PID ") }!
        pid = String(line.dropFirst(4))
        run(0.3)
        if view.keys - before != typed {
            fail("opening the \(name) client took \(typed - view.keys + before) of \(typed) keys")
        }
    }

    /// Its frames in the last second.
    var rate: Int {
        let line = read(log).split(separator: "\n").last { $0.hasPrefix("fps ") }
        return Int(line?.split(separator: " ").last ?? "") ?? 0
    }
}

func run(_ seconds: Double) {
    let end = Date().addingTimeInterval(seconds)
    while Date() < end {
        if let event = app.nextEvent(matching: .any, until: end, inMode: .default, dequeue: true) {
            app.sendEvent(event)
        }
    }
}

func wait(_ what: String, _ done: () -> Bool) {
    let deadline = Date().addingTimeInterval(60)
    while !done() {
        if Date() > deadline { fail("\(what) took too long") }
        run(0.05)
    }
}

var front: pid_t { NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0 }

func press(_ key: CGKeyCode) {
    for down in [true, false] {
        CGEvent(keyboardEventSource: nil, virtualKey: key, keyDown: down)!.post(tap: .cghidEventTap)
        run(0.03)
    }
}

func type(_ what: String) {
    if front != getpid() {
        let name = NSWorkspace.shared.frontmostApplication?.localizedName ?? "nothing"
        fail("after \(what), \(name) (\(front)) is in front")
    }
    press(keyA)
    run(0.05)
}

/// Type for a while, which only our window should get.
func checkTyping(_ what: String) {
    let before = view.keys
    for _ in 0..<20 { type(what) }
    run(0.3)
    if view.keys - before != 20 {
        fail("after \(what), only \(view.keys - before) of 20 keys went where they should")
    }
}

/// Windows from front to back: whose, title and where.
func windows() -> [(pid_t, String, CGRect)] {
    let options: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
    let list = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] ?? []
    return list.filter { $0["kCGWindowLayer"] as? Int == 0 }.map {
        let bounds = CGRect(dictionaryRepresentation: $0["kCGWindowBounds"] as! CFDictionary)!
        return ($0["kCGWindowOwnerPID"] as! pid_t, $0["kCGWindowName"] as? String ?? "", bounds)
    }
}

/// Click where a window shows, and return whose it is.
func click(_ title: String) -> pid_t {
    guard let (pid, _, bounds) = windows().first(where: { $0.1 == title }) else {
        fail("there's no window called \(title), or this may not record the screen")
    }
    for y in stride(from: bounds.maxY - 30, to: bounds.minY + 40, by: -20) {
        for x in stride(from: bounds.minX + 30, to: bounds.maxX - 30, by: 20) {
            let at = CGPoint(x: x, y: y)
            guard windows().first(where: { $0.2.contains(at) })?.1 == title else { continue }
            for type in [CGEventType.mouseMoved, .leftMouseDown, .leftMouseUp] {
                CGEvent(
                    mouseEventSource: nil, mouseType: type, mouseCursorPosition: at,
                    mouseButton: .left)!.post(tap: .cghidEventTap)
                run(0.05)
            }
            return pid
        }
    }
    fail("other windows cover \(title)")
}

try FileManager.default.createDirectory(atPath: folder, withIntermediateDirectories: true)
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let height = NSScreen.screens[0].frame.height
let window = NSWindow(
    // Clients open further right, and mustn't cover all of it.
    contentRect: NSRect(x: 5, y: height - 460, width: 500, height: 400),
    styleMask: [.titled], backing: .buffered, defer: false)
window.title = "opening.swift"
let view = TypingView()
window.contentView = view
window.makeKeyAndOrderFront(nil)
window.makeFirstResponder(view)
app.activate(ignoringOtherApps: true)
run(1)

let relay = Program([build + "/cork.exe", "relay"])
wait("starting the relay") { relay.output.contains("scanned") }
checkTyping("opening nothing")

let clients = ["first", "second"].map(Client.init)
checkTyping("opening the clients")

// What the launcher sends when it's clicked there, and what changes its size.
let first = clients[0]
wait("finding the client") { relay.output.contains("client \(first.pid)") }
for message in ["513 1 0", "514 0 0", "256 113 3932161"] { relay.send("\(first.pid) \(message)") }
wait("resizing the client") { read(first.log).contains("resized") }
checkTyping("clicking the client in the launcher")

// The first is larger now, so it shows behind the second.
for client in clients.reversed() {
    let unix = click("Asheron's Call #\(client.pid)")
    run(2.5)
    if front != unix { fail("clicking a client's window didn't bring it to the front") }
    press(keyA)
    run(0.5)
    if !read(client.log).contains("key down 0x41") { fail("the client didn't get the key") }
    if client.rate < 30 { fail("the client draws only \(client.rate) frames a second") }

    _ = click("opening.swift")
    run(2.5)
    checkTyping("going back from the client")
    if client.rate > 15 { fail("the client still draws \(client.rate) frames a second") }
}

for client in clients { relay.send("\(client.pid) 16 0 0") }
run(1)
try relay.input.fileHandleForWriting.close()
try? FileManager.default.removeItem(atPath: folder)
print("The clients left the keyboard alone until they were clicked, and then they got it")
