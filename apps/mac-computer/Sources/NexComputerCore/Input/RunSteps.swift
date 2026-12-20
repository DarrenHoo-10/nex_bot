import Foundation

enum RunSteps {
    typealias Invoke = (String, ToolArgs) async -> ToolResult
    private static let actions: Set<String> = [
        "click", "double_click", "right_click", "set_value", "type_text",
        "press_key", "hotkey", "scroll", "drag", "move_cursor",
    ]

    private static let outerTargetFields = ["pid", "window_id", "target", "element_token", "delivery_mode"]

    struct Step {
        let name: String
        let args: ToolArgs
        var check: Bool { name == "wait_for" || name == "expect" }

        static func valuesEqual(_ lhs: JSONValue, _ rhs: JSONValue) -> Bool {
            if lhs == rhs { return true }
            if let li = lhs.intValue, let ri = rhs.intValue { return li == ri }
            if let lo = lhs.objectValue, let ro = rhs.objectValue {
                let lf = lo.filter { !$0.value.isNull }
                let rf = ro.filter { !$0.value.isNull }
                guard lf.count == rf.count else { return false }
                for (k, lv) in lf {
                    guard let rv = rf[k], valuesEqual(lv, rv) else { return false }
                }
                return true
            }
            if let la = lhs.arrayValue, let ra = rhs.arrayValue {
                guard la.count == ra.count else { return false }
                return zip(la, ra).allSatisfy(valuesEqual)
            }
            return false
        }

        private static func mergeOuterTargets(
            from outer: [String: JSONValue],
            into inner: [String: JSONValue]
        ) throws -> [String: JSONValue] {
            var merged = inner
            for field in RunSteps.outerTargetFields {
                guard let outerValue = outer[field], !outerValue.isNull else { continue }
                if let innerValue = merged[field], !innerValue.isNull {
                    guard valuesEqual(outerValue, innerValue) else {
                        throw ToolError.invalid("Conflicting \(field) between step and args")
                    }
                } else {
                    merged[field] = outerValue
                }
            }
            return merged
        }

