import Foundation
import OSLog

/// Which `/api/state` projection to fetch.
public enum StateView: String, Sendable { case full, summary }

/// Response type for endpoints whose body is ignored (`{"ok":true}`).
public struct Empty: Decodable, Sendable { public init() {} }

/// Refuses every redirect, so a token never follows a `Location` header.
final class RedirectRefuser: NSObject, URLSessionTaskDelegate, Sendable {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

/// Async HTTP client for one Core origin. Bearer auth, JSON bodies, 15 s timeout, no cookies, no redirects.
public struct CoreClient: Sendable {
    public let origin: CoreOrigin
    public let token: String?
    public let statsCache = CliStatsCache()
    let session: URLSession
    static let refuser = RedirectRefuser()
    private static let logger = Logger(subsystem: "cn.nexorai.nexbot", category: "CoreClient")

    static func requestID(from response: HTTPURLResponse?) -> String? {
        guard let headers = response?.allHeaderFields else { return nil }
        for (key, value) in headers {
            if let name = key as? String, name.caseInsensitiveCompare("x-request-id") == .orderedSame,
               let text = value as? String {
                let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
                if !trimmed.isEmpty { return trimmed }
            }
        }
        return nil
    }

    static func logFailure(method: String, path: String, error: CoreError) {
        guard !error.isCancellation else { return }
        let ts = ISO8601DateFormatter().string(from: Date())
        let summary = error.diagnosticSummary
        logger.error("[\(ts, privacy: .public)] \(method, privacy: .public) \(path, privacy: .public) failed: \(summary, privacy: .public)")
    }

    /// An ephemeral session without cookie or cache storage. Tests pass `protocolClasses` to stub the network.
    public static func makeSession(protocolClasses: [AnyClass]? = nil) -> URLSession {
        let c = URLSessionConfiguration.ephemeral
        c.httpShouldSetCookies = false
        c.httpCookieAcceptPolicy = .never
        c.httpCookieStorage = nil
        c.urlCache = nil
        c.requestCachePolicy = .reloadIgnoringLocalCacheData
        c.timeoutIntervalForRequest = 15
        c.waitsForConnectivity = false
        if let protocolClasses { c.protocolClasses = protocolClasses }
        return URLSession(configuration: c)
    }

    public init(origin: CoreOrigin, token: String? = nil, session: URLSession = CoreClient.makeSession()) {
        self.origin = origin; self.token = token; self.session = session
    }

    public func get<T: Decodable & Sendable>(_ path: String, query: [(String, String)] = [], timeout: TimeInterval = 15) async throws -> T {
        try await send(request(path, query: query, body: nil, timeout: timeout), as: T.self)
    }

    /// The same client with another bearer token (after a session refresh). Origin and URLSession are kept.
    public func withToken(_ token: String?) -> CoreClient { CoreClient(origin: origin, token: token, session: session) }

    func authorizedWebSocketRequest(_ path: String) -> URLRequest? {
        guard let token, var components = URLComponents(string: origin.string + path) else { return nil }
        components.scheme = origin.isHTTPS ? "wss" : "ws"
        guard let url = components.url else { return nil }
        var r = URLRequest(url: url)
        r.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        return r
    }

    /// `GET` of a non-JSON body. Returns the bytes and the response headers (lower-cased names).
    func getData(_ path: String, query: [(String, String)] = [], timeout: TimeInterval = 60) async throws -> (data: Data, headers: [String: String]) {
        let r = try request(path, query: query, body: nil, timeout: timeout)
        let data: Data, response: URLResponse
        do { (data, response) = try await session.data(for: r, delegate: Self.refuser) } catch {
            let wrapped = CoreError.wrap(error)
            Self.logFailure(method: r.httpMethod ?? "GET", path: path, error: wrapped)
            throw wrapped
        }
        let http = response as? HTTPURLResponse
        let status = http?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let err = Self.httpError(status: status, data: data, requestID: Self.requestID(from: http))
            Self.logFailure(method: r.httpMethod ?? "GET", path: path, error: err)
            throw err
        }
        var headers: [String: String] = [:]
        for (k, v) in http?.allHeaderFields ?? [:] { if let k = k as? String, let v = v as? String { headers[k.lowercased()] = v } }
        return (data, headers)
    }

