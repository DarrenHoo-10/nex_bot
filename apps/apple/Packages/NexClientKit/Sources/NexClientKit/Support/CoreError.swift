import Foundation

/// Any failure talking to Core. `message` is user-presentable (Core's own `error` text where available).
public struct CoreError: Error, LocalizedError, Sendable, Equatable {
    public enum Kind: Sendable, Equatable { case http, network, invalidOrigin, unsupported, identityChanged, decoding, cancelled }
    public var kind: Kind
    public var message: String
    /// HTTP status, when the failure came from a response.
    public var status: Int?
    /// Core's machine-readable `code`, e.g. `identity_unavailable`.
    public var code: String?
    /// Underlying `URLError.Code`, when `kind == .network` came from `URLSession`.
    public var urlErrorCode: URLError.Code?
    /// Server-assigned `X-Request-Id` header (or JSON `requestId`) for tracing failed requests.
    public var requestID: String?

    public init(kind: Kind, message: String, status: Int? = nil, code: String? = nil, urlErrorCode: URLError.Code? = nil, requestID: String? = nil) {
        self.kind = kind; self.message = message; self.status = status; self.code = code; self.urlErrorCode = urlErrorCode; self.requestID = requestID
    }
    public var errorDescription: String? { message }

    /// Concise structured diagnostic string (status, requestID, code, urlErrorCode) for client logs.
    public var diagnosticSummary: String {
        var parts = ["kind=\(kind)"]
        if let status { parts.append("status=\(status)") }
        if let requestID, !requestID.isEmpty { parts.append("requestId=\(requestID)") }
        if let code, !code.isEmpty { parts.append("code=\(code)") }
        if let urlErrorCode { parts.append("urlError=\(urlErrorCode.rawValue)") }
        return parts.joined(separator: " ")
    }

    public static func invalidOrigin(_ message: String) -> CoreError { .init(kind: .invalidOrigin, message: message) }
    public static let cancelled = CoreError(kind: .cancelled, message: "已取消")
    public static func identityChanged(_ message: String) -> CoreError { .init(kind: .identityChanged, message: message, status: 409) }

    /// The stored credential is no longer valid (401/403/409).
    public var invalidatesCredential: Bool { [401, 403, 409].contains(status ?? 0) }
    /// Core explicitly rejected the current login.
    public var endsSession: Bool { status == 401 }
    public var isCancellation: Bool { kind == .cancelled }

    /// True when the request may have reached Core before the connection dropped or timed out,
    /// so the outcome is uncertain and retrying must reuse the same `clientId`.
    public var isDeliveryUncertain: Bool {
        if kind == .decoding { return true }
        if let status, status == 408 || status == 504 { return true }
        guard let urlErrorCode else { return false }
        switch urlErrorCode {
        case .timedOut, .networkConnectionLost, .badServerResponse, .zeroByteResource,
             .cannotDecodeRawData, .cannotDecodeContentData, .cannotParseResponse:
            return true
        default:
            return false
        }
    }

    /// Maps any thrown error to a `CoreError`.
    public static func wrap(_ error: Error) -> CoreError {
        if let e = error as? CoreError { return e }
        if error is CancellationError { return .cancelled }
        if let e = error as? URLError {
            if e.code == .cancelled { return .cancelled }
            let message: String
            switch e.code {
            case .notConnectedToInternet, .dataNotAllowed, .internationalRoamingOff:
                message = "当前无网络连接，请检查网络后重试"
            case .timedOut:
                message = "服务响应超时，结果待确认，请重试"
            case .networkConnectionLost, .badServerResponse, .zeroByteResource,
                 .cannotDecodeRawData, .cannotDecodeContentData, .cannotParseResponse:
                message = "与服务的连接中断，结果待确认，请重试"
            case .cannotFindHost, .cannotConnectToHost, .dnsLookupFailed:
                message = "无法连接服务，请稍后重试"
            case .secureConnectionFailed, .serverCertificateHasBadDate, .serverCertificateUntrusted,
                 .serverCertificateHasUnknownRoot, .serverCertificateNotYetValid, .clientCertificateRejected,
                 .clientCertificateRequired:
                message = "安全连接失败，请稍后重试"
            default:
                message = "连接服务失败，请稍后重试"
            }
            return .init(kind: .network, message: message, urlErrorCode: e.code)
        }
        if error is DecodingError { return .init(kind: .decoding, message: "服务返回的数据无法识别，请稍后重试") }
        // system wording is not for people: one plain line instead
        return .init(kind: .network, message: "操作失败，请稍后重试")
    }

    /// The line for a failed HTTP status when the server sent no wording of its own (same as the web client).
    public static func statusText(_ status: Int) -> String {
        switch status {
        case 0: return "无法连接服务，请稍后重试"
        case 401: return "登录已过期，请重新登录"
        case 403: return "没有权限执行这个操作"
        case 404: return "当前服务版本不支持这个功能"
        case 408, 504: return "服务响应超时，结果待确认，请重试"
        case 413: return "内容太大，无法发送"
        case 429: return "请求太频繁，请稍后再试"
        case 502: return "网关连接异常（502），请稍后重试"
        case 503: return "服务暂时不可用（503），可能正在更新，请稍后重试"
        case 500...: return "服务出错了，请稍后重试"
        default: return "请求失败，请稍后重试"
        }
    }
}
