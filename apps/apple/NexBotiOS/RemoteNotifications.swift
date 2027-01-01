import SwiftUI
import UIKit
import UserNotifications
import NexClientKit

@MainActor
final class PushAppDelegate: NSObject, UIApplicationDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        AgentNotifier.shared.installDelegate()
        NotificationActionRunner.shared.install()
        let allow = UNNotificationAction(
            identifier: NotificationActionID.allow,
            title: "批准",
            options: [.authenticationRequired]
        )
        let deny = UNNotificationAction(
            identifier: NotificationActionID.deny,
            title: "拒绝",
            options: []
        )
        let reply = UNTextInputNotificationAction(
            identifier: NotificationActionID.reply,
            title: "回复",
            options: [.authenticationRequired],
            textInputButtonTitle: "发送",
            textInputPlaceholder: "回复…"
        )
        let approval = UNNotificationCategory(
            identifier: NotificationCategoryID.approval,
            actions: [allow, deny],
            intentIdentifiers: [],
            options: []
        )
        let replyCategory = UNNotificationCategory(
            identifier: NotificationCategoryID.reply,
            actions: [reply],
            intentIdentifiers: [],
            options: []
        )
        let message = UNNotificationCategory(
            identifier: NotificationCategoryID.message,
            actions: [],
            intentIdentifiers: [],
            options: []
        )
        UNUserNotificationCenter.current().setNotificationCategories([approval, replyCategory, message])
        return true
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        RemoteNotifications.shared.received(deviceToken.map { String(format: "%02x", $0) }.joined())
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
        RemoteNotifications.shared.didFailToRegisterForRemoteNotifications()
    }

    func application(
        _ application: UIApplication,
        didReceiveRemoteNotification userInfo: [AnyHashable: Any],
        fetchCompletionHandler completionHandler: @escaping (UIBackgroundFetchResult) -> Void
    ) {
        guard let payload = NotificationWithdrawPayload(userInfo: userInfo) else {
            completionHandler(.noData)
            return
        }
        Task { @MainActor in
            await AgentNotifier.shared.withdrawDeliveredNow(payload)
            completionHandler(.newData)
        }
    }
}

/// One signed-in workspace per iPhone. The token comes from iOS on every launch, never from disk.
@MainActor @Observable
final class RemoteNotifications {
    static let shared = RemoteNotifications()

    private struct UploadTarget: Equatable, Sendable {
        let sessionID: String
        let environment: String
        let bundleID: String
        let token: String
        let liveToken: String?
        let startToken: String?
        let appearance: String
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
    private(set) var systemSettings = MobileNotificationSystemSettings()
    private(set) var hasWorkspaceState = false
    private(set) var isConnected = false
    private(set) var serverApnsTopic: String?
    private(set) var serverRegistered: Bool?
    private(set) var serverDeliveryIssue = false
    private(set) var serverRejectedDisabled = false
    private(set) var deviceTokenFailed = false
    private(set) var uploadFailed = false
    private(set) var isSyncing = false
    private(set) var registrationConfirmed = false
    private(set) var hasDeviceToken = false

    @ObservationIgnored private weak var workspace: WorkspaceStore?
    private var coreID = ""
    private var bootID = ""
    private var sessionID = ""
    private var currentBotIDs: [String] = []
    private var liveActivityEnabled = true
    private var token: String?
    private var activityToken: String?
    private var activityStartToken: String?
    private var upload: Task<Void, Never>?
    private var settingsTask: Task<Void, Never>?
    private var syncState = MobilePushSyncState<UploadTarget>()
    private var lastConfirmedTarget: UploadTarget?
    private var authGuard = MobilePreferenceAuthGuard()
    private var lastManualRetryAt: Date?

    var hasLoadedPreference: Bool { !coreID.isEmpty }
    var masterEnabled: Bool { preference.enabled }
    var rules: MobileNotificationRules { preference.rules }
    var mutedBotIDs: [String] { preference.replyScope == .all ? preference.mutedBotIDs : [] }
    var isPermissionDenied: Bool { systemSettings.authorization == .denied }
    var showsPermissionDenied: Bool { preference.enabled && isPermissionDenied }
    var isEffectivelyEnabled: Bool { preference.enabled && !isPermissionDenied }
    var effectiveCliEnabled: Bool { !isPermissionDenied && preference.effectiveCliEnabled }
    var allowsActivityCli: Bool { preference.allowsActivityCli }
    var isLegacyCustomScope: Bool { preference.enabled && preference.legacyCustomScope }
    var mutedBotCount: Int { preference.mutedBotCount }
    var customScopeSummary: String { preference.customScopeSummary }