    public func post<T: Decodable & Sendable, B: Encodable>(_ path: String, body: B, as: T.Type = T.self, timeout: TimeInterval = 15) async throws -> T {
        try await send(request(path, query: [], body: JSONEncoder().encode(body), method: "POST", timeout: timeout), as: T.self)
    }

    /// POST whose response body is ignored.
    public func post<B: Encodable>(_ path: String, body: B, timeout: TimeInterval = 15) async throws {
        _ = try await post(path, body: body, as: Empty.self, timeout: timeout)
    }

    /// POST that returns the 2xx status with the raw body, for endpoints whose success statuses differ
    /// (`/api/auth/poll` answers 202 while pending). Non-2xx throws like ``post(_:body:as:timeout:)``.
    func postForStatus<B: Encodable>(_ path: String, body: B, timeout: TimeInterval = 15) async throws -> (status: Int, data: Data) {
        let r = try request(path, query: [], body: JSONEncoder().encode(body), method: "POST", timeout: timeout)
        let data: Data, response: URLResponse
        do { (data, response) = try await session.data(for: r, delegate: Self.refuser) } catch { throw CoreError.wrap(error) }
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else { throw Self.httpError(status: status, data: data) }
        return (status, data)
    }

    public func patch<T: Decodable & Sendable, B: Encodable>(_ path: String, body: B, as: T.Type = T.self, timeout: TimeInterval = 15) async throws -> T {
        try await send(request(path, query: [], body: JSONEncoder().encode(body), method: "PATCH", timeout: timeout), as: T.self)
    }

    public func delete<T: Decodable & Sendable, B: Encodable>(_ path: String, query: [(String, String)] = [], body: B, as: T.Type = T.self, timeout: TimeInterval = 15) async throws -> T {
        try await send(request(path, query: query, body: JSONEncoder().encode(body), method: "DELETE", timeout: timeout), as: T.self)
    }

