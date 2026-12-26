// Opens the packaged app with sample data on a Mac, pictures its window in both
// themes, and tries the header: a drag moves the window, a double click zooms
// it, and full screen keeps the logo clear of the window buttons.
//
//   swift mac-window.swift <Clean Code Shit.app> <output folder>
//
// It writes the app's theme file, so it runs on disposable CI Macs only.
import AppKit

let args = CommandLine.arguments
guard ProcessInfo.processInfo.environment["GITHUB_ACTIONS"] == "true", args.count == 3 else {
  print("Runs on a GitHub-hosted Mac: swift mac-window.swift <app> <output folder>")
  exit(2)
}
let binary = URL(fileURLWithPath: args[1]).appendingPathComponent("Contents/MacOS/cleancodeshit-desktop")
let output = URL(fileURLWithPath: args[2])
let config = FileManager.default.homeDirectoryForCurrentUser
  .appendingPathComponent("Library/Application Support/app.cleancodeshit.desktop")
try FileManager.default.createDirectory(at: output, withIntermediateDirectories: true)
try FileManager.default.createDirectory(at: config, withIntermediateDirectories: true)
var problems: [String] = []

func run(_ tool: String, _ arguments: [String]) {
  let process = Process()
  process.executableURL = URL(fileURLWithPath: tool)
  process.arguments = arguments
  try? process.run()
  process.waitUntilExit()
}

func window(of pid: Int32) -> (id: Int, frame: CGRect)? {
  let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
  for entry in list where entry[kCGWindowOwnerPID as String] as? Int32 == pid {
    guard entry[kCGWindowLayer as String] as? Int == 0, let id = entry[kCGWindowNumber as String] as? Int,
      let bounds = entry[kCGWindowBounds as String] as? NSDictionary,
      let frame = CGRect(dictionaryRepresentation: bounds), frame.height > 300 else { continue }
    return (id, frame)
  }
  return nil
}

func mouse(_ type: CGEventType, _ point: CGPoint, clicks: Int64 = 1) {
  let event = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: point, mouseButton: .left)
  event?.setIntegerValueField(.mouseEventClickState, value: clicks)
  event?.post(tap: .cghidEventTap)
  usleep(40_000)
}

for theme in ["light", "dark"] {
  try theme.write(to: config.appendingPathComponent("theme"), atomically: true, encoding: .utf8)
  let app = Process()
  app.executableURL = binary
  app.environment = ProcessInfo.processInfo.environment.merging(["CCS_DESKTOP_DEMO": "1"]) { $1 }
  try app.run()
  let pid = app.processIdentifier
  defer { app.terminate() }
  func shot(_ name: String) {
    guard let id = window(of: pid)?.id else { return problems.append("\(theme): no window for \(name)") }
    run("/usr/sbin/screencapture", ["-x", "-l\(id)", output.appendingPathComponent("\(name)-\(theme).png").path])
  }
  for _ in 0..<100 where window(of: pid) == nil { usleep(100_000) }
  sleep(4)
  NSRunningApplication(processIdentifier: pid)?.activate()
  sleep(1)
  shot("mac-window")
  guard let start = window(of: pid)?.frame else { continue }
  print("\(theme): window \(start)")
  if theme == "dark" { continue }

  // Empty header, between the logo and the disk meter.
  var grip = CGPoint(x: start.minX + 260, y: start.minY + 12)
  mouse(.mouseMoved, grip)
  mouse(.leftMouseDown, grip)
  for step in 1...12 { mouse(.leftMouseDragged, CGPoint(x: grip.x + CGFloat(step * 3), y: grip.y + CGFloat(step * 5))) }
  mouse(.leftMouseUp, CGPoint(x: grip.x + 36, y: grip.y + 60))
  sleep(1)
  let moved = window(of: pid)?.frame ?? start
  print("after a drag: \(moved)")
  if moved.origin == start.origin { problems.append("the header did not move the window") }

  grip = CGPoint(x: moved.minX + 260, y: moved.minY + 12)
  for click in 1...2 {
    mouse(.leftMouseDown, grip, clicks: Int64(click))
    mouse(.leftMouseUp, grip, clicks: Int64(click))
  }
  sleep(2)
  let zoomed = window(of: pid)?.frame ?? moved
  print("after a double click: \(zoomed)")
  if zoomed == moved { problems.append("a double click did not zoom the window") }
  shot("mac-zoomed")

  let key: CGKeyCode = 3  // F
  for down in [true, false] {
    let event = CGEvent(keyboardEventSource: nil, virtualKey: key, keyDown: down)
    event?.flags = [.maskCommand, .maskControl]
    event?.post(tap: .cghidEventTap)
  }
  sleep(4)
  print("full screen: \(window(of: pid)?.frame ?? .zero)")
  shot("mac-full-screen")
}
if !problems.isEmpty {
  print(problems.joined(separator: "\n"))
  exit(1)
}
