import Foundation
import UserNotifications
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
import CryptoKit
import Intents
#endif

/// Local notifications and iOS push taps share the same NexAgent and Bot deep links.
@MainActor
final class AgentNotifier: NSObject, CliNotifying {
    static let shared = AgentNotifier()

    /// Deep-link handlers installed by the connected root view (Mac `MainView` / iOS `ConnectedView`).
    var onOpenCliSession: (@MainActor (CliSessionKey) -> Void)?
    var onOpenBot: (@MainActor (String) -> Void)?
    /// Returns the currently visible bot ID so active-chat replies do not spam banners.
    var activeBotID: (@MainActor () -> String?)?

    #if os(iOS)
    private enum ActivityTarget {
        case cli(String)
        case bot(String)
    }
    weak var connectedWorkspace: WorkspaceStore?
    var remoteRegistered = false
    /// Returns the loaded notification preference for the connected workspace, if available.
    var currentNotificationPreference: (@MainActor () -> MobileNotificationPreference?)?
    /// Handles interactive Allow / Deny / Reply actions from iOS notifications.
    var onActionResponse: (@MainActor (_ actionIdentifier: String, _ replyText: String?, _ context: NotificationActionContext, _ notificationIdentifier: String) async -> Void)?
    private var sessionID: String?
    var activeSessionID: String? { sessionID }
    private var lastSound: [String: Date] = [:]
    private var activityLink: (scope: String, target: ActivityTarget)?
    private var visibleCliSessions: [UUID: (workspaceID: ObjectIdentifier, keys: Set<CliSessionKey>)] = [:]

    func setVisibleCliSession(id: UUID, workspace: WorkspaceStore, keys: Set<CliSessionKey>) {
        if keys.isEmpty {
            visibleCliSessions.removeValue(forKey: id)
        } else {
            visibleCliSessions[id] = (ObjectIdentifier(workspace), keys)
            withdrawDelivered(NotificationWithdrawPayload(sessions: Array(keys)))
        }
    }

    func withdrawDelivered(_ payload: NotificationWithdrawPayload) {
        guard !payload.isEmpty else { return }
        Task { await self.withdrawDeliveredNow(payload) }
    }

    func withdrawDeliveredNow(_ payload: NotificationWithdrawPayload) async {
        guard !payload.isEmpty else { return }
        let center = UNUserNotificationCenter.current()
        let delivered = await center.deliveredNotifications()
        let matched = delivered
            .filter { payload.matches(userInfo: $0.request.content.userInfo) }
            .map { $0.request.identifier }
        if !matched.isEmpty {
            center.removeDeliveredNotifications(withIdentifiers: matched)
        }
    }

    func isViewingCliSession(_ key: CliSessionKey) -> Bool {
        guard let connectedWorkspace else { return false }
        let activeWorkspaceID = ObjectIdentifier(connectedWorkspace)
        return visibleCliSessions.values.contains { $0.workspaceID == activeWorkspaceID && $0.keys.contains(key) }
    }

    func shouldSuppressCliNotification(for key: CliSessionKey) -> Bool {
        Self.foreground && isViewingCliSession(key)
    }

    func foregroundPresentationOptions(
        session: String?,
        cliKey: String?,
        botID: String?,
        kind: String?,
        interruptionLevel: MobileNotificationInterruptionLevel = .active,
        hasSound: Bool
    ) -> UNNotificationPresentationOptions {
        let decision = MobileForegroundNotificationPolicy.decide(
            activeSessionID: sessionID,
            payloadSessionID: session,
            cliSessionKey: cliKey,
            botID: botID,
            botKind: kind,
            interruptionLevel: interruptionLevel,
            hasSound: hasSound,
            isViewingCliSession: { self.isViewingCliSession($0) },
            activeBotID: activeBotID?(),
            preference: currentNotificationPreference?()
        )
        switch decision {
        case .suppress:
            return []
        case .present(let banner, let list, let sound):
            var options: UNNotificationPresentationOptions = []
            if banner { options.insert(.banner) }
            if list { options.insert(.list) }
            if sound { options.insert(.sound) }
            return options
        }
    }