    func request(_ path: String, query: [(String, String)], body: Data?, method: String? = nil, timeout: TimeInterval = 15) throws -> URLRequest {
        var allowed = CharacterSet.urlQueryAllowed; allowed.remove(charactersIn: "&=+#")
        let q = query.map { "\($0.0.addingPercentEncoding(withAllowedCharacters: allowed) ?? "")=\($0.1.addingPercentEncoding(withAllowedCharacters: allowed) ?? "")" }.joined(separator: "&")
        guard let url = URL(string: origin.string + path + (q.isEmpty ? "" : "?" + q)) else { throw CoreError.invalidOrigin("请求地址无效") }
        var r = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        r.httpShouldHandleCookies = false
        r.setValue("application/json", forHTTPHeaderField: "Accept")
        if let token { r.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
        if let method {
            r.httpMethod = method
            if let body { r.httpBody = body; r.setValue("application/json", forHTTPHeaderField: "Content-Type") }
        } else if let body {
            r.httpMethod = "POST"; r.httpBody = body; r.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        return r
    }

    func send<T: Decodable & Sendable>(_ request: URLRequest, as: T.Type) async throws -> T {
        let method = request.httpMethod ?? "GET"
        let path = request.url?.path ?? ""
        let data: Data, response: URLResponse
        do { (data, response) = try await session.data(for: request, delegate: Self.refuser) } catch {
            let wrapped = CoreError.wrap(error)
            Self.logFailure(method: method, path: path, error: wrapped)
            throw wrapped
        }
        let http = response as? HTTPURLResponse
        let status = http?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let err = Self.httpError(status: status, data: data, requestID: Self.requestID(from: http))
            Self.logFailure(method: method, path: path, error: err)
            throw err
        }
        do { return try JSONDecoder().decode(T.self, from: data) } catch {
            let wrapped = CoreError.wrap(error)
            Self.logFailure(method: method, path: path, error: wrapped)
            throw wrapped
        }
    }

    static func httpError(status: Int, data: Data, requestID: String? = nil) -> CoreError {
        let body = try? JSONDecoder().decode(JSONValue.self, from: data)
        // a proxy's HTML page (Core restarting) has no `error`: the status says what happened
        let detail = body?["error"]?.stringValue ?? ""
        let control = body?["code"]?.stringValue == "busy" && FailureText.isSwitchSignal(detail)
        let message = control ? detail : FailureText.message(detail, fallback: CoreError.statusText(status))
        let resolvedRequestID = requestID ?? body?["requestId"]?.stringValue.flatMap { $0.isEmpty ? nil : $0 }
        return CoreError(kind: .http, message: message, status: status, code: body?["code"]?.stringValue, requestID: resolvedRequestID)
    }

    /// Opens a long-lived SSE response. The request timeout is long because Core sends no heartbeat.
    func openStream(_ path: String, lastEventID: String?, query: [(String, String)] = []) async throws -> URLSession.AsyncBytes {
        var r = try request(path, query: query, body: nil, timeout: 3600)
        r.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        if let lastEventID { r.setValue(lastEventID, forHTTPHeaderField: "Last-Event-ID") }
        do {
            let (bytes, response) = try await session.bytes(for: r, delegate: Self.refuser)
            let http = response as? HTTPURLResponse
            let status = http?.statusCode ?? 0
            guard (200..<300).contains(status) else {
                var data = Data(); for try await b in bytes { data.append(b); if data.count > 4096 { break } }
                let err = Self.httpError(status: status, data: data, requestID: Self.requestID(from: http))
                Self.logFailure(method: "GET", path: path, error: err)
                throw err
            }
            return bytes
        } catch {
            let wrapped = CoreError.wrap(error)
            if wrapped.kind != .http { Self.logFailure(method: "GET", path: path, error: wrapped) }
            throw wrapped
        }
    }
}

// MARK: - Typed endpoints

struct EmptyBody: Encodable {}
struct BotSeq: Encodable { let botId: String; let seq: Int }
struct InputBody: Encodable {
    let botId: String; let text: String; let clientId: String; let attachments: [String]
    var ask: TaskAskReply? = nil
    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: AnyKey.self)
        try c.encode(botId, forKey: .init("botId")); try c.encode(text, forKey: .init("text")); try c.encode(clientId, forKey: .init("clientId"))
        if !attachments.isEmpty { try c.encode(attachments, forKey: .init("attachments")) }
        if let ask {
            try c.encode(ask.id, forKey: .init("askId"))
            try c.encode(ask.action, forKey: .init("askAction"))
        }
    }
}
struct DeleteMessageImageBody: Encodable { let botId: String; let messageId: String; let attachmentId: String }
struct TaskBody: Encodable { let taskId: String }
struct ApprovalBody: Encodable { let id: String; let hash: String; let allow: Bool; let remember: Bool; var action: String? = nil }
struct RevokeApprovalRuleBody: Encodable { let id: String; let botId: String }
struct SessionBody: Encodable { let token: String }
struct StartBody: Encodable { let account: String; let name: String; let clientInstanceId: String? }
struct RevokeBody: Encodable { let sessionId: String }
struct DeleteDeviceBody: Encodable { let deviceId: String?; let sessionId: String? }
struct RenameDeviceBody: Encodable { let deviceId: String?; let sessionId: String?; let name: String }
struct RenameDeviceResult: Decodable, Sendable { let ok: Bool; let name: String }
struct CleanOfflineResult: Decodable, Sendable { let ok: Bool; let removed: Int }
struct SecretPatchBody: Encodable {
    let expectedVersion: Int
    let scene: String?
    let form: SecretForm?
    let values: [String: String]?
}
struct SecretDeleteBody: Encodable { let expectedVersion: Int }
struct SecretRestoreBody: Encodable { let expectedVersion: Int }
struct SecretSubmitBody: Encodable { let values: [String: String] }
struct RespondBody: Encodable {
    let transaction: LoginTransaction; let password: String
    func encode(to encoder: Encoder) throws {
        try transaction.encode(to: encoder)
        var c = encoder.container(keyedBy: AnyKey.self); try c.encode(password, forKey: .init("password"))
    }
}

