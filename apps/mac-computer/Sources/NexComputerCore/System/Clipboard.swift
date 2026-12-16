import AppKit
import Foundation

protocol PasteboardClient {
    @discardableResult func clearContents() -> Int
    var changeCount: Int { get }
    var typeNames: [String] { get }
    func setString(_ string: String) -> Bool
    func readString() -> String?
    func writeImage(_ image: NSImage) -> Bool
    func canReadImage() -> Bool
    func writeFileURL(_ url: URL) -> Bool
    func readFileURLs() -> [URL]
}

private struct SystemPasteboardClient: PasteboardClient {
    let pb: NSPasteboard

    @discardableResult
    func clearContents() -> Int {
        pb.clearContents()
    }

    var changeCount: Int {
        pb.changeCount
    }

    var typeNames: [String] {
        (pb.types ?? []).map(\.rawValue)
    }

    func setString(_ string: String) -> Bool {
        pb.setString(string, forType: .string)
    }

    func readString() -> String? {
        pb.string(forType: .string)
    }

    func writeImage(_ image: NSImage) -> Bool {
        pb.writeObjects([image])
    }

    func canReadImage() -> Bool {
        pb.canReadObject(forClasses: [NSImage.self], options: nil)
    }

    func writeFileURL(_ url: URL) -> Bool {
        pb.writeObjects([url as NSURL])
    }

    func readFileURLs() -> [URL] {
        (pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
    }
}

public enum Clipboard {
    public static let maxTextLength = 20_000

    public static func truncateText(_ text: String, limit: Int = maxTextLength) -> (text: String, truncated: Bool, originalLength: Int) {
        let count = text.count
        guard count > limit else { return (text, false, count) }
        return (String(text.prefix(limit)), true, count)
    }

    public static func read(includeText: Bool) async -> ToolResult {
        let (types, rawText): ([String], String?) = await MainActor.run {
            let pb = NSPasteboard.general
            let typeNames = (pb.types ?? []).map(\.rawValue)
            let str = pb.string(forType: .string)
            return (typeNames, str)
        }

        let hasText = rawText != nil
        var structured: [String: JSONValue] = [
            "types": .array(types.map { .string($0) }),
            "has_text": .bool(hasText),
        ]

        if includeText, let rawText {
            let (outText, truncated, originalLen) = truncateText(rawText)
            structured["text"] = .string(outText)
            if truncated {
                structured["truncated"] = .bool(true)
                structured["original_length"] = .int(originalLen)
            }
            let displayText = truncated
                ? "\(outText)\n...[truncated at \(maxTextLength) chars; original length \(originalLen)]"
                : outText
            return .ok(displayText, structured: .object(structured))
        }

        let typeSummary = types.isEmpty ? "empty" : types.joined(separator: ", ")
        let msg = includeText
            ? "clipboard has no text (types: \(typeSummary))"
            : "clipboard has_text=\(hasText) (types: \(typeSummary))"
        return .ok(msg, structured: .object(structured))
    }

    public static func write(text: String?, imagePath: String?, filePath: String?) async throws -> ToolResult {
        if Task.isCancelled {
            throw ToolError("user_aborted", "request cancelled", completion: 1)
        }
        let prepared = try prepareWrite(text: text, imagePath: imagePath, filePath: filePath)
        return await MainActor.run {
            let client = SystemPasteboardClient(pb: .general)
            return executeWrite(prepared, on: client)
        }
    }

    static func writeForTesting(
        text: String?,
        imagePath: String?,
        filePath: String?,
        pasteboard: PasteboardClient
    ) throws -> ToolResult {
        let prepared = try prepareWrite(text: text, imagePath: imagePath, filePath: filePath)
        return executeWrite(prepared, on: pasteboard)
    }

    private enum PreparedWrite {
        case text(String)
        case image(path: String, image: NSImage)
        case file(path: String, url: URL)
    }

    /// Performs all argument and file/image validations before clearing the clipboard (so failures return completion=1).
    private static func prepareWrite(text: String?, imagePath: String?, filePath: String?) throws -> PreparedWrite {
        let providedCount = (text != nil ? 1 : 0) + (imagePath != nil ? 1 : 0) + (filePath != nil ? 1 : 0)
        guard providedCount == 1 else {
            throw ToolError.invalid("provide exactly one of text, image_path, or file_path")
        }
        if let text {
            return .text(text)
        }
        if let imagePath {
            try validateAbsoluteExistingFile(imagePath, key: "image_path", allowDirectory: false)
            guard let image = NSImage(contentsOfFile: imagePath), !image.representations.isEmpty else {
                throw ToolError.invalid("image_path is not a readable image: \(imagePath)")
            }
            return .image(path: imagePath, image: image)
        }
        if let filePath {
            try validateAbsoluteExistingFile(filePath, key: "file_path", allowDirectory: true)
            return .file(path: filePath, url: URL(fileURLWithPath: filePath))
        }
        throw ToolError.invalid("provide exactly one of text, image_path, or file_path")
    }