    static func activityScope(_ session: String) -> String {
        SHA256.hash(data: Data(session.utf8)).map { String(format: "%02x", $0) }.joined()
    }

    func openActivity(_ url: URL) {
        guard url.scheme == "nexbot-activity", url.host == "open",
              let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems,
              let scope = items.first(where: { $0.name == "scope" })?.value, scope.count == 64 else { return }
        let kind = items.first(where: { $0.name == "kind" })?.value
        let target: ActivityTarget
        if kind == "bot" {
            guard let botID = items.first(where: { $0.name == "botId" })?.value,
                  !botID.isEmpty, botID.utf8.count <= 128 else { return }
            target = .bot(botID)
        } else {
            guard let key = items.first(where: { $0.name == "key" })?.value,
                  !key.isEmpty, key.utf8.count <= 1024 else { return }
            target = .cli(key)
        }
        activityLink = (scope, target)
        if let sessionID { ready(session: sessionID) }
    }

    private enum DeliveryStyle {
        case timeSensitive
        case timely
        case silentActive
        case passive
    }

    private func configure(_ content: UNMutableNotificationContent, thread: String, style: DeliveryStyle) {
        content.threadIdentifier = thread
        switch style {
        case .silentActive:
            // Completion results stay visible on the lock screen without sound or consuming urgent cooldown.
            content.interruptionLevel = .active
            content.sound = nil
        case .passive:
            content.interruptionLevel = .passive
            content.sound = nil
        case .timeSensitive:
            lastSound = lastSound.filter { $0.value.timeIntervalSinceNow > -30 }
            content.interruptionLevel = .timeSensitive
            if lastSound[thread] != nil {
                content.sound = nil
            } else {
                content.sound = .default
                lastSound[thread] = Date()
            }
        case .timely:
            lastSound = lastSound.filter { $0.value.timeIntervalSinceNow > -30 }
            // Still something the user has to handle: skip the sound, keep it on the Lock Screen.
            content.interruptionLevel = .active
            if lastSound[thread] != nil {
                content.sound = nil
            } else {
                content.sound = .default
                lastSound[thread] = Date()
            }
        }
    }

    private func look(botID: String) -> NotificationLook? {
        guard let store = connectedWorkspace, let bot = store.bot(botID) else { return nil }
        return switch AppearanceChoice.of(bot, in: store.bots) {
        case .plush(let avatar): NotificationLook(rawValue: avatar.rawValue)
        case .external(let id): NotificationLook(rawValue: "external-" + id)
        case .custom: nil
        }
    }

    /// Matches what the notification service extension does to a push.
    private func styled(
        _ content: UNMutableNotificationContent,
        look: NotificationLook?,
        category: String = NotificationLook.category
    ) -> UNNotificationContent {
        content.categoryIdentifier = category
        guard let look else { return content }
        content.userInfo["look"] = look.rawValue
        return look.style(content)
    }

    var onOpenWaiting: ((WaitingNotification) -> Bool)?
    private var pending: (session: String, cliKey: String?, botID: String?, waiting: WaitingNotification?)?

    // A cold-start tap can arrive before login resumes and the navigation handlers exist.
    func ready(session: String) {
        guard onOpenBot != nil, onOpenCliSession != nil else { return }
        sessionID = session
        if let link = activityLink {
            activityLink = nil
            if Self.activityScope(session) == link.scope {
                switch link.target {
                case .cli(let key): onOpenCliSession?(key)
                case .bot(let botID): onOpenBot?(botID)
                }
            }
        }
        guard let target = pending else { return }
        pending = nil
        open(session: target.session, cliKey: target.cliKey, botID: target.botID, waiting: target.waiting)
    }