    private var authorized: Bool { systemSettings.authorization.isAllowed }

    var readiness: MobilePushReadiness {
        let aps = Bundle.main.object(forInfoDictionaryKey: "NexBotAPNsEnvironment") as? String
        let hasValidEnv = aps == "development" || aps == "production"
        return MobilePushReadiness.resolve(.init(
            masterEnabled: preference.enabled,
            system: systemSettings,
            hasWorkspaceState: hasWorkspaceState,
            isConnected: isConnected,
            serverApnsTopic: serverApnsTopic,
            appBundleID: Bundle.main.bundleIdentifier,
            hasValidApnsEnvironment: hasValidEnv,
            serverRejectedDisabled: serverRejectedDisabled,
            deviceTokenFailed: deviceTokenFailed,
            uploadFailed: uploadFailed,
            hasDeviceToken: hasDeviceToken,
            isSyncing: isSyncing,
            registrationConfirmed: registrationConfirmed,
            serverRegistered: serverRegistered,
            serverDeliveryIssue: serverDeliveryIssue
        ))
    }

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
        isSyncing = false
        registrationConfirmed = false
        syncState.reset()
    }

    private func invalidateUpload() {
        upload?.cancel()
        upload = nil
        isSyncing = false
        registrationConfirmed = false
        syncState.invalidate()
    }

    private func updateRemoteRegistered() {
        AgentNotifier.shared.remoteRegistered = MobilePushReadiness.hasActiveServerRegistration(
            enabled: enabled,
            authorized: authorized,
            serverRejectedDisabled: serverRejectedDisabled,
            deviceTokenFailed: deviceTokenFailed,
            registrationConfirmed: registrationConfirmed,
            serverRegistered: serverRegistered,
            lastConfirmedAlertsEnabled: lastConfirmedTarget?.payload.notificationsEnabled
        )
    }

    private nonisolated static func readSystemSettings() async -> MobileNotificationSystemSettings {
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        let auth: MobileNotificationSystemSettings.Authorization
        switch settings.authorizationStatus {
        case .notDetermined: auth = .notDetermined
        case .denied: auth = .denied
        case .authorized: auth = .authorized
        case .provisional: auth = .provisional
        case .ephemeral: auth = .ephemeral
        @unknown default: auth = .notDetermined
        }
        func mapDisplay(_ value: UNNotificationSetting) -> MobileNotificationSystemSettings.DisplaySetting {
            switch value {
            case .notSupported: .notSupported
            case .disabled: .disabled
            case .enabled: .enabled
            @unknown default: .notSupported
            }
        }
        return MobileNotificationSystemSettings(
            authorization: auth,
            lockScreen: mapDisplay(settings.lockScreenSetting),
            alert: mapDisplay(settings.alertSetting),
            notificationCenter: mapDisplay(settings.notificationCenterSetting)
        )
    }