extension CoreClient {
    public func identity() async throws -> ClientIdentity { try await get("/api/client/identity") }
    /// `GET /api/state`. `.summary` (`?view=summary`) omits memory `content` and `journal`; the stores poll with it.
    /// `.full` sends no query and returns everything.
    public func state(view: StateView = .full) async throws -> WorkspaceState {
        try await get("/api/state", query: view == .summary ? [("view", "summary")] : [])
    }
    public func workspaceState(page: String, botID: String? = nil, conversationID: String? = nil, resources: [String] = []) async throws -> WorkspaceState {
        var query = [("view", "workspace"), ("page", page)]
        if let botID { query.append(("bot", botID)) }
        if let conversationID { query.append(("conversationId", conversationID)) }
        if !resources.isEmpty { query.append(("resources", resources.joined(separator: ","))) }
        return try await get("/api/state", query: query)
    }

    public func feed(bot: String, before: Int? = nil, after: Int? = nil, around: String? = nil, at: Int? = nil) async throws -> Feed {
        try await historyFeed(bot: bot, before: before, after: after, around: around, at: at)
    }

    func historyFeed(bot: String, conversationID: String? = nil, before: Int?, after: Int?, around: String? = nil, at: Int?) async throws -> Feed {
        let timestamp = at ?? Int(Date().timeIntervalSince1970 * 1000)
        var query = [("bot", bot), ("view", "window"), ("at", String(timestamp))]
        if let conversationID { query.append(("conversationId", conversationID)) }
        if let around { query.append(("around", around)) }
        else if let after { query.append(("after", String(after))) }
        else { query.append(("before", String(before ?? 9_007_199_254_740_991))) }
        return try await get("/api/agents/messages", query: query)
    }
    /// `POST /api/agents/input`. `attachments` are ids from ``uploadAttachment(botID:name:data:)``; text may be empty
    /// when at least one is given. The same `clientID` is idempotent.
    public func sendInput(bot: String, text: String, clientID: String, attachments: [String] = [], ask: TaskAskReply? = nil) async throws {
        _ = try await sendInputReturningTask(bot: bot, text: text, clientID: clientID, attachments: attachments, ask: ask)
    }

    struct SendInputReceipt: Decodable, Sendable {
        let taskId: String?
    }

    /// Sends input and returns the server-assigned `taskId` when available (used for client latency correlation).
    public func sendInputReturningTask(bot: String, text: String, clientID: String, attachments: [String] = [], ask: TaskAskReply? = nil) async throws -> String? {
        let receipt: SendInputReceipt = try await post("/api/agents/input", body: InputBody(botId: bot, text: ask?.text ?? text, clientId: clientID, attachments: ask == nil ? attachments : [], ask: ask))
        return receipt.taskId
    }

    struct ClientTimingBody: Encodable {
        let botId: String
        let taskId: String
        let firstVisibleMs: Int
        let platform: String
    }

    /// Best-effort fire-and-forget reporting of local monotonic foreground first-visible latency (`POST /api/agents/client-timing`).
    public func reportClientTiming(_ sample: ClientLatencySample) async {
        _ = try? await post("/api/agents/client-timing", body: ClientTimingBody(
            botId: sample.botID,
            taskId: sample.taskID,
            firstVisibleMs: sample.firstVisibleMs,
            platform: sample.platform.rawValue
        ))
    }
    /// `POST /api/agents/messages/image/delete`: removes one image from a sent message. Text and other attachments stay;
    /// when the image was the whole message, Core removes the message too.
    public func deleteMessageImage(bot: String, messageID: String, attachmentID: String) async throws {
        try await post("/api/agents/messages/image/delete", body: DeleteMessageImageBody(botId: bot, messageId: messageID, attachmentId: attachmentID))
    }
    /// `POST /api/auth/refresh` with the current bearer: rotates the token and extends the session.
    /// 401 = session over; 409 = another refresh already rotated it; 429 = throttled.
    public func refreshSession() async throws -> LoginSession { try await post("/api/auth/refresh", body: EmptyBody()) }
    public func markRead(bot: String, seq: Int) async throws { try await post("/api/agents/read", body: BotSeq(botId: bot, seq: seq)) }
    public func cancel(task: String) async throws { try await post("/api/cancel", body: TaskBody(taskId: task)) }
    public func decide(approval id: String, hash: String, allow: Bool, remember: Bool = false) async throws {
        try await post("/api/approvals", body: ApprovalBody(id: id, hash: hash, allow: allow, remember: remember))
    }

