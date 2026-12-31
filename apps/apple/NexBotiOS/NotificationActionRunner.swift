import ActivityKit
import Foundation
import NexClientKit
import UIKit
import UserNotifications

/// Executes interactive Approve / Deny / Reply actions from both iOS push notifications and Live Activities
/// directly against Core using Keychain credentials, without waiting for `WorkspaceStore` to finish loading.
@MainActor
final class NotificationActionRunner {
    static let shared = NotificationActionRunner()

    private struct StoredDrafts: Codable {
        var cli: [String: String] = [:]
        var bot: [String: String] = [:]
    }

    private static let draftStoragePrefix = "nexbot.notificationReplyDrafts.v1."
    private var installed = false

    func install() {
        guard !installed else { return }
        installed = true
        ActivityDecisions.shared.handler = { key, requestID, allow in
            await NotificationActionRunner.shared.handleLiveActivityDecision(
                key: key,
                requestID: requestID,
                allow: allow
            )
        }
        AgentNotifier.shared.onActionResponse = { actionID, replyText, context, notificationID in
            await NotificationActionRunner.shared.handleNotificationAction(
                actionIdentifier: actionID,
                replyText: replyText,
                context: context,
                notificationIdentifier: notificationID
            )
        }
    }

    func handleNotificationAction(
        actionIdentifier: String,
        replyText: String?,
        context: NotificationActionContext,
        notificationIdentifier: String
    ) async {
        let input: NotificationActionPolicy.ActionInput
        switch actionIdentifier {
        case NotificationActionID.allow:
            input = .allow
        case NotificationActionID.deny:
            input = .deny
        case NotificationActionID.reply:
            input = .reply(replyText ?? "")
        default:
            return
        }
        await execute(action: input, context: context, notificationIdentifier: notificationIdentifier)
    }

    private struct LiveActivityTarget {
        let activity: Activity<NexActivityAttributes>
        let key: String
        let requestID: String
    }

    func handleLiveActivityDecision(key: String, requestID: String, allow: Bool) async {
        guard !key.isEmpty, !requestID.isEmpty else { return }
        guard let matched = findLiveActivityItem(key: key, requestID: requestID) else {
            return
        }
        let item = matched.item
        guard let req = item.request else { return }
        let meta = NotificationRequestMetadata(
            id: req.id,
            kind: req.kind,
            quick: req.quick,
            command: req.command,
            hash: req.hash
        )
        let isBot = (item.source ?? matched.activity.content.state.source) == "bot"
        let botID = isBot ? (item.botId ?? matched.activity.content.state.botId) : nil
        let cliKey = isBot ? nil : item.key
        let context = NotificationActionContext(
            pushSession: nil,
            activityScope: matched.activity.attributes.scope,
            cliSessionKey: cliKey,
            botID: botID,
            stage: item.phase,
            request: meta,
            title: item.title,
            category: NotificationCategoryID.approval
        )
        let target = LiveActivityTarget(activity: matched.activity, key: key, requestID: requestID)
        await execute(
            action: allow ? .allow : .deny,
            context: context,
            notificationIdentifier: nil,
            liveActivityTarget: target
        )
    }

    private func findLiveActivityItem(
        key: String,
        requestID: String
    ) -> (activity: Activity<NexActivityAttributes>, item: NexActivityAttributes.Item)? {
        for activity in Activity<NexActivityAttributes>.activities {
            guard activity.activityState == .active || activity.activityState == .stale else { continue }
            if let item = activity.content.state.items?.first(where: { $0.key == key && $0.request?.id == requestID }) {
                return (activity, item)
            }
        }
        return nil
    }

    private func activeCredential() -> StoredCredential? {
        let profile = LaunchOptions.parse(
            arguments: ProcessInfo.processInfo.arguments,
            environment: ProcessInfo.processInfo.environment
        ).effectiveProfile
        guard case .found(let credential) = KeychainCredentialStore(profile: profile).loadSilent(),
              !credential.token.isEmpty,
              !credential.sessionId.isEmpty else {
            return nil
        }
        return credential
    }

