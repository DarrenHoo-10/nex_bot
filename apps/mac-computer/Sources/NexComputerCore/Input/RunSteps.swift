import Foundation

enum RunSteps {
    typealias Invoke = (String, ToolArgs) async -> ToolResult
    private static let actions: Set<String> = [
        "click", "double_click", "right_click", "set_value", "type_text",
        "press_key", "hotkey", "scroll", "drag", "move_cursor",
    ]

    struct Step {
        let name: String
        let args: ToolArgs
        var check: Bool { name == "wait_for" || name == "expect" }

        init(_ raw: JSONValue) throws {
            guard let object = raw.objectValue else { throw ToolError.invalid("Each step must be an object") }
            let step = ToolArgs(object)
            if let tool = try step.string("tool") {
                guard actions.contains(tool), let args = try step.object("args") else {
                    throw ToolError.invalid("Expected an allowed action tool and args")
                }
                name = tool
                self.args = args
                return
            }

            let keys = object.keys.filter { actions.contains($0) || $0 == "wait_for" || $0 == "expect" }
            guard keys.count == 1, let key = keys.first, let body = object[key] else {
                throw ToolError.invalid("Expected one action, wait_for or expect")
            }
            name = key
            switch key {
            case "wait_for":
                guard var predicate = body.objectValue else { throw ToolError.invalid("wait_for needs a predicate") }
                let timeout = try ToolArgs(predicate).inputInteger("timeout_ms", default: 3000)
                predicate.removeValue(forKey: "timeout_ms")
                guard !predicate.isEmpty else { throw ToolError.invalid("wait_for needs a predicate") }
                args = ToolArgs(["expect": [.object(predicate)], "timeout_ms": .int(timeout)])
            case "expect":
                let predicates = body.arrayValue ?? [body]
                guard !predicates.isEmpty, predicates.allSatisfy({ $0.objectValue?.isEmpty == false }) else {
                    throw ToolError.invalid("expect needs a predicate or array of predicates")
                }
                args = ToolArgs(["expect": .array(predicates), "timeout_ms": 0])
            default:
                guard let object = body.objectValue else { throw ToolError.invalid("Action arguments must be an object") }
                args = ToolArgs(object)
            }
        }

        /// Cancel the outstanding read as soon as Esc fires. Keep the serial gate until the read unwinds.
        private func verify(_ options: ToolArgs, ticket: InputGuard.Ticket, invoke: @escaping Invoke) async throws -> ToolResult {
            guard name == "wait_for" else { return await invoke("verify_state", options) }
            return try await withThrowingTaskGroup(of: ToolResult.self) { group in
                group.addTask { await invoke("verify_state", options) }
                group.addTask {
                    while true { try await ticket.pause(ms: 20) }
                }
                defer { group.cancelAll() }
                guard let first = try await group.next() else { throw ToolError("internal_error", "Missing check result") }
                return first
            }
        }

        func execute(_ merged: ToolArgs, fallback: Bool, ticket: InputGuard.Ticket,
                     invoke: @escaping Invoke) async throws -> ToolResult {
            try ticket.check()
            if check {
                let result = try await verify(merged, ticket: ticket, invoke: invoke)
                if !result.isError, result.structured?["satisfied"]?.boolValue == true { return result }
                try ticket.check()
                if result.isError { return result }
                return .error("timeout", "\(name) did not match. \(result.text)")
            }
            let result = await invoke(name, merged)
            if fallback, result.isError, result.errorCode == "background_unavailable", result.completion == 1,
               try merged.inputMode() == "background" {
                try ticket.check()
                return await invoke(name, merged.merging(["delivery_mode": "foreground"], overwrite: true))
            }
            return result
        }
    }

    static func run(_ args: ToolArgs, invoke: @escaping Invoke = ToolRegistry.invoke) async throws -> ToolResult {
        let ticket = try InputGuard.shared.begin()
        guard let steps = try args.array("steps"), !steps.isEmpty else { throw ToolError.invalid("steps must be nonempty") }
        try args.checkInputIDs()
        _ = try args.inputMode()
        let fallback = try args.bool("foreground_fallback") ?? false
        let delay = try args.inputInteger("delay_ms", default: 0)
        let observe = try args.object("observe")
        let defaults = args.raw.filter { ["pid", "window_id", "delivery_mode"].contains($0.key) }
        var mainWindow = defaults.filter { $0.key != "delivery_mode" }
        var rows: [JSONValue] = []
        var failure: ToolResult?
        var completed = 0

        for (index, raw) in steps.enumerated() {
            var name = raw["tool"]?.stringValue ?? raw.objectValue?.keys.sorted().first ?? "invalid"
            let result: ToolResult
            do {
                if index > 0 { try await ticket.pause(ms: Double(delay)) }
                let step = try Step(raw)
                name = step.name
                var options = step.args.merging(defaults)
                try options.checkInputIDs()
                if step.check { options = options.merging(mainWindow) }
                if mainWindow["pid"] == nil || mainWindow["window_id"] == nil,
                   let window = try? TargetResolver.resolve(options, allowDesktop: false),
                   let pid = window.pid, let id = window.windowId {
                    mainWindow = ["pid": .int(Int(pid)), "window_id": .int(Int(id))]
                }
                result = try await step.execute(options, fallback: fallback, ticket: ticket, invoke: invoke)
            } catch let error as ToolError {
                result = .error(error.code, error.message, structured: error.structured, completion: error.completion)
            }
            var row: [String: JSONValue] = ["index": .int(index), "tool": .string(name), "ok": .bool(!result.isError)]
            row["via"] = result.structured?["via"]
            row["effect"] = result.structured?["effect"]
            if result.isError {
                row["error_code"] = .string(result.errorCode ?? "internal_error")
                row["message"] = .string(result.text)
                failure = result
            }
            rows.append(.object(row))
            if result.isError { break }
            completed += 1
        }

        var data: [String: JSONValue] = ["steps": .array(rows), "completed": .int(completed)]
        var text = "\(completed)/\(steps.count) steps completed"
        if let failure {
            data["failed_at"] = .int(completed)
            data["error_code"] = .string(failure.errorCode ?? "internal_error")
            text += "\nStep \(completed) failed. \(failure.text)"
        }
        var images: [ToolImage] = []
        if let observe {
            let options = observe.merging(mainWindow).merging(["since": "latest", "include_screenshot": false])
            let observation: ToolResult
            do {
                try options.checkInputIDs()
                observation = await invoke("get_window_state", options)
            } catch let error as ToolError {
                observation = .error(error.code, error.message)
            }
            data["observation"] = observation.structured ?? .null
            images = observation.images
            text += "\n" + observation.text
        }
        return ToolResult(text: text, images: images, structured: .object(data), isError: failure != nil,
                          errorCode: failure?.errorCode, completion: failure?.completion ?? 1)
    }
}
