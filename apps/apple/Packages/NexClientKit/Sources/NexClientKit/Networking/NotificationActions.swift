import CryptoKit
import Foundation

/// Notification category identifiers agreed with Core (`aps.category`).
public enum NotificationCategoryID {
    public static let approval = "nexbot.approval"
    public static let reply = "nexbot.reply"
    public static let message = "nexbot.message"
}

/// Interactive notification action identifiers registered on iOS.
public enum NotificationActionID {
    public static let allow = "nexbot.action.allow"
    public static let deny = "nexbot.action.deny"
    public static let reply = "nexbot.action.reply"
}

/// Optional `request` object carried by Core pushes, Live Activity items, and attention views.
public struct NotificationRequestMetadata: Codable, Hashable, Sendable {
    public let id: String
    /// `permission`, `question`, or `secret`.
    public let kind: String
    /// Core explicitly allows a one-shot approve/deny action. Client never infers `true`.
    public let quick: Bool?
    /// Body/preview is a single shell command.
    public let command: Bool?
    /// Optional Bot approval argument hash when carried by Core.
    public let hash: String?

    public init(id: String, kind: String, quick: Bool? = nil, command: Bool? = nil, hash: String? = nil) {
        self.id = id
        self.kind = kind
        self.quick = quick
        self.command = command
        self.hash = hash
    }

    public init?(dictionary: [AnyHashable: Any]) {
        guard let id = dictionary["id"] as? String, !id.isEmpty,
              let kind = dictionary["kind"] as? String, !kind.isEmpty else { return nil }
        self.id = id
        self.kind = kind
        self.quick = dictionary["quick"] as? Bool
        self.command = dictionary["command"] as? Bool
        self.hash = (dictionary["hash"] as? String).flatMap { $0.isEmpty ? nil : $0 }
    }

    public var userInfoDictionary: [String: Any] {
        var dict: [String: Any] = ["id": id, "kind": kind]
        if let quick { dict["quick"] = quick }
        if let command { dict["command"] = command }
        if let hash, !hash.isEmpty { dict["hash"] = hash }
        return dict
    }
}

/// Platform-independent context extracted from a push notification `userInfo` or Live Activity item.
public struct NotificationActionContext: Equatable, Sendable {
    public let pushSession: String?
    /// SHA-256 hex digest of `sessionId` carried by Live Activity attributes (`scope`).
    public let activityScope: String?
    public let cliSessionKey: String?
    public let botID: String?
    public let stage: String?
    public let request: NotificationRequestMetadata?
    public let title: String?
    public let category: String?

    public init(
        pushSession: String? = nil,
        activityScope: String? = nil,
        cliSessionKey: String? = nil,
        botID: String? = nil,
        stage: String? = nil,
        request: NotificationRequestMetadata? = nil,
        title: String? = nil,
        category: String? = nil
    ) {
        self.pushSession = pushSession.flatMap { $0.isEmpty ? nil : $0 }
        self.activityScope = activityScope.flatMap { $0.isEmpty ? nil : $0 }
        self.cliSessionKey = cliSessionKey.flatMap { $0.isEmpty ? nil : $0 }
        self.botID = botID.flatMap { $0.isEmpty ? nil : $0 }
        self.stage = stage.flatMap { $0.isEmpty ? nil : $0 }
        self.request = request
        self.title = title.flatMap { $0.isEmpty ? nil : $0 }
        self.category = category.flatMap { $0.isEmpty ? nil : $0 }
    }

    public init(userInfo: [AnyHashable: Any], title: String? = nil, category: String? = nil) {
        let reqDict = userInfo["request"] as? [AnyHashable: Any]
        let parsedRequest = reqDict.flatMap(NotificationRequestMetadata.init(dictionary:))
        self.init(
            pushSession: userInfo["pushSession"] as? String,
            activityScope: nil,
            cliSessionKey: userInfo["cliSessionKey"] as? String,
            botID: userInfo["botID"] as? String,
            stage: userInfo["stage"] as? String,
            request: parsedRequest,
            title: title,
            category: category
        )
    }
}

/// Pure rules for notification & Live Activity buttons, execution safety, and failure reporting.
public enum NotificationActionPolicy {
    public enum ActionKind: Equatable, Sendable {
        case allow
        case deny
        case reply
    }

    public enum ActionInput: Equatable, Sendable {
        case allow
        case deny
        case reply(String)

        public var kind: ActionKind {
            switch self {
            case .allow: .allow
            case .deny: .deny
            case .reply: .reply
            }
        }
    }

