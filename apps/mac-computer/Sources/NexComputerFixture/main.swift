import AppKit

/// Known value of the secure field: e2e checks it never appears in any tool output.
let fixtureSecret = "fixture-secret-7Q2"

// NexComputerFixture: a small, deterministic AppKit window for testing nex-computer end to end.
// Every state change is written to the JSON file given by `--state-file <path>` so tests can verify effects
// independently of nex-computer's own Accessibility reads.
//
// Controls (accessibility identifiers in brackets):
//   Name field [name-field], Greet button [greet] -> greeting label [greeting] "Hello, <name>"
//   Agree checkbox [agree], Color popup [color] (Red/Green/Blue), Secret field [secret]
//   Notes text view [notes], Rows table [rows] (100 rows "Row N"), selection -> [selected-row]
//   Canvas [canvas]: an AXGroup labelled "canvas" with no AX actions; records mouse clicks, drags, scrolls and keys
//   Last event label [last-event]
//   State key "raw_events": every pointer/scroll/key event the process received, with its window number and
//   window-local location, so a test can tell "never arrived" apart from "arrived but AppKit did not route it"
//   Menu "Fixture": "Reset" (cmd+R), "Say Hi" (cmd+shift+H) -> greeting "menu: hi"

final class State {
    static let shared = State()
    var path: String?
    var values: [String: Any] = [:]

    func set(_ key: String, _ value: Any) {
        values[key] = value
        values["updated_at"] = Date().timeIntervalSince1970
        flush()
    }

    func flush() {
        guard let path, let data = try? JSONSerialization.data(withJSONObject: values, options: [.sortedKeys]) else { return }
        try? data.write(to: URL(fileURLWithPath: path), options: .atomic)
    }
}

final class Canvas: NSView {
    var onEvent: ((String) -> Void)?
    private var dragStart: NSPoint?

    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        NSColor(calibratedRed: 0.92, green: 0.95, blue: 1, alpha: 1).setFill()
        bounds.fill()
        NSColor.systemBlue.setStroke()
        NSBezierPath(rect: bounds.insetBy(dx: 1, dy: 1)).stroke()
        let s = "canvas" as NSString
        s.draw(at: NSPoint(x: 8, y: bounds.height - 22), withAttributes: [.foregroundColor: NSColor.systemBlue])
    }

    private func local(_ e: NSEvent) -> NSPoint {
        let p = convert(e.locationInWindow, from: nil)
        return NSPoint(x: p.x.rounded(), y: (bounds.height - p.y).rounded())  // top-left origin
    }

    override func mouseDown(with e: NSEvent) {
        window?.makeFirstResponder(self)
        dragStart = local(e)
        let p = local(e)
        onEvent?("mouse_down \(Int(p.x)),\(Int(p.y)) clicks=\(e.clickCount)")
    }

    override func mouseUp(with e: NSEvent) {
        let p = local(e)
        if let s = dragStart, hypot(s.x - p.x, s.y - p.y) > 4 {
            onEvent?("drag \(Int(s.x)),\(Int(s.y))->\(Int(p.x)),\(Int(p.y))")
        } else {
            onEvent?("click \(Int(p.x)),\(Int(p.y)) clicks=\(e.clickCount)")
        }
        dragStart = nil
    }

    override func rightMouseDown(with e: NSEvent) {
        let p = local(e)
        onEvent?("right_click \(Int(p.x)),\(Int(p.y))")
    }

    override func scrollWheel(with e: NSEvent) {
        onEvent?("scroll dx=\(Int(e.scrollingDeltaX)) dy=\(Int(e.scrollingDeltaY))")
    }

    override func keyDown(with e: NSEvent) {
        var mods: [String] = []
        if e.modifierFlags.contains(.command) { mods.append("cmd") }
        if e.modifierFlags.contains(.shift) { mods.append("shift") }
        if e.modifierFlags.contains(.option) { mods.append("option") }
        if e.modifierFlags.contains(.control) { mods.append("ctrl") }
        onEvent?("key \(e.charactersIgnoringModifiers ?? "") code=\(e.keyCode) mods=\(mods.joined(separator: "+"))")
    }
}