    func disconnect() {
        // Forget the senders this account's notifications introduced to the system.
        INInteraction.deleteAll(completion: nil)
        connectedWorkspace = nil
        sessionID = nil
        activityLink = nil
        lastSound.removeAll()
        visibleCliSessions.removeAll()
        pending = nil
        remoteRegistered = false
        currentNotificationPreference = nil
        onOpenWaiting = nil
        onOpenBot = nil
        onOpenCliSession = nil
        activeBotID = nil
    }
    #endif

    private func open(session: String?, cliKey: String?, botID: String?, waiting: WaitingNotification?) {
        #if os(iOS)
        if let session {
            guard let sessionID else { pending = (session, cliKey, botID, waiting); return }
            guard sessionID == session else { return }
        }
        if let waiting, onOpenWaiting?(waiting) == true { return }
        #else
        NSApp.activate()
        #endif
        if let cliKey, !cliKey.isEmpty { onOpenCliSession?(cliKey) }
        else if let botID, !botID.isEmpty { onOpenBot?(botID) }
    }

    private var delegateInstalled = false

    // UserNotifications invokes completion handlers on its own callback queue.
    // Keep this callback outside the MainActor to avoid a Swift isolation trap.
    private nonisolated static func ignoreNotificationError(_: Error?) {}

    func installDelegate() {
        guard !delegateInstalled else { return }
        delegateInstalled = true
        UNUserNotificationCenter.current().delegate = self
    }