    public enum ExecutionPlan: Equatable, Sendable {
        /// Account changed or logged out: never execute the action; open the app instead.
        case sessionMismatch
        /// Missing/ineligible request or empty reply text: do not send any network call.
        case ignore
        /// One-shot Agent permission answer (`always` is always false).
        case answerCli(requestID: String, key: String?, allow: Bool)
        /// One-shot Bot tool approval (`remember` is always false).
        case decideBotApproval(requestID: String, hash: String?, botID: String, allow: Bool)
        /// Plain text reply to an Agent session.
        case sendCliMessage(key: String, text: String)
        /// Plain text reply to a Bot via `sendInput`.
        case sendBotInput(botID: String, text: String)
    }

    public struct FailureNotice: Equatable, Sendable {
        public let title: String
        public let body: String
        public let isStale: Bool
        public let saveDraft: Bool
        public let retryable: Bool

        public init(title: String, body: String, isStale: Bool, saveDraft: Bool, retryable: Bool) {
            self.title = title
            self.body = body
            self.isStale = isStale
            self.saveDraft = saveDraft
            self.retryable = retryable
        }
    }

    /// SHA-256 hex digest matching `AgentNotifier.activityScope(_:)`.
    public static func sessionScopeDigest(_ sessionID: String) -> String {
        SHA256.hash(data: Data(sessionID.utf8)).map { String(format: "%02x", $0) }.joined()
    }

    /// Safety gate: an approve button may appear ONLY when Core explicitly sent `quick == true`
    /// for a `permission` request with a non-empty ID. Client never infers `quick`.
    public static func canQuickApprove(request: NotificationRequestMetadata?, stage: String? = nil) -> Bool {
        guard let request, !request.id.isEmpty, request.kind == "permission", request.quick == true else {
            return false
        }
        if let stage, !stage.isEmpty, stage != "needs_you" {
            return false
        }
        return true
    }

    /// Downgrades `nexbot.approval` to `nexbot.message` if `request.quick != true`.
    public static func sanitizedCategory(
        rawCategory: String,
        request: NotificationRequestMetadata?,
        stage: String? = nil
    ) -> String {
        if rawCategory == NotificationCategoryID.approval && !canQuickApprove(request: request, stage: stage) {
            return NotificationCategoryID.message
        }
        return rawCategory
    }

    /// Whether a notification supports quick text reply (`asked`, `done`, or ordinary Bot reply).
    public static func allowsReply(
        stage: String?,
        botID: String?,
        cliSessionKey: String?,
        request: NotificationRequestMetadata?
    ) -> Bool {
        let hasTarget = (cliSessionKey?.isEmpty == false) || (botID?.isEmpty == false)
        guard hasTarget else { return false }
        if request != nil { return false }
        if let stage, !stage.isEmpty {
            return stage == "asked" || stage == "done"
        }
        return botID?.isEmpty == false
    }

    /// Approve and reply require device unlock; deny does not.
    public static func requiresUnlock(for action: ActionKind) -> Bool {
        switch action {
        case .allow, .reply: true
        case .deny: false
        }
    }

    /// Verifies session identity against the Keychain-stored active session.
    /// Fails closed when logged out or when neither `pushSession` nor `activityScope` matches.
    public static func matchesActiveSession(context: NotificationActionContext, activeSessionID: String?) -> Bool {
        guard let activeSessionID, !activeSessionID.isEmpty else { return false }
        if let pushSession = context.pushSession {
            return pushSession == activeSessionID
        }
        if let scope = context.activityScope {
            return scope == sessionScopeDigest(activeSessionID)
        }
        return false
    }

    /// Resolves whether and how a notification or Live Activity button should execute.
    public static func planExecution(
        action: ActionInput,
        context: NotificationActionContext,
        activeSessionID: String?
    ) -> ExecutionPlan {
        guard matchesActiveSession(context: context, activeSessionID: activeSessionID) else {
            return .sessionMismatch
        }
        switch action {
        case .allow:
            guard canQuickApprove(request: context.request, stage: context.stage),
                  let request = context.request else {
                return .ignore
            }
            if let key = context.cliSessionKey {
                return .answerCli(requestID: request.id, key: key, allow: true)
            }
            if let botID = context.botID {
                return .decideBotApproval(requestID: request.id, hash: request.hash, botID: botID, allow: true)
            }
            return .ignore

        case .deny:
            guard canQuickApprove(request: context.request, stage: context.stage),
                  let request = context.request else {
                return .ignore
            }
            if let key = context.cliSessionKey {
                return .answerCli(requestID: request.id, key: key, allow: false)
            }
            if let botID = context.botID {
                return .decideBotApproval(requestID: request.id, hash: request.hash, botID: botID, allow: false)
            }
            return .ignore

        case .reply(let rawText):
            let text = rawText.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { return .ignore }
            if let key = context.cliSessionKey {
                return .sendCliMessage(key: key, text: text)
            }
            if let botID = context.botID {
                return .sendBotInput(botID: botID, text: text)
            }
            return .ignore
        }
    }

