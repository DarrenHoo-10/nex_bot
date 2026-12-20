import SwiftUI
import UIKit
import UserNotifications
import NexClientKit

@MainActor
final class PushAppDelegate: NSObject, UIApplicationDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        AgentNotifier.shared.installDelegate()
        return true
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        RemoteNotifications.shared.received(deviceToken.map { String(format: "%02x", $0) }.joined())
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
        AgentNotifier.shared.remoteRegistered = false
    }
}

/// One signed-in workspace per iPhone. The token comes from iOS on every launch, never from disk.
@MainActor @Observable
final class RemoteNotifications {
    static let shared = RemoteNotifications()
    private(set) var replyBotIDs: Set<String> = []
    private(set) var enabled = false
    @ObservationIgnored private weak var workspace: WorkspaceStore?
    private var preferenceKey = ""
    private var cliEnabled = false
    private var liveActivityEnabled = true
    private var token: String?
    private var activityToken: String?
    private var upload: Task<Void, Never>?
    private var authorized = false

    func connect(_ store: WorkspaceStore, cliEnabled: Bool, liveActivityEnabled: Bool = true) {
        guard let state = store.state else { return }
        let supportsPush = state.apnsTopic != nil && state.apnsTopic == Bundle.main.bundleIdentifier
        if enabled && !supportsPush { stop() }
        workspace = store
        self.cliEnabled = cliEnabled
        self.liveActivityEnabled = liveActivityEnabled
        if !liveActivityEnabled { activityToken = nil }
        preferenceKey = "nexbot.apns.replies." + state.sync.coreId
        replyBotIDs = Set(UserDefaults.standard.stringArray(forKey: preferenceKey) ?? [])
        enabled = supportsPush
        if enabled { refreshAuthorization() }
    }

    func refreshAuthorization() {
        guard enabled, let workspace else { return }
        UNUserNotificationCenter.current().getNotificationSettings { settings in
            let status = settings.authorizationStatus
            Task { @MainActor in
                guard self.workspace === workspace else { return }
                self.authorized = [.authorized, .provisional, .ephemeral].contains(status)
                if self.authorized {
                    UIApplication.shared.registerForRemoteNotifications()
                } else if status == .denied {
                    AgentNotifier.shared.remoteRegistered = false
                    self.token = nil
                    self.activityToken = nil
                    await self.upload?.value
                    guard self.workspace === workspace, !self.authorized else { return }
                    try? await workspace.client.unregisterPush()
                }
            }
        }
    }

    func received(_ value: String) {
        guard authorized, enabled else { return }
        token = value
        sync()
    }

    func setActivityToken(_ data: Data?) {
        let value = data?.map { String(format: "%02x", $0) }.joined()
        guard value != activityToken else { return }
        activityToken = value
        sync()
    }

    func setCliEnabled(_ on: Bool) {
        cliEnabled = on
        if on && !authorized { refreshAuthorization() }
        sync()
    }

    func setLiveActivityEnabled(_ on: Bool) {
        guard liveActivityEnabled != on else { return }
        liveActivityEnabled = on
        if !on { activityToken = nil }
        if on && !authorized { refreshAuthorization() }
        sync()
    }

    func toggleReply(_ botID: String) {
        if !replyBotIDs.insert(botID).inserted { replyBotIDs.remove(botID) }
        UserDefaults.standard.set(replyBotIDs.sorted(), forKey: preferenceKey)
        sync()
    }

    private func sync() {
        guard enabled, authorized, let workspace, let token, let bundleID = Bundle.main.bundleIdentifier,
              let aps = Bundle.main.object(forInfoDictionaryKey: "NexBotAPNsEnvironment") as? String,
              aps == "development" || aps == "production" else { return }
        // Serialize changes so a slow registration cannot overwrite a newer token or switch.
        let prior = upload
        let liveToken = liveActivityEnabled ? activityToken : nil
        let botLive = liveActivityEnabled
        upload = Task {
            await prior?.value
            guard !Task.isCancelled, self.workspace === workspace, self.token == token, authorized else { return }
            let registered = try? await workspace.client.registerPush(
                token: token,
                environment: aps == "development" ? "sandbox" : "production",
                bundleID: bundleID,
                cliEnabled: cliEnabled,
                replyBotIDs: replyBotIDs.sorted(),
                activityToken: liveToken,
                activityBotEnabled: botLive
            )
            guard !Task.isCancelled, self.workspace === workspace, self.token == token, authorized else { return }
            if let registered { AgentNotifier.shared.remoteRegistered = registered }
        }
    }

    func stop() {
        upload?.cancel()
        upload = nil
        if enabled { UIApplication.shared.unregisterForRemoteNotifications() }
        workspace = nil
        enabled = false
        authorized = false
        token = nil
        activityToken = nil
        replyBotIDs = []
        AgentNotifier.shared.remoteRegistered = false
    }
}