    static func requestAuthorization() async -> Bool {
        shared.installDelegate()
        return (try? await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge])) ?? false
    }

    static var foreground: Bool {
        #if os(macOS)
        NSApp.isActive
        #else
        UIApplication.shared.applicationState == .active
        #endif
    }

    func notifyRequest(title: String, subtitle: String?, body: String, key: CliSessionKey, id: String) {
        notify(
            title: title,
            subtitle: subtitle,
            body: body,
            key: key,
            kind: .request,
            details: CliNotificationDetails(
                stage: "needs_you",
                request: NotificationRequestMetadata(id: id, kind: "permission", quick: nil, command: nil)
            )
        )
    }

    func notify(title: String, subtitle: String?, body: String, key: CliSessionKey, kind: CliNotificationKind) {
        notify(title: title, subtitle: subtitle, body: body, key: key, kind: kind, details: CliNotificationDetails())
    }

    func notify(title: String, subtitle: String?, body: String, key: CliSessionKey, kind: CliNotificationKind, details: CliNotificationDetails) {
        #if os(iOS)
        if remoteRegistered { return }
        if Self.foreground && isViewingCliSession(key) { return }
        let pref = currentNotificationPreference?()
        if let pref, !pref.effectiveCliEnabled { return }
        let rules = pref?.rules ?? MobileNotificationRules()
        let stage = details.stage ?? Self.defaultStage(for: kind)
        let eventKind = MobileLocalNotificationPolicy.eventKind(for: kind, stage: stage)
        guard case .deliver(let quiet) = MobileLocalNotificationPolicy.evaluate(
            rules: rules,
            kind: eventKind,
            durationMs: details.durationMs
        ) else { return }
        #endif
        installDelegate()
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        content.sound = .default
        content.userInfo = ["cliSessionKey": key]
        #if os(iOS)
        let requestMeta = details.request
        if let formattedSubtitle = MobileLocalNotificationPolicy.formattedSubtitle(
            stage: stage,
            request: requestMeta,
            deviceSubtitle: subtitle
        ) {
            content.subtitle = formattedSubtitle
        }
        content.userInfo["kind"] = String(describing: kind)
        if !stage.isEmpty {
            content.userInfo["stage"] = stage
        }
        if let requestMeta {
            content.userInfo["requestID"] = requestMeta.id
            content.userInfo["request"] = requestMeta.userInfoDictionary
        }
        guard let sessionID else { return }
        content.userInfo["pushSession"] = sessionID
        let style: DeliveryStyle
        if quiet {
            style = .passive
        } else if eventKind == .completion {
            style = .silentActive
        } else if requestMeta?.kind == "permission" {
            style = .timeSensitive
        } else {
            style = .timely
        }
        configure(content, thread: "cli:" + key, style: style)
        let category = MobileLocalNotificationPolicy.categoryIdentifier(
            stage: stage,
            request: requestMeta,
            isBot: false
        )
        let shown = styled(content, look: .green, category: category)
        #else
        if let subtitle, !subtitle.isEmpty {
            content.subtitle = subtitle
        }
        let shown = content
        #endif
        let request = UNNotificationRequest(identifier: "cli-agent-" + key, content: shown, trigger: nil)
        UNUserNotificationCenter.current().add(request, withCompletionHandler: Self.ignoreNotificationError)
    }

    func notify(title: String, body: String, key: CliSessionKey, kind: CliNotificationKind) {
        notify(title: title, subtitle: nil, body: body, key: key, kind: kind)
    }

    func notifyBot(
        title: String,
        body: String,
        botID: String,
        kind: BotNotificationKind,
        details: BotNotificationDetails = BotNotificationDetails()
    ) {
        #if os(iOS)
        if remoteRegistered { return }
        if Self.foreground && activeBotID?() == botID && kind != .approval { return }
        let pref = currentNotificationPreference?()
        if let pref, !pref.allowsBotNotification(botID: botID, kind: kind) { return }
        let rules = pref?.rules ?? MobileNotificationRules()
        let eventKind = MobileLocalNotificationPolicy.eventKind(for: kind)
        guard case .deliver(let quiet) = MobileLocalNotificationPolicy.evaluate(
            rules: rules,
            kind: eventKind,
            durationMs: details.durationMs
        ) else { return }
        #else
        if Self.foreground && activeBotID?() == botID && kind != .approval { return }
        #endif
        installDelegate()
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        content.sound = kind == .knowledgeReminder ? nil : .default
        content.userInfo = ["botID": botID, "kind": kind.rawValue]
        #if os(iOS)
        let stage = details.stage ?? Self.defaultBotStage(for: kind)
        let requestMeta = details.request
        if let formattedSubtitle = MobileLocalNotificationPolicy.formattedSubtitle(
            stage: stage,
            request: requestMeta,
            deviceSubtitle: nil
        ) {
            content.subtitle = formattedSubtitle
        }
        if let stage, !stage.isEmpty {
            content.userInfo["stage"] = stage
        }
        if let requestMeta {
            content.userInfo["requestID"] = requestMeta.id
            content.userInfo["request"] = requestMeta.userInfoDictionary
        }
        guard let sessionID else { return }
        content.userInfo["pushSession"] = sessionID
        let style: DeliveryStyle
        if quiet || kind.passive {
            style = .passive
        } else if kind.silentActive {
            style = .silentActive
        } else if kind == .approval {
            style = .timeSensitive
        } else {
            style = .timely
        }
        configure(content, thread: "bot:" + botID, style: style)
        let category = MobileLocalNotificationPolicy.categoryIdentifier(
            stage: stage,
            request: requestMeta,
            isBot: true
        )
        let shown = styled(content, look: look(botID: botID), category: category)
        #else
        let shown = content
        if kind == .knowledgeReminder {
            content.interruptionLevel = .passive
            content.threadIdentifier = "bot:" + botID
        }
        #endif
        let id: String
        switch kind {
        case .approval:
            id = "nexbot-approval-\(botID)-\(UUID().uuidString)"
        case .report, .urgentReply:
            id = "nexbot-report-\(botID)-\(UUID().uuidString)"
        case .reply:
            id = "nexbot-reply-\(botID)"
        case .knowledgeReminder:
            id = "nexbot-knowledge-reminder-\(botID)"
        }
        let request = UNNotificationRequest(identifier: id, content: shown, trigger: nil)
        UNUserNotificationCenter.current().add(request, withCompletionHandler: Self.ignoreNotificationError)
    }

    #if os(iOS)
    private static func defaultStage(for kind: CliNotificationKind) -> String {
        switch kind {
        case .request, .waiting: "needs_you"
        case .decide: "decide"
        case .question: "asked"
        case .error: "error"
        case .reply: "done"
        }
    }

    private static func defaultBotStage(for kind: BotNotificationKind) -> String? {
        switch kind {
        case .approval: "needs_you"
        case .report: "done"
        case .urgentReply: "decide"
        case .reply, .knowledgeReminder: nil
        }
    }
    #endif
}

