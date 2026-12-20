import ApplicationServices
import Foundation

enum MenuInput {
    // Recheck after potentially slow AX traversal and enabled reads.
    private static func press(_ item: AXNode, target: InputTarget) throws -> Bool {
        try item.inputAction(kAXPressAction, via: "ax-menu", ticket: target.ticket) {
            try target.checkDestination()
        }
    }

    static func shortcut(_ chord: KeyChord, target: InputTarget) throws -> ToolResult? {
        try target.checkDestination()
        guard let bar = target.app?.menuBar else { return nil }
        var pending = Array(bar.children.reversed())
        var visited = 0
        var disabled: AXNode?
        while visited < 4000, let item = pending.popLast() {
            visited += 1
            try target.ticket.check()
            if item.role == kAXMenuItemRole,
               let character = item.string(kAXMenuItemCmdCharAttribute), !character.isEmpty,
               let modifiers = (item.attr(kAXMenuItemCmdModifiersAttribute) as? NSNumber)?.intValue,
               chord.matchesMenu(character: character, modifiers: modifiers, enabled: true) {
                if item.enabled {
                    if try press(item, target: target) { return inputResult("ax-menu") }
                } else if disabled == nil {
                    disabled = item
                }
            }
            pending.append(contentsOf: item.children.reversed())
        }
        // The app owns this shortcut but keeps the command disabled. AppKit disables document commands such as
        // Save while the app is inactive, and key events posted to it would be dropped the same way, so say so
        // instead of reporting an unverifiable keystroke.
        if let disabled, target.background {
            let title = disabled.title
            throw ToolError("background_unavailable",
                            "Menu command \"\(title)\" for this shortcut is disabled while the app is in the background. " +
                            "Retry with delivery_mode \"foreground\", or use the matching control inside the window.",
                            structured: ["menu_item": .string(title)])
        }
        return nil
    }

    static func match(_ label: String, titles: [String]) throws -> Int {
        var matches = titles.indices.filter { titles[$0] == label }
        if matches.isEmpty {
            matches = titles.indices.filter { titles[$0].caseInsensitiveCompare(label) == .orderedSame }
        }
        guard matches.count == 1, let index = matches.first else {
            // List what is there so the caller can correct the path (menu titles are localized).
            let available = titles.filter { !$0.isEmpty }.prefix(40)
            throw ToolError("menu_path_not_found",
                            (matches.isEmpty ? "Menu segment \"\(label)\" not found" : "Ambiguous menu segment \"\(label)\"") +
                            "; available: " + available.joined(separator: " | "),
                            structured: ["available": .array(available.map { .string($0) })])
        }
        return index
    }

    static func invoke(_ args: ToolArgs) async throws -> ToolResult {
        guard let path = try args.strings("path"), !path.isEmpty, !path.contains("") else {
            throw ToolError.invalid("path must contain nonempty menu titles")
        }
        let target = try InputTarget(args, allowDesktop: false)
        return try await target.deliver {
            try target.checkDestination()
            guard var container = target.app?.menuBar else {
                throw ToolError("menu_path_not_found", "Application has no accessible menu bar")
            }
            var menus = [AXNode]()
            defer {
                for menu in menus.reversed() { menu.perform(kAXCancelAction) }
            }
            for (index, segment) in path.enumerated() {
                try target.ticket.check()
                let items = container.children
                let item = try items[match(segment, titles: items.map(\.title))]
                guard item.enabled else { throw ToolError("menu_item_disabled", "Menu segment \(index) is disabled") }
                func submenu() -> AXNode? { item.children.first { $0.role == kAXMenuRole } }
                var menu = submenu()
                if index == path.count - 1 {
                    guard item.role == kAXMenuItemRole, menu == nil else {
                        throw ToolError("menu_path_not_found", "Path ends at a submenu, not a command")
                    }
                    guard try press(item, target: target) else {
                        throw ToolError("menu_path_not_found", "Menu item cannot be invoked")
                    }
                    return inputResult("ax-menu")
                }

                // Never press a leaf command while trying to open the next path component.
                guard menu != nil || item.role == kAXMenuBarItemRole else {
                    throw ToolError("menu_path_not_found", "Expected submenu at segment \(index)")
                }
                if menu?.children.isEmpty != false {
                    menus.append(item)
                    guard try press(item, target: target) else {
                        throw ToolError("menu_path_not_found", "Could not open submenu at segment \(index)")
                    }
                    for _ in 0..<10 {
                        try await target.ticket.pause(ms: 25)
                        menu = submenu()
                        if menu?.children.isEmpty == false { break }
                    }
                }
                guard let menu else { throw ToolError("menu_path_not_found", "Expected submenu at segment \(index)") }
                menus.append(menu)
                container = menu
            }
            throw ToolError("menu_path_not_found", "No final menu item")
        }
    }
}
