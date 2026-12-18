import Foundation

/// Constants matching `shared/computer-preview.ts`.
public enum ComputerPreviewProtocol {
    public static let streamPath = "/api/computer/stream"
    public static let frameKind: UInt8 = 0x21
    public static let frameHeaderBytes = 17
    public static let maxJpegBytes = 1_500_000
    public static let maxFrameEdge: Int = 4096
    public static let maxFramePixels: Int = 4_194_304
    public static let pointerMarkDuration: Double = 1.2
    public static let pingMessage = #"{"type":"ping"}"#
    public static let resyncMessage = #"{"type":"resync"}"#

    /// Parses pixel dimensions from a JPEG SOF segment without decoding entropy data. Returns nil if malformed.
    public static func parseJpegDimensions(_ data: Data) -> (width: Int, height: Int)? {
        data.withUnsafeBytes { (raw: UnsafeRawBufferPointer) -> (width: Int, height: Int)? in
            let count = raw.count
            guard count >= 4, raw[0] == 0xFF, raw[1] == 0xD8 else { return nil }
            var i = 2
            while i < count {
                guard raw[i] == 0xFF else { return nil }
                while i < count, raw[i] == 0xFF { i += 1 }
                guard i < count else { return nil }
                let marker = raw[i]
                i += 1
                if marker == 0x00 || marker == 0xD9 || marker == 0xDA { return nil }
                if marker == 0x01 || (marker >= 0xD0 && marker <= 0xD8) { continue }
                guard i + 2 <= count else { return nil }
                let segLen = (Int(raw[i]) << 8) | Int(raw[i + 1])
                guard segLen >= 2, i + segLen <= count else { return nil }
                let isSof =
                    (marker >= 0xC0 && marker <= 0xC3)
                    || (marker >= 0xC5 && marker <= 0xC7)
                    || (marker >= 0xC9 && marker <= 0xCB)
                    || (marker >= 0xCD && marker <= 0xCF)
                if isSof {
                    guard segLen >= 7 else { return nil }
                    let height = (Int(raw[i + 3]) << 8) | Int(raw[i + 4])
                    let width = (Int(raw[i + 5]) << 8) | Int(raw[i + 6])
                    guard width >= 1, height >= 1 else { return nil }
                    return (width: width, height: height)
                }
                i += segLen
            }
            return nil
        }
    }
}

extension CoreClient {
    /// Authorized WebSocket request for `/api/computer/stream?taskId=<id>`.
    public func computerStreamRequest(taskID: String) -> URLRequest? {
        guard var request = authorizedWebSocketRequest(ComputerPreviewProtocol.streamPath),
              let url = request.url,
              var components = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return nil }
        components.queryItems = [URLQueryItem(name: "taskId", value: taskID)]
        guard let finalURL = components.url else { return nil }
        request.url = finalURL
        return request
    }
}

/// Viewer stream status sent by Core (`ViewerStatus` in `shared/computer-preview.ts`).
public enum ComputerViewerStatus: String, Sendable, Equatable, Hashable, Codable {
    case waiting
    case live
    case paused
    case unsupported
    case ended
}

/// Pause reason sent with `status == "paused"` (`ComputerPreviewPauseReason` in `shared/computer-preview.ts`).
public enum ComputerPreviewPauseReason: String, Sendable, Equatable, Hashable, Codable {
    case noWindow = "no_window"
    case desktopScope = "desktop_scope"
    case windowGone = "window_gone"
    case windowHidden = "window_hidden"
    case screenLocked = "screen_locked"
    case permission = "permission"
    case captureFailed = "capture_failed"
}

/// End reason sent with `status == "ended"` (`ViewerEndReason` in `shared/computer-preview.ts`).
public enum ComputerViewerEndReason: String, Sendable, Equatable, Hashable, Codable {
    case finished
    case cancelled
    case failed
    case deviceOffline = "device_offline"
    case sessionLost = "session_lost"
    case notFound = "not_found"
}

/// Execution status of one `device.computer` step (`step.status` in `shared/computer-preview.ts`).
public enum ComputerViewerStepStatus: String, Sendable, Equatable, Hashable, Codable {
    case running
    case done
    case failed
    case unknown
}

/// Normalized pointer coordinates (0...1) relative to the previewed frame's top-left corner.
/// Matches `ComputerPointer` in `shared/computer-preview.ts`.
public struct ComputerViewerPointer: Sendable, Equatable, Hashable, Codable {
    public var x: Double
    public var y: Double

    public init(x: Double, y: Double) {
        self.x = x
        self.y = y
    }

    /// True when both `x` and `y` are finite numbers in `0...1`.
    public var isValid: Bool {
        Self.isValidFraction(x) && Self.isValidFraction(y)
    }

    private enum CodingKeys: String, CodingKey {
        case x, y
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let x = try c.decode(Double.self, forKey: .x)
        let y = try c.decode(Double.self, forKey: .y)
        guard Self.isValidFraction(x), Self.isValidFraction(y) else {
            throw DecodingError.dataCorrupted(
                .init(codingPath: c.codingPath, debugDescription: "Pointer coordinates must be finite numbers in 0...1")
            )
        }
        self.x = x
        self.y = y
    }