    func connect(
        _ store: WorkspaceStore,
        sessionID: String? = nil,
        liveActivityEnabled: Bool = true,
        reconnected: Bool = false
    ) {
        isConnected = (store.connection == .connected)
        guard let state = store.state else {
            hasWorkspaceState = false
            return
        }
        hasWorkspaceState = true
        serverApnsTopic = state.apnsTopic
        let supportsPush = state.apnsTopic != nil && state.apnsTopic == Bundle.main.bundleIdentifier
        let switchedWorkspace = workspace !== store || coreID != state.sync.coreId
        let bootChanged = bootID != state.sync.bootId
        let nextSessionID = sessionID ?? self.sessionID
        let sessionChanged = !nextSessionID.isEmpty && nextSessionID != self.sessionID
        let recentlyConfirmed = !switchedWorkspace && !sessionChanged && !bootChanged && !reconnected
            && (syncState.lastAcknowledgedAt.map { Date().timeIntervalSince($0) < 5 } ?? false)
        if !(state.apnsRegistered == false && recentlyConfirmed) {
            serverRegistered = state.apnsRegistered
        }
        serverDeliveryIssue = state.apnsDeliveryIssue == true

        if enabled && !supportsPush {
            cancelUploadAndResetSync()
            UIApplication.shared.unregisterForRemoteNotifications()
            token = nil
            hasDeviceToken = false
            lastConfirmedTarget = nil
            deviceTokenFailed = false
            uploadFailed = false
        }
        workspace = store
        if switchedWorkspace {
            settingsTask?.cancel()
            settingsTask = nil
            cancelUploadAndResetSync()
            coreID = state.sync.coreId
            bootID = state.sync.bootId
            self.sessionID = nextSessionID
            token = nil
            hasDeviceToken = false
            activityToken = nil
            lastConfirmedTarget = nil
            deviceTokenFailed = false
            uploadFailed = false
            serverRejectedDisabled = false
            authGuard.switchScope(workspaceScopeID(for: store, coreID: coreID))
            preference = MobileNotificationPreference.loadOrMigrate(coreID: coreID)
        } else {
            if sessionChanged {
                self.sessionID = nextSessionID
                invalidateUpload()
                lastConfirmedTarget = nil
                uploadFailed = false
            }
            if bootChanged {
                bootID = state.sync.bootId
                invalidateUpload()
                uploadFailed = false
                serverRejectedDisabled = false
            }
        }
        if supportsPush {
            serverRejectedDisabled = false
        }
        if state.apnsRegistered == false, !recentlyConfirmed {
            lastConfirmedTarget = nil
            if syncState.acknowledged != nil, syncState.invalidateAcknowledgedForServerMismatch() {
                registrationConfirmed = false
            }
        } else if reconnected, state.apnsRegistered == nil,
                  syncState.invalidateAcknowledgedIfStale() {
            registrationConfirmed = false
        }

        currentBotIDs = state.bots.map(\.id).sorted()
        self.liveActivityEnabled = liveActivityEnabled
        if !liveActivityEnabled { activityToken = nil }
        enabled = supportsPush
        updateRemoteRegistered()
        refreshAuthorization()
        if enabled && authorized && isConnected && token != nil {
            sync(automatic: true)
        }
    }

    func handleForegroundResume(fromBackground: Bool) {
        if fromBackground, enabled, authorized, serverRegistered == nil,
           syncState.invalidateAcknowledgedIfStale() {
            registrationConfirmed = false
        }
        refreshAuthorization(automaticSync: true)
    }

    func retryRegistration() {
        let now = Date()
        if let last = lastManualRetryAt, now.timeIntervalSince(last) < 1.0 { return }
        lastManualRetryAt = now
        deviceTokenFailed = false
        uploadFailed = false
        if enabled { serverRejectedDisabled = false }
        // Do not clear `serverDeliveryIssue` locally: Core retains `last_error` for the same token/session
        // until an actual APNs delivery succeeds or the token/session/environment changes.
        invalidateUpload()
        updateRemoteRegistered()
        refreshAuthorization(automaticSync: false)
        if let workspace {
            Task { [weak workspace] in
                await workspace?.refresh()
            }
        }
    }

    func refreshAuthorization(automaticSync: Bool = true) {
        guard let workspace else { return }
        let expectedScope = authGuard.scopeID
        settingsTask?.cancel()
        settingsTask = Task {
            let nextSettings = await Self.readSystemSettings()
            guard !Task.isCancelled, self.workspace === workspace, self.authGuard.scopeID == expectedScope else { return }
            self.systemSettings = nextSettings
            guard self.enabled else {
                self.updateRemoteRegistered()
                return
            }
            if self.authorized {
                self.updateRemoteRegistered()
                UIApplication.shared.registerForRemoteNotifications()
                if self.token != nil && self.isConnected { self.sync(automatic: automaticSync) }
            } else {
                let prior = self.upload
                self.cancelUploadAndResetSync()
                self.lastConfirmedTarget = nil
                self.deviceTokenFailed = false
                self.uploadFailed = false
                self.updateRemoteRegistered()
                if nextSettings.authorization == .denied {
                    self.token = nil
                    self.hasDeviceToken = false
                    self.activityToken = nil
                    await prior?.value
                    guard !Task.isCancelled, self.workspace === workspace,
                          self.authGuard.scopeID == expectedScope, !self.authorized else { return }
                    try? await workspace.client.unregisterPush()
                    self.serverRegistered = false
                    self.updateRemoteRegistered()
                }
            }
        }
    }