/// Transfers an Objective-C notification completion handler across a main-queue hop.
private struct NotificationCallbackBox<Value>: @unchecked Sendable {
    let value: Value
}

extension AgentNotifier: UNUserNotificationCenterDelegate {
    // `UNUserNotificationCenterDelegate` is an Objective-C protocol whose Swift `async`
    // bridge returns on the cooperative pool when declared `nonisolated`, invoking UIKit's
    // completion handler off the main thread and crashing snapshot/state restoration.
    // Implement the completion-handler methods directly and finish on the main queue.
    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        let finish = NotificationCallbackBox(value: completionHandler)
        #if os(iOS)
        let content = notification.request.content
        let info = content.userInfo
        let session = info["pushSession"] as? String
        let cliKey = info["cliSessionKey"] as? String
        let botID = info["botID"] as? String
        let kind = info["kind"] as? String
        let hasSound = content.sound != nil
        let level: MobileNotificationInterruptionLevel
        switch content.interruptionLevel {
        case .passive: level = .passive
        case .active: level = .active
        case .timeSensitive: level = .timeSensitive
        case .critical: level = .critical
        @unknown default: level = .active
        }
        DispatchQueue.main.async {
            let options = MainActor.assumeIsolated {
                AgentNotifier.shared.foregroundPresentationOptions(
                    session: session,
                    cliKey: cliKey,
                    botID: botID,
                    kind: kind,
                    interruptionLevel: level,
                    hasSound: hasSound
                )
            }
            finish.value(options)
        }
        #else
        let suppress = notification.request.content.userInfo["kind"] as? String == BotNotificationKind.knowledgeReminder.rawValue
        DispatchQueue.main.async {
            finish.value(suppress ? [] : [.banner, .sound])
        }
        #endif
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let content = response.notification.request.content
        let info = content.userInfo
        let finish = NotificationCallbackBox(value: completionHandler)
        #if os(iOS)
        let actionID = response.actionIdentifier
        if actionID == NotificationActionID.allow
            || actionID == NotificationActionID.deny
            || actionID == NotificationActionID.reply {
            let replyText = (response as? UNTextInputNotificationResponse)?.userText
            let context = NotificationActionContext(
                userInfo: info,
                title: content.title,
                category: content.categoryIdentifier
            )
            let notificationID = response.notification.request.identifier
            Task { @MainActor in
                await AgentNotifier.shared.onActionResponse?(actionID, replyText, context, notificationID)
                finish.value()
            }
            return
        }
        #endif
        let cliKey = info["cliSessionKey"] as? String
        let botID = info["botID"] as? String
        let session = info["pushSession"] as? String
        let kind = info["kind"] as? String
        // Older remote CLI pushes carry only a session key. Match live requests,
        // never infer a decision from the human-readable notification body.
        let candidate = cliKey != nil ? kind == nil || kind == "request" || kind == "waiting" : kind == "approval"
        let waiting = candidate ? WaitingNotification(
            key: cliKey, botID: botID, requestID: NotificationWithdrawPayload.requestID(in: info),
            preview: kind == nil ? content.body : nil
        ) : nil
        DispatchQueue.main.async {
            MainActor.assumeIsolated {
                AgentNotifier.shared.open(session: session, cliKey: cliKey, botID: botID, waiting: waiting)
            }
            finish.value()
        }
    }
}

extension CliAgentsModel {
    /// Wires the model to the system: macOS suppresses notifications while active;
    /// iOS suppresses only the session currently visible on screen.
    func installNotifier() {
        AgentNotifier.shared.installDelegate()
        notifier = AgentNotifier.shared
        isForeground = { AgentNotifier.foreground }
        #if os(iOS)
        suppressesNotification = { key in AgentNotifier.shared.shouldSuppressCliNotification(for: key) }
        #endif
    }
}