    /// Decodes an optional `pointer` field leniently: malformed or out-of-range values yield nil without failing the parent step.
    static func decodeOptional<K: CodingKey>(from container: KeyedDecodingContainer<K>, forKey key: K) -> ComputerViewerPointer? {
        guard container.contains(key) else { return nil }
        guard let pointer = try? container.decodeIfPresent(ComputerViewerPointer.self, forKey: key), pointer.isValid else {
            return nil
        }
        return pointer
    }

    private static func isValidFraction(_ value: Double) -> Bool {
        value.isFinite && value >= 0 && value <= 1
    }
}

/// One tool step pushed over the viewer WebSocket (`{type:"step",callId,text,status,at,pointer?}`).
public struct ComputerViewerStep: Sendable, Equatable, Hashable, Identifiable, Codable {
    public var id: String { callId }
    public var callId: String
    public var text: String
    public var status: ComputerViewerStepStatus
    public var at: Double
    public var pointer: ComputerViewerPointer?

    public init(
        callId: String,
        text: String,
        status: ComputerViewerStepStatus,
        at: Double,
        pointer: ComputerViewerPointer? = nil
    ) {
        self.callId = callId
        self.text = text
        self.status = status
        self.at = at
        self.pointer = pointer
    }

    private enum CodingKeys: String, CodingKey {
        case callId, text, status, at, pointer
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        callId = try c.decode(String.self, forKey: .callId)
        text = try c.decode(String.self, forKey: .text)
        let rawStatus = try c.decode(String.self, forKey: .status)
        status = ComputerViewerStepStatus(rawValue: rawStatus) ?? .unknown
        at = try c.decode(Double.self, forKey: .at)
        pointer = ComputerViewerPointer.decodeOptional(from: c, forKey: .pointer)
    }
}

/// State snapshot pushed over the viewer WebSocket (`{type:"state",...}`).
public struct ComputerViewerStateMessage: Sendable, Equatable, Hashable, Codable {
    public var taskId: String
    public var status: ComputerViewerStatus
    public var reason: String?
    public var deviceId: String?
    public var deviceName: String?
    public let devicePlatform: String?
    public var app: String?
    public var title: String?

    public init(
        taskId: String,
        status: ComputerViewerStatus,
        reason: String? = nil,
        deviceId: String? = nil,
        deviceName: String? = nil,
        devicePlatform: String? = nil,
        app: String? = nil,
        title: String? = nil
    ) {
        self.taskId = taskId
        self.status = status
        self.reason = reason
        self.deviceId = deviceId
        self.deviceName = deviceName
        self.devicePlatform = WorkspaceState.normalizeComputerDevicePlatform(devicePlatform)
        self.app = app
        self.title = title
    }

    private enum CodingKeys: String, CodingKey {
        case taskId, status, reason, deviceId, deviceName, devicePlatform, app, title
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        taskId = try c.decode(String.self, forKey: .taskId)
        status = try c.decode(ComputerViewerStatus.self, forKey: .status)
        reason = try c.decodeIfPresent(String.self, forKey: .reason)
        deviceId = try c.decodeIfPresent(String.self, forKey: .deviceId)
        deviceName = try c.decodeIfPresent(String.self, forKey: .deviceName)
        devicePlatform = WorkspaceState.normalizeComputerDevicePlatform(
            try c.decodeIfPresent(String.self, forKey: .devicePlatform)
        )
        app = try c.decodeIfPresent(String.self, forKey: .app)
        title = try c.decodeIfPresent(String.self, forKey: .title)
    }

    public var pauseReason: ComputerPreviewPauseReason? {
        reason.flatMap(ComputerPreviewPauseReason.init(rawValue:))
    }

    public var endReason: ComputerViewerEndReason? {
        reason.flatMap(ComputerViewerEndReason.init(rawValue:))
    }
}

/// JSON text messages sent from Core to the viewer (`ViewerMessage` in `shared/computer-preview.ts`).
public enum ComputerViewerMessage: Sendable, Equatable, Decodable {
    case state(ComputerViewerStateMessage)
    case step(ComputerViewerStep)
    case tick(capturedAt: Double)
    case pong

