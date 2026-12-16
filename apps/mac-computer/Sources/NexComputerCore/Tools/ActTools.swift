import AppKit

public enum ActTools {
    public static var all: [ToolSpec] {
        actions
    }

    private static let mode = Schema.enumeration(["background", "foreground"], "Default background. Foreground briefly activates the target and sends HID events.")
    private static let token = Schema.string("Element token from the latest get_window_state tree. Can supply the window identity.")
    private static let window = Schema.windowTarget.merging(["delivery_mode": mode]) { _, new in new }
    private static let target = window.merging([
        "element_token": token,
        "scope": Schema.enumeration(["window", "desktop"], "Desktop sends real HID input and requires get_desktop_state within 120 s."),
    ]) { _, new in new }
    private static let modifiers = Schema.strings("cmd/command, shift, option/alt, ctrl/control, fn")
    private static let modifierFields = ["modifiers": modifiers, "modifier": modifiers]
    private static let button = Schema.enumeration(["left", "right", "middle"], "Default left.")
    private static let zoom = Schema.bool("Use the most recent zoom image for this window.")
    private static let point = [
        "x": Schema.number("Horizontal screenshot pixel."), "y": Schema.number("Vertical screenshot pixel."),
        "from_zoom": zoom,
    ]
    private static let pointer = point.merging(modifierFields) { _, new in new }

    private static func tool(_ name: String, _ description: String, base: [String: JSONValue] = target,
                             fields: [String: JSONValue] = [:], required: [String] = [],
                             run: @escaping (ToolArgs) async throws -> ToolResult) -> ToolSpec {
        let props = base.merging(fields) { _, new in new }
        return ToolSpec(name: name, description: description, inputSchema: Schema.object(props, required: required),
                        isWrite: true) { args in
            _ = try InputGuard.shared.begin()
            return try await run(args)
        }
    }

    private static var actions: [ToolSpec] {
        [
            tool("click", "Click an element_token or screenshot x,y. Background prefers AX, then process events.",
                 fields: pointer.merging([
                    "button": button, "count": Schema.int("Click count 1–3, default 1."),
                    "action": Schema.enumeration(PointerInput.actions.keys.sorted(), "AX action for an element token."),
                 ]) { _, new in new }) { try await PointerInput.click($0, kind: .click) },
            tool("double_click", "Open an element with AXOpen or send two clicks at its center or x,y.",
                 fields: pointer) { try await PointerInput.click($0, kind: .double) },
            tool("right_click", "Show the context menu of an element or right-click at x,y.",
                 fields: pointer) { try await PointerInput.click($0, kind: .right) },
            tool("move_cursor", "Move the real cursor only in foreground or desktop mode. Background is a no-op.",
                 fields: point, required: ["x", "y"], run: PointerInput.move),
            tool("type_text", "Insert text into a token element or the focused element. Background tries AX before Unicode events.",
                 fields: ["text": Schema.string("Text to insert."), "delay_ms": Schema.int("Delay between typed characters, default 30 ms.")],
                 required: ["text"], run: KeyboardInput.type),
            tool("set_value", "Set an AX value and verify it when readable.", base: window,
                 fields: ["element_token": token, "value": ["type": ["string", "boolean"], "description": "String, or 0/1 strings or booleans for checkboxes."]],
                 required: ["element_token", "value"], run: KeyboardInput.setValue),
            tool("press_key", "Press and release a key, optionally focusing an element first.",
                 fields: modifierFields.merging(["key": Schema.string("ANSI key, return, tab, esc, arrow, page_up, f1–f12, etc.")]) { _, new in new },
                 required: ["key"]) { try await KeyboardInput.press($0, hotkey: false) },
            tool("hotkey", "Send a shortcut. Background first looks for an enabled AX menu item.",
                 fields: ["keys": Schema.strings("Modifiers then one key, e.g. [\"cmd\",\"shift\",\"h\"].")],
                 required: ["keys"]) { try await KeyboardInput.press($0, hotkey: true) },
            tool("scroll", "Scroll at an element, x,y or the window center. Page mode prefers AX scrolling.",
                 fields: pointer.merging([
                    "direction": Schema.enumeration(["up", "down", "left", "right"], "Scroll direction."),
                    "amount": Schema.int("Wheel lines, default 3."),
                    "by": Schema.enumeration(["line", "page"], "Default line."),
                 ]) { _, new in new }, required: ["direction"], run: PointerInput.scroll),
            tool("drag", "Press, drag linearly between screenshot pixels and release.",
                 fields: modifierFields.merging([
                    "from_x": Schema.number("Start x."), "from_y": Schema.number("Start y."),
                    "to_x": Schema.number("End x."), "to_y": Schema.number("End y."),
                    "from_zoom": zoom, "button": button, "duration_ms": Schema.int("Duration, default 300 ms."),
                    "steps": Schema.int("Number of dragged events, default 12."),
                 ]) { _, new in new }, required: ["from_x", "from_y", "to_x", "to_y"], run: PointerInput.drag),
            tool("invoke_menu", "Invoke a native application menu item by its full path.", base: window,
                 fields: ["path": Schema.strings("Ordered titles from menu bar to item.")], required: ["path"], run: MenuInput.invoke),
            tool("run_steps", "Execute actions and verify_state checks in order. Stop at the first failure. Optionally observe after success or failure.",
                 base: ["pid": Schema.windowTarget["pid"]!, "window_id": Schema.windowTarget["window_id"]!, "delivery_mode": mode],
                 fields: [
                    "steps": Schema.array("Each step is {tool,args}, {toolName:args}, {wait_for:predicate} or {expect:predicate|[predicate]}."),
                    "delay_ms": Schema.int("Pause between steps, default 0."),
                    "foreground_fallback": Schema.bool("Retry a refused background action once in foreground."),
                    "observe": Schema.anyObject("Final get_window_state arguments. Defaults to since=latest and no screenshot."),
                 ], required: ["steps"]) { try await RunSteps.run($0) },
        ]
    }
}
