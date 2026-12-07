import Foundation

extension CoreClient {
    public func dictationRequest() -> URLRequest? { authorizedWebSocketRequest("/api/dictation/stream") }
}

/// NexBot dictation v1 carries mono PCM16LE and whole-transcript snapshots.
public enum DictationProtocol {
    public static let sampleRate: Double = 16_000
    public static let start = #"{"type":"start","version":1}"#
    public static let stop = #"{"type":"stop"}"#
}

public enum DictationEvent: Decodable {
    case ready, transcript(String, final: Bool), failure(String)

    private enum Keys: String, CodingKey { case type, text, final, code }
    public init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: Keys.self)
        switch try fields.decode(String.self, forKey: .type) {
        case "ready": self = .ready
        case "transcript": self = .transcript(try fields.decode(String.self, forKey: .text), final: try fields.decode(Bool.self, forKey: .final))
        case "error":
            switch try fields.decode(String.self, forKey: .code) {
            case "unavailable": self = .failure("Core 尚未配置语音识别")
            case "busy": self = .failure("语音识别繁忙，请稍后再试")
            case "invalid": self = .failure("听写协议不兼容，请更新客户端")
            case "timeout": self = .failure("语音识别超时")
            case "unauthorized": self = .failure("登录已过期，请重新登录")
            default: self = .failure("语音识别连接失败")
            }
        default: throw DecodingError.dataCorruptedError(forKey: .type, in: fields, debugDescription: "Unknown dictation event")
        }
    }
}