final class Controller: NSObject, NSTableViewDataSource, NSTableViewDelegate, NSTextFieldDelegate, NSTextViewDelegate {
    let window: NSWindow
    let name = NSTextField(string: "")
    let greeting = NSTextField(labelWithString: "Waiting")
    let agree = NSButton(checkboxWithTitle: "Agree", target: nil, action: nil)
    let color = NSPopUpButton(frame: .zero, pullsDown: false)
    let secret = NSSecureTextField(string: fixtureSecret)
    let notes = NSTextView()
    let table = NSTableView()
    let selected = NSTextField(labelWithString: "selected: none")
    let canvas = Canvas()
    let lastEvent = NSTextField(labelWithString: "last event: none")

    override init() {
        window = NSWindow(contentRect: NSRect(x: 200, y: 200, width: 640, height: 560),
                          styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
        super.init()
        window.title = "NexComputer Fixture"
        build()
        reset()
    }

    func build() {
        name.placeholderString = "Name"
        name.setAccessibilityIdentifier("name-field")
        name.delegate = self
        let greet = NSButton(title: "Greet", target: self, action: #selector(greetPressed))
        greet.setAccessibilityIdentifier("greet")
        greeting.setAccessibilityIdentifier("greeting")
        agree.target = self
        agree.action = #selector(agreeChanged)
        agree.setAccessibilityIdentifier("agree")
        color.addItems(withTitles: ["Red", "Green", "Blue"])
        color.target = self
        color.action = #selector(colorChanged)
        color.setAccessibilityIdentifier("color")
        secret.placeholderString = "Secret"
        secret.setAccessibilityIdentifier("secret")
        secret.delegate = self

        notes.isRichText = false
        notes.setAccessibilityIdentifier("notes")
        notes.delegate = self
        let notesScroll = NSScrollView()
        notesScroll.documentView = notes
        notesScroll.hasVerticalScroller = true
        notes.autoresizingMask = [.width]
        notes.minSize = NSSize(width: 0, height: 60)
        notes.isVerticallyResizable = true

        let col = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("row"))
        col.title = "Rows"
        table.addTableColumn(col)
        table.dataSource = self
        table.delegate = self
        table.setAccessibilityIdentifier("rows")
        let tableScroll = NSScrollView()
        tableScroll.documentView = table
        tableScroll.hasVerticalScroller = true
        selected.setAccessibilityIdentifier("selected-row")

        // Visible to AX as a plain group (so tests can find its frame) but with no actions: input to it
        // must take the pixel / key-event path.
        canvas.setAccessibilityElement(true)
        canvas.setAccessibilityRole(.group)
        canvas.setAccessibilityLabel("canvas")
        canvas.setAccessibilityIdentifier("canvas")
        canvas.onEvent = { [weak self] s in self?.record(s) }
        lastEvent.setAccessibilityIdentifier("last-event")

        let row1 = NSStackView(views: [name, greet, greeting])
        let row2 = NSStackView(views: [agree, color, secret])
        let stack = NSStackView(views: [row1, row2, notesScroll, tableScroll, selected, canvas, lastEvent])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        stack.edgeInsets = NSEdgeInsets(top: 12, left: 12, bottom: 12, right: 12)
        stack.translatesAutoresizingMaskIntoConstraints = false
        window.contentView = NSView()
        window.contentView!.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: window.contentView!.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: window.contentView!.trailingAnchor),
            stack.topAnchor.constraint(equalTo: window.contentView!.topAnchor),
            stack.bottomAnchor.constraint(equalTo: window.contentView!.bottomAnchor),
            name.widthAnchor.constraint(equalToConstant: 200),
            secret.widthAnchor.constraint(equalToConstant: 160),
            notesScroll.heightAnchor.constraint(equalToConstant: 70),
            notesScroll.widthAnchor.constraint(equalToConstant: 600),
            tableScroll.heightAnchor.constraint(equalToConstant: 140),
            tableScroll.widthAnchor.constraint(equalToConstant: 600),
            canvas.heightAnchor.constraint(equalToConstant: 120),
            canvas.widthAnchor.constraint(equalToConstant: 600),
        ])
    }

    func record(_ event: String) {
        lastEvent.stringValue = "last event: \(event)"
        State.shared.set("last_event", event)
        var log = State.shared.values["events"] as? [String] ?? []
        log.append(event)
        State.shared.set("events", Array(log.suffix(50)))
    }

    @objc func greetPressed() {
        greeting.stringValue = "Hello, \(name.stringValue)"
        State.shared.set("greeting", greeting.stringValue)
        record("greet")
    }

    @objc func agreeChanged() {
        State.shared.set("agree", agree.state == .on)
        record("agree \(agree.state == .on)")
    }

    @objc func colorChanged() {
        State.shared.set("color", color.titleOfSelectedItem ?? "")
        record("color \(color.titleOfSelectedItem ?? "")")
    }

    @objc func reset() {
        name.stringValue = ""
        greeting.stringValue = "Waiting"
        agree.state = .off
        color.selectItem(at: 0)
        secret.stringValue = fixtureSecret
        notes.string = ""
        table.deselectAll(nil)
        State.shared.values = ["name": "", "greeting": "Waiting", "agree": false, "color": "Red", "secret_length": 0,
                               "notes": "", "selected_row": -1, "events": [String](), "last_event": "reset"]
        State.shared.set("pid", Int(ProcessInfo.processInfo.processIdentifier))
        State.shared.set("window_number", window.windowNumber)
    }

    @objc func sayHi() {
        greeting.stringValue = "menu: hi"
        State.shared.set("greeting", greeting.stringValue)
        record("menu say_hi")
    }

    func controlTextDidChange(_ n: Notification) {
        State.shared.set("name", name.stringValue)
        State.shared.set("secret_length", secret.stringValue.count)
    }

    func textDidChange(_ n: Notification) { State.shared.set("notes", notes.string) }

    func numberOfRows(in tableView: NSTableView) -> Int { 100 }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        let cell = NSTextField(labelWithString: "Row \(row + 1)")
        return cell
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        let r = table.selectedRow
        selected.stringValue = r >= 0 ? "selected: Row \(r + 1)" : "selected: none"
        State.shared.set("selected_row", r >= 0 ? r + 1 : -1)
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    var controller: Controller!

    func applicationDidFinishLaunching(_ notification: Notification) {
        controller = Controller()
        buildMenu()
        controller.window.makeKeyAndOrderFront(nil)
        State.shared.set("window_number", controller.window.windowNumber)
        // Every pointer, scroll and key event the app receives, before AppKit routes it. Lets tests tell
        // "never reached the process" apart from "reached it but was not routed to the view".
        let mask: NSEvent.EventTypeMask = [.leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp,
                                           .leftMouseDragged, .mouseMoved, .scrollWheel, .keyDown, .keyUp]
        NSEvent.addLocalMonitorForEvents(matching: mask) { e in
            var line = "t=\(e.type.rawValue) win=\(e.windowNumber) loc=\(Int(e.locationInWindow.x)),\(Int(e.locationInWindow.y))"
            if let cg = e.cgEvent {
                line += " cg=\(Int(cg.location.x)),\(Int(cg.location.y))"
                line += " f91=\(cg.getIntegerValueField(CGEventField(rawValue: 91)!))"
                line += " f92=\(cg.getIntegerValueField(CGEventField(rawValue: 92)!))"
                line += " srcpid=\(cg.getIntegerValueField(.eventSourceUnixProcessID))"
            }
            line += " active=\(NSApp.isActive) key=\(NSApp.keyWindow?.windowNumber ?? 0)"
            var raw = State.shared.values["raw_events"] as? [String] ?? []
            raw.append(line)
            State.shared.set("raw_events", Array(raw.suffix(40)))
            return e
        }
    }

    func buildMenu() {
        let main = NSMenu()
        let appItem = NSMenuItem()
        main.addItem(appItem)
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "Quit NexComputer Fixture", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu

        let fixtureItem = NSMenuItem()
        main.addItem(fixtureItem)
        let fixture = NSMenu(title: "Fixture")
        let reset = NSMenuItem(title: "Reset", action: #selector(Controller.reset), keyEquivalent: "r")
        reset.target = controller
        fixture.addItem(reset)
        let hi = NSMenuItem(title: "Say Hi", action: #selector(Controller.sayHi), keyEquivalent: "H")
        hi.keyEquivalentModifierMask = [.command, .shift]
        hi.target = controller
        fixture.addItem(hi)
        fixtureItem.submenu = fixture
        NSApp.mainMenu = main
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

var args = CommandLine.arguments
if let i = args.firstIndex(of: "--state-file"), i + 1 < args.count { State.shared.path = args[i + 1] }
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = AppDelegate()
app.delegate = delegate
app.run()