    func received(_ value: String) {
        guard authorized, enabled else { return }
        deviceTokenFailed = false
        if token != value {
            token = value
            hasDeviceToken = true
            invalidateUpload()
        } else {
            hasDeviceToken = true
        }
        updateRemoteRegistered()
        sync(automatic: true)
    }

    func didFailToRegisterForRemoteNotifications() {
        guard workspace != nil else { return }
        deviceTokenFailed = true
        token = nil
        hasDeviceToken = false
        lastConfirmedTarget = nil
        cancelUploadAndResetSync()
        updateRemoteRegistered()
    }

    func setActivityToken(_ data: Data?) {
        let value = data?.map { String(format: "%02x", $0) }.joined()
        guard value != activityToken else { return }
        activityToken = value
        sync(automatic: false)
    }

    func setActivityStartToken(_ data: Data?) {
        let value = data?.map { String(format: "%02x", $0) }.joined()
        guard value != activityStartToken else { return }
        activityStartToken = value
        sync(automatic: false)
    }

    func setRules(_ next: MobileNotificationRules) async {
        guard let expectedWorkspace = workspace, !coreID.isEmpty else { return }
        let expectedCoreID = coreID
        let clamped = next.clamped
        let needsPermission = clamped.anyEnabled && systemSettings.authorization == .notDetermined
        let ticket = authGuard.recordMutation()
        if needsPermission {
            let granted = await AgentNotifier.requestAuthorization()
            guard workspace === expectedWorkspace, coreID == expectedCoreID, authGuard.isSameScope(ticket) else { return }
            if granted {
                systemSettings.authorization = .authorized
                uploadFailed = false
                deviceTokenFailed = false
            } else {
                systemSettings.authorization = .denied
                lastConfirmedTarget = nil
                cancelUploadAndResetSync()
            }
            updateRemoteRegistered()
            refreshAuthorization(automaticSync: false)
            guard authGuard.isCurrent(ticket) else { return }
        }
        preference.setRules(clamped)
        preference.save(coreID: expectedCoreID)
        if clamped.anyEnabled && authorized {
            if enabled { UIApplication.shared.registerForRemoteNotifications() }
        }
        sync(automatic: false)
    }

    func setMasterEnabled(_ on: Bool) async {
        guard let expectedWorkspace = workspace, !coreID.isEmpty else { return }
        let expectedCoreID = coreID
        let ticket = authGuard.recordMutation()
        if !on {
            preference.setEnabled(false)
            preference.save(coreID: expectedCoreID)
            sync(automatic: false)
            return
        }
        let granted = await AgentNotifier.requestAuthorization()
        guard workspace === expectedWorkspace, coreID == expectedCoreID, authGuard.isSameScope(ticket) else { return }
        if granted {
            systemSettings.authorization = .authorized
            uploadFailed = false
            deviceTokenFailed = false
        } else {
            systemSettings.authorization = .denied
            lastConfirmedTarget = nil
            cancelUploadAndResetSync()
        }
        updateRemoteRegistered()
        refreshAuthorization(automaticSync: false)
        guard authGuard.isCurrent(ticket) else { return }
        preference.setEnabled(true)
        preference.save(coreID: expectedCoreID)
        if granted {
            if enabled { UIApplication.shared.registerForRemoteNotifications() }
            sync(automatic: false)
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
            if granted {
                systemSettings.authorization = .authorized
                uploadFailed = false
                deviceTokenFailed = false
            } else {
                systemSettings.authorization = .denied
                lastConfirmedTarget = nil
                cancelUploadAndResetSync()
            }
            updateRemoteRegistered()
            refreshAuthorization(automaticSync: false)
            guard authGuard.isCurrent(ticket) else { return }
        }
        preference.switchToAll()
        preference.save(coreID: expectedCoreID)
        if granted {
            if enabled { UIApplication.shared.registerForRemoteNotifications() }
            sync(automatic: false)
        }
    }

    func setLiveActivityEnabled(_ on: Bool) {
        guard liveActivityEnabled != on else { return }
        liveActivityEnabled = on
        if !on { activityToken = nil }
        if on && !authorized { refreshAuthorization(automaticSync: false) }
        sync(automatic: false)
    }

    /// Pushed Live Activity updates carry the app's appearance, so Core has to know about a change.
    func appearanceChanged() { sync(automatic: false) }