    /// Classifies an action failure into the truthful local notification shown to the user.
    /// Decisions never retry; failed replies preserve the original text to the draft.
    public static func failureNotice(
        status: Int?,
        code: String?,
        message: String?,
        action: ActionKind,
        targetTitle: String?
    ) -> FailureNotice {
        let title = (targetTitle?.trimmingCharacters(in: .whitespacesAndNewlines)).flatMap { $0.isEmpty ? nil : $0 } ?? "NexBot"
        let trimmed = message?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let lower = trimmed.lowercased()
        let staleCodes: Set<String> = ["not_found", "expired", "already_resolved", "turn_changed", "conflict"]
        let staleText = trimmed.contains("已处理")
            || trimmed.contains("已过期")
            || trimmed.contains("已关闭")
            || trimmed.contains("不存在")
            || lower.contains("expired")
            || lower.contains("already resolved")
            || lower.contains("already decided")

        if action != .reply,
           (status == 404 || status == 409 || status == 410
            || code.map(staleCodes.contains) == true
            || staleText) {
            return FailureNotice(
                title: title,
                body: "该请求已处理或已过期",
                isStale: true,
                saveDraft: false,
                retryable: false
            )
        }

        if status == 401 || status == 403 {
            return FailureNotice(
                title: title,
                body: action == .reply ? "登录已失效，回复已保存到草稿" : "登录已失效，操作未执行",
                isStale: false,
                saveDraft: action == .reply,
                retryable: false
            )
        }

        if action == .reply {
            return FailureNotice(
                title: title,
                body: "回复未发出，已保存到草稿",
                isStale: false,
                saveDraft: true,
                retryable: false
            )
        }

        let detail = trimmed.isEmpty ? "操作未成功，请打开应用查看" : "操作未成功：\(trimmed)"
        return FailureNotice(
            title: title,
            body: detail,
            isStale: false,
            saveDraft: false,
            retryable: false
        )
    }

    public static func failureNotice(
        for error: Error,
        action: ActionKind,
        targetTitle: String?
    ) -> FailureNotice {
        let wrapped = CoreError.wrap(error)
        return failureNotice(
            status: wrapped.status,
            code: wrapped.code,
            message: wrapped.message,
            action: action,
            targetTitle: targetTitle
        )
    }
}

/// Silent-push withdraw payload (`{"aps":{"content-available":1},"withdraw":{"at":ms,"requests":[...],"sessions":[...],"bots":[...]}}`).
public struct NotificationWithdrawPayload: Equatable, Sendable {
    public static let maxIDsPerKind = 40

    public let requests: Set<String>
    public let sessions: Set<String>
    public let bots: Set<String>
    /// Core time the batch was closed. iOS may hold a silent push for minutes, so a session or Bot
    /// notification sent after it is a newer one and stays.
    public let at: Int64?

    public init(requests: [String] = [], sessions: [String] = [], bots: [String] = [], at: Int64? = nil) {
        self.at = at
        self.requests = Set(requests.filter { !$0.isEmpty }.prefix(Self.maxIDsPerKind))
        self.sessions = Set(sessions.filter { !$0.isEmpty }.prefix(Self.maxIDsPerKind))
        self.bots = Set(bots.filter { !$0.isEmpty }.prefix(Self.maxIDsPerKind))
    }

    public init?(userInfo: [AnyHashable: Any]) {
        guard let withdraw = userInfo["withdraw"] as? [AnyHashable: Any] else { return nil }
        let reqs = (withdraw["requests"] as? [String]) ?? []
        let sess = (withdraw["sessions"] as? [String]) ?? []
        let bots = (withdraw["bots"] as? [String]) ?? []
        self.init(requests: reqs, sessions: sess, bots: bots, at: (withdraw["at"] as? NSNumber)?.int64Value)
        if isEmpty { return nil }
    }

    public var isEmpty: Bool {
        requests.isEmpty && sessions.isEmpty && bots.isEmpty
    }

    /// Reads the request ID from either the new nested `request.id` object or legacy `requestID`.
    public static func requestID(in userInfo: [AnyHashable: Any]) -> String? {
        if let req = userInfo["request"] as? [AnyHashable: Any],
           let id = req["id"] as? String, !id.isEmpty {
            return id
        }
        if let legacy = userInfo["requestID"] as? String, !legacy.isEmpty {
            return legacy
        }
        return nil
    }

    public func matches(userInfo: [AnyHashable: Any]) -> Bool {
        if !requests.isEmpty, let id = Self.requestID(in: userInfo), requests.contains(id) {
            return true
        }
        if let at, let sentAt = (userInfo["sentAt"] as? NSNumber)?.int64Value, sentAt > at { return false }
        if !sessions.isEmpty, let key = userInfo["cliSessionKey"] as? String, !key.isEmpty, sessions.contains(key) {
            return true
        }
        if !bots.isEmpty, let botID = userInfo["botID"] as? String, !botID.isEmpty, bots.contains(botID) {
            return true
        }
        return false
    }
}