        init(_ raw: JSONValue) throws {
            guard let object = raw.objectValue else { throw ToolError.invalid("Each step must be an object") }
            let step = ToolArgs(object)
            if let tool = try step.string("tool") {
                guard actions.contains(tool), let args = try step.object("args") else {
                    throw ToolError.invalid("Expected an allowed action tool and args")
                }
                name = tool
                self.args = ToolArgs(try Self.mergeOuterTargets(from: object, into: args.raw))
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
                if let outerToken = object["element_token"], !outerToken.isNull,
                   let predToken = predicate["element_token"], !predToken.isNull,
                   !Self.valuesEqual(outerToken, predToken) {
                    throw ToolError.invalid("Conflicting element_token between step and wait_for")
                }
                let base: [String: JSONValue] = ["expect": [.object(predicate)], "timeout_ms": .int(timeout)]
                args = ToolArgs(try Self.mergeOuterTargets(from: object, into: base))
            case "expect":
                let predicates = body.arrayValue ?? [body]
                guard !predicates.isEmpty, predicates.allSatisfy({ $0.objectValue?.isEmpty == false }) else {
                    throw ToolError.invalid("expect needs a predicate or array of predicates")
                }
                let base: [String: JSONValue] = ["expect": .array(predicates), "timeout_ms": 0]
                args = ToolArgs(try Self.mergeOuterTargets(from: object, into: base))
            default:
                guard let bodyObject = body.objectValue else { throw ToolError.invalid("Action arguments must be an object") }
                args = ToolArgs(try Self.mergeOuterTargets(from: object, into: bodyObject))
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

    static func hasUsableObservation(_ observation: ToolResult) -> Bool {
        guard !observation.isError else { return false }
        if let explicit = observation.structured?["observation_valid"]?.boolValue {
            return explicit
        }
        let hasSnapshot = observation.structured?["snapshot_id"]?.stringValue?.isEmpty == false
        let hasScreenshot = !observation.images.isEmpty
            || (observation.structured?["screenshot"]?.objectValue != nil)
        return hasSnapshot || hasScreenshot
    }

    private static func observedWindow(from observation: ToolResult, options: ToolArgs) -> (pid: Int, windowId: Int)? {
        if let pid = observation.structured?["pid"]?.intValue, pid > 0,
           let wid = observation.structured?["window_id"]?.intValue, wid > 0 {
            return (pid, wid)
        }
        if let resolved = try? TargetResolver.resolve(options, allowDesktop: false),
           let pid = resolved.pid, let wid = resolved.windowId {
            return (Int(pid), Int(wid))
        }
        return nil
    }

    static func run(_ args: ToolArgs, invoke: @escaping Invoke = ToolRegistry.invoke) async throws -> ToolResult {
        let ticket = try InputGuard.shared.begin()
        guard let steps = try args.array("steps"), !steps.isEmpty else { throw ToolError.invalid("steps must be nonempty") }
        try args.checkInputIDs()
        _ = try args.inputMode()
        let fallback = try args.bool("foreground_fallback") ?? false
        let delay = try args.inputInteger("delay_ms", default: 0)
        let observe = try args.object("observe")
        let defaults = args.raw.filter { ["pid", "window_id", "delivery_mode"].contains($0.key) && !$0.value.isNull }
        let explicitBatchWindow: [String: JSONValue]? =
            (defaults["pid"] != nil && defaults["window_id"] != nil)
            ? ["pid": defaults["pid"]!, "window_id": defaults["window_id"]!]
            : nil
        var lastWriteWindow: [String: JSONValue] = [:]
        var rows: [JSONValue] = []
        var failure: ToolResult?
        var completed = 0
        var hadWriteSideEffect = false

        for (index, raw) in steps.enumerated() {
            var name = raw["tool"]?.stringValue ?? raw.objectValue?.keys.sorted().first ?? "invalid"
            var isCheckStep = false
            let result: ToolResult
            do {
                if index > 0 { try await ticket.pause(ms: Double(delay)) }
                let step = try Step(raw)
                name = step.name
                isCheckStep = step.check
                let stepScope = try step.args.string("scope")
                let stepHasExplicitTarget = step.args.has("target")
                    || step.args.has("element_token")
                    || stepScope == "desktop"
                var stepDefaults: [String: JSONValue] = [:]
                if let mode = defaults["delivery_mode"] {
                    stepDefaults["delivery_mode"] = mode
                }
                if !stepHasExplicitTarget {
                    let stepHasPid = step.args.has("pid")
                    let stepHasWid = step.args.has("window_id")
                    if !stepHasPid && !stepHasWid {
                        if let p = defaults["pid"] { stepDefaults["pid"] = p }
                        if let w = defaults["window_id"] { stepDefaults["window_id"] = w }
                    } else if !stepHasPid && stepHasWid {
                        if let p = defaults["pid"] { stepDefaults["pid"] = p }
                    } else if stepHasPid && !stepHasWid {
                        if let p = defaults["pid"], let stepPid = step.args.raw["pid"],
                           Step.valuesEqual(p, stepPid), let w = defaults["window_id"] {
                            stepDefaults["window_id"] = w
                        }
                    }
                }
                var options = step.args.merging(stepDefaults)
                try options.checkInputIDs()
                let currentMainWindow = explicitBatchWindow ?? lastWriteWindow
                if step.check && !stepHasExplicitTarget && !step.args.has("pid") && !step.args.has("window_id") {
                    options = options.merging(currentMainWindow)
                }
                if !step.check,
                   let window = try? TargetResolver.resolve(options, allowDesktop: false),
                   let pid = window.pid, let id = window.windowId {
                    lastWriteWindow = ["pid": .int(Int(pid)), "window_id": .int(Int(id))]
                }
                result = try await step.execute(options, fallback: fallback, ticket: ticket, invoke: invoke)
            } catch let error as ToolError {
                result = .error(error.code, error.message, structured: error.structured, completion: error.completion)
            }
            if !isCheckStep {
                if !result.isError {
                    if result.structured?["via"]?.stringValue != "noop" {
                        hadWriteSideEffect = true
                    }
                } else if result.completion == 2 {
                    hadWriteSideEffect = true
                }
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

        let mainWindow = explicitBatchWindow ?? lastWriteWindow
        var data: [String: JSONValue] = ["steps": .array(rows), "completed": .int(completed)]
        var text = "\(completed)/\(steps.count) steps completed"
        if let failure {
            data["failed_at"] = .int(completed)
            data["error_code"] = .string(failure.errorCode ?? "internal_error")
            text += "\nStep \(completed) failed. \(failure.text)"
        }
        var images: [ToolImage] = []
        if let observe {
            let observeHasTarget = observe.has("target") || observe.has("pid") || observe.has("window_id")
            let observeBase = observeHasTarget ? observe : observe.merging(mainWindow)
            let options = observeBase.merging(["since": "latest", "include_screenshot": false])
            let observation: ToolResult
            do {
                try options.checkInputIDs()
                observation = await invoke("get_window_state", options)
            } catch let error as ToolError {
                observation = .error(error.code, error.message)
            }
            data["observation"] = observation.structured ?? .null
            if observation.isError {
                data["observation_error"] = .string(observation.errorCode ?? "internal_error")
            } else if !Self.hasUsableObservation(observation) {
                let reason = observation.structured?["degraded_reason"]?.stringValue
                data["observation_error"] = .string(reason?.isEmpty == false ? reason! : "observation_degraded")
            } else if let observedWindow = Self.observedWindow(from: observation, options: options) {
                data["observed"] = ["pid": .int(observedWindow.pid), "window_id": .int(observedWindow.windowId)]
            } else {
                data["observation_error"] = .string("invalid_observation")
            }
            images = observation.images
            text += "\n" + observation.text
        }
        let completion: Int
        if let failure {
            completion = (failure.completion == 2 || hadWriteSideEffect) ? 2 : failure.completion
        } else {
            completion = 1
        }
        return ToolResult(text: text, images: images, structured: .object(data), isError: failure != nil,
                          errorCode: failure?.errorCode, completion: completion)
    }
}