    public func decide(approval id: String, hash: String, decision: ToolApprovalDecision) async throws {
        let body = ApprovalBody(id: id, hash: hash, allow: decision == .allowOnce || decision == .allowAlways,
                                remember: decision == .allowAlways, action: decision == .discuss ? "discuss" : nil)
        try await post("/api/approvals", body: body)
    }
    public func revokeApprovalRule(id: String, botID: String) async throws {
        try await post("/api/approvals/revoke", body: RevokeApprovalRuleBody(id: id, botId: botID))
    }
    public func clientSessions() async throws -> ClientSessionList { try await get("/api/clients") }
    public func authStatus() async throws -> AccountStatus { try await get("/api/auth/status") }
    /// `POST /api/account/delete` (注销账号) with the current session. 202: the account is disabled at once and its data
    /// deleted in the background; every session, this one included, is revoked. 403: the owner of this Core cannot delete it.
    public func deleteAccount() async throws { try await post("/api/account/delete", body: AccountDeleteBody(), timeout: 40) }
    public func revoke(sessionID: String) async throws { try await post("/api/clients/revoke", body: RevokeBody(sessionId: sessionID)) }
    public func deleteDevice(deviceID: String?, sessionID: String?) async throws {
        try await post("/api/devices/delete", body: DeleteDeviceBody(deviceId: deviceID, sessionId: sessionID))
    }
    @discardableResult
    public func renameDevice(deviceID: String?, sessionID: String?, name: String) async throws -> String {
        let result: RenameDeviceResult = try await post("/api/devices/rename", body: RenameDeviceBody(deviceId: deviceID, sessionId: sessionID, name: name))
        return result.name
    }
    public func cleanOfflineDevices() async throws -> Int {
        let result: CleanOfflineResult = try await post("/api/devices/clean-offline", body: EmptyBody())
        return result.removed
    }

    public struct DeviceNexBotUpgradeResponse: Decodable, Sendable, Equatable {
        public let ok: Bool
        public let alreadyCurrent: Bool?
        public let nexbot: DeviceNexBotInfo?
    }

    public func deviceNexBotStatus(deviceID: String, refresh: Bool = false) async throws -> DeviceNexBotInfo {
        struct Body: Encodable { let deviceId: String; let refresh: Bool }
        struct Response: Decodable { let nexbot: DeviceNexBotInfo }
        let res: Response = try await post("/api/devices/nexbot/status", body: Body(deviceId: deviceID, refresh: refresh), timeout: 25)
        return res.nexbot
    }

    public func upgradeDeviceNexBot(deviceID: String, confirmDefaultProfileFor: String? = nil) async throws -> DeviceNexBotUpgradeResponse {
        struct Body: Encodable { let deviceId: String; let confirmDefaultProfileFor: String? }
        return try await post("/api/devices/nexbot/upgrade", body: Body(deviceId: deviceID, confirmDefaultProfileFor: confirmDefaultProfileFor), timeout: 30)
    }

    // MARK: External Bots

    public struct ExternalBotPairingStart: Codable, Sendable, Equatable {
        public var platform: String
        public var code: String
        public var connectUrl: String
        public var instruction: String
        public var expiresAt: Double
    }

    public struct ExternalBotPairingStatus: Codable, Sendable, Equatable {
        public var code: String
        public var platform: String
        public var status: String
        public var botId: String?
        public var botName: String?
        public var linkedDeviceId: String?
        public var wakeStatus: String?
        public var wakeError: String?
        public var signalLastSeenAt: Double?
        public var checkinEveryMinutes: Int?
        public var expiresAt: Double
    }

    public struct ExternalBotWakeResult: Codable, Sendable, Equatable {
        public var ok: Bool
        public var detail: String?
        public var online: Bool?
    }

    public struct ExternalBotSleepResult: Codable, Sendable, Equatable {
        public var ok: Bool?
        /// `releasing` or `asleep`.
        public var state: String?
    }

