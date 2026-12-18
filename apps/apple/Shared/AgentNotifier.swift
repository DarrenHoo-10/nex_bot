import Foundation
import UserNotifications
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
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
    weak var connectedWorkspace: WorkspaceStore?
    var remoteRegistered = false
    private var sessionID: String?
    private var pending: (session: String, cliKey: String?, botID: String?)?

    // A cold-start tap can arrive before login resumes and the navigation handlers exist.
    func ready(session: String) {
        guard onOpenBot != nil, onOpenCliSession != nil else { return }
        sessionID = session
        guard let target = pending else { return }
        pending = nil
        open(session: target.session, cliKey: target.cliKey, botID: target.botID)
    }

    func disconnect() {
        connectedWorkspace = nil
        sessionID = nil
        pending = nil
        remoteRegistered = false
        onOpenBot = nil
        onOpenCliSession = nil
        activeBotID = nil
    }
    #endif

    private func open(session: String?, cliKey: String?, botID: String?) {
        #if os(iOS)
        if let session {
            guard let sessionID else { pending = (session, cliKey, botID); return }
            guard sessionID == session else { return }
        }
        #else
        NSApp.activate()
        #endif
        if let cliKey, !cliKey.isEmpty { onOpenCliSession?(cliKey) }
        else if let botID, !botID.isEmpty { onOpenBot?(botID) }
    }

    private var delegateInstalled = false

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

    func notify(title: String, body: String, key: CliSessionKey) {
        #if os(iOS)
        if remoteRegistered && !Self.foreground { return }
        #endif
        installDelegate()
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        content.sound = .default
        content.userInfo = ["cliSessionKey": key]
        #if os(iOS)
        if let sessionID { content.userInfo["pushSession"] = sessionID }
        #endif
        let request = UNNotificationRequest(identifier: "cli-agent-" + key, content: content, trigger: nil)
        UNUserNotificationCenter.current().add(request) { _ in }
    }

    func notifyBot(title: String, body: String, botID: String, kind: String) {
        #if os(iOS)
        if remoteRegistered && !Self.foreground { return }
        #endif
        if Self.foreground && activeBotID?() == botID && kind != "approval" { return }
        installDelegate()
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        content.sound = .default
        content.userInfo = ["botID": botID, "kind": kind]
        #if os(iOS)
        if let sessionID { content.userInfo["pushSession"] = sessionID }
        #endif
        let id = kind == "approval" ? "nexbot-approval-\(botID)-\(Int(Date().timeIntervalSince1970))" : "nexbot-reply-\(botID)"
        let request = UNNotificationRequest(identifier: id, content: content, trigger: nil)
        UNUserNotificationCenter.current().add(request) { _ in }
    }
}

extension AgentNotifier: UNUserNotificationCenterDelegate {
    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        #if os(iOS)
        if notification.request.trigger is UNPushNotificationTrigger { return [] }
        #endif
        return [.banner, .sound]
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse
    ) async {
        let info = response.notification.request.content.userInfo
        let cliKey = info["cliSessionKey"] as? String
        let botID = info["botID"] as? String
        let session = info["pushSession"] as? String
        await MainActor.run {
            AgentNotifier.shared.open(session: session, cliKey: cliKey, botID: botID)
        }
    }
}

extension CliAgentsModel {
    /// Wires the model to the system: notifications go out only when the app is in the background.
    func installNotifier() {
        AgentNotifier.shared.installDelegate()
        notifier = AgentNotifier.shared
        isForeground = { AgentNotifier.foreground }
    }
}