    func toggleBotReply(_ botID: String) {
        guard !coreID.isEmpty else { return }
        authGuard.recordMutation()
        preference.toggleBotReply(botID)
        preference.save(coreID: coreID)
        sync(automatic: false)
    }

    private func sync(automatic: Bool) {
        guard enabled, authorized, isConnected, let workspace, let token, !sessionID.isEmpty,
              let bundleID = Bundle.main.bundleIdentifier,
              let aps = Bundle.main.object(forInfoDictionaryKey: "NexBotAPNsEnvironment") as? String,
              aps == "development" || aps == "production" else { return }
        let liveToken = liveActivityEnabled ? activityToken : nil
        let startToken = liveActivityEnabled ? activityStartToken : nil
        let payload = preference.registrationPayload(currentBotIDs: currentBotIDs, liveActivityEnabled: liveActivityEnabled)
        let target = UploadTarget(
            sessionID: sessionID,
            environment: aps == "development" ? "sandbox" : "production",
            bundleID: bundleID,
            token: token,
            liveToken: liveToken,
            startToken: startToken,
            appearance: AppAppearance.current.rawValue,
            payload: payload
        )
        let job: MobilePushSyncState<UploadTarget>.Job
        switch syncState.planSync(target, automatic: automatic) {
        case .alreadyAcknowledged:
            registrationConfirmed = true
            isSyncing = false
            updateRemoteRegistered()
            return
        case .deferredByCooldown:
            return
        case .coalescedInFlight:
            isSyncing = true
            registrationConfirmed = false
            updateRemoteRegistered()
            return
        case .start(let started):
            job = started
        }
        isSyncing = true
        registrationConfirmed = false
        updateRemoteRegistered()
        upload = Task {
            var current: MobilePushSyncState<UploadTarget>.Job? = job
            while let active = current, !Task.isCancelled {
                guard self.workspace === workspace, self.enabled, self.authorized,
                      self.syncState.generation == active.generation else { return }
                let t = active.target
                let registered: Bool?
                do {
                    registered = try await workspace.client.registerPush(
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
                        mutedBotIDs: t.payload.mutedBotIDs,
                        appearance: t.appearance,
                        rules: t.payload.rules,
                        startToken: t.startToken,
                        features: t.payload.features
                    )
                } catch {
                    registered = nil
                }
                guard !Task.isCancelled, self.workspace === workspace, self.enabled, self.authorized else { return }
                let outcome = self.syncState.complete(active, registered: registered)
                guard outcome.accepted else { return }
                if registered == true {
                    self.lastConfirmedTarget = active.target
                    self.uploadFailed = false
                    self.serverRejectedDisabled = false
                    self.serverRegistered = true
                    self.registrationConfirmed = (self.syncState.acknowledged == active.target && outcome.next == nil)
                    self.updateRemoteRegistered()
                    if self.serverDeliveryIssue && outcome.next == nil {
                        Task { [weak target = workspace] in await target?.refresh() }
                    }
                } else if registered == false {
                    self.lastConfirmedTarget = nil
                    self.serverRejectedDisabled = true
                    self.uploadFailed = false
                    self.serverRegistered = false
                    self.registrationConfirmed = false
                    self.updateRemoteRegistered()
                } else {
                    self.uploadFailed = true
                    self.registrationConfirmed = false
                    self.updateRemoteRegistered()
                }
                current = outcome.next
            }
            if self.syncState.generation == job.generation, self.syncState.inFlight == nil {
                self.isSyncing = false
                self.upload = nil
            }
        }
    }

    func stop() {
        settingsTask?.cancel()
        settingsTask = nil
        cancelUploadAndResetSync()
        lastConfirmedTarget = nil
        authGuard.reset()
        if enabled { UIApplication.shared.unregisterForRemoteNotifications() }
        workspace = nil
        coreID = ""
        bootID = ""
        sessionID = ""
        currentBotIDs = []
        enabled = false
        systemSettings = MobileNotificationSystemSettings()
        hasWorkspaceState = false
        isConnected = false
        serverApnsTopic = nil
        serverRegistered = nil
        serverDeliveryIssue = false
        serverRejectedDisabled = false
        deviceTokenFailed = false
        uploadFailed = false
        token = nil
        hasDeviceToken = false
        activityToken = nil
        activityStartToken = nil
        lastManualRetryAt = nil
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
