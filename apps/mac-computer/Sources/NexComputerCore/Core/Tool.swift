import Foundation

/// One image returned by a tool. Encoded as base64 only at the transport boundary.
public struct ToolImage {
    public var mimeType: String
    public var data: Data
    public init(mimeType: String, data: Data) {
        self.mimeType = mimeType
        self.data = data
    }
}

/// The result of one tool call, in the shape every transport (socket, stdio, MCP, NexBot) consumes.
///
/// `completion`: 1 = the call finished, or was refused before any input was sent; 2 = input may have been
/// partially delivered and the outcome is unknown (callers must not replay it automatically).
public struct ToolResult {
    public var text: String
    public var images: [ToolImage]
    public var structured: JSONValue?
    public var isError: Bool
    public var errorCode: String?
    public var completion: Int

    public init(text: String, images: [ToolImage] = [], structured: JSONValue? = nil, isError: Bool = false,
                errorCode: String? = nil, completion: Int = 1)
    {
        self.text = text
        self.images = images
        self.structured = structured
        self.isError = isError
        self.errorCode = errorCode
        self.completion = completion
    }

    public static func ok(_ text: String, structured: JSONValue? = nil, images: [ToolImage] = []) -> ToolResult {
        ToolResult(text: text, images: images, structured: structured)
    }

    /// A refusal or failure. `code` is a stable snake_case identifier (e.g. `background_unavailable`,
    /// `stale_snapshot`, `invalid_arguments`); `message` is one plain sentence for the model.
    public static func error(_ code: String, _ message: String, structured: JSONValue? = nil, completion: Int = 1)
        -> ToolResult
    {
        var s = structured?.objectValue ?? [:]
        s["error_code"] = .string(code)
        return ToolResult(text: "\(code): \(message)", structured: .object(s), isError: true, errorCode: code,
                          completion: completion)
    }

    /// Wire form: `{text, images:[{mimeType,dataBase64}], structured, isError, errorCode, completion}`.
    public func toJSON() -> JSONValue {
        [
            "text": .string(text),
            "images": .array(images.map { ["mimeType": .string($0.mimeType), "dataBase64": .string($0.data.base64EncodedString())] }),
            "structured": structured ?? .null,
            "isError": .bool(isError),
            "errorCode": .from(errorCode),
            "completion": .int(completion),
        ]
    }
}

/// Thrown by tool handlers; converted to `ToolResult.error` by the registry.
public struct ToolError: Error, CustomStringConvertible {
    public var code: String
    public var message: String
    public var structured: JSONValue?
    public var completion: Int

    public init(_ code: String, _ message: String, structured: JSONValue? = nil, completion: Int = 1) {
        self.code = code
        self.message = message
        self.structured = structured
        self.completion = completion
    }

    public static func invalid(_ message: String) -> ToolError { ToolError("invalid_arguments", message) }
    public var description: String { "\(code): \(message)" }
}

/// Typed, lenient access to a tool's arguments. Unknown keys are ignored; wrongly typed known keys throw
/// `invalid_arguments`.
public struct ToolArgs {
    public let raw: [String: JSONValue]

    public init(_ raw: [String: JSONValue] = [:]) { self.raw = raw }
    public init(json: JSONValue?) { self.raw = json?.objectValue ?? [:] }

    public func has(_ key: String) -> Bool {
        guard let v = raw[key] else { return false }
        return !v.isNull
    }

    public func int(_ key: String) throws -> Int? {
        guard let v = raw[key], !v.isNull else { return nil }
        guard let i = v.intValue else { throw ToolError.invalid("`\(key)` must be an integer") }
        return i
    }

    public func requireInt(_ key: String) throws -> Int {
        guard let i = try int(key) else { throw ToolError.invalid("`\(key)` is required") }
        return i
    }

    public func double(_ key: String) throws -> Double? {
        guard let v = raw[key], !v.isNull else { return nil }
        guard let d = v.doubleValue, d.isFinite else { throw ToolError.invalid("`\(key)` must be a number") }
        return d
    }

    public func requireDouble(_ key: String) throws -> Double {
        guard let d = try double(key) else { throw ToolError.invalid("`\(key)` is required") }
        return d
    }