    private func execute(
        action: NotificationActionPolicy.ActionInput,
        context: NotificationActionContext,
        notificationIdentifier: String?,
        liveActivityTarget: LiveActivityTarget? = nil
    ) async {
        let credential = activeCredential()
        let plan = NotificationActionPolicy.planExecution(
            action: action,
            context: context,
            activeSessionID: credential?.sessionId
        )

        switch plan {
        case .sessionMismatch:
            // Account changed or logged out: never execute the old notification's action.
            if let notificationIdentifier {
                UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: [notificationIdentifier])
            }
            return

        case .ignore:
            return

        case .answerCli(let requestID, let key, let allow):
            guard let credential else { return }
            let optimistic = await applyOptimisticLiveActivity(liveActivityTarget)
            do {
                let client = try CoreClient(origin: CoreOrigin(credential.origin), token: credential.token)
                // Always one-shot (`always: false`); never grant session-wide approval from notifications or Live Activity.
                _ = try await client.cliAnswer(id: requestID, decision: allow ? .allow : .deny, always: false)
                await removeNotifications(
                    identifier: notificationIdentifier,
                    payload: NotificationWithdrawPayload(requests: [requestID], sessions: key.map { [$0] } ?? [])
                )
            } catch {
                let notice = NotificationActionPolicy.failureNotice(for: error, action: action.kind, targetTitle: context.title)
                if !notice.isStale, let liveActivityTarget, let optimistic {
                    await AgentActivity.shared.restoreStateIfUnchanged(
                        activity: liveActivityTarget.activity,
                        update: optimistic
                    )
                }
                if notice.isStale {
                    await removeNotifications(
                        identifier: notificationIdentifier,
                        payload: NotificationWithdrawPayload(requests: [requestID])
                    )
                }
                postFeedbackNotice(notice, context: context, sessionID: credential.sessionId)
            }

        case .decideBotApproval(let requestID, let hash, let botID, let allow):
            guard let credential else { return }
            let optimistic = await applyOptimisticLiveActivity(liveActivityTarget)
            do {
                let client = try CoreClient(origin: CoreOrigin(credential.origin), token: credential.token)
                let resolvedHash: String
                if let hash, !hash.isEmpty {
                    resolvedHash = hash
                } else {
                    let state = try await client.state(view: .summary)
                    guard let approval = state.approvals.first(where: { $0.id == requestID }),
                          !approval.argumentHash.isEmpty else {
                        let stale = NotificationActionPolicy.failureNotice(
                            status: 404,
                            code: "not_found",
                            message: nil,
                            action: action.kind,
                            targetTitle: context.title
                        )
                        await removeNotifications(
                            identifier: notificationIdentifier,
                            payload: NotificationWithdrawPayload(requests: [requestID], bots: [botID])
                        )
                        postFeedbackNotice(stale, context: context, sessionID: credential.sessionId)
                        return
                    }
                    resolvedHash = approval.argumentHash
                }
                // Always one-shot (`remember: false`); never create a persistent approval rule.
                try await client.decide(approval: requestID, hash: resolvedHash, allow: allow, remember: false)
                await removeNotifications(
                    identifier: notificationIdentifier,
                    payload: NotificationWithdrawPayload(requests: [requestID], bots: [botID])
                )
            } catch {
                let notice = NotificationActionPolicy.failureNotice(for: error, action: action.kind, targetTitle: context.title)
                if !notice.isStale, let liveActivityTarget, let optimistic {
                    await AgentActivity.shared.restoreStateIfUnchanged(
                        activity: liveActivityTarget.activity,
                        update: optimistic
                    )
                }
                if notice.isStale {
                    await removeNotifications(
                        identifier: notificationIdentifier,
                        payload: NotificationWithdrawPayload(requests: [requestID])
                    )
                }
                postFeedbackNotice(notice, context: context, sessionID: credential.sessionId)
            }

        case .sendCliMessage(let key, let text):
            guard let credential else { return }
            do {
                let client = try CoreClient(origin: CoreOrigin(credential.origin), token: credential.token)
                _ = try await client.cliSend(key: key, text: text)
                await removeNotifications(
                    identifier: notificationIdentifier,
                    payload: NotificationWithdrawPayload(sessions: [key])
                )
            } catch {
                let notice = NotificationActionPolicy.failureNotice(for: error, action: .reply, targetTitle: context.title)
                if notice.saveDraft {
                    saveFailedReplyDraft(sessionID: credential.sessionId, cliKey: key, botID: nil, text: text)
                }
                postFeedbackNotice(notice, context: context, sessionID: credential.sessionId)
            }

        case .sendBotInput(let botID, let text):
            guard let credential else { return }
            do {
                let client = try CoreClient(origin: CoreOrigin(credential.origin), token: credential.token)
                try await client.sendInput(bot: botID, text: text, clientID: UUID().uuidString)
                await removeNotifications(
                    identifier: notificationIdentifier,
                    payload: NotificationWithdrawPayload(bots: [botID])
                )
            } catch {
                let notice = NotificationActionPolicy.failureNotice(for: error, action: .reply, targetTitle: context.title)
                if notice.saveDraft {
                    saveFailedReplyDraft(sessionID: credential.sessionId, cliKey: nil, botID: botID, text: text)
                }
                postFeedbackNotice(notice, context: context, sessionID: credential.sessionId)
            }
        }
    }

    private func applyOptimisticLiveActivity(_ target: LiveActivityTarget?) async -> AgentActivity.OptimisticUpdate? {
        guard let target else { return nil }
        return await AgentActivity.shared.applyOptimisticDecisionSettled(
            activity: target.activity,
            key: target.key,
            requestID: target.requestID
        )
    }

    private func removeNotifications(identifier: String?, payload: NotificationWithdrawPayload) async {
        if let identifier, !identifier.isEmpty {
            UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: [identifier])
        }
        await AgentNotifier.shared.withdrawDeliveredNow(payload)
    }

    private func postFeedbackNotice(
        _ notice: NotificationActionPolicy.FailureNotice,
        context: NotificationActionContext,
        sessionID: String
    ) {
        let content = UNMutableNotificationContent()
        content.title = notice.title
        content.body = notice.body
        content.categoryIdentifier = NotificationCategoryID.message
        content.interruptionLevel = .active
        content.sound = .default
        var info: [String: Any] = ["pushSession": sessionID]
        if let cliKey = context.cliSessionKey { info["cliSessionKey"] = cliKey }
        if let botID = context.botID { info["botID"] = botID }
        content.userInfo = info
        let id = "nexbot-action-feedback-\(UUID().uuidString)"
        let request = UNNotificationRequest(identifier: id, content: content, trigger: nil)
        UNUserNotificationCenter.current().add(request, withCompletionHandler: nil)
    }

    // MARK: - Failed Reply Draft Preservation

    private func saveFailedReplyDraft(sessionID: String, cliKey: String?, botID: String?, text: String) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !sessionID.isEmpty else { return }

        if let cliKey, !cliKey.isEmpty {
            let existing = AgentDrafts.texts[cliKey] ?? ""
            if existing.isEmpty {
                AgentDrafts.texts[cliKey] = trimmed
            } else if !existing.contains(trimmed) {
                AgentDrafts.texts[cliKey] = existing + "\n" + trimmed
            }
        }
        if let botID, !botID.isEmpty,
           let workspace = AgentNotifier.shared.connectedWorkspace,
           AgentNotifier.shared.activeSessionID == sessionID {
            let conversation = workspace.conversation(for: botID)
            if conversation.draft.isEmpty {
                conversation.draft = trimmed
            } else if !conversation.draft.contains(trimmed) {
                conversation.draft = conversation.draft + "\n" + trimmed
            }
        }

        // Persist scoped to `sessionID` so a cold-background failure still restores the draft on next open.
        var stored = loadStoredDrafts(sessionID: sessionID)
        if let cliKey, !cliKey.isEmpty {
            let prev = stored.cli[cliKey] ?? ""
            stored.cli[cliKey] = prev.isEmpty ? trimmed : (prev.contains(trimmed) ? prev : prev + "\n" + trimmed)
        }
        if let botID, !botID.isEmpty {
            let prev = stored.bot[botID] ?? ""
            stored.bot[botID] = prev.isEmpty ? trimmed : (prev.contains(trimmed) ? prev : prev + "\n" + trimmed)
        }
        saveStoredDrafts(stored, sessionID: sessionID)
    }

    func restorePendingDrafts(for workspace: WorkspaceStore, sessionID: String) {
        guard !sessionID.isEmpty else { return }
        let stored = loadStoredDrafts(sessionID: sessionID)
        guard !stored.cli.isEmpty || !stored.bot.isEmpty else { return }
        for (key, text) in stored.cli where !text.isEmpty {
            let existing = AgentDrafts.texts[key] ?? ""
            if existing.isEmpty {
                AgentDrafts.texts[key] = text
            } else if !existing.contains(text) {
                AgentDrafts.texts[key] = existing + "\n" + text
            }
        }
        for (botID, text) in stored.bot where !text.isEmpty {
            let conversation = workspace.conversation(for: botID)
            if conversation.draft.isEmpty {
                conversation.draft = text
            } else if !conversation.draft.contains(text) {
                conversation.draft = conversation.draft + "\n" + text
            }
        }
        UserDefaults.standard.removeObject(forKey: Self.draftStoragePrefix + sessionID)
    }

    func clearStoredDrafts(sessionID: String?) {
        guard let sessionID, !sessionID.isEmpty else { return }
        UserDefaults.standard.removeObject(forKey: Self.draftStoragePrefix + sessionID)
    }

    private func loadStoredDrafts(sessionID: String) -> StoredDrafts {
        guard let data = UserDefaults.standard.data(forKey: Self.draftStoragePrefix + sessionID),
              let decoded = try? JSONDecoder().decode(StoredDrafts.self, from: data) else {
            return StoredDrafts()
        }
        return decoded
    }

    private func saveStoredDrafts(_ drafts: StoredDrafts, sessionID: String) {
        guard let data = try? JSONEncoder().encode(drafts) else { return }
        UserDefaults.standard.set(data, forKey: Self.draftStoragePrefix + sessionID)
    }
}