    private struct StartExternalBotPairingBody: Encodable {
        let platform: String
        let name: String?
        let botId: String?
    }

    private struct WakeExternalDeviceBody: Encodable {
        let deviceId: String
        let waitOnlineMs: Int
    }

    private struct SleepExternalDeviceBody: Encodable {
        let deviceId: String
    }

    public func startExternalBotPairing(platform: String, name: String? = nil, botID: String? = nil) async throws -> ExternalBotPairingStart {
        try await post("/api/external-bots/pair/start", body: StartExternalBotPairingBody(platform: platform, name: name, botId: botID))
    }

    public func externalBotPairingStatus(code: String) async throws -> ExternalBotPairingStatus {
        try await get("/api/external-bots/pair/status", query: [("code", code)])
    }

    /// Core holds the request until the device is online or `waitOnlineMs` passes, so the timeout covers that wait.
    public func wakeExternalDevice(deviceID: String, waitOnlineMs: Int = 60_000) async throws -> ExternalBotWakeResult {
        try await post(
            "/api/external-bots/wake",
            body: WakeExternalDeviceBody(deviceId: deviceID, waitOnlineMs: waitOnlineMs),
            timeout: TimeInterval(waitOnlineMs) / 1000.0 + 15.0
        )
    }

    /// Core answers 409 while the device still has active sessions or calls.
    @discardableResult
    public func sleepExternalDevice(deviceID: String) async throws -> ExternalBotSleepResult {
        try await post("/api/external-bots/sleep", body: SleepExternalDeviceBody(deviceId: deviceID))
    }

    // MARK: Secrets

    private static func encodedPathSegment(_ raw: String) -> String {
        var allowed = CharacterSet.urlPathAllowed
        allowed.remove(charactersIn: "/?#")
        return raw.addingPercentEncoding(withAllowedCharacters: allowed) ?? raw
    }

    public func listSecrets(query: String? = nil) async throws -> SecretListResponse {
        let trimmed = query?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return try await get("/api/secrets", query: trimmed.isEmpty ? [] : [("q", trimmed)])
    }

    public func getSecret(id: String) async throws -> SecretDetailResponse {
        try await get("/api/secrets/\(Self.encodedPathSegment(id))")
    }

    public func patchSecret(
        id: String,
        expectedVersion: Int,
        scene: String? = nil,
        form: SecretForm? = nil,
        values: [String: String]? = nil
    ) async throws -> SecretItemSummary {
        try await patch(
            "/api/secrets/\(Self.encodedPathSegment(id))",
            body: SecretPatchBody(expectedVersion: expectedVersion, scene: scene, form: form, values: values)
        )
    }

    public func deleteSecret(id: String, expectedVersion: Int) async throws -> SecretItemSummary {
        try await delete(
            "/api/secrets/\(Self.encodedPathSegment(id))",
            query: [("expectedVersion", String(expectedVersion))],
            body: SecretDeleteBody(expectedVersion: expectedVersion)
        )
    }

    public func restoreSecret(id: String, expectedVersion: Int) async throws -> SecretItemSummary {
        try await post(
            "/api/secrets/\(Self.encodedPathSegment(id))/restore",
            body: SecretRestoreBody(expectedVersion: expectedVersion)
        )
    }

    public func createRevealTicket(id: String) async throws -> SecretTicketResponse {
        try await post("/api/secrets/\(Self.encodedPathSegment(id))/reveal-ticket", body: EmptyBody())
    }

    public func submitSecretRequest(requestId: String, values: [String: String]) async throws -> SecretSubmitResponse {
        try await post(
            "/api/secret-requests/\(Self.encodedPathSegment(requestId))/submit",
            body: SecretSubmitBody(values: values)
        )
    }

    public func dismissSecretRequest(requestId: String) async throws {
        try await post("/api/secret-requests/\(Self.encodedPathSegment(requestId))/dismiss", body: EmptyBody())
    }

    public func revealSecretRequest(requestId: String) async throws -> SecretRevealResponse {
        try await post("/api/secret-requests/\(Self.encodedPathSegment(requestId))/reveal", body: EmptyBody())
    }
}