    /// Executes clearContents + write + readback verification on `pasteboard`.
    /// Because `clearContents()` mutates the system clipboard, any failure after clearing reports `completion: 2`.
    private static func executeWrite(_ prepared: PreparedWrite, on pb: PasteboardClient) -> ToolResult {
        switch prepared {
        case .text(let text):
            let expectedChange = pb.clearContents()
            let wrote = pb.setString(text)
            let types = pb.typeNames
            let readBack = pb.readString()
            let currentChange = pb.changeCount
            guard wrote else {
                return .error(
                    "internal_error",
                    "failed to write text to clipboard",
                    structured: [
                        "types": .array(types.map { .string($0) }),
                        "written": .string("text"),
                        "length": .int(text.count),
                        "via": .string("pasteboard"),
                        "effect": .string("unverifiable"),
                    ],
                    completion: 2
                )
            }
            guard currentChange == expectedChange, readBack == text else {
                return .error(
                    "unverifiable",
                    "clipboard text write succeeded but readback did not confirm written content",
                    structured: [
                        "types": .array(types.map { .string($0) }),
                        "written": .string("text"),
                        "length": .int(text.count),
                        "via": .string("pasteboard"),
                        "effect": .string("unverifiable"),
                    ],
                    completion: 2
                )
            }
            return .ok(
                "wrote \(text.count) chars to clipboard",
                structured: [
                    "types": .array(types.map { .string($0) }),
                    "written": .string("text"),
                    "length": .int(text.count),
                    "via": .string("pasteboard"),
                    "effect": .string("confirmed"),
                ]
            )

        case .image(let imagePath, let image):
            let expectedChange = pb.clearContents()
            let wrote = pb.writeImage(image)
            let types = pb.typeNames
            let readable = pb.canReadImage()
            let currentChange = pb.changeCount
            guard wrote else {
                return .error(
                    "internal_error",
                    "failed to write image to clipboard",
                    structured: [
                        "types": .array(types.map { .string($0) }),
                        "written": .string("image"),
                        "path": .string(imagePath),
                        "via": .string("pasteboard"),
                        "effect": .string("unverifiable"),
                    ],
                    completion: 2
                )
            }
            guard currentChange == expectedChange, readable, !types.isEmpty else {
                return .error(
                    "unverifiable",
                    "clipboard image write succeeded but readback could not confirm image on clipboard",
                    structured: [
                        "types": .array(types.map { .string($0) }),
                        "written": .string("image"),
                        "path": .string(imagePath),
                        "via": .string("pasteboard"),
                        "effect": .string("unverifiable"),
                    ],
                    completion: 2
                )
            }
            return .ok(
                "wrote image \(imagePath) to clipboard",
                structured: [
                    "types": .array(types.map { .string($0) }),
                    "written": .string("image"),
                    "path": .string(imagePath),
                    "via": .string("pasteboard"),
                    "effect": .string("confirmed"),
                ]
            )

        case .file(let filePath, let url):
            let expectedStd = url.standardizedFileURL.path
            let expectedResolved = url.resolvingSymlinksInPath().standardizedFileURL.path
            let expectedChange = pb.clearContents()
            let wrote = pb.writeFileURL(url)
            let types = pb.typeNames
            let readURLs = pb.readFileURLs()
            let currentChange = pb.changeCount
            guard wrote else {
                return .error(
                    "internal_error",
                    "failed to write file URL to clipboard",
                    structured: [
                        "types": .array(types.map { .string($0) }),
                        "written": .string("file"),
                        "path": .string(filePath),
                        "via": .string("pasteboard"),
                        "effect": .string("unverifiable"),
                    ],
                    completion: 2
                )
            }
            let matched = readURLs.contains { readURL in
                let pathURL = (readURL as NSURL).filePathURL ?? readURL
                let std = pathURL.standardizedFileURL.path
                let resolved = pathURL.resolvingSymlinksInPath().standardizedFileURL.path
                return std == expectedStd || resolved == expectedResolved
            }
            guard currentChange == expectedChange, matched else {
                return .error(
                    "unverifiable",
                    "clipboard file URL write succeeded but readback could not confirm file URL on clipboard",
                    structured: [
                        "types": .array(types.map { .string($0) }),
                        "written": .string("file"),
                        "path": .string(filePath),
                        "via": .string("pasteboard"),
                        "effect": .string("unverifiable"),
                    ],
                    completion: 2
                )
            }
            return .ok(
                "wrote file URL \(filePath) to clipboard",
                structured: [
                    "types": .array(types.map { .string($0) }),
                    "written": .string("file"),
                    "path": .string(filePath),
                    "via": .string("pasteboard"),
                    "effect": .string("confirmed"),
                ]
            )
        }
    }

    static func validateAbsoluteExistingFile(_ path: String, key: String, allowDirectory: Bool) throws {
        guard path.hasPrefix("/") else {
            throw ToolError.invalid("`\(key)` must be an absolute path")
        }
        var isDir: ObjCBool = false
        guard FileManager.default.fileExists(atPath: path, isDirectory: &isDir) else {
            throw ToolError.invalid("`\(key)` does not exist: \(path)")
        }
        if !allowDirectory && isDir.boolValue {
            throw ToolError.invalid("`\(key)` must be a file, not a directory: \(path)")
        }
    }
}