    public func string(_ key: String) throws -> String? {
        guard let v = raw[key], !v.isNull else { return nil }
        guard let s = v.stringValue else { throw ToolError.invalid("`\(key)` must be a string") }
        return s
    }

    public func requireString(_ key: String) throws -> String {
        guard let s = try string(key) else { throw ToolError.invalid("`\(key)` is required") }
        return s
    }

    public func bool(_ key: String) throws -> Bool? {
        guard let v = raw[key], !v.isNull else { return nil }
        guard let b = v.boolValue else { throw ToolError.invalid("`\(key)` must be a boolean") }
        return b
    }

    public func strings(_ key: String) throws -> [String]? {
        guard let v = raw[key], !v.isNull else { return nil }
        if let s = v.stringValue { return [s] }  // lenient: a single string
        guard let a = v.arrayValue else { throw ToolError.invalid("`\(key)` must be an array of strings") }
        return try a.map {
            guard let s = $0.stringValue else { throw ToolError.invalid("`\(key)` must be an array of strings") }
            return s
        }
    }

    public func array(_ key: String) throws -> [JSONValue]? {
        guard let v = raw[key], !v.isNull else { return nil }
        guard let a = v.arrayValue else { throw ToolError.invalid("`\(key)` must be an array") }
        return a
    }

    public func object(_ key: String) throws -> ToolArgs? {
        guard let v = raw[key], !v.isNull else { return nil }
        guard let o = v.objectValue else { throw ToolError.invalid("`\(key)` must be an object") }
        return ToolArgs(o)
    }

    /// A copy with some keys replaced (used by run_steps to inject batch defaults).
    public func merging(_ extra: [String: JSONValue], overwrite: Bool = false) -> ToolArgs {
        var r = raw
        for (k, v) in extra where overwrite || r[k] == nil || r[k]!.isNull { r[k] = v }
        return ToolArgs(r)
    }

    public var json: JSONValue { .object(raw) }
}

/// One tool: schema plus handler. `isWrite` marks tools that can change the target app or system state.
public struct ToolSpec {
    public let name: String
    public let description: String
    public let inputSchema: JSONValue
    public let isWrite: Bool
    public let run: (ToolArgs) async throws -> ToolResult

    public init(name: String, description: String, inputSchema: JSONValue, isWrite: Bool,
                run: @escaping (ToolArgs) async throws -> ToolResult)
    {
        self.name = name
        self.description = description
        self.inputSchema = inputSchema
        self.isWrite = isWrite
        self.run = run
    }

    public var listing: JSONValue {
        ["name": .string(name), "description": .string(description), "inputSchema": inputSchema]
    }
}

/// Small helpers for writing JSON Schemas compactly.
public enum Schema {
    public static func object(_ props: [String: JSONValue], required: [String] = []) -> JSONValue {
        var o: [String: JSONValue] = ["type": "object", "properties": .object(props)]
        if !required.isEmpty { o["required"] = .array(required.map { .string($0) }) }
        return .object(o)
    }

    public static func int(_ d: String) -> JSONValue { ["type": "integer", "description": .string(d)] }
    public static func number(_ d: String) -> JSONValue { ["type": "number", "description": .string(d)] }
    public static func string(_ d: String) -> JSONValue { ["type": "string", "description": .string(d)] }
    public static func bool(_ d: String) -> JSONValue { ["type": "boolean", "description": .string(d)] }
    public static func strings(_ d: String) -> JSONValue {
        ["type": "array", "items": ["type": "string"], "description": .string(d)]
    }
    public static func enumeration(_ values: [String], _ d: String) -> JSONValue {
        ["type": "string", "enum": .array(values.map { .string($0) }), "description": .string(d)]
    }
    public static func anyObject(_ d: String) -> JSONValue { ["type": "object", "description": .string(d)] }
    public static func array(_ d: String, items: JSONValue = ["type": "object"]) -> JSONValue {
        ["type": "array", "items": items, "description": .string(d)]
    }

    /// Common window-target properties shared by most tools.
    public static let windowTarget: [String: JSONValue] = [
        "pid": int("Target process id (from list_apps / list_windows)."),
        "window_id": int("Target window id (from list_windows)."),
        "target": anyObject("Alternative form: {kind:'window', pid, window_id} or {kind:'desktop', display_id:'primary'}."),
    ]
}
