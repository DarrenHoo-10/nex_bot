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

    private struct UploadTarget: Equatable, Sendable {
        let environment: String
        let bundleID: String
        let token: String
        let liveToken: String?
        let payload: MobileNotificationPreference.RegistrationPayload
    }

    private(set) var preference = MobileNotificationPreference(
        enabled: false,
        cliEnabled: false,
        replyScope: .selected,
        replyBotIDs: [],
        mutedBotIDs: [],
        legacyCustomScope: false
    )
    private(set) var enabled = false
    private(set) var authorizationStatus: UNAuthorizationStatus = .notDetermined
    @ObservationIgnored private weak var workspace: WorkspaceStore?
    private var coreID = ""
    private var bootID = ""
    private var currentBotIDs: [String] = []
    private var liveActivityEnabled = true
    private var token: String?
    private var activityToken: String?
    private var upload: Task<Void, Never>?
    private var syncState = MobilePushSyncState<UploadTarget>()
    private var authGuard = MobilePreferenceAuthGuard()
    private var authorized = false

    var masterEnabled: Bool { preference.enabled }
    var isPermissionDenied: Bool { authorizationStatus == .denied }
    var showsPermissionDenied: Bool { preference.enabled && isPermissionDenied }
    var isEffectivelyEnabled: Bool { preference.enabled && !isPermissionDenied }
    var effectiveCliEnabled: Bool { !isPermissionDenied && preference.effectiveCliEnabled }
    var allowsActivityCli: Bool { preference.allowsActivityCli }
    var isLegacyCustomScope: Bool { preference.enabled && preference.legacyCustomScope }
    var mutedBotCount: Int { preference.mutedBotCount }
    var customScopeSummary: String { preference.customScopeSummary }

    func isBotReplyEnabled(_ botID: String) -> Bool {
        preference.isBotReplyEnabled(botID)
    }

    func allowsLocalBotNotification(botID: String, kind: BotNotificationKind) -> Bool {
        guard !isPermissionDenied else { return false }
        return preference.allowsBotNotification(botID: botID, kind: kind)
    }

    private func workspaceScopeID(for store: WorkspaceStore, coreID: String) -> String {
        "\(ObjectIdentifier(store).hashValue):\(coreID)"
    }

    private func cancelUploadAndResetSync() {
        upload?.cancel()
        upload = nil
        syncState.reset()
    }

    func connect(_ store: WorkspaceStore, liveActivityEnabled: Bool = true) {
        guard let state = store.state else { return }
        let supportsPush = state.apnsTopic != nil && state.apnsTopic == Bundle.main.bundleIdentifier
        let switchedWorkspace = workspace !== store || coreID != state.sync.coreId
        let bootChanged = bootID != state.sync.bootId
        if enabled && !supportsPush {
            cancelUploadAndResetSync()
            UIApplication.shared.unregisterForRemoteNotifications()
            token = nil
            AgentNotifier.shared.remoteRegistered = false
        }
        workspace = store
        if switchedWorkspace {
            cancelUploadAndResetSync()
            coreID = state.sync.coreId
            authGuard.switchScope(workspaceScopeID(for: store, coreID: coreID))
            preference = MobileNotificationPreference.loadOrMigrate(coreID: coreID)
        }
        if bootChanged {
            bootID = state.sync.bootId
            upload?.cancel()
            upload = nil
            syncState.invalidate()
        }
        let nextBotIDs = state.bots.map(\.id).sorted()
        currentBotIDs = nextBotIDs
        self.liveActivityEnabled = liveActivityEnabled
        if !liveActivityEnabled { activityToken = nil }
        enabled = supportsPush
        refreshAuthorization()
        if enabled && authorized && token != nil {
            sync()
        }
    }

    func refreshAuthorization() {
        guard let workspace else { return }
        let expectedScope = authGuard.scopeID
        UNUserNotificationCenter.current().getNotificationSettings { settings in
            let status = settings.authorizationStatus
            Task { @MainActor in
                guard self.workspace === workspace, self.authGuard.scopeID == expectedScope else { return }
                self.authorizationStatus = status
                self.authorized = [.authorized, .provisional, .ephemeral].contains(status)
                guard self.enabled else { return }
                if self.authorized {
                    UIApplication.shared.registerForRemoteNotifications()
                    if self.token != nil { self.sync() }
                } else {
                    AgentNotifier.shared.remoteRegistered = false
                    let prior = self.upload
                    self.cancelUploadAndResetSync()
                    if status == .denied {
                        self.token = nil
                        self.activityToken = nil
                        await prior?.value
                        guard self.workspace === workspace, self.authGuard.scopeID == expectedScope, !self.authorized else { return }
                        try? await workspace.client.unregisterPush()
                    }
                }
            }
        }
    }

    func received(_ value: String) {
        guard authorized, enabled else { return }
        if token != value {
            token = value
            upload?.cancel()
            upload = nil
            syncState.invalidate()
        }
        sync()
    }

    func setActivityToken(_ data: Data?) {
        let value = data?.map { String(format: "%02x", $0) }.joined()
        guard value != activityToken else { return }
        activityToken = value
        sync()
    }

    func setMasterEnabled(_ on: Bool) async {
        guard let expectedWorkspace = workspace, !coreID.isEmpty else { return }
        let expectedCoreID = coreID
        let ticket = authGuard.recordMutation()
        if !on {
            preference.setEnabled(false)
            preference.save(coreID: expectedCoreID)
            sync()
            return
        }
        let granted = await AgentNotifier.requestAuthorization()
        guard workspace === expectedWorkspace, coreID == expectedCoreID, authGuard.isSameScope(ticket) else { return }
        refreshAuthorization()
        if granted {
            authorizationStatus = .authorized
            authorized = true
        } else {
            authorizationStatus = .denied
            authorized = false
            AgentNotifier.shared.remoteRegistered = false
            cancelUploadAndResetSync()
        }
        guard authGuard.isCurrent(ticket) else { return }
        preference.setEnabled(true)
        preference.save(coreID: expectedCoreID)
        if granted {
            if enabled { UIApplication.shared.registerForRemoteNotifications() }
            sync()
        }
    }

    func switchToAllNotifications() async {
        guard let expectedWorkspace = workspace, !coreID.isEmpty else { return }
        let expectedCoreID = coreID
        let ticket = authGuard.recordMutation()
        let granted: Bool
        if authorized {
            granted = true
        } else {
            granted = await AgentNotifier.requestAuthorization()
            guard workspace === expectedWorkspace, coreID == expectedCoreID, authGuard.isSameScope(ticket) else { return }
            refreshAuthorization()
            if granted {
                authorizationStatus = .authorized
                authorized = true
            } else {
                authorizationStatus = .denied
                authorized = false
                AgentNotifier.shared.remoteRegistered = false
                cancelUploadAndResetSync()
            }
            guard authGuard.isCurrent(ticket) else { return }
        }
        preference.switchToAll()
        preference.save(coreID: expectedCoreID)
        if granted {
            if enabled { UIApplication.shared.registerForRemoteNotifications() }
            sync()
        }
    }

    func setLiveActivityEnabled(_ on: Bool) {
        guard liveActivityEnabled != on else { return }
        liveActivityEnabled = on
        if !on { activityToken = nil }
        if on && !authorized { refreshAuthorization() }
        sync()
    }

    func toggleBotReply(_ botID: String) {
        guard !coreID.isEmpty else { return }
        authGuard.recordMutation()
        preference.toggleBotReply(botID)
        preference.save(coreID: coreID)
        sync()
    }

    private func sync() {
        guard enabled, authorized, let workspace, let token, let bundleID = Bundle.main.bundleIdentifier,
              let aps = Bundle.main.object(forInfoDictionaryKey: "NexBotAPNsEnvironment") as? String,
              aps == "development" || aps == "production" else { return }
        let liveToken = liveActivityEnabled ? activityToken : nil
        let payload = preference.registrationPayload(currentBotIDs: currentBotIDs, liveActivityEnabled: liveActivityEnabled)
        let target = UploadTarget(
            environment: aps == "development" ? "sandbox" : "production",
            bundleID: bundleID,
            token: token,
            liveToken: liveToken,
            payload: payload
        )
        guard let job = syncState.enqueue(target) else { return }
        upload = Task {
            var current: MobilePushSyncState<UploadTarget>.Job? = job
            while let active = current, !Task.isCancelled {
                guard self.workspace === workspace, self.enabled, self.authorized,
                      self.syncState.generation == active.generation else { return }
                let t = active.target
                let registered = try? await workspace.client.registerPush(
                    token: t.token,
                    environment: t.environment,
                    bundleID: t.bundleID,
                    cliEnabled: t.payload.cliEnabled,
                    replyBotIDs: t.payload.replyBotIDs,
                    activityToken: t.liveToken,
                    activityBotEnabled: t.payload.activityBotEnabled,
                    activityCliEnabled: t.payload.activityCliEnabled,
                    notificationsEnabled: t.payload.notificationsEnabled,
                    replyMode: t.payload.replyMode,
                    mutedBotIDs: t.payload.mutedBotIDs
                )
                guard !Task.isCancelled, self.workspace === workspace, self.enabled, self.authorized else { return }
                let outcome = self.syncState.complete(active, registered: registered)
                guard outcome.accepted else { return }
                if let registered {
                    AgentNotifier.shared.remoteRegistered = registered
                }
                current = outcome.next
            }
            if self.syncState.generation == job.generation, self.syncState.inFlight == nil {
                self.upload = nil
            }
        }
    }

    func stop() {
        cancelUploadAndResetSync()
        authGuard.reset()
        if enabled { UIApplication.shared.unregisterForRemoteNotifications() }
        workspace = nil
        coreID = ""
        bootID = ""
        currentBotIDs = []
        enabled = false
        authorized = false
        authorizationStatus = .notDetermined
        token = nil
        activityToken = nil
        preference = MobileNotificationPreference(
            enabled: false,
            cliEnabled: false,
            replyScope: .selected,
            replyBotIDs: [],
            mutedBotIDs: [],
            legacyCustomScope: false
        )
        AgentNotifier.shared.remoteRegistered = false
    }
}