    private enum Keys: String, CodingKey {
        case type, taskId, status, reason, deviceId, deviceName, devicePlatform, app, title
        case callId, text, at, pointer
        case capturedAt
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        let type = try c.decode(String.self, forKey: .type)
        switch type {
        case "state":
            let taskId = try c.decode(String.self, forKey: .taskId)
            let status = try c.decode(ComputerViewerStatus.self, forKey: .status)
            let reason = try c.decodeIfPresent(String.self, forKey: .reason)
            let deviceId = try c.decodeIfPresent(String.self, forKey: .deviceId)
            let deviceName = try c.decodeIfPresent(String.self, forKey: .deviceName)
            let devicePlatform = try c.decodeIfPresent(String.self, forKey: .devicePlatform)
            let app = try c.decodeIfPresent(String.self, forKey: .app)
            let title = try c.decodeIfPresent(String.self, forKey: .title)
            self = .state(ComputerViewerStateMessage(
                taskId: taskId,
                status: status,
                reason: reason,
                deviceId: deviceId,
                deviceName: deviceName,
                devicePlatform: devicePlatform,
                app: app,
                title: title
            ))
        case "step":
            let callId = try c.decode(String.self, forKey: .callId)
            let text = try c.decode(String.self, forKey: .text)
            let rawStatus = try c.decode(String.self, forKey: .status)
            let status = ComputerViewerStepStatus(rawValue: rawStatus) ?? .unknown
            let at = try c.decode(Double.self, forKey: .at)
            let pointer = ComputerViewerPointer.decodeOptional(from: c, forKey: .pointer)
            self = .step(ComputerViewerStep(callId: callId, text: text, status: status, at: at, pointer: pointer))
        case "tick":
            let capturedAt = try c.decode(Double.self, forKey: .capturedAt)
            self = .tick(capturedAt: capturedAt)
        case "pong":
            self = .pong
        default:
            throw DecodingError.dataCorruptedError(forKey: .type, in: c, debugDescription: "Unknown viewer message type: \(type)")
        }
    }

    /// Parses one JSON text message; returns nil on malformed JSON or unknown message types.
    public static func parse(_ data: Data) -> ComputerViewerMessage? {
        try? JSONDecoder().decode(ComputerViewerMessage.self, from: data)
    }
}

/// Binary viewer frame: `[u8 0x21][u32 LE seq][u16 LE width][u16 LE height][f64 LE capturedAt][JPEG bytes]`.
/// Port of `encodeViewerFrame` / `decodeViewerFrame` in `shared/computer-preview.ts`.
public struct ComputerViewerFrame: Sendable, Equatable {
    public static let kind: UInt8 = ComputerPreviewProtocol.frameKind
    public static let headerBytes = ComputerPreviewProtocol.frameHeaderBytes

    public var seq: UInt32
    public var width: UInt16
    public var height: UInt16
    public var capturedAt: Double
    public var jpeg: Data

    public init(seq: UInt32, width: UInt16, height: UInt16, capturedAt: Double, jpeg: Data) {
        self.seq = seq
        self.width = width
        self.height = height
        self.capturedAt = capturedAt
        self.jpeg = jpeg
    }

    /// Decodes a binary WebSocket message. Returns nil if too short (<= 17 bytes),
    /// if the JPEG payload exceeds `ComputerPreviewProtocol.maxJpegBytes`, if `width`/`height` are out of bounds,
    /// if `capturedAt` is non-finite or negative, if the first byte is not `0x21`,
    /// or if the JPEG SOF dimensions do not match the header.
    public static func decode(_ data: Data) -> ComputerViewerFrame? {
        let payloadBytes = data.count - headerBytes
        guard payloadBytes > 0, payloadBytes <= ComputerPreviewProtocol.maxJpegBytes else { return nil }
        let header = [UInt8](data.prefix(headerBytes))
        guard header[0] == kind else { return nil }
        let seq = UInt32(header[1])
            | (UInt32(header[2]) << 8)
            | (UInt32(header[3]) << 16)
            | (UInt32(header[4]) << 24)
        let width = UInt16(header[5]) | (UInt16(header[6]) << 8)
        let height = UInt16(header[7]) | (UInt16(header[8]) << 8)
        let widthInt = Int(width)
        let heightInt = Int(height)
        guard widthInt >= 1, widthInt <= ComputerPreviewProtocol.maxFrameEdge,
              heightInt >= 1, heightInt <= ComputerPreviewProtocol.maxFrameEdge,
              widthInt * heightInt <= ComputerPreviewProtocol.maxFramePixels else { return nil }
        var tsBits: UInt64 = 0
        for i in 0..<8 {
            tsBits |= UInt64(header[9 + i]) << (UInt64(i) * 8)
        }
        let capturedAt = Double(bitPattern: tsBits)
        guard capturedAt.isFinite, capturedAt >= 0 else { return nil }
        let jpegSlice = data.dropFirst(headerBytes)
        guard let dims = ComputerPreviewProtocol.parseJpegDimensions(jpegSlice),
              dims.width == widthInt, dims.height == heightInt else { return nil }
        let jpeg = Data(jpegSlice)
        return ComputerViewerFrame(seq: seq, width: width, height: height, capturedAt: capturedAt, jpeg: jpeg)
    }

    /// Encodes into the 17-byte binary header followed by JPEG payload.
    public func encode() -> Data {
        var out = Data(capacity: Self.headerBytes + jpeg.count)
        out.append(Self.kind)
        var s = seq.littleEndian
        withUnsafeBytes(of: &s) { out.append(contentsOf: $0) }
        var w = width.littleEndian
        withUnsafeBytes(of: &w) { out.append(contentsOf: $0) }
        var h = height.littleEndian
        withUnsafeBytes(of: &h) { out.append(contentsOf: $0) }
        var ts = capturedAt.bitPattern.littleEndian
        withUnsafeBytes(of: &ts) { out.append(contentsOf: $0) }
        out.append(jpeg)
        return out
    }
}
