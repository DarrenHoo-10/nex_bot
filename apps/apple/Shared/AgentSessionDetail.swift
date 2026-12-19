import SwiftUI
import UniformTypeIdentifiers
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

private struct AgentStoredLaunchChoice: Codable, Equatable, Sendable {
    var model: String?
    var effort: String?
    var appliedModel: String?
    var appliedEffort: String?
    var isEmpty: Bool { model == nil && effort == nil && appliedModel == nil && appliedEffort == nil }
}

private struct AgentPersistedLaunchStore: Codable, Sendable {
    var order: [CliSessionKey] = []
    var items: [CliSessionKey: AgentStoredLaunchChoice] = [:]
}

/// Drafts survive switching between sessions; per-session model/effort choices also persist in UserDefaults.
@MainActor
enum AgentDrafts {
    private static let launchStorageKey = "nexagent.session.launchChoices"
    private static let maxStoredLaunchChoices = 200
    private static var suppressLaunchPersist = false
    private static var persistedLaunchStore: AgentPersistedLaunchStore = {
        guard let data = UserDefaults.standard.data(forKey: launchStorageKey),
              let decoded = try? JSONDecoder().decode(AgentPersistedLaunchStore.self, from: data) else {
            return AgentPersistedLaunchStore()
        }
        return decoded
    }()

    static var texts: [CliSessionKey: String] = [:]
    static var editedAt: [CliSessionKey: Date] = [:]
    static var images: [CliSessionKey: [CliImageUpload]] = [:]
    static var files: [CliSessionKey: [CliFileUpload]] = [:]
    static var textCards: [CliSessionKey: [PastedTextCard]] = [:]
    static var notes: [CliSessionKey: [CliNote]] = [:]
    static var goals: [CliSessionKey: String] = [:]
    static var models: [CliSessionKey: String] = persistedLaunchStore.items.compactMapValues(\.model) {
        didSet { persistDiff(oldValue, models) }
    }
    static var appliedModels: [CliSessionKey: String] = persistedLaunchStore.items.compactMapValues(\.appliedModel) {
        didSet { persistDiff(oldValue, appliedModels) }
    }
    static var efforts: [CliSessionKey: String] = persistedLaunchStore.items.compactMapValues(\.effort) {
        didSet { persistDiff(oldValue, efforts) }
    }
    static var appliedEfforts: [CliSessionKey: String] = persistedLaunchStore.items.compactMapValues(\.appliedEffort) {
        didSet { persistDiff(oldValue, appliedEfforts) }
    }
    /// The permission mode picked in the + menu, and whether the CLI still has to take it.
    static var permissions: [CliSessionKey: (mode: CliPermissionMode, pending: Bool)] = [:]

    static func recordLaunch(key: CliSessionKey, model: String, effort: String) {
        suppressLaunchPersist = true
        if !model.isEmpty {
            models[key] = model
            appliedModels[key] = model
        }
        if !effort.isEmpty {
            efforts[key] = effort
            appliedEfforts[key] = effort
        }
        suppressLaunchPersist = false
        if stageLaunchKey(key) { flushLaunchStore() }
    }

    static func savedModel(for key: CliSessionKey, launchedFrom: CliSessionKey? = nil) -> String? {
        if let value = models[key], !value.isEmpty { return value }
        if let launchedFrom, let value = models[launchedFrom], !value.isEmpty { return value }
        return nil
    }

    static func savedEffort(for key: CliSessionKey, launchedFrom: CliSessionKey? = nil) -> String? {
        if let value = efforts[key], !value.isEmpty { return value }
        if let launchedFrom, let value = efforts[launchedFrom], !value.isEmpty { return value }
        return nil
    }

    /// What was typed while a session was being started follows it to the session it became.
    static func adopt(from launch: CliSessionKey?, to key: CliSessionKey) {
        guard let launch, launch != key else { return }
        func move<Value>(_ drafts: inout [CliSessionKey: Value]) {
            if let value = drafts.removeValue(forKey: launch), drafts[key] == nil { drafts[key] = value }
        }
        suppressLaunchPersist = true
        move(&texts); move(&editedAt); move(&images); move(&files); move(&textCards); move(&notes)
        move(&goals); move(&models); move(&appliedModels); move(&efforts); move(&appliedEfforts); move(&permissions)
        suppressLaunchPersist = false
        let movedFrom = stageLaunchKey(launch)
        let movedTo = stageLaunchKey(key)
        if movedFrom || movedTo { flushLaunchStore() }
    }

    private static func nonEmpty(_ value: String?) -> String? {
        guard let value, !value.isEmpty else { return nil }
        return value
    }

    private static func persistDiff(_ old: [CliSessionKey: String], _ current: [CliSessionKey: String]) {
        guard !suppressLaunchPersist else { return }
        var dirty = false
        for key in Set(old.keys).union(current.keys) where old[key] != current[key] {
            if stageLaunchKey(key) { dirty = true }
        }
        if dirty { flushLaunchStore() }
    }

    private static func stageLaunchKey(_ key: CliSessionKey) -> Bool {
        guard !CliLaunches.isLaunchKey(key) else { return false }
        let entry = AgentStoredLaunchChoice(
            model: nonEmpty(models[key]),
            effort: nonEmpty(efforts[key]),
            appliedModel: nonEmpty(appliedModels[key]),
            appliedEffort: nonEmpty(appliedEfforts[key])
        )
        let target: AgentStoredLaunchChoice? = entry.isEmpty ? nil : entry
        guard persistedLaunchStore.items[key] != target else { return false }
        persistedLaunchStore.order.removeAll { $0 == key }
        if let target {
            persistedLaunchStore.items[key] = target
            persistedLaunchStore.order.append(key)
            while persistedLaunchStore.order.count > maxStoredLaunchChoices {
                let evicted = persistedLaunchStore.order.removeFirst()
                persistedLaunchStore.items.removeValue(forKey: evicted)
            }
        } else {
            persistedLaunchStore.items.removeValue(forKey: key)
        }
        return true
    }

    private static func flushLaunchStore() {
        if let data = try? JSONEncoder().encode(persistedLaunchStore) {
            UserDefaults.standard.set(data, forKey: launchStorageKey)
        }
    }
}

/// The conversation column (transcript above the composer): the composer measures the room above it here.
private enum AgentConversationSpace {
    static let name = "agentConversation"
}

private enum AgentSidePaneMode: Hashable {
    case terminal
    case inspector
    case pastedText
    /// a file from a reply, tool row or the workspace (Web's file tab)
    case file
}

/// A message sent from this screen that the session's records do not hold yet: it shows at once, with the dots under it.
struct AgentPendingSend: Identifiable, Equatable {
    let id = UUID()
    var text: String
    var localImages: [CliImageUpload] = []
    var uploading = false
    var queueSubmission = false
    var waitCancelled = false
    var outboxID: String?
    var knownQueueIDs: Set<String> = []
    var at: Int = Int(Date().timeIntervalSince1970 * 1000)
    /// the items the transcript held when it was sent
    let known: Set<String>

    private static let staleToleranceMs = 5_000

    private func tailSlice(in items: [CliItem]) -> ArraySlice<CliItem> {
        guard let lastKnown = items.lastIndex(where: { known.contains($0.id) }) else { return items[...] }
        return items[(lastKnown + 1)...]
    }

    fileprivate func isFreshItem(_ item: CliItem) -> Bool {
        guard !item.id.hasPrefix("pending:"), !known.contains(item.id) else { return false }
        let floor = at > Self.staleToleranceMs ? at - Self.staleToleranceMs : 0
        if floor > 0, item.ts > 0, item.ts < floor { return false }
        return true
    }

    /// Still waiting: no new user item with its text, and nothing of the agent after it.
    func waiting(in items: [CliItem]) -> Bool {
        if uploading { return true }
        let plain = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return !tailSlice(in: items).contains { item in
            guard isFreshItem(item) else { return false }
            if item.kind == .user { return item.text.trimmingCharacters(in: .whitespacesAndNewlines) == plain }
            return Self.isAgentRecord(item)
        }
    }

    func awaitingAgent(in items: [CliItem], engine: CliEngine) -> Bool {
        !waitCancelled && !tailSlice(in: items).contains { isFreshItem($0) && Self.endsLocalWait($0, engine: engine) }
    }

    // An idle discovery snapshot can label even a live Codex reasoning step as ended.
    fileprivate static func endsLocalWait(_ item: CliItem, engine: CliEngine) -> Bool {
        if engine == .codex {
            let info = item.turnInfo
            if info?.nativeComplete == true || info?.state == .aborted || info?.state == .failed { return true }
            if item.kind == .user && CliTranscript.isInterruptRecord(item.text) { return true }
            if item.kind == .notice && item.level == .error { return true }
            if item.kind == .assistant && (item.replyPhase == "final" || (item.turnId == nil && item.replyPhase == nil)) { return true }
            if item.kind == .turn && (item.phase == .aborted || (info == nil && item.phase == .ended)) { return true }
            // Older executors only expose the projected state.
            return info?.nativeComplete == nil && info?.state == .running
        }
        if isAgentRecord(item) { return true }
        if item.kind == .turn && item.phase != .started { return true }
        if item.kind == .user && CliTranscript.isInterruptRecord(item.text) { return true }
        guard let info = item.turnInfo else { return false }
        return info.state != .ended || info.hasDetails
    }

    /// Answered before any new user record appeared: show inline right before the new agent items.
    func inlineIn(_ items: [CliItem]) -> Bool {
        guard !uploading, localImages.isEmpty else { return false }
        var hasNewUser = false
        var hasNewAgent = false
        for item in tailSlice(in: items) where isFreshItem(item) {
            if item.kind == .user { hasNewUser = true; break }
            if Self.isAgentRecord(item) { hasNewAgent = true }
        }
        return !hasNewUser && hasNewAgent
    }

    func insertIndex(in merged: [CliItem]) -> Int? {
        let start = merged.lastIndex(where: { known.contains($0.id) }).map { $0 + 1 } ?? 0
        guard start < merged.count else { return nil }
        for index in start..<merged.count where isFreshItem(merged[index]) {
            return index
        }
        return nil
    }

    fileprivate static func isAgentRecord(_ item: CliItem) -> Bool {
        switch item.kind {
        case .user, .turn: return false
        case .notice: return !item.text.isEmpty
        default: return true
        }
    }
}

/// A stream revision changes with every token. Only a different turn or transcript epoch
/// invalidates the identity of a live prompt.
struct AgentRevisionTarget: Equatable {
    let key: CliSessionKey
    let epoch: Int
    let turnID: String
    let messageID: String

    init?(session: CliSession, transcript: CliAgentsModel.Transcript, last: CliConversationTurn?) {
        guard transcript.loaded, session.state == .running || session.state == .waiting,
              let last, last.showsProgress,
              !last.items.contains(where: { $0.kind == .notice && $0.level == .error }),
              let user = last.items.last(where: { $0.kind == .user && !$0.queued }),
              !user.id.isEmpty, !user.id.hasPrefix("guide:"), !user.id.hasPrefix("pending:") else { return nil }
        key = session.key
        epoch = transcript.epoch
        turnID = last.id
        messageID = user.id
    }
}

private extension CliSession {
    var managedProtocol: Bool {
        (engine == .agy && sendVia == "acp") || (engine == .zcode && sendVia == "host" && liveIn == .background)
    }
    /// External idle `agy` / `zcode` session without a host-only route; can be resumed into a managed process on send.
    var canTakeOverProtocol: Bool {
        (engine == .agy && sendVia != "acp") || (engine == .zcode && sendVia == nil)
    }
}

#if os(iOS)
/// The session title with Web's status chip under it. It sits in the centre, so a chip that comes and goes
/// never moves the buttons beside it.
private struct AgentNavigationTitle: View {
    let title: String
    let status: (text: String, tone: CliTone)?

    var body: some View {
        VStack(spacing: 1) {
            Text(title)
                .font(Theme.font(15, weight: .semibold))
                .foregroundStyle(Theme.nexAgentInk)
                .lineLimit(1)
                .truncationMode(.tail)
            if let status {
                CliChip(text: status.text, tone: status.tone)
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isHeader)
    }
}

private extension View {
    /// An opaque bar like the Bot chat. Under the translucent iOS 26 bar, scrolled cards showed through as blurred,
    /// moving shapes beside the back button that looked like toolbar controls.
    func agentSessionNavigationBar() -> some View {
        toolbarBackground(Theme.nexAgentCanvas, for: .navigationBar)
            .toolbarBackground(.visible, for: .navigationBar)
    }
}
#endif

private extension CliItem {
    var userMessageText: String {
        let paths = images.filter { $0.hasPrefix("/api/cli-agents/images/") && !text.contains($0) }
        return ([text] + paths).filter { !$0.isEmpty }.joined(separator: "\n")
    }
}

/// Owned above the lazy rows so a queue reconciliation or a stream reset cannot lose the edit.
@MainActor @Observable private final class AgentRevision {
    let target: AgentRevisionTarget
    let original: CliItem
    let attachments: String
    private let initialDraft: String
    var draft: String
    var expired = false
    var issue = ""
    private var attempt: (text: String, id: String)?

    init(target: AgentRevisionTarget, original: CliItem) {
        self.target = target
        self.original = original
        // Devices without file upload append inline text files after the prompt.
        let text = original.userMessageText
        let split = text.range(of: #"(?:^|\n\n)文件：[^\r\n]+\r?\n"#, options: .regularExpression)?.lowerBound ?? text.endIndex
        let inlineFiles = String(text[split...]).trimmingCharacters(in: .newlines)
        let (caption, images) = AgentImageMessage.contents(of: String(text[..<split]))
        let files = CliFileRefs.sentFiles(in: caption)
        var body = caption
        for file in files.reversed() { body.removeSubrange(file.range) }
        initialDraft = body.trimmingCharacters(in: .whitespacesAndNewlines)
        draft = initialDraft
        let media = images.map { "![\($0.name)](\($0.path))" }
        let references = media + files.map { String(caption[$0.range]) } + [inlineFiles]
        attachments = references.filter { !$0.isEmpty }.joined(separator: "\n\n")
    }

    var message: String {
        if draft == initialDraft { return original.userMessageText.trimmingCharacters(in: .whitespacesAndNewlines) }
        return [draft.trimmingCharacters(in: .whitespacesAndNewlines), attachments].filter { !$0.isEmpty }.joined(separator: "\n\n")
    }

    var validation: String? {
        if message.utf8.count > CoreClient.cliMaxSendBytes { return "内容太长" }
        if message.firstMatch(of: /^\/[\w-]+(?:\s|$)/) != nil { return "不能将消息改为命令" }
        return nil
    }

    func rejected(_ error: Error) {
        let failure = CoreError.wrap(error)
        if failure.code == "turn_changed" { expired = true; return }
        // A lost HTTP response can still mean the prompt was delivered. Reuse its ID on retry.
        if let status = failure.status, (400..<500).contains(status), failure.code != "unknown" { attempt = nil }
        issue = CliErrorText.text(for: failure, fallback: "重新生成失败")
    }

    func requestID(for message: String) -> String {
        if let attempt, attempt.text == message { return attempt.id }
        let id = UUID().uuidString
        attempt = (message, id)
        return id
    }
}

/// Kept out of the detail body: one more inline alert pushes its modifier chain past the type-checker budget.
private struct AgentGuidanceAlert: ViewModifier {
    @Binding var message: String?

    func body(content: Content) -> some View {
        content.alert("操作结果待确认", isPresented: Binding(get: { message != nil }, set: { if !$0 { message = nil } })) {
            Button("知道了", role: .cancel) { message = nil }
        } message: {
            Text(message ?? "")
        }
    }
}

/// Opens a CLI session inside the macOS floating panel (nil on iOS).
private struct AgentOpenFloatKey: EnvironmentKey {
    static var defaultValue: (@MainActor (CliSessionKey) -> Void)? { nil }
}

extension EnvironmentValues {
    var agentOpenFloat: (@MainActor (CliSessionKey) -> Void)? {
        get { self[AgentOpenFloatKey.self] }
        set { self[AgentOpenFloatKey.self] = newValue }
    }
}

/// The session chat, workspace inspector and persistent remote terminal.
struct AgentSessionDetail: View {
    #if os(macOS)
    @Environment(\.controlActiveState) private var controlActiveState
    @Environment(\.agentOpenFloat) private var agentOpenFloat
    #endif
    @State private var detailVisible = false
    @Environment(\.scenePhase) private var scenePhase
    let model: CliAgentsModel
    let workspace: WorkspaceStore
    let key: CliSessionKey
    var autoFocusComposer: Bool = false
    var compact: Bool = false
    let openAssistant: (String) -> Void
    /// The session continues under another key (or user navigates to a lead/worker session).
    let onKeyChange: (CliSessionKey) -> Void

    @State private var forking = false
    @State private var statsQuotas: CliStatsQuotasResponse?
    @State private var quotaReadFailed = false
    @State private var celebrateNonce = 0
    @State private var prevSessionState: CliSessionState?
    @State private var forkItemId: String?
    @State private var branchedChat: CliForkResult?
    #if os(iOS)
    @Environment(Navigation.self) private var phoneNavigation: Navigation?
    @State private var phoneActionsOpen = false
    @State private var pendingPhoneAction: (() -> Void)?
    @State private var projectSessionsOpen = false
    @State private var teamSwitcher = AgentTeamSwitchState()
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    #endif
    @State private var composerFocusBridge = IOSKeyboardDismissBridge()
    @State private var editingQueue: CliQueuedEntry?
    @State private var sending = false
    @State private var takingOver = false
    @State private var guides: [AgentGuide] = []
    @State private var pending: [AgentPendingSend] = []
    @State private var revision: AgentRevision?
    @State private var branchingSession = false
    @State private var branchError: String?
    @State private var guidanceError: String?
    @State private var terminalError: String?
    @State private var executionTarget: CliAgentsModel.ExecutionTarget?

    // Right side pane & Team panel state
    @State private var sidePaneOpen = false
    @State private var sidePaneMode: AgentSidePaneMode = .inspector
    /// The file shown in the side panel, and the panel it replaced (back to it on close).
    @State private var paneFile: AgentFileTarget?
    @State private var paneFileReturn: AgentSidePaneMode?
    /// Once opened for this session, the terminal view stays mounted (hidden when closed) so PTY survives tab/panel toggles.
    @State private var terminalMounted = false
    @State private var inspectorTab: AgentWorkbenchTab = .sideChats
    @State private var sessionInfoOpen = false
    @State private var notes: [CliNote] = []
    @State private var sideChatPrefill: String?
    @State private var previewingPastedCard: PastedTextCard?
    @State private var pastedCardAction: PastedCardAction?
    @State private var discussionFocusRequest = 0
    @State private var teamPanelOpen = false
    @State private var minimizedRequestID: String?
    @State private var confirmingCancelDispatch: CliAttentionDispatch?
    @State private var actionError = ""

    private var visibleAttention: CliAttentionView? {
        guard detailVisible, scenePhase == .active, model.selectedKey == key,
              !CliLaunches.isLaunchKey(key), session != nil, !forking else { return nil }
        #if os(macOS)
        guard controlActiveState == .key else { return nil }
        #else
        guard phoneNavigation == nil || phoneNavigation?.rootTab == .agent || phoneNavigation?.path.last == .agentSessions,
              !projectSessionsOpen, !phoneActionsOpen, !teamSwitcher.coversDetail,
              usesSidePane || (executionTarget == nil && !sidePaneOpen && !teamPanelOpen && previewingPastedCard == nil) else { return nil }
        #endif
        return model.attention?.byKey[key]
    }

    /// A session being started shows as itself at once; the computer starts it in the background.
    private var launch: CliLaunch? { model.launches.first { $0.key == key } }
    private var session: CliSession? { model.sessions.first { $0.key == key && !model.isDeleted($0) } ?? launch.map(CliLaunches.row) }

    /// Web's header chip: a starting session's launch status, else 运行中 / 离线 / 已停止.
    private static func headerStatus(_ session: CliSession, launch: CliLaunch?) -> (text: String, tone: CliTone)? {
        let tone = CliSessions.tone(session)
        if let text = launch.flatMap(launchStatus) { return (text, tone) }
        guard tone == .running || tone == .offline || tone == .stopped else { return nil }
        return (CliSessions.statusLabel(session), tone)
    }

    private static func launchStatus(_ launch: CliLaunch) -> String? {
        switch launch.phase {
        case .starting: "正在启动"
        case .sending: launch.request.engine == .codex ? nil : "正在发送"
        case .sent: launch.request.engine == .codex ? nil : "等待回复"
        case .failed: launch.target == nil ? "未启动" : "发送失败"
        }
    }

    private static let lapsedRetryText = "刚才的请求过期了，我没来得及处理。请重新发起。"

    private func sendLapsedRetry(_ session: CliSession) {
        let retryText = Self.lapsedRetryText
        let entry = AgentPendingSend(
            text: retryText,
            localImages: [],
            uploading: false,
            queueSubmission: false,
            knownQueueIDs: [],
            known: Set(model.transcript(session.key).items.map(\.id))
        )
        pending.append(entry)
        Task {
            do {
                var targetKey = session.key
                if session.state == .stopped {
                    targetKey = try await model.continueSession(session.key)
                    if targetKey != session.key { onKeyChange(targetKey) }
                }
                _ = try await model.send(
                    targetKey,
                    text: retryText,
                    clientMessageId: entry.id.uuidString,
                    requestId: UUID().uuidString
                )
            } catch {
                pending.removeAll { $0.id == entry.id }
                actionError = CliErrorText.text(for: error, fallback: "发送失败")
            }
        }
    }

    private var detailBodyWithLifecycle: some View {
        Group {
            if let session {
                content(session)
            } else {
                Text("会话不存在").foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Theme.nexAgentCanvas)
            }
        }
        .onAppear {
            detailVisible = true
            model.openSession(key)
            consumePendingTerminal()
        }
        .onDisappear {
            detailVisible = false
            model.closeSession(key)
        }
        .onChange(of: visibleAttention, initial: true) { _, view in
            if let view { model.markSeenIfNeeded(view) }
        }
        .onChange(of: key, initial: true) { _, nextKey in
            AgentDrafts.adopt(from: model.launchedFrom[nextKey], to: nextKey)
            notes = AgentDrafts.notes[nextKey] ?? []
        }
        .onChange(of: notes) { _, value in
            AgentDrafts.notes[key] = value.isEmpty ? nil : value
        }
        .onChange(of: workspace.client.statsCache.generation) { _, _ in
            statsQuotas = nil
            quotaReadFailed = false
        }
        .task(id: "\(key)|\(scenePhase == .active)|\(workspace.client.statsCache.generation)") {
            guard scenePhase == .active, !workspace.client.statsCache.accessDenied else { return }
            await refreshQuotas()
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(60)) } catch { return }
                await refreshQuotas()
            }
        }
        .onChange(of: session?.state) { oldState, newState in
            let previous = oldState ?? prevSessionState
            prevSessionState = newState
            if previous == .running && newState == .idle {
                celebrateNonce += 1
                Task { await refreshQuotas() }
            }
        }
        .onChange(of: key) { previous, next in
            // Launch promotion retains this view's identity and does not fire onAppear again.
            model.closeSession(previous)
            model.openSession(next)
            pending = []
            editingQueue = nil
            revision = nil
            terminalMounted = false
            previewingPastedCard = nil
            pastedCardAction = nil
            if sidePaneMode == .terminal || sidePaneMode == .pastedText || sidePaneMode == .file {
                sidePaneOpen = false
            }
            paneFile = nil
            paneFileReturn = nil
            executionTarget = nil
            if inspectorTab == .execution {
                inspectorTab = .sideChats
                if sidePaneMode == .inspector { sidePaneOpen = false }
            }
            sessionInfoOpen = false
            teamPanelOpen = false
            confirmingCancelDispatch = nil
            actionError = ""
            consumePendingTerminal()
        }
        .onChange(of: session.map(CliSessions.canAttach)) { _, allowed in
            if allowed == false, sidePaneMode == .terminal {
                sidePaneOpen = false
                terminalMounted = false
            }
            consumePendingTerminal()
        }
        .onChange(of: model.pendingTerminalKey) { _, _ in
            consumePendingTerminal()
        }
    }

    var body: some View {
        detailBodyWithLifecycle
        .alert(
            "取消派活",
            isPresented: Binding(get: { confirmingCancelDispatch != nil }, set: { if !$0 { confirmingCancelDispatch = nil } }),
            presenting: confirmingCancelDispatch
        ) { dispatch in
            Button("取消", role: .cancel) { confirmingCancelDispatch = nil }
            Button("确认", role: .destructive) {
                confirmingCancelDispatch = nil
                performCancelDispatch(dispatch.id)
            }
        } message: { dispatch in
            let title = dispatch.title.isEmpty ? "当前派活" : dispatch.title
            Text("取消派活「\(title)」？")
        }
        #if os(iOS)
        .background {
            if executionTarget == nil && !sidePaneOpen && !sessionInfoOpen && !teamPanelOpen && !teamSwitcher.coversDetail && !forking && confirmingCancelDispatch == nil {
                Group {
                    Button("") { stepDetailSession(1) }
                        .keyboardShortcut(.downArrow, modifiers: [.option, .command])
                    Button("") { stepDetailSession(-1) }
                        .keyboardShortcut(.upArrow, modifiers: [.option, .command])
                }
                .opacity(0)
                .frame(width: 0, height: 0)
                .allowsHitTesting(false)
                .accessibilityHidden(true)
            }
        }
        #endif
        .modifier(AgentGuidanceAlert(message: $guidanceError))
        .alert("分支会话启动失败", isPresented: Binding(get: { branchError != nil }, set: { if !$0 { branchError = nil } })) {
            Button("知道了", role: .cancel) { branchError = nil }
        } message: {
            Text(branchError ?? "")
        }
        .alert("无法打开终端", isPresented: Binding(get: { terminalError != nil }, set: { if !$0 { terminalError = nil } })) {
            Button("知道了", role: .cancel) { terminalError = nil }
        } message: {
            Text(terminalError ?? "")
        }
        .sheet(isPresented: $forking, onDismiss: {
            forkItemId = nil
            branchedChat = nil
        }) {
            if let branchedChat {
                FinanceTopicsView(workspace: workspace, botID: branchedChat.botId, conversationID: branchedChat.conversationId,
                                  onClose: { forking = false })
                    #if os(macOS)
                    .frame(minWidth: 520, minHeight: 460)
                    #endif
            } else if let session {
                AgentForkSheet(model: model, workspace: workspace, session: session, itemId: forkItemId) { result in
                    if forkItemId != nil {
                        branchedChat = result
                    } else {
                        forking = false
                        openAssistant(result.botId)
                    }
                }
            }
        }
    }

    #if os(iOS)
    @ViewBuilder private func phoneTitle(_ session: CliSession) -> some View {
        if let phoneNavigation, !phoneNavigation.regularWidth {
            HStack(spacing: 0) {
                Button { phoneNavigation.selectTab(.bot) } label: {
                    PlushTabIcon(agent: false, size: 23, active: false)
                        .frame(width: 44, height: 44).contentShape(Rectangle())
                }
                .chatPress(.icon).accessibilityLabel("切换到 Bot")
                sessionTitle(session)
                    .padding(.horizontal, 10)
                    .background(Capsule().fill(Theme.card).shadow(color: .black.opacity(0.08), radius: 2, y: 1))
            }
            .padding(.trailing, 3)
            .background(Capsule().fill(Theme.secondary))
            .frame(maxWidth: 224)
        } else {
            sessionTitle(session)
        }
    }

    private func sessionTitle(_ session: CliSession) -> some View {
        Button { projectSessionsOpen = true } label: {
            VStack(spacing: 2) {
                HStack(spacing: 4) {
                    Text(model.displayTitle(for: session))
                        .font(Theme.font(15, weight: .semibold)).lineLimit(1).minimumScaleFactor(0.8)
                    Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold))
                }
                HStack(spacing: 4) {
                    Text(CliSessions.projectLabel(session) + " · " + session.engine.label)
                        .font(Theme.font(11.5)).foregroundStyle(Theme.muted).lineLimit(1)
                    if let status = Self.headerStatus(session, launch: launch) {
                        CliChip(text: status.text, tone: status.tone).fixedSize()
                    }
                }
            }
            .foregroundStyle(Theme.ink).frame(maxWidth: 208, minHeight: 40).contentShape(Rectangle())
        }
        .chatPress(.button)
        .accessibilityHint("切换同一项目的会话")
    }

    private func phoneActions(_ session: CliSession, hasTeam: Bool) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 4) {
                Text(model.displayTitle(for: session)).font(Theme.font(18, weight: .semibold))
                    .lineLimit(2).padding(.bottom, 8)
                actionRow("工作区面板", "sidebar.right") { teamPanelOpen = false; sessionInfoOpen = true }
                if hasTeam { actionRow("协作", "network") { sessionInfoOpen = false; teamPanelOpen = true } }
                if !workspace.bots.isEmpty {
                    actionRow("交给助手", "arrow.triangle.branch") { forking = true }
                }
                if let phoneNavigation, phoneNavigation.regularWidth {
                    Divider().padding(.vertical, 4)
                    actionRow("返回 Bot", "bubble.left.and.bubble.right") { phoneNavigation.selectTab(.bot) }
                }
            }
            .padding(24).foregroundStyle(Theme.ink)
        }
        .modifier(PhoneWorkspaceSheet())
    }

    private func actionRow(_ title: String, _ icon: String, perform: @escaping () -> Void) -> some View {
        Button {
            pendingPhoneAction = perform
            phoneActionsOpen = false
        } label: {
            HStack(spacing: 14) {
                Image(systemName: icon).frame(width: 22)
                Text(title)
                Spacer()
                Image(systemName: "chevron.right").font(.caption).foregroundStyle(Theme.muted)
            }
            .frame(minHeight: 48).contentShape(Rectangle())
        }
        .chatPress(.row)
    }
    #endif

    private func canMaterializeTerminal(_ session: CliSession) -> Bool {
        model.workbenchMeta[session.key]?.hasPendingHandoff == true && session.engine != .agy && session.engine != .zcode
    }

    private func consumePendingTerminal() {
        guard model.pendingTerminalKey == key else { return }
        if let session, CliSessions.canAttach(session) {
            model.pendingTerminalKey = nil
            openTerminalPane()
        }
    }

    private func openTerminalOrMaterialize(_ session: CliSession, attach: Bool) {
        if attach || !canMaterializeTerminal(session) {
            openTerminalPane()
            return
        }
        let pendingPerm = AgentDrafts.permissions[session.key]?.pending == true ? AgentDrafts.permissions[session.key]?.mode : nil
        let pendingModel = AgentDrafts.models[session.key]
        let pendingEffort = AgentDrafts.efforts[session.key]
        Task {
            do {
                let res = try await model.materializeHandoff(session.key, effort: pendingEffort, model: pendingModel, permissions: pendingPerm)
                AgentDrafts.adopt(from: session.key, to: res.key)
                if let pendingPerm, res.permissions == pendingPerm {
                    AgentDrafts.permissions[res.key] = (pendingPerm, false)
                }
                if res.key != key {
                    model.pendingTerminalKey = res.key
                    onKeyChange(res.key)
                } else {
                    model.pendingTerminalKey = res.key
                    consumePendingTerminal()
                }
            } catch {
                terminalError = CliErrorText.text(for: error, fallback: "无法启动待交接终端")
            }
        }
    }

    private func openTerminalPane() {
        #if os(iOS)
        composerFocusBridge.dismiss(force: true)
        #endif
        terminalMounted = true
        sidePaneMode = .terminal
        sidePaneOpen = true
        sessionInfoOpen = false
        teamPanelOpen = false
    }

    private func openFilePane(_ target: AgentFileTarget) {
        if !(sidePaneOpen && sidePaneMode == .file) { paneFileReturn = sidePaneOpen ? sidePaneMode : nil }
        paneFile = target
        sidePaneMode = .file
        sidePaneOpen = true
        sessionInfoOpen = false
        teamPanelOpen = false
    }

    private func closeFilePane() {
        paneFile = nil
        if let back = paneFileReturn {
            sidePaneMode = back
            paneFileReturn = nil
        } else {
            sidePaneOpen = false
        }
    }

    /// macOS always, iPad at regular width: Web's right-hand panel instead of sheets and full-screen pages.
    private var usesSidePane: Bool {
        #if os(macOS)
        return true
        #else
        return horizontalSizeClass == .regular && UIDevice.current.userInterfaceIdiom != .phone
        #endif
    }

    private func performCancelDispatch(_ dispatchId: String) {
        Task {
            actionError = ""
            do { try await model.cancelDispatch(id: dispatchId) }
            catch { actionError = CliErrorText.text(for: error) }
        }
    }

    #if os(iOS)
    private func stepDetailSession(_ delta: Int) {
        let keys = model.visibleSessionKeys.isEmpty
            ? model.displaySessions.filter { !model.isDeleted($0) && !model.isSideSession($0) && !model.isArchived($0) }.map(\.key)
            : model.visibleSessionKeys
        guard let next = CliAttention.stepSession(visibleKeys: keys, selectedKey: key, delta: delta) else { return }
        onKeyChange(next)
    }
    #endif

    private func openInspector(_ tab: AgentWorkbenchTab) {
        inspectorTab = tab
        sidePaneMode = .inspector
        sidePaneOpen = true
        sessionInfoOpen = false
        teamPanelOpen = false
    }

    private func openPastedTextPreview(_ card: PastedTextCard) {
        previewingPastedCard = card
        guard usesSidePane else { return }
        sidePaneMode = .pastedText
        sidePaneOpen = true
        sessionInfoOpen = false
        teamPanelOpen = false
    }

    private func openExecution(_ target: CliAgentsModel.ExecutionTarget) {
        guard target.key == key, model.transcript(key).epoch == target.epoch else { return }
        executionTarget = target
        sessionInfoOpen = false
        teamPanelOpen = false
        if usesSidePane {
            openInspector(.execution)
        } else {
            sidePaneOpen = false
        }
    }

    private func refreshQuotas(force: Bool = false) async {
        let client = workspace.client
        let scope = client.statsCache.generation
        let page = try? await client.readStats(CliStatsQuery(tab: .quotas), force: force)
        guard !Task.isCancelled, scope == workspace.client.statsCache.generation else { return }
        if case .quotas(let quotas)? = page, quotas.error?.isEmpty != false {
            statsQuotas = quotas
            quotaReadFailed = false
        } else {
            // Keep the current login's sample and its timestamp on a transient failure.
            quotaReadFailed = true
        }
    }

    private func content(_ session: CliSession) -> some View {
        let attach = CliSessions.canAttach(session)
        let launch = self.launch
        let launchFailure: String? = {
            guard let launch, case .failed(let reason) = launch.phase else { return nil }
            return reason
        }()
        let requestKey = launch?.target ?? key
        let cards = model.shownCards(requestKey)
        let dismissLapsed: () -> Void = {
            model.dismissRequests(requestKey, ids: cards.filter { model.cardState($0) == .expired }.map(\.view.id))
        }
        let pendingCards = cards.filter { model.cardState($0) == .pending }
        let teamRuns = model.teamIndex.runsByLead[key] ?? []
        let workerBinding = model.teamIndex.workerBySession[key]
        let leadTitle: String = workerBinding.flatMap { b in
            model.sessions.first(where: { $0.key == b.run.leadKey }).map { model.displayTitle(for: $0) } ?? b.run.title
        } ?? ""
        let sideCount = model.sideSessions(of: key).count

        let canForkCliSession: Bool = {
            guard !CliLaunches.isLaunchKey(session.key),
                  !model.isTeamWorker(session),
                  CliSessions.deviceBlocker(model.device(session.deviceId), engine: session.engine) == nil,
                  model.device(session.deviceId)?.cliAgents?.forkEngines?.contains(session.engine) == true else {
                return false
            }
            if let parent = model.parentKey(of: session), model.workbenchMeta[parent]?.parent != nil {
                return false
            }
            return true
        }()

        #if os(iOS)
        let hideComposer = !usesSidePane && revision != nil
        #endif
        let visibleCards: [CliRequestRecord] = pendingCards.isEmpty
            ? cards
            : [pendingCards[0]] + cards.filter { model.cardState($0) != .pending && $0.view.kind == .secretReveal }
        let activeModalCard: CliRequestRecord? = visibleCards.first { record in
            model.cardState(record) == .pending && record.view.kind != .secretFill && record.view.kind != .secretReveal
        }
        let inlineCards = visibleCards.filter { $0.view.id != activeModalCard?.view.id }
        let modalMinimized = activeModalCard.map { minimizedRequestID == $0.view.id } ?? false
        let keyboardDismissBlocked = sessionInfoOpen || teamPanelOpen
            || (activeModalCard != nil && !modalMinimized)
            || (!usesSidePane && (executionTarget != nil || (attach && terminalMounted && sidePaneOpen && sidePaneMode == .terminal)))

        let conversationColumn = ZStack {
        VStack(spacing: 0) {
            #if os(macOS)
            if !compact {
                macHeader(session, attach: attach, teamRuns: teamRuns, sideCount: sideCount, status: launch.flatMap(Self.launchStatus))
            }
            #endif
            ZStack(alignment: .topTrailing) {
            VStack(spacing: 0) {
            if !CliLaunches.isLaunchKey(key), let view = model.attention?.byKey[key], let dispatch = view.dispatch {
                AgentDispatchBar(
                    view: view,
                    dispatch: dispatch,
                    asked: pendingCards.count,
                    bots: workspace.state?.bots ?? [],
                    onOpenBot: openAssistant,
                    onCancelDispatch: { confirmingCancelDispatch = dispatch }
                )
            }
            if !actionError.isEmpty {
                HStack(spacing: 8) {
                    Text(actionError)
                        .font(.caption)
                        .foregroundStyle(Theme.danger)
                    Spacer(minLength: 4)
                    Button {
                        actionError = ""
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentMuted)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 6)
                .background(Theme.nexAgentInset)
                .overlay(alignment: .bottom) { Rectangle().fill(Theme.nexAgentBorder).frame(height: 1) }
            }
            if let workerBinding {
                HStack(spacing: 0) {
                    AgentTeamWorkerBanner(
                        binding: workerBinding,
                        leadTitle: leadTitle,
                        session: session,
                        pendingCount: model.pendingCounts[key] ?? 0,
                        onOpenLead: onKeyChange
                    )
                    #if os(iOS)
                    if !usesSidePane {
                        AgentTeamSwitcher(model: model, run: workerBinding.run, selectedKey: key, onSelect: onKeyChange, picker: $teamSwitcher)
                    }
                    #endif
                }
                #if os(iOS)
                .padding(.trailing, 6)
                .background(Theme.nexAgentInset)
                #endif
            }
            #if os(iOS)
            if !usesSidePane, workerBinding == nil, let run = model.teamIndex.activeRunByLead[key] {
                AgentTeamSwitcher(model: model, run: run, selectedKey: key, onSelect: onKeyChange, picker: $teamSwitcher)
            }
            #endif
            AgentTranscript(
                model: model,
                session: session,
                openExecution: openExecution,
                executionVisible: sidePaneOpen && sidePaneMode == .inspector && inspectorTab == .execution,
                sessionGuides: $guides,
                editing: $editingQueue,
                sending: $sending,
                engine: session.engine,
                active: session.state == .running || session.state == .waiting,
                running: session.state == .running,
                working: launchFailure == nil && session.online && session.state == .running ? "执行中" : nil,
                suppressWaiting: launchFailure != nil || !pendingCards.isEmpty,
                pending: $pending,
                revision: $revision,
                onSelectSession: { onKeyChange($0) },
                branching: branchingSession,
                branch: canForkCliSession ? { itemId in
                    guard !branchingSession else { return }
                    branchingSession = true
                    // the branch ends at this reply where the computer can cut a session; older ones carry it whole
                    let forkAt: CliForkPoint? = model.device(session.deviceId)?.cliAgents?.features.contains("forkAt") == true
                        ? CliForkPoint(itemId: itemId, turnId: model.transcript(key).items.first { $0.id == itemId }?.turnId)
                        : nil
                    Task {
                        defer { branchingSession = false }
                        do {
                            let forkedKey = try await model.forkWorkbenchSession(session, title: "", kind: .fork, requestId: UUID().uuidString, forkAt: forkAt)
                            onKeyChange(forkedKey)
                        } catch {
                            branchError = CliErrorText.text(for: error, fallback: "分支会话启动失败")
                        }
                    }
                } : nil,
                iosFocusBridge: composerFocusBridge,
                iosKeyboardDismissBlocked: keyboardDismissBlocked
            )
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .id(key)
            .onChange(of: workspace.cliTranslationState, initial: true) { _, settings in
                if let settings { model.applyTranslationEnabled(settings.version > 0 && settings.available, version: settings.version) }
            }

            if !inlineCards.isEmpty {
                ScrollView {
                    VStack(spacing: 8) {
                        ForEach(inlineCards) { record in
                            AgentRequestCard(
                                model: model,
                                record: record,
                                queueCount: model.cardState(record) == .pending ? pendingCards.count : 1,
                                onDiscuss: { discussionFocusRequest += 1 },
                                onGuidanceError: { guidanceError = $0 },
                                onRetry: {
                                    dismissLapsed()
                                    sendLapsedRetry(session)
                                },
                                onDismiss: {
                                    model.dismissRequests(requestKey, ids: [record.view.id])
                                }
                            )
                        }
                    }
                    .frame(maxWidth: 740)
                    .frame(maxWidth: .infinity)
                    .padding(.horizontal, 14).padding(.vertical, 6)
                }
                .frame(maxHeight: 220)
            }

            if let activeModalCard, modalMinimized {
                AgentRequestMinimizedBar(
                    record: activeModalCard,
                    queueCount: pendingCards.count
                ) {
                    minimizedRequestID = nil
                }
                .frame(maxWidth: 740)
                .frame(maxWidth: .infinity)
                .padding(.horizontal, 14).padding(.vertical, 6)
            }

            if let launch, let launchFailure {
                VStack(alignment: .leading, spacing: 6) {
                    AgentByline(engine: launch.request.engine)
                    Text(launchFailure).font(.footnote).foregroundStyle(Theme.danger)
                    HStack(spacing: 10) {
                        Button("重试") { model.retryLaunch(launch.id) }.buttonStyle(ConversationActionButtonStyle())
                        Button("关闭") { model.dismissLaunch(launch.id) }.buttonStyle(ConversationActionButtonStyle(tone: .dark))
                    }
                }
                .frame(maxWidth: 740, alignment: .leading)
                .frame(maxWidth: .infinity)
                .padding(.horizontal, 14).padding(.vertical, 6)
            }

            AgentComposer(
                client: workspace.client,
                model: model,
                session: session,
                telemetry: AgentComposerTelemetrySnapshot.build(
                    context: session.context,
                    quotas: statsQuotas,
                    quotaReadFailed: quotaReadFailed,
                    quotaDenied: workspace.client.statsCache.accessDenied,
                    isRunning: session.online && session.state == .running,
                    engine: session.engine,
                    deviceId: session.deviceId,
                    sessionTelemetry: model.telemetries[key] ?? session.telemetry
                ),
                refreshQuotas: { await refreshQuotas(force: true) },
                celebrateNonce: celebrateNonce,
                autoFocus: autoFocusComposer,
                pending: $pending,
                sending: $sending,
                takingOver: $takingOver,
                notes: $notes,
                guides: $guides,
                editingQueue: $editingQueue,
                previewingPastedCard: $previewingPastedCard,
                pastedCardAction: $pastedCardAction,
                onPreviewPastedCard: { openPastedTextPreview($0) },
                discussionFocusRequest: discussionFocusRequest,
                editingRevision: revision != nil,
                onOpenInSide: !compact && usesSidePane && CliSessions.deviceBlocker(model.device(session.deviceId), engine: session.engine) == nil ? { text in
                    sideChatPrefill = text
                    openInspector(.sideChats)
                } : nil,
                onWillSend: dismissLapsed,
                focusBridge: composerFocusBridge,
                onKeyChange: { next in onKeyChange(next) }
            )
            .disabled(revision != nil)
            #if os(iOS)
            .frame(height: hideComposer ? 0 : nil)
            .layoutPriority(1)
            .allowsHitTesting(!hideComposer)
            .opacity(hideComposer ? 0 : 1)
            .accessibilityHidden(hideComposer)
            #endif
        }
        .background(Theme.nexAgentCanvas)
        .coordinateSpace(.named(AgentConversationSpace.name))

            if sessionInfoOpen {
                floatingWorkspaceLayer(compact: !usesSidePane) {
                    AgentSessionInfoCard(
                        model: model,
                        session: session,
                        canOpenTerminal: attach || canMaterializeTerminal(session),
                        onOpenTerminal: {
                            sessionInfoOpen = false
                            openTerminalOrMaterialize(session, attach: attach)
                        },
                        onAfterOpenFile: { sessionInfoOpen = false }
                    )
                }
            }
            #if os(iOS)
            if !usesSidePane && teamPanelOpen {
                floatingWorkspaceLayer(compact: true) {
                    teamPanel(teamRuns, embedded: true)
                }
            }
            #endif
            }
            // The iPhone file sheet must outlive the floating card that opened it.
            .agentFileLinks(model: model, key: key)
        }
        .animation(.easeOut(duration: 0.16), value: sessionInfoOpen)
        .animation(.easeOut(duration: 0.16), value: teamPanelOpen)

        if let activeModalCard, !modalMinimized {
            #if os(iOS)
            let modalAlignment: Alignment = .bottom
            #else
            let modalAlignment: Alignment = .center
            #endif
            ZStack(alignment: modalAlignment) {
                Color.black.opacity(0.42)
                    .ignoresSafeArea()
                    .onTapGesture { minimizedRequestID = activeModalCard.view.id }
                AgentRequestCard(
                    model: model,
                    record: activeModalCard,
                    queueCount: pendingCards.count,
                    isModal: true,
                    onDiscuss: {
                        minimizedRequestID = pendingCards.dropFirst().first?.view.id
                        discussionFocusRequest += 1
                    },
                    onGuidanceError: { guidanceError = $0 },
                    onMinimize: { minimizedRequestID = activeModalCard.view.id }
                )
                .id(activeModalCard.view.id)
                #if os(macOS)
                .frame(maxWidth: 560, maxHeight: 580)
                .padding(24)
                #else
                .frame(maxWidth: .infinity)
                #endif
            }
            .transition(.opacity)
        }
        }
        .animation(.easeOut(duration: 0.18), value: activeModalCard?.view.id)
        .animation(.easeOut(duration: 0.18), value: modalMinimized)

        let sidePaneVisible: Bool = {
            guard sidePaneOpen else { return false }
            switch sidePaneMode {
            case .terminal: return attach && terminalMounted
            case .inspector: return true
            case .pastedText: return previewingPastedCard != nil
            case .file: return paneFile != nil
            }
        }()
        #if os(macOS)
        return sidePaneLayout(conversationColumn, session: session, attach: attach, visible: !compact && sidePaneVisible)
        #else
        let regular = usesSidePane
        // iPhone swaps in a full page for execution details; iPad shows them in the side panel like the Mac.
        let pagedExecution = executionTarget != nil && !regular
        return Group {
            if regular {
                sidePaneLayout(conversationColumn, session: session, attach: attach, visible: sidePaneVisible)
            } else {
                phoneLayout(conversationColumn, session: session, attach: attach)
            }
        }
        .navigationTitle(pagedExecution ? "执行详情" : model.displayTitle(for: session))
        .navigationBarTitleDisplayMode(.inline)
        .navigationBarBackButtonHidden(pagedExecution)
        .agentSessionNavigationBar()
        .onChange(of: horizontalSizeClass) { _, size in
            // a file panel has no iPhone form; the workspace and pasted text fall back to their sheets
            if size != .regular && sidePaneMode == .file { sidePaneOpen = false; paneFile = nil; paneFileReturn = nil }
        }
        .toolbar { sessionToolbar(session, teamRuns: teamRuns, sideCount: sideCount, launch: launch, regular: regular, pagedExecution: pagedExecution) }
        .sheet(isPresented: $projectSessionsOpen) {
            ProjectSessionPicker(model: model, current: session) { target in
                projectSessionsOpen = false
                if target != key { onKeyChange(target) }
            }
        }
        .sheet(isPresented: $phoneActionsOpen, onDismiss: {
            let action = pendingPhoneAction
            pendingPhoneAction = nil
            action?()
        }) {
            phoneActions(session, hasTeam: teamRuns.contains { $0.status.isLive || !$0.visibleWorkers.isEmpty })
        }
        .sheet(item: Binding(get: { regular ? nil : previewingPastedCard }, set: { previewingPastedCard = $0 })) { card in
            PastedTextPreviewPane(
                card: card,
                surface: .nexAgent,
                actionsDisabled: sending || takingOver,
                onShowInInput: {
                    guard !(sending || takingOver) else { return }
                    pastedCardAction = .expand(card.id)
                    previewingPastedCard = nil
                },
                onRemove: {
                    guard !(sending || takingOver) else { return }
                    pastedCardAction = .remove(card.id)
                },
                onClose: { previewingPastedCard = nil }
            )
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
        }
        #endif
    }

    #if os(iOS)
    /// Kept out of `body` so the type checker sees one small builder: web order and icons, team popover on iPad.
    @ToolbarContentBuilder
    private func sessionToolbar(_ session: CliSession, teamRuns: [CliTeamRunView], sideCount: Int, launch: CliLaunch?,
                                regular: Bool, pagedExecution: Bool) -> some ToolbarContent {
        if pagedExecution {
            ToolbarItem(placement: .topBarLeading) {
                Button { executionTarget = nil } label: {
                    Label("返回对话", systemImage: "chevron.left")
                }
                .chatPress(.icon)
                .accessibilityLabel("返回对话")
            }
        } else if !regular {
            let attach = CliSessions.canAttach(session)
            let terminalVisible = attach && terminalMounted && sidePaneOpen && sidePaneMode == .terminal
            ToolbarItem(placement: .principal) {
                if terminalVisible {
                    VStack(spacing: 2) {
                        Text("远程终端").font(Theme.font(15, weight: .semibold))
                        Text(model.displayTitle(for: session)).font(Theme.font(11.5))
                            .foregroundStyle(Theme.muted).lineLimit(1)
                    }.frame(maxWidth: 192)
                } else {
                    phoneTitle(session)
                }
            }
            ToolbarItemGroup(placement: .topBarTrailing) {
                if attach || canMaterializeTerminal(session) {
                    Button {
                        if terminalVisible { sidePaneOpen = false }
                        else { openTerminalOrMaterialize(session, attach: attach) }
                    } label: {
                        if terminalVisible {
                            Text("回到对话").font(Theme.font(14, weight: .medium)).foregroundStyle(Theme.ink)
                        } else {
                            Image(systemName: "terminal").font(.system(size: 16, weight: .medium))
                                .foregroundStyle(Theme.ink)
                        }
                    }
                    .chatPress(.icon)
                    .accessibilityLabel(terminalVisible ? "返回对话" : "打开远程终端")
                }
                if !terminalVisible {
                    Button { phoneActionsOpen = true } label: {
                        Image(systemName: "ellipsis").foregroundStyle(Theme.ink)
                    }
                    .chatPress(.icon).accessibilityLabel("会话操作")
                }
            }
        } else {
            ToolbarItem(placement: .principal) {
                AgentNavigationTitle(title: model.displayTitle(for: session), status: Self.headerStatus(session, launch: launch))
            }
            ToolbarItemGroup(placement: .topBarTrailing) {
                let activeRun = teamRuns.first(where: { $0.status.isLive })
                let visibleWorkers = activeRun?.visibleWorkers ?? []
                let hasVisibleHistory = teamRuns.contains { $0.id != activeRun?.id && !$0.visibleWorkers.isEmpty }
                // Web order and icons: 协作 · 侧聊 · 交给助手 · Git 工作区. The workspace button is always present and
                // stays rightmost, so buttons that load later grow the group leftwards instead of pushing it around.
                // The remote terminal lives in the workspace panel, as on Web.
                if activeRun != nil || hasVisibleHistory {
                    Button {
                        sessionInfoOpen = false
                        teamPanelOpen.toggle()
                    } label: {
                        HStack(spacing: 4) {
                            LucideIcon(glyph: .network, size: 17)
                            if !visibleWorkers.isEmpty {
                                Text("\(visibleWorkers.count)").font(.caption.weight(.semibold)).monospacedDigit()
                            }
                        }
                        .foregroundStyle(activeRun != nil || teamPanelOpen ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                    }
                    .accessibilityLabel(activeRun != nil && !visibleWorkers.isEmpty ? "协作 \(visibleWorkers.count)" : "协作")
                    // iPad: Web's floating team card under the button
                    .popover(isPresented: Binding(get: { regular && teamPanelOpen }, set: { teamPanelOpen = $0 }), arrowEdge: .top) {
                        teamPanel(teamRuns)
                            .frame(width: 404, height: 480)
                    }
                }
                if sideCount > 0 && regular {
                    Button { openInspector(.sideChats) } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "bubble.left")
                            Text("\(sideCount)").font(.caption.weight(.semibold)).monospacedDigit()
                        }
                        .foregroundStyle(Theme.nexAgentInk)
                    }
                    .accessibilityLabel("侧边会话 \(sideCount)")
                }
                if !workspace.bots.isEmpty {
                    Button { forking = true } label: {
                        LucideIcon(glyph: .share, size: 17).foregroundStyle(Theme.nexAgentInk)
                    }
                    .accessibilityLabel("交给助手")
                }
                Button {
                    teamPanelOpen = false
                    sessionInfoOpen.toggle()
                } label: {
                    Image(systemName: "list.bullet")
                        .foregroundStyle(sessionInfoOpen ? Theme.nexAgentAccent : Theme.nexAgentInk)
                }
                .accessibilityLabel("Git 工作区")
            }
        }
    }
    #endif

    /// Top-right floating workspace/team overlay matching Android & Web `.na-workspace-layer`.
    private func floatingWorkspaceLayer<Card: View>(compact: Bool, @ViewBuilder card: @escaping () -> Card) -> some View {
        let topInset: CGFloat = compact ? 8 : 12
        let trailingInset: CGFloat = compact ? 9 : 14
        return GeometryReader { geo in
            let cardWidth = min(354, max(220, geo.size.width - trailingInset * 2))
            let maxCardHeight = max(200, geo.size.height - topInset * 2)
            ZStack(alignment: .topTrailing) {
                Color.black.opacity(0.001)
                    .contentShape(Rectangle())
                    .onTapGesture {
                        sessionInfoOpen = false
                        teamPanelOpen = false
                    }
                    .accessibilityHidden(true)

                card()
                    .frame(width: cardWidth)
                    .frame(maxHeight: maxCardHeight, alignment: .top)
                    .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                    .shadow(color: Color.black.opacity(0.10), radius: 18, y: 8)
                    .shadow(color: Color.black.opacity(0.05), radius: 3, y: 1)
                    .padding(.top, topInset)
                    .padding(.trailing, trailingInset)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topTrailing)
        }
        .background {
            Button("") {
                sessionInfoOpen = false
                teamPanelOpen = false
            }
            .keyboardShortcut(.escape, modifiers: [])
            .opacity(0)
            .frame(width: 0, height: 0)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
        }
        .transition(.opacity.combined(with: .offset(y: -5)))
    }

    #if os(iOS)
    private func teamPanel(_ teamRuns: [CliTeamRunView], embedded: Bool = false) -> some View {
        AgentTeamPanel(
            runs: teamRuns,
            selectedKey: key,
            onOpenSession: { next in teamPanelOpen = false; onKeyChange(next) },
            onPause: { try await model.pauseTeam($0) },
            onResume: { try await model.resumeTeam($0) },
            onCancel: { try await model.cancelTeam($0) },
            onStopWorker: { try await model.stopTeamWorker(runId: $0, workerName: $1) },
            onRetryWorker: { try await model.retryTeamWorker(runId: $0, workerName: $1) },
            permissionDetail: { model.permissionDetail($0, $1) },
            onAnswer: { try await model.answerTeamPermission(key: $0, id: $1, decision: $2) },
            embedded: embedded
        )
    }

    /// iPhone: execution details as their own page and the terminal full screen, both kept over the mounted chat.
    private func phoneLayout<Conversation: View>(_ conversation: Conversation, session: CliSession, attach: Bool) -> some View {
        let terminalVisible = attach && terminalMounted && sidePaneOpen && sidePaneMode == .terminal
        return ZStack {
            conversation
                // Keep the chat, its scroll position, and its single live subscription mounted
                // behind the dedicated phone page. Returning does not reopen the session.
                .opacity(executionTarget == nil ? 1 : 0)
                .accessibilityHidden(executionTarget != nil || terminalVisible)
                .allowsHitTesting(executionTarget == nil && !terminalVisible)
                .disabled(executionTarget != nil || terminalVisible)

            if let executionTarget {
                AgentExecutionDetails(model: model, session: session, target: executionTarget)
                    .id(executionTarget)
                    .agentFileLinks(model: model, key: key)
            }

            // Switch the surface, never the PTY. A hidden terminal receives no input.
            if attach && terminalMounted {
                AgentTerminalPane(model: model, key: key, isVisible: terminalVisible, onClose: { sidePaneOpen = false })
                    .background(Theme.nexAgentCanvas)
                    .opacity(terminalVisible ? 1 : 0)
                    .allowsHitTesting(terminalVisible)
                    .accessibilityHidden(!terminalVisible)
            }
        }
    }
    #endif

    /// Web's widths: the workspace about 312, the terminal about half, a file half up to 720. Under 900pt the
    /// panel slides over the chat like Web's 721–1150px drawer.
    private func sidePaneWidth(_ total: CGFloat, wide: Bool) -> CGFloat {
        let inspector: CGFloat = executionTarget == nil ? 312 : min(510, max(398, total * 0.38))
        switch sidePaneMode {
        case .terminal: return wide ? min(max(420, total * 0.48), 680) : min(total - 40, 560)
        case .pastedText: return wide ? min(max(340, total * 0.36), 520) : min(total - 40, 360)
        case .file: return wide ? min(max(420, total * 0.5), 720) : min(total - 40, 680)
        case .inspector: return wide ? inspector : min(total - 40, inspector)
        }
    }

    /// The chat with Web's right-hand panel (macOS, iPad). Files named anywhere in it open in the panel.
    private func sidePaneLayout<Conversation: View>(_ conversation: Conversation, session: CliSession, attach: Bool, visible: Bool) -> some View {
        GeometryReader { geo in
            let wide = geo.size.width >= 900
            let paneWidth = sidePaneWidth(geo.size.width, wide: wide)
            let showWidePane = wide && visible
            let showOverlay = !wide && visible
            ZStack(alignment: .trailing) {
                HStack(spacing: 0) {
                    conversation
                        .frame(maxWidth: .infinity, maxHeight: .infinity)

                    if showWidePane {
                        Rectangle().fill(Theme.nexAgentBorder).frame(width: 1)
                        Color.clear.frame(width: paneWidth)
                    }
                }

                if showOverlay {
                    Color.black.opacity(0.22)
                        .ignoresSafeArea()
                        .onTapGesture { sidePaneOpen = false }
                }

                // Single structural slot keeps AgentTerminalPane mounted across wide/narrow resizes and open/close toggles so PTY never drops.
                sidePaneContent(session, attach: attach, overlay: !wide)
                    .frame(width: paneWidth, height: geo.size.height)
                    .shadow(color: showOverlay ? .black.opacity(0.18) : .clear, radius: showOverlay ? 16 : 0, x: showOverlay ? -4 : 0)
                    .opacity(visible ? 1 : 0)
                    .allowsHitTesting(visible)
                    .accessibilityHidden(!visible)
            }
        }
        .environment(\.agentFilePresenter, AgentFilePresenter { openFilePane($0) })
    }

    private func sidePaneContent(_ session: CliSession, attach: Bool, overlay: Bool) -> some View {
        ZStack {
            if attach && terminalMounted {
                VStack(spacing: 0) {
                    HStack(spacing: 6) {
                        Label("远程终端", systemImage: "terminal")
                            .font(Theme.font(13, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentInk)
                        Spacer()
                        Button { sidePaneOpen = false } label: {
                            Image(systemName: "xmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 24, height: 24).contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .help("收起右侧面板")
                    }
                    .padding(.horizontal, 12).padding(.vertical, 8)
                    .background(Theme.nexAgentSurface)
                    Divider().overlay(Theme.nexAgentBorder)
                    #if os(iOS)
                    AgentTerminalPane(model: model, key: key, isVisible: sidePaneOpen && sidePaneMode == .terminal,
                                      onClose: { sidePaneOpen = false })
                    #else
                    AgentTerminalPane(model: model, key: key, onClose: { sidePaneOpen = false })
                    #endif
                }
                .background(Theme.nexAgentCanvas)
                .opacity(sidePaneMode == .terminal ? 1 : 0)
                .allowsHitTesting(sidePaneMode == .terminal)
                .accessibilityHidden(sidePaneMode != .terminal)
            }

            if sidePaneOpen && sidePaneMode == .inspector {
                AgentWorkbenchInspector(
                    model: model,
                    session: session,
                    tab: $inspectorTab,
                    sideChatPrefill: $sideChatPrefill,
                    executionTarget: executionTarget,
                    onClose: { sidePaneOpen = false }
                )
            }

            if sidePaneOpen && sidePaneMode == .file, let paneFile {
                AgentFileViewer(model: model, target: paneFile, onClose: { closeFilePane() })
                    .id(paneFile.id)
                    .background(Theme.nexAgentCanvas)
            }

            if sidePaneOpen && sidePaneMode == .pastedText, let card = previewingPastedCard {
                PastedTextPreviewPane(
                    card: card,
                    surface: .nexAgent,
                    actionsDisabled: sending || takingOver,
                    onShowInInput: {
                        guard !(sending || takingOver) else { return }
                        pastedCardAction = .expand(card.id)
                        previewingPastedCard = nil
                        sidePaneOpen = false
                    },
                    onRemove: {
                        guard !(sending || takingOver) else { return }
                        pastedCardAction = .remove(card.id)
                    },
                    onClose: {
                        previewingPastedCard = nil
                        sidePaneOpen = false
                    }
                )
            }
        }
    }

    #if os(macOS)
    /// `status` replaces the session's own state while it is being started.
    private func macHeader(_ session: CliSession, attach: Bool, teamRuns: [CliTeamRunView], sideCount: Int, status: String? = nil) -> some View {
        let tone = CliSessions.tone(session)
        let metaText = [agentName(session.engine), CliSessions.projectLabel(session), session.gitBranch ?? ""].filter { !$0.isEmpty }.joined(separator: " · ")
        let activeTeamRun = teamRuns.first { $0.status.isLive }
        let visibleActiveWorkers = activeTeamRun?.visibleWorkers ?? []
        let hasVisibleHistoryRuns = teamRuns.contains { $0.id != activeTeamRun?.id && !$0.visibleWorkers.isEmpty }
        let showTeamControl = activeTeamRun != nil || hasVisibleHistoryRuns
        let workerCount = visibleActiveWorkers.count
        let teamDotColor: Color? = activeTeamRun.flatMap { run in
            if run.limitHit != nil || (run.heldCount ?? 0) > 0 || visibleActiveWorkers.contains(where: { $0.status == .waiting }) { return Theme.approval }
            if run.status == .paused { return Theme.approval }
            if visibleActiveWorkers.contains(where: { $0.status.isWorking }) { return Theme.nexAgentAccent }
            return nil
        }

        return VStack(spacing: 0) {
            HStack(spacing: 10) {
                Text(model.displayTitle(for: session))
                    .font(Theme.font(15, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                    .help(metaText)
                AgentEngineIcon(engine: session.engine, tone: tone, size: 20)
                if let branch = session.gitBranch, !branch.isEmpty {
                    Text(branch)
                        .font(Theme.font(11, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .lineLimit(1)
                        .padding(.horizontal, 7).padding(.vertical, 2)
                        .background(Theme.nexAgentInset, in: Capsule())
                }
                Spacer(minLength: 8)
                if tone == .running || tone == .offline || tone == .stopped {
                    CliChip(text: status ?? CliSessions.statusLabel(session), tone: tone)
                }

                if showTeamControl {
                    Button {
                        sessionInfoOpen = false
                        teamPanelOpen.toggle()
                    } label: {
                        HStack(spacing: 5) {
                            LucideIcon(glyph: .network, size: 13)
                            Text(activeTeamRun != nil && workerCount > 0 ? "协作 \(workerCount)" : "协作")
                                .font(Theme.font(12, weight: .medium))
                            if let dot = teamDotColor {
                                Circle().fill(dot).frame(width: 6, height: 6)
                            }
                        }
                        .foregroundStyle(activeTeamRun != nil ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                        .padding(.horizontal, 9).padding(.vertical, 4)
                        .background(teamPanelOpen ? Theme.nexAgentSoft : Theme.nexAgentInset, in: Capsule())
                        .overlay(Capsule().strokeBorder(activeTeamRun != nil ? Theme.nexAgentAccent.opacity(0.3) : Theme.nexAgentBorder))
                    }
                    .buttonStyle(.plain)
                    .popover(isPresented: $teamPanelOpen, arrowEdge: .bottom) {
                        AgentTeamPanel(
                            runs: teamRuns,
                            selectedKey: key,
                            onOpenSession: { next in teamPanelOpen = false; onKeyChange(next) },
                            onPause: { try await model.pauseTeam($0) },
                            onResume: { try await model.resumeTeam($0) },
                            onCancel: { try await model.cancelTeam($0) },
                            onStopWorker: { try await model.stopTeamWorker(runId: $0, workerName: $1) },
                            onRetryWorker: { try await model.retryTeamWorker(runId: $0, workerName: $1) },
                            permissionDetail: { model.permissionDetail($0, $1) },
                            onAnswer: { try await model.answerTeamPermission(key: $0, id: $1, decision: $2) }
                        )
                        .frame(width: 360, height: 420)
                    }
                }

                if sideCount > 0 {
                    Button { openInspector(.sideChats) } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "bubble.left").font(.system(size: 11.5))
                            Text("\(sideCount)").font(Theme.font(11.5, weight: .medium))
                        }
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 8).padding(.vertical, 4)
                        .background(Theme.nexAgentInset, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .help("侧边会话 \(sideCount)")
                }

                if attach {
                    Button {
                        if sidePaneOpen && sidePaneMode == .terminal { sidePaneOpen = false }
                        else { openTerminalPane() }
                    } label: {
                        Image(systemName: "terminal")
                            .font(.system(size: 13))
                            .foregroundStyle(sidePaneOpen && sidePaneMode == .terminal ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                            .frame(width: 28, height: 28)
                            .background(sidePaneOpen && sidePaneMode == .terminal ? Theme.nexAgentSoft : .clear, in: RoundedRectangle(cornerRadius: 7))
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help(sidePaneOpen && sidePaneMode == .terminal ? "收起远程终端" : "打开远程终端")
                    .accessibilityLabel("远程终端")
                }

                if !workspace.bots.isEmpty {
                    Button { forking = true } label: {
                        LucideIcon(glyph: .share, size: 14)
                            .foregroundStyle(Theme.nexAgentMuted)
                            .frame(width: 28, height: 28)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("交给助手")
                    .accessibilityLabel("交给助手")
                }

                if let onOpenFloat = agentOpenFloat, !CliLaunches.isLaunchKey(key), !session.hidden, !model.isArchived(session) {
                    Button { onOpenFloat(key) } label: {
                        Image(systemName: "pip.enter")
                            .font(.system(size: 13.5))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .frame(width: 28, height: 28)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("在悬浮窗中打开")
                    .accessibilityLabel("在悬浮窗中打开")
                }

                Button {
                    teamPanelOpen = false
                    sessionInfoOpen.toggle()
                } label: {
                    Image(systemName: "list.bullet")
                        .font(.system(size: 13.5))
                        .foregroundStyle(sessionInfoOpen ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                        .frame(width: 28, height: 28)
                        .background(sessionInfoOpen ? Theme.nexAgentSoft : .clear, in: RoundedRectangle(cornerRadius: 7))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help(sessionInfoOpen ? "收起 Git 工作区" : "展开 Git 工作区")
                .accessibilityLabel("Git 工作区")
            }
            .workspaceHeaderRow()
            .background(Theme.nexAgentCanvas)
            Divider().overlay(Theme.nexAgentBorder)
        }
    }
    #endif

}

#if os(iOS)
/// The picker is created on demand. Project scans and sorting stay off the streaming render path.
private struct ProjectSessionPicker: View {
    let model: CliAgentsModel
    let current: CliSession
    let choose: (CliSessionKey) -> Void

    private var sessions: [CliSession] {
        let root = CliSessions.projectRoot(current)
        guard root != nil || !current.cwd.isEmpty else { return [current] }
        let removals = model.pendingRemovalKeys
        let peers = model.sessions.filter {
            $0.deviceId == current.deviceId && $0.key != current.key &&
            !model.isDeleted($0) && !model.isArchived($0) && !removals.contains($0.key) &&
            (root != nil ? CliSessions.projectRoot($0) == root : $0.cwd == current.cwd)
        }
        return [current] + peers.sorted {
            $0.lastActivityAt == $1.lastActivityAt ? $0.key < $1.key : $0.lastActivityAt > $1.lastActivityAt
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Image(systemName: "folder")
                Text(CliSessions.projectLabel(current)).lineLimit(1).truncationMode(.middle)
            }
            .font(Theme.font(18, weight: .semibold)).padding(.horizontal, 12).padding(.top, 24)
            PhoneSwitcherList(items: sessions, selected: current.id, prompt: "搜索会话、分支或引擎",
                              matches: { item, term in
                model.displayTitle(for: item).localizedStandardContains(term)
                    || item.gitBranch?.localizedStandardContains(term) == true
                    || item.engine.label.localizedStandardContains(term)
            }) { item in
                let active = item.key == current.key
                Button { choose(item.key) } label: {
                    HStack(spacing: 12) {
                        Circle().fill(item.online ? Theme.success : Theme.offline)
                            .frame(width: 7, height: 7)
                        VStack(alignment: .leading, spacing: 4) {
                            Text(model.displayTitle(for: item)).font(Theme.font(15, weight: .medium)).lineLimit(1)
                            Text(item.engine.label + " · " + (item.online ? item.gitBranch ?? "在线" : "离线"))
                                .font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
                        }
                        Spacer()
                        if active { Image(systemName: "checkmark").font(.subheadline.bold()) }
                    }
                    .padding(.horizontal, 14).frame(minHeight: 62)
                    .background(active ? Theme.secondary : Color.clear, in: RoundedRectangle(cornerRadius: 16))
                    .contentShape(Rectangle())
                }
                .chatPress(.row).accessibilityAddTraits(active ? .isSelected : [])
            }
        }
        .foregroundStyle(Theme.ink).padding(.horizontal, 14)
        .modifier(PhoneWorkspaceSheet())
    }
}
#endif

// MARK: Terminal (with FindBar, OSC 52, Mac shortcuts & Context Menu)

private struct AgentTerminalPane: View {
    let model: CliAgentsModel
    let key: CliSessionKey
    #if os(iOS)
    let isVisible: Bool
    #endif
    var onClose: (() -> Void)? = nil
    @Environment(\.colorScheme) private var colorScheme
    @AppStorage(CliTerminalPrefKeys.theme) private var themeRaw = CliTermThemeID.ink.rawValue
    @AppStorage(CliTerminalPrefKeys.fontSize) private var fontSize = CliTerminalPrefKeys.defaultFontSize
    @AppStorage(CliTerminalPrefKeys.cursorStyle) private var cursorStyleRaw = CliTermCursorStyle.block.rawValue
    @AppStorage(CliTerminalPrefKeys.cursorBlink) private var cursorBlink = true
    @AppStorage(CliTerminalPrefKeys.keyBar) private var showKeyBar = CliTerminalPrefKeys.defaultKeyBar
    @AppStorage(CliTerminalPrefKeys.optionAsMeta) private var optionAsMeta = true
    @AppStorage(CliTerminalPrefKeys.shortcuts) private var shortcutsJSON = ""

    @State private var controller: CliTerminalController?
    @State private var actions = CliTerminalActions()
    @State private var mods = CliTermModifiers()
    @State private var showSettings = false
    @State private var findOpen = false
    @State private var findQuery = ""
    @State private var findCaseSensitive = false
    @State private var findMatches: [CliTermSearchMatch] = []
    @State private var findIndex = 0
    @FocusState private var findFocused: Bool
    @State private var pickingFile = false
    @State private var uploadingText: String?
    @State private var dropping = false
    @State private var pendingPaste: String?
    @State private var toastText: String?
    @State private var toastError = false
    @State private var toastTask: Task<Void, Never>?

    private var inputEnabled: Bool {
        #if os(iOS)
        isVisible && controller?.key == key && controller?.status == .controlling
        #else
        controller?.status == .controlling
        #endif
    }

    private func canSend(to controller: CliTerminalController) -> Bool {
        #if os(iOS)
        guard self.controller === controller, actions.inputEnabled else { return false }
        #endif
        return controller.status == .controlling
    }

    private var style: CliTerminalStyle {
        #if os(iOS)
        let blink = cursorBlink && inputEnabled
        #else
        let blink = cursorBlink
        #endif
        return CliTerminalStyle(
            theme: CliTermThemeID.named(themeRaw),
            fontSize: CGFloat(fontSize),
            cursorStyle: CliTermCursorStyle.named(cursorStyleRaw),
            cursorBlink: blink,
            optionAsMeta: optionAsMeta,
            dark: colorScheme == .dark
        )
    }

    var body: some View {
        let palette = style.palette
        VStack(spacing: 0) {
            if let controller {
                toolbar(controller)
                if findOpen { findBar }
                GeometryReader { proxy in
                    #if os(macOS)
                    CliTerminalView(
                        controller: controller,
                        actions: actions,
                        width: proxy.size.width,
                        control: controller.wantsControl,
                        style: style,
                        transformInput: transformInput,
                        onClipboardCopy: { showToast("已通过终端复制到剪贴板") },
                        onOpenFind: { openFindBar() },
                        onPasteCommand: { pasteClipboard(controller) },
                        onCopyCommand: {
                            if actions.copySelection() { showToast("已复制到剪贴板") }
                        }
                    )
                    .id(ObjectIdentifier(controller))
                    .padding(6)
                    #else
                    CliTerminalView(
                        controller: controller,
                        actions: actions,
                        width: proxy.size.width,
                        control: controller.status == .controlling,
                        inputEnabled: inputEnabled,
                        style: style,
                        transformInput: transformInput,
                        onPinchFontSize: { next in fontSize = Double(next) },
                        onClipboardCopy: { showToast("已通过终端复制到剪贴板") }
                    )
                    .id(ObjectIdentifier(controller))
                    .padding(6)
                    #endif
                }
                .opacity(isStale(controller.status) ? 0.52 : 1)
                .saturation(isStale(controller.status) ? 0.45 : 1)
                .animation(.easeOut(duration: 0.2), value: controller.status)
                .overlay(alignment: .top) {
                    VStack(spacing: 6) {
                        banners(controller)
                    }
                    .padding(8)
                }
                .overlay(alignment: .bottom) {
                    if let toastText {
                        Text(toastText)
                            .font(.caption)
                            .foregroundStyle(.white)
                            .padding(.horizontal, 12).padding(.vertical, 6)
                            .background(toastError ? Theme.danger.opacity(0.95) : SwiftUI.Color.black.opacity(0.84), in: Capsule())
                            .padding(.bottom, 12)
                            .transition(.opacity)
                            .allowsHitTesting(false)
                    }
                }
                .background(SwiftUI.Color(hex: palette.background))
                .overlay {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(dropping ? Theme.nexAgentAccent : (palette.isDark ? SwiftUI.Color.white.opacity(0.08) : Theme.nexAgentBorder), lineWidth: dropping ? 2 : 1)
                }
                .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                .padding(.horizontal, 10)
                .padding(.bottom, showKeyBar ? 6 : 8)
                #if os(macOS)
                .onDrop(of: [.fileURL], isTargeted: $dropping) { providers in
                    handleFileDrop(providers, controller: controller)
                }
                #endif

                if showKeyBar {
                    CliTerminalKeyBar(
                        mods: $mods,
                        disabled: !inputEnabled,
                        isDark: palette.isDark,
                        shortcuts: CliTermShortcuts.decode(shortcutsJSON),
                        onSendKey: { sendKey($0, to: controller) },
                        onSendBare: { sendKey($0, to: controller) },
                        onTypeCommand: { text, run in
                            if canSend(to: controller) { controller.sendText(run ? text + "\r" : text) }
                        },
                        onCopy: {
                            if actions.copySelection() { showToast("已复制到剪贴板") }
                            else { showToast("请先选中终端文本", error: true) }
                        },
                        onPaste: { pasteClipboard(controller) },
                        onPickFile: { pickingFile = true },
                        onOpenSettings: { showSettings = true },
                        onToggleKeyboard: { actions.toggleKeyboard() }
                    )
                    #if os(iOS)
                    .disabled(!inputEnabled)
                    #endif
                    .padding(.horizontal, 10).padding(.bottom, 8)
                }
            } else {
                Text("正在连接").font(.footnote).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .onAppear { create() }
        .onChange(of: model.connected) { _, _ in create() }
        .onChange(of: model.streamRevision) { _, _ in create(replacing: true) }
        #if os(iOS)
        .onChange(of: inputEnabled) { _, enabled in
            if !enabled {
                findFocused = false
                mods = CliTermModifiers()
                pendingPaste = nil
            }
        }
        #endif
        .onChange(of: findQuery) { _, _ in recomputeFind(jumpToLast: true) }
        .onChange(of: findCaseSensitive) { _, _ in recomputeFind(jumpToLast: false) }
        .onDisappear {
            toastTask?.cancel()
            controller?.stop()
            model.attach(nil)
            controller = nil
        }
        .sheet(isPresented: $showSettings) {
            CliTerminalSettingsView()
        }
        .fileImporter(isPresented: $pickingFile, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            guard let controller else { return }
            #if os(iOS)
            guard canSend(to: controller) else { return }
            #endif
            switch result {
            case .failure(let cause): showToast(cause.localizedDescription, error: true)
            case .success(let urls): Task { await uploadURLs(urls, controller: controller) }
            }
        }
        .alert("粘贴多行内容？", isPresented: Binding(get: { pendingPaste != nil }, set: { if !$0 { pendingPaste = nil } })) {
            Button("取消", role: .cancel) { pendingPaste = nil }
            Button("粘贴") {
                if let text = pendingPaste, let controller, canSend(to: controller) {
                    controller.sendInput(CliTermPaste.pasteData(text))
                }
                pendingPaste = nil
            }
        } message: {
            if let text = pendingPaste {
                Text("即将粘贴 \(CliTermPaste.lineCount(text)) 行内容到终端。")
            }
        }
    }

    private func openFindBar() {
        if let sel = actions.selectionText?.trimmingCharacters(in: .whitespacesAndNewlines),
           !sel.isEmpty, !sel.contains("\n"), !sel.contains("\r") {
            findQuery = String(sel.prefix(200))
        }
        findOpen = true
        recomputeFind(jumpToLast: true)
        findFocused = true
    }

    private func recomputeFind(jumpToLast: Bool) {
        findMatches = actions.findMatches(query: findQuery, caseSensitive: findCaseSensitive)
        if findMatches.isEmpty {
            findIndex = 0
        } else if jumpToLast {
            findIndex = findMatches.count - 1
        } else {
            findIndex = min(findIndex, findMatches.count - 1)
        }
    }

    private var findBar: some View {
        let label: String = findQuery.isEmpty ? "" : findMatches.isEmpty ? "无结果" : "\(findIndex + 1)/\(findMatches.count)"
        let currentLine = findMatches.indices.contains(findIndex) ? findMatches[findIndex].lineText : nil
        return VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass").font(.system(size: 11.5)).foregroundStyle(Theme.nexAgentMuted)
                TextField("在终端输出中查找…", text: $findQuery)
                    .textFieldStyle(.plain)
                    .font(Theme.font(12.5))
                    .focused($findFocused)
                    #if os(iOS)
                    .disabled(!inputEnabled)
                    #endif
                    .onSubmit {
                        if !findMatches.isEmpty { findIndex = (findIndex + 1) % findMatches.count }
                    }
                    #if os(macOS)
                    .onExitCommand { findOpen = false; actions.focus() }
                    #endif
                if !label.isEmpty {
                    Text(label).font(.system(size: 11, design: .monospaced)).foregroundStyle(findMatches.isEmpty ? Theme.danger : Theme.nexAgentMuted)
                }
                Button { findCaseSensitive.toggle() } label: {
                    Text("Aa").font(Theme.font(11, weight: .semibold))
                        .foregroundStyle(findCaseSensitive ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                        .padding(.horizontal, 5).padding(.vertical, 2)
                        .background(findCaseSensitive ? Theme.nexAgentSoft : .clear, in: RoundedRectangle(cornerRadius: 4))
                }
                .buttonStyle(.plain)
                .help("区分大小写")
                Button {
                    guard !findMatches.isEmpty else { return }
                    findIndex = (findIndex - 1 + findMatches.count) % findMatches.count
                } label: { Image(systemName: "chevron.up").font(.system(size: 11)) }
                .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted).disabled(findMatches.isEmpty)
                Button {
                    guard !findMatches.isEmpty else { return }
                    findIndex = (findIndex + 1) % findMatches.count
                } label: { Image(systemName: "chevron.down").font(.system(size: 11)) }
                .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted).disabled(findMatches.isEmpty)
                Button { findOpen = false; actions.focus() } label: {
                    Image(systemName: "xmark").font(.system(size: 11))
                }
                .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted)
            }
            if let currentLine {
                HStack(spacing: 6) {
                    Text(currentLine).font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.nexAgentInk).lineLimit(1).truncationMode(.middle)
                    Spacer(minLength: 4)
                    Button("复制行") {
                        #if os(macOS)
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(currentLine, forType: .string)
                        #else
                        UIPasteboard.general.string = currentLine
                        #endif
                        showToast("已复制匹配行")
                    }
                    .buttonStyle(.plain).font(Theme.font(10.5, weight: .medium)).foregroundStyle(Theme.nexAgentAccent)
                }
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 6)
        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.nexAgentBorder))
        .padding(.horizontal, 10).padding(.bottom, 6)
    }

    private func create(replacing: Bool = false) {
        guard replacing || controller == nil else { return }
        #if os(iOS)
        let mode = model.preferredTerminalMode(for: key)
        #else
        let mode: CliTermMode = controller?.wantsControl == false ? .observe : .control
        #endif
        if replacing {
            controller?.stop()
            model.attach(nil)
            controller = nil
        }
        guard let made = model.makeTerminal(key: key, mode: mode) else { return }
        controller = made
        model.attach(made)
    }

    private func isStale(_ status: CliTermStatus) -> Bool {
        status == .reconnecting || status == .closed
    }

    private func statusColor(_ status: CliTermStatus) -> SwiftUI.Color {
        switch status {
        case .controlling: Theme.success
        case .observing: Theme.brand
        case .connecting, .reconnecting: Theme.approval
        case .closed: Theme.danger
        }
    }

    private func toolbar(_ controller: CliTerminalController) -> some View {
        let mode = Binding<CliTermMode>(get: { controller.wantsControl ? .control : .observe }, set: { choice in
            #if os(iOS)
            model.setPreferredTerminalMode(choice, for: key)
            #endif
            controller.setMode(choice)
        })
        let status = controller.status
        let dims = controller.state.cols > 0 && controller.state.rows > 0 ? "\(controller.state.cols)×\(controller.state.rows)" : ""
        let tabs = PillTabs(items: [CliTermMode.control, .observe], title: { $0 == .control ? "控制" : "只看" }, selection: mode)
            .frame(maxWidth: 112)
        let info = HStack(spacing: 5) {
            Circle().fill(statusColor(status)).frame(width: 7, height: 7)
            Text(status.text).font(.caption).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
            if !dims.isEmpty {
                Text(dims).font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.nexAgentMuted.opacity(0.85))
                    .lineLimit(1)
            }
        }
        let tools = HStack(spacing: 3) {
            toolbarIcon("magnifyingglass", label: "查找 (⌘F)", active: findOpen) {
                if findOpen {
                    findOpen = false
                    actions.focus()
                } else {
                    openFindBar()
                }
            }
            #if os(iOS)
            .disabled(!inputEnabled && !findOpen)
            #endif
            toolbarIcon("keyboard", label: showKeyBar ? "隐藏快捷键栏" : "显示快捷键栏", active: showKeyBar) {
                showKeyBar.toggle()
            }
            #if os(iOS)
            .disabled(!inputEnabled)
            #endif
            toolbarIcon("slider.horizontal.3", label: "终端设置", active: showSettings) {
                showSettings = true
            }
            toolbarIcon("arrow.clockwise", label: "重新连接", active: false) {
                controller.reconnect()
            }
        }
        #if os(iOS)
        return ViewThatFits(in: .horizontal) {
            HStack(spacing: 4) {
                tabs
                info.fixedSize()
                Spacer(minLength: 0)
                tools
            }
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 2) {
                    tabs
                    Spacer(minLength: 0)
                    tools
                }
                info
            }
        }
        .padding(.horizontal, 8).padding(.vertical, 3)
        #else
        return HStack(spacing: 8) {
            tabs
            info
            Spacer(minLength: 4)
            tools
        }
        .padding(.horizontal, 10).padding(.vertical, 7)
        #endif
    }

    private func toolbarIcon(_ symbol: String, label: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(active ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                .frame(width: 28, height: 28)
                .background(active ? Theme.nexAgentSoft : SwiftUI.Color.clear, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .contentShape(Rectangle())
        }
        .chatPress(.icon)
        .help(label)
        .accessibilityLabel(label)
    }

    @ViewBuilder
    private func banners(_ controller: CliTerminalController) -> some View {
        let status = controller.status
        if status == .reconnecting {
            bannerRow("正在重新连接…", tone: .warn, button: "立即重试") { controller.reconnect() }
        }
        if status == .closed {
            let reason = controller.state.errorCode.flatMap { CliErrorText.byCode[$0] } ?? CliTermState.closeReasonText(controller.state.reason)
            bannerRow(reason.isEmpty ? "终端已断开" : reason, tone: .danger, button: "重新连接") { controller.reconnect() }
        }
        if status == .observing && controller.controlDeclined {
            bannerRow("暂未取得终端控制权", tone: .warn, button: "重新接管") {
                #if os(iOS)
                model.setPreferredTerminalMode(.control, for: key)
                #endif
                controller.reconnect(mode: .control)
            }
        }
        if let uploadingText {
            bannerRow(uploadingText, tone: .info, button: nil, action: nil)
        }
    }

    private enum BannerTone { case info, warn, danger }

    private func bannerRow(_ text: String, tone: BannerTone, button: String?, action: (() -> Void)?) -> some View {
        HStack(spacing: 8) {
            Text(text)
                .font(.caption)
                .foregroundStyle(tone == .danger ? Theme.danger : Theme.nexAgentInk)
                .lineLimit(1)
            Spacer(minLength: 4)
            if let button, let action {
                Button(button, action: action)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(Theme.onInk)
                    .padding(.horizontal, 9).padding(.vertical, 4)
                    .background(Theme.nexAgentSolid, in: RoundedRectangle(cornerRadius: ToneRadius.sm, style: .continuous))
                    .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 6)
        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .strokeBorder(tone == .danger ? Theme.danger.opacity(0.45) : tone == .warn ? Theme.approval.opacity(0.45) : Theme.nexAgentBorder)
        )
        .shadow(color: .black.opacity(0.18), radius: 8, y: 3)
    }

    private func sendKey(_ keyName: String, to controller: CliTerminalController) {
        guard canSend(to: controller) else { return }
        controller.sendKey(keyName, appCursor: actions.isAppCursor)
    }

    private func transformInput(_ raw: Data, _ appCursor: Bool) -> Data {
        guard mods.active else { return raw }
        if let keyName = CliTermKeyEncoder.keyName(for: raw),
           let encoded = CliTermKeyEncoder.encode(mods.apply(keyName), appCursor: appCursor) {
            mods.pressed()
            return encoded
        }
        if let str = String(data: raw, encoding: .utf8), str.count == 1, let ch = str.first {
            let mapped = mods.typed(ch)
            mods.pressed()
            if let key = mapped.key, let encoded = CliTermKeyEncoder.encode(key, appCursor: appCursor) { return encoded }
            if let text = mapped.text { return Data(text.utf8) }
        }
        return raw
    }

    private func pasteClipboard(_ controller: CliTerminalController) {
        guard canSend(to: controller) else {
            showToast("请先切换到控制模式", error: true)
            return
        }
        #if os(macOS)
        let pb = NSPasteboard.general
        if let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL], !urls.isEmpty {
            Task { await uploadURLs(urls, controller: controller) }
            return
        }
        if let text = pb.string(forType: .string), !text.isEmpty {
            submitPaste(text, controller: controller)
            return
        }
        if let png = pb.data(forType: .png) {
            Task { await uploadData([(name: "image.png", data: png)], controller: controller) }
            return
        }
        if let tiff = pb.data(forType: .tiff),
           let png = NSBitmapImageRep(data: tiff)?.representation(using: .png, properties: [:]) {
            Task { await uploadData([(name: "image.png", data: png)], controller: controller) }
            return
        }
        #else
        if let text = UIPasteboard.general.string, !text.isEmpty {
            submitPaste(text, controller: controller)
            return
        }
        if let img = UIPasteboard.general.image?.pngData() {
            Task { await uploadData([(name: "image.png", data: img)], controller: controller) }
            return
        }
        #endif
        showToast("剪贴板为空", error: true)
    }

    private func submitPaste(_ text: String, controller: CliTerminalController) {
        if CliTermPaste.lineCount(text) > 1 {
            pendingPaste = text
        } else {
            controller.sendInput(CliTermPaste.pasteData(text))
        }
    }

    #if os(macOS)
    private func handleFileDrop(_ providers: [NSItemProvider], controller: CliTerminalController) -> Bool {
        let matching = providers.filter { $0.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) }
        guard !matching.isEmpty else { return false }
        let expected = matching.count
        let (stream, continuation) = AsyncStream<URL?>.makeStream()
        for provider in matching {
            provider.loadItem(forTypeIdentifier: UTType.fileURL.identifier, options: nil) { item, _ in
                if let data = item as? Data, let url = URL(dataRepresentation: data, relativeTo: nil) {
                    continuation.yield(url)
                } else if let url = item as? URL {
                    continuation.yield(url)
                } else {
                    continuation.yield(nil)
                }
            }
        }
        Task { @MainActor in
            var urls: [URL] = []
            var seen = 0
            for await url in stream {
                if let url { urls.append(url) }
                seen += 1
                if seen >= expected { break }
            }
            continuation.finish()
            if !urls.isEmpty { await uploadURLs(urls, controller: controller) }
        }
        return true
    }
    #endif

    private func uploadURLs(_ urls: [URL], controller: CliTerminalController) async {
        var files: [(name: String, data: Data)] = []
        for url in urls {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            if let values = try? url.resourceValues(forKeys: [.isDirectoryKey, .fileSizeKey]) {
                if values.isDirectory == true { showToast("不支持直接上传文件夹", error: true); continue }
                if let size = values.fileSize, size > CoreClient.cliMaxAttachBytes { showToast("附件不能超过 8 MB", error: true); continue }
            }
            guard let data = try? Data(contentsOf: url, options: .mappedIfSafe), !data.isEmpty else {
                showToast("无法读取文件 \(url.lastPathComponent)", error: true)
                continue
            }
            files.append((name: url.lastPathComponent, data: data))
        }
        if !files.isEmpty { await uploadData(files, controller: controller) }
    }

    private func uploadData(_ files: [(name: String, data: Data)], controller: CliTerminalController) async {
        guard canSend(to: controller) else { showToast("请先切换到控制模式再上传文件", error: true); return }
        uploadingText = files.count == 1 ? "正在上传 \(files[0].name)…" : "正在上传 \(files[0].name) 等 \(files.count) 个文件…"
        defer { uploadingText = nil }
        var paths: [String] = []
        for file in files {
            do {
                let remotePath = try await model.attachTerminalFile(key, name: file.name, data: file.data)
                paths.append(remotePath)
            } catch {
                showToast("\(file.name) 上传失败：\(CliErrorText.text(for: error))", error: true)
            }
        }
        guard !paths.isEmpty else { return }
        guard canSend(to: controller) else { showToast("终端控制已结束，文件未填入", error: true); return }
        controller.sendInput(CliTermPaste.pasteData(CliTermPaste.pastedPaths(paths)))
    }

    private func showToast(_ text: String, error: Bool = false) {
        toastTask?.cancel()
        toastText = text
        toastError = error
        toastTask = Task {
            try? await Task.sleep(for: .seconds(2.4))
            guard !Task.isCancelled else { return }
            toastText = nil
        }
    }
}

// MARK: Transcript

struct AgentGuide: Equatable {
    let key: CliSessionKey
    let entry: CliQueuedEntry
    var id: String { entry.id }
    var text: String { entry.text }
    let at: Int
    let known: Set<String>
    let tail: CliItem?
    var continued: CliItem?
    var deliveryStatus = "claimed"

    static func preview(_ turn: CliConversationTurn?, _ guides: [Self]) -> String? {
        guard let turn, let text = turn.preview else { return nil }
        for guide in guides {
            if let tail = guide.continued ?? guide.tail, tail.turnId == turn.id,
               tail.text.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix(text) { return nil }
        }
        return text
    }

    static func capture(_ turn: CliConversationTurn?, id: String, at: Int, guides: [Self]) -> CliItem? {
        guard let turn, turn.showsProgress else { return nil }
        let segment = turn.items.suffix(from: (turn.items.lastIndex { $0.kind == .user } ?? -1) + 1)
        if let reply = segment.last(where: { $0.kind == .assistant && $0.replyPhase != "artifact" }) {
            return reply.replyPhase == nil ? reply : nil
        }
        guard turn.localDetails == nil, let text = preview(turn, guides) else { return nil }
        return CliItem(id: "guide-preview:" + id, ts: at, kind: .assistant, text: text, turnId: turn.id)
    }

    static func timeline(_ items: [CliItem], _ guides: [Self], turns: [CliConversationTurn]) -> [CliItem] {
        guard let first = guides.first else { return items }
        // A later operation can move the provisional reply into execution details.
        // Restore the longest captured prefix once, then split it at each guide below.
        let firstUser = items.firstIndex { $0.kind == .user && first.known.contains($0.id) } ?? 0
        let history = Set(items.prefix(firstUser).map(\.id))
        var sources = items
        for guide in guides.reversed() {
            guard var tail = guide.continued ?? guide.tail, !sources.contains(where: { $0.id == tail.id }),
                  let turn = turns.first(where: { $0.id == tail.turnId }) else { continue }
            if let recorded = sources.firstIndex(where: {
                $0.turnId == turn.id && $0.kind == .assistant && $0.replyPhase != "artifact"
                    && $0.text == tail.text && !guide.known.contains($0.id)
            }) {
                if sources[recorded].replyPhase == nil { sources[recorded].id = tail.id }
                continue
            }
            let index = sources.lastIndex { guide.known.contains($0.id) } ?? -1
            tail.turnInfo = nil
            sources.insert(tail, at: index + 1)
        }
        var echoes = Set<String>()
        var rows: [(item: CliItem, rank: Int)] = []
        for (index, guide) in guides.enumerated() {
            let text = CliQueuedEntry.echoText(guide.text)
            let echo = items.first { $0.kind == .user && !history.contains($0.id) && !guide.known.contains($0.id) && !echoes.contains($0.id)
                && !$0.id.hasPrefix("pending:") && CliQueuedEntry.echoText($0.text) == text }
            if let echo { echoes.insert(echo.id) }
            var row = echo ?? CliItem(id: "guide:" + guide.id, ts: guide.at, kind: .user, text: guide.text)
            row.id = "guide:" + guide.id
            row.ts = guide.at
            row.queued = false
            rows.append((row, 2 * index + 1))
        }
        for item in sources where !echoes.contains(item.id) {
            var rank = history.contains(item.id) ? 0 : 2 * (guides.firstIndex { $0.known.contains(item.id) || $0.tail?.id == item.id } ?? guides.count)
            guard item.kind == .assistant else { rows.append((item, rank)); continue }
            var prefix = ""
            var id = item.id
            var startAt = Int.min
            for (index, guide) in guides.enumerated() {
                guard let tail = guide.tail, tail.id == item.id else { continue }
                var part = tail
                if tail.text.hasPrefix(prefix) { part.text = String(tail.text.dropFirst(prefix.count)) }
                if !part.text.isEmpty {
                    part.id = id
                    part.ts = min(guide.at, max(startAt, tail.ts))
                    rows.append((part, rank))
                }
                prefix = tail.text
                id = "after-guide:" + guide.id
                startAt = guide.at
                rank = 2 * index + 2
            }
            if prefix.isEmpty { rows.append((item, rank)) }
            else if !prefix.hasPrefix(item.text) {
                var part = item
                part.id = id
                part.ts = max(item.ts, startAt)
                if item.text.hasPrefix(prefix) { part.text = String(item.text.dropFirst(prefix.count)) }
                rows.append((part, rank))
            }
        }
        // Keep native order between guide clicks, independently of the device clock.
        return rows.sorted { $0.rank < $1.rank }.map(\.item)
    }
}

/// One view-local snapshot. Rows contain only values, so a hit cannot capture a
/// stale execution callback, editor, translation verdict or selection binding.
@MainActor final class AgentPresentationCache {
    struct Footer: Equatable {
        let pages: [String]
        let duration: String?
        let target: CliAgentsModel.ExecutionTarget?
    }

    // Array copy-on-write during a tail replacement copies references, not every
    // historical CliBlock and queue payload. Published rows are immutable.
    final class DisplayRow: Identifiable, Equatable, Sendable {
        let id: String
        let byline: Bool
        let ts: Int?
        let block: CliBlock?
        let footer: Footer?
        let queuedEntry: CliQueuedEntry?
        let editingRevision: Bool
        let teamDispatch: CliTeamWorkerView?
        var queuedMessage: AgentQueuedMessage? { queuedEntry.map(AgentQueuedMessage.init) }

        init(id: String, byline: Bool, ts: Int?, block: CliBlock?, footer: Footer? = nil,
             queuedEntry: CliQueuedEntry? = nil, editingRevision: Bool = false,
             teamDispatch: CliTeamWorkerView? = nil) {
            self.id = id
            self.byline = byline
            self.ts = ts
            self.block = block
            self.footer = footer
            self.queuedEntry = queuedEntry
            self.editingRevision = editingRevision
            self.teamDispatch = teamDispatch
        }

        static func == (lhs: DisplayRow, rhs: DisplayRow) -> Bool {
            lhs === rhs || (lhs.id == rhs.id && lhs.byline == rhs.byline && lhs.ts == rhs.ts &&
                lhs.block == rhs.block && lhs.footer == rhs.footer && lhs.queuedEntry == rhs.queuedEntry &&
                lhs.editingRevision == rhs.editingRevision && lhs.teamDispatch == rhs.teamDispatch)
        }
    }

    struct Presentation {
        var rows: [DisplayRow]
        var queuedRows: [DisplayRow]?
        let turns: [AgentTimelineTurn]
        let turnIndices: [String: Int]
        let target: AgentRevisionTarget?
        let conclusions: Set<String>
        let translatable: Set<String>
        let seenAssistant: Bool
        var last: CliConversationTurn?
    }

    private struct Context: Equatable {
        let owner: ObjectIdentifier
        let key: CliSessionKey
        let epoch: Int
        let view: String?
        let loaded: Bool
        let state: CliSessionState
        let active: Bool
        let running: Bool
        let pendingCodexTurn: Bool
        let direct: [AgentPendingSend]
        let guides: [AgentGuide]
        let entries: [CliQueuedEntry]
        let anchors: [String: CliAgentsModel.QueueAnchor]
        let more: Bool
        let runs: [CliTeamRunView]
    }

    private let timelineCache = AgentTimelineCache()
    private var context: Context?
    private var items: [CliItem] = []
    private var cached: Presentation?

    func presentation(_ t: CliAgentsModel.Transcript, owner: ObjectIdentifier, session: CliSession,
                      active: Bool, running: Bool, pendingCodexTurn: Bool, direct: [AgentPendingSend],
                      guides: [AgentGuide], entries: [CliQueuedEntry], anchors: [String: CliAgentsModel.QueueAnchor],
                      runs: [CliTeamRunView] = []) -> Presentation {
        let input = Context(owner: owner, key: session.key, epoch: t.epoch, view: t.view, loaded: t.loaded,
                            state: session.state, active: active, running: running, pendingCodexTurn: pendingCodexTurn,
                            direct: direct, guides: guides, entries: entries, anchors: anchors, more: t.more, runs: runs)
        if input == context, let cached {
            // Equal arrays normally share storage. Check the tail first on streaming frames.
            if items.last == t.items.last, items == t.items { return cached }
            if let updated = updatingReply(cached, items: t.items, context: input) {
                items = t.items
                self.cached = updated
                return updated
            }
        }
        let result = build(t, session: session, context: input)
        context = input
        items = t.items
        cached = result
        return result
    }

    private func updatingReply(_ prior: Presentation, items next: [CliItem], context: Context) -> Presentation? {
        // Guides split text into independently identified rows. A timestamp change
        // can also move an inline echo across the fresh-item threshold.
        guard let last = prior.last, let old = items.last,
              !context.guides.contains(where: { ($0.continued ?? $0.tail)?.turnId == last.id || $0.tail?.id == old.id }),
              let turn = CliTranscript.updatedLiveReply(last, previous: items, items: next, active: context.active),
              let reply = turn.items.last, let tail = prior.rows.last(where: { $0.teamDispatch == nil }),
              tail.id == reply.id,
              case .assistant = tail.block else { return nil }
        if old.ts != reply.ts, !context.runs.isEmpty || context.direct.contains(where: { $0.isFreshItem(old) != $0.isFreshItem(reply) }) {
            return nil
        }
        var result = prior
        let replacement = DisplayRow(id: reply.id, byline: tail.byline, ts: reply.ts > 0 ? reply.ts : nil,
                                     block: .assistant(reply), footer: context.loaded ? footer(for: turn, context: context) : nil)
        func replace(in rows: inout [DisplayRow]) {
            guard let index = rows.lastIndex(where: { $0.id == reply.id }) else { return }
            rows[index] = replacement
            if let first = turn.items.first, first.kind == .assistant, first.id != reply.id,
               first.turnInfo != last.items.first?.turnInfo,
               let header = rows.lastIndex(where: { $0.id == first.id }) {
                let row = rows[header]
                rows[header] = DisplayRow(id: row.id, byline: row.byline, ts: row.ts, block: .assistant(first), footer: row.footer)
            }
        }
        replace(in: &result.rows)
        if var queued = prior.queuedRows {
            if old.ts == reply.ts {
                replace(in: &queued)
                result.queuedRows = queued
            } else {
                result.queuedRows = rowsWithQueue(result.rows, items: next, context: context)
            }
        }
        result.last = turn
        return result
    }

    private func footer(for turn: CliConversationTurn, context: Context) -> Footer? {
        let pages = AgentFileTools.pages(for: turn)
        let canOpen = !turn.showsProgress && turn.info.hasDetails
        let duration = CliTranscript.formatWorkDuration(turn.info.durationMs)
        guard !pages.isEmpty || canOpen || (turn.conclusion != nil && duration != nil) else { return nil }
        let target = CliAgentsModel.ExecutionTarget(key: context.key, turnId: turn.id, epoch: context.epoch)
        return Footer(pages: pages, duration: duration, target: canOpen ? target : nil)
    }

    private func build(_ t: CliAgentsModel.Transcript, session: CliSession, context: Context) -> Presentation {
        let turns = CliTranscript.conversation(t.items, active: context.active)
        let target = AgentRevisionTarget(session: session, transcript: t, last: turns.last)
        var timeline: [CliItem] = []
        var footers: [String: Footer] = [:]
        var conclusions = Set<String>()
        for turn in turns {
            timeline.append(contentsOf: turn.items)
            guard t.loaded else { continue }
            let conclusion = turn.conclusion
            if let conclusion, !turn.showsProgress, conclusion.id != turn.info.provisionalId {
                conclusions.insert(conclusion.id)
            }
            if context.pendingCodexTurn && turn.id == turns.last?.id && conclusion == nil { continue }
            guard let footer = footer(for: turn, context: context) else { continue }
            let anchor = conclusion?.id ?? "footer:" + turn.id
            footers[anchor] = footer
            if conclusion == nil {
                // No answer to attach to (e.g. interruption or a file-only delivery).
                timeline.append(CliItem(id: anchor, ts: turn.info.endedAt ?? turn.items.last?.ts ?? turn.info.startedAt,
                                        kind: .turn, turnId: turn.id))
            }
        }
        for entry in context.direct where entry.inlineIn(t.items) {
            let synthetic = CliItem(id: "pending:" + entry.id.uuidString, ts: entry.at, kind: .user, text: entry.text)
            timeline.insert(synthetic, at: entry.insertIndex(in: timeline) ?? timeline.count)
        }
        timeline = AgentGuide.timeline(timeline, context.guides, turns: turns)
        var rows: [DisplayRow] = []
        var seenAssistant = false
        var currentTurn: String?
        var userBlocks: [CliBlock] = []
        let eligibleDispatches: [CliTeamWorkerView] = {
            let runs = context.runs
            guard !runs.isEmpty else { return [] }
            var seen = Set<String>()
            var out: [CliTeamWorkerView] = []
            for run in runs {
                for worker in run.visibleWorkers where worker.createdAt > 0 && seen.insert(worker.id).inserted {
                    out.append(worker)
                }
            }
            let sorted = out.sorted { $0.createdAt == $1.createdAt ? $0.id < $1.id : $0.createdAt < $1.createdAt }
            guard t.more, let firstTs = timeline.first(where: { $0.ts > 0 })?.ts else { return sorted }
            return sorted.filter { $0.createdAt >= firstTs }
        }()
        var dispatchIndex = 0
        func flushDispatches(before untilTs: Int?) {
            while dispatchIndex < eligibleDispatches.count {
                let worker = eligibleDispatches[dispatchIndex]
                if let untilTs, worker.createdAt >= untilTs { break }
                rows.append(DisplayRow(id: "team-dispatch:" + worker.id, byline: false, ts: worker.createdAt,
                                       block: nil, teamDispatch: worker))
                dispatchIndex += 1
            }
        }
        for item in timeline {
            if currentTurn != item.turnId {
                if item.ts > 0 { flushDispatches(before: item.ts) }
                currentTurn = item.turnId
                seenAssistant = false
            }
            let footer = footers[item.id]
            if item.kind == .turn {
                rows.append(DisplayRow(id: item.id, byline: false, ts: item.ts, block: nil, footer: footer))
                continue
            }
            guard var block = CliTranscript.group([item]).first else { continue }
            if case .user(var prompt) = block {
                // Revision and preview belong to the turn. They change on every chunk
                // even when the prompt, its attachments and its edit target do not.
                prompt.turnInfo = nil
                block = .user(prompt)
                seenAssistant = false
                userBlocks.append(block)
            }
            let byline = item.kind == .assistant && !seenAssistant
            if item.kind == .assistant { seenAssistant = true }
            rows.append(DisplayRow(id: block.id, byline: byline, ts: item.ts > 0 ? item.ts : nil,
                                   block: block, footer: footer))
        }
        flushDispatches(before: nil)
        let queuedRows = rowsWithQueue(rows, items: t.items, context: context)
        let translatable = t.loaded ? CliTranscript.translatableReplies(t.items, running: context.running) : []
        let resolvedTurns = timelineCache.resolve(from: userBlocks)
        return Presentation(rows: rows, queuedRows: queuedRows, turns: resolvedTurns.turns,
                            turnIndices: resolvedTurns.indices, target: target, conclusions: conclusions,
                            translatable: translatable,
                            seenAssistant: seenAssistant && currentTurn == turns.last?.id, last: turns.last)
    }

    private func rowsWithQueue(_ rows: [DisplayRow], items: [CliItem], context: Context) -> [DisplayRow]? {
        let anchors = context.anchors
        let entries = context.entries.filter {
            !$0.isHiddenInQueue && ($0.revisesMessageId == nil || $0.status == "pending" || $0.status == "failed")
        }
        guard !anchors.isEmpty || entries.contains(where: {
            $0.delivery == nil && ($0.status == "sent" || $0.status == "confirmed")
        }) else { return nil }
        let guided = Set(context.guides.map(\.id))
        var matchedEchoes = Set<String>()
        var replacedRows = Set<String>()
        var messages: [AgentQueuedMessage] = []
        let liveIDs = Set(entries.map(\.id))
        var candidates = entries + anchors.values.filter { !liveIDs.contains($0.entry.id) }.map(\.entry)
        var deliveredBlocks: [String: CliBlock] = [:]
        candidates.sort { ($0.seq ?? Int.max, $0.createdAt ?? Int.max) < ($1.seq ?? Int.max, $1.createdAt ?? Int.max) }
        let users = rows.compactMap { row -> CliItem? in
            guard case .user(let item) = row.block, !item.id.hasPrefix("guide:"), !item.id.hasPrefix("pending:") else { return nil }
            return item
        }
        let nativeUsers = Dictionary(grouping: users) { CliQueuedEntry.echoText($0.text) }
        for entry in candidates {
            guard !guided.contains(entry.id) else { continue }
            let anchor = anchors[entry.id]
            // Older queue snapshots have no delivery kind. For typed entries only
            // render a queue handoff observed here, never direct sends or team mail.
            if let delivery = entry.delivery, delivery != "queue" || anchor == nil { continue }
            let detached = !liveIDs.contains(entry.id)
            let delivered = entry.status == "sent" || entry.status == "confirmed" || (detached && anchor != nil && entry.status == "claimed")
            guard delivered else { continue }
            let message = AgentQueuedMessage(entry)
            if var echo = nativeUsers[CliQueuedEntry.echoText(entry.text)]?.first(where: { item in
                   guard !matchedEchoes.contains(item.id), anchor?.priorEchoIDs.contains(item.id) != true else { return false }
                   if item.id == entry.id { return true }
                   guard let at = entry.createdAt else { return false }
                   return item.ts >= at
               }) {
                matchedEchoes.insert(echo.id)
                replacedRows.insert(echo.id)
                echo.queued = false
                deliveredBlocks[message.id] = .user(echo)
            }
            messages.append(message)
        }
        guard !messages.isEmpty else { return nil }
        messages.sort { ($0.at, $0.entry?.seq ?? Int.max) < ($1.at, $1.entry?.seq ?? Int.max) }
        var result: [DisplayRow] = []
        var cursor = 0
        func appendMessages(before ts: Int?) {
            while cursor < messages.count, ts.map({ messages[cursor].at < $0 }) ?? true {
                let message = messages[cursor]
                let block = deliveredBlocks[message.id]
                let row = DisplayRow(id: message.id, byline: false, ts: message.at,
                                     block: block, queuedEntry: block == nil ? message.entry : nil)
                result.append(row)
                cursor += 1
            }
        }
        let noticeTimes = Dictionary(items.filter { $0.kind == .notice || $0.kind == .turn }.map { ($0.id, $0.ts) }, uniquingKeysWith: { _, last in last })
        for row in rows {
            if !replacedRows.contains(row.id) {
                if let ts = row.ts ?? noticeTimes[row.id] { appendMessages(before: ts) }
                result.append(row)
            }
        }
        appendMessages(before: nil)
        return result
    }
}

/// Non-observable reference box so scrolling visibility updates do not re-evaluate `AgentTranscript.body`
/// (the active turn lives in `AgentActiveTurn`, which only the timeline rail observes).
private final class AgentVisibleTurnsBox {
    var ids: Set<String> = []
}

private struct AgentTranscript: View {
    let model: CliAgentsModel
    let session: CliSession
    private var key: CliSessionKey { session.key }
    let openExecution: (CliAgentsModel.ExecutionTarget) -> Void
    let executionVisible: Bool
    @Binding var sessionGuides: [AgentGuide]
    private var guides: [AgentGuide] { sessionGuides.filter { $0.key == key } }
    @Binding var editing: CliQueuedEntry?
    @Binding var sending: Bool
    @State private var editedText = ""
    @State private var queueError = ""
    var engine: CliEngine = .claude
    var active = false
    var running = false
    var working: String?
    var suppressWaiting = false
    @Binding var pending: [AgentPendingSend]
    @Binding var revision: AgentRevision?
    @State private var selectedMessageID: String?
    @State private var settledWaitID: String?
    @State private var lastRegenerated: AgentRevisionTarget?
    var onSelectSession: ((CliSessionKey) -> Void)?
    var branching = false
    var branch: ((String) -> Void)?
    let iosFocusBridge: IOSKeyboardDismissBridge
    var iosKeyboardDismissBlocked = false
    @State private var follow = TranscriptFollow()
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    private var followPaused: Bool { editing != nil || revision != nil || selectedMessageID != nil }
    @State private var visibleTurns = AgentVisibleTurnsBox()
    @State private var presentationCache = AgentPresentationCache()
    private typealias Presentation = AgentPresentationCache.Presentation
    private typealias DisplayRow = AgentPresentationCache.DisplayRow
    @State private var initialScrollSettled = false
    /// Read only by the timeline rail; keeping it out of this view's state stops scrolling from rebuilding the transcript.
    @State private var activeTurn = AgentActiveTurn()
    @State private var flashTurnID: String?
    @State private var flashTask: Task<Void, Never>?
    @State private var imageGallery: AgentImageGallerySelection?
    #if os(macOS)
    @Environment(\.controlActiveState) private var controlActiveState
    @State private var findOpen = false
    @State private var findQuery = ""
    @State private var findFocusTick = 0
    @State private var findSelectedID: String?
    @State private var findNavTick = 0
    #endif
    #if os(macOS)
    private static let turnSpacing: CGFloat = 18
    private static let padH: CGFloat = 24
    private static let padV: CGFloat = 16
    private static let timelineTrailingInset: CGFloat = 10
    private static func trailingPad(hasTimeline: Bool) -> CGFloat { padH }
    #else
    private static let turnSpacing: CGFloat = 14
    private static let padH: CGFloat = 16
    private static let padV: CGFloat = 12
    private static let timelineTrailingInset: CGFloat = 2
    private static func trailingPad(hasTimeline: Bool) -> CGFloat { hasTimeline ? 26 : padH }
    #endif

    #if os(iOS)
    private var canDismissKeyboard: Bool {
        revision == nil && !iosKeyboardDismissBlocked
    }
    #endif

    var body: some View {
        let t = model.transcript(key)
        let direct = pending.filter { !$0.queueSubmission }
        let sent = direct.filter { $0.waiting(in: t.items) }
        let queue = model.queues[key]
        let echo = model.echoes[key].flatMap { launch in
            let recorded = t.items.contains { $0.kind == .user || (launch.nativeQueued && AgentPendingSend.isAgentRecord($0)) }
            return recorded ? nil : launch
        }
        let uploading = sent.contains(where: \.uploading)
        let waitID = direct.last?.id.uuidString ?? (model.echoes[key] == nil ? nil : key)
        let suspended = suppressWaiting || !session.online || session.state == .waiting || !pendingRequests.isEmpty
            || (session.state == .stopped && !sending && echo == nil)
        let waitingForReply = direct.last?.awaitingAgent(in: t.items, engine: engine)
            ?? (waitID != nil && !t.items.contains { AgentPendingSend.endsLocalWait($0, engine: engine) })
        let settledID = suspended || !waitingForReply ? waitID : nil
        let waiting = waitID != nil && waitID != settledWaitID && settledID == nil
        // Leave the previous turn's footer intact until this send has its own records.
        let newTail = t.items.last.map { direct.last?.known.contains($0.id) != true } ?? false
        let display = presentationCache.presentation(
            t, owner: ObjectIdentifier(model), session: session, active: active, running: running,
            pendingCodexTurn: engine == .codex && waiting && newTail, direct: direct, guides: guides,
            entries: queue?.entries ?? [], anchors: model.queueAnchors[key] ?? [:],
            runs: model.teamIndex.runsByLead[key] ?? [])
        let live = t.loaded && display.last?.showsProgress == true ? display.last : nil
        let displayList = displayRows(display.queuedRows ?? display.rows, epoch: t.epoch)
        let revisable = sent.isEmpty && echo == nil ? availableTarget(display.target, for: session) : nil
        let timelineTurns = display.turns
        let translatable = display.translatable
        let awaiting = waiting && live == nil
        let working: String? = { () -> String? in
            guard !suspended, !uploading, queue?.compactEntry?.status != "claimed" else { return nil }
            if awaiting { return engine == .codex ? "输出中" : "等待回复" }
            guard session.state != .stopped else { return nil }
            if let live {
                if let activity = live.info.activity, !activity.isEmpty { return activity }
                // Never use the raw command, tool arguments, stdout or thinking as a status label.
                if let details = live.localDetails,
                   let tool = details.last(where: { (item: CliItem) in item.kind == .tool && item.status == .running }) {
                    return AgentToolKind.classify(tool.name).liveLabel
                }
                return engine == .codex ? "输出中" : "正在思考"
            }
            guard display.last == nil, let label = self.working else { return nil }
            return engine == .codex ? "输出中" : label
        }()
        let liveTarget = live.map { CliAgentsModel.ExecutionTarget(key: key, turnId: $0.id, epoch: t.epoch) }
        let progress = working.map { label in
            AgentWorkingRow(engine: engine, label: label, byline: awaiting || !display.seenAssistant,
                            preview: AgentGuide.preview(live, guides), openDetails: liveTarget.map { target in
                                { openExecution(target) }
                            })
        }
        let progressBefore = live != nil && echo == nil && sent.isEmpty ? firstTrailingPendingID(displayList) : nil
        #if os(macOS)
        let findMatches: [TranscriptSearchMatch] = findOpen ? TranscriptSearch.search(searchEntries(from: displayList), query: findQuery) : []
        let findIndex: Int = {
            guard !findMatches.isEmpty else { return 0 }
            if let findSelectedID, let existing = findMatches.firstIndex(where: { $0.id == findSelectedID }) {
                return existing
            }
            return findMatches.count - 1
        }()
        let activeFindMatch: TranscriptSearchMatch? = findMatches.indices.contains(findIndex) ? findMatches[findIndex] : nil
        let findMatchedScrollIDs = Set(findMatches.map(\.scrollID))
        #endif

        let lastAssistantItem: CliItem? = t.items.last(where: { $0.kind == .assistant })
        let lastItemCount: Int? = t.items.last?.text.count
        #if os(macOS)
        let activeFindScrollID: String? = findOpen ? activeFindMatch?.scrollID : nil
        let findScrollHits: Set<String> = findOpen ? findMatchedScrollIDs : []
        #else
        let activeFindScrollID: String? = nil
        let findScrollHits: Set<String> = []
        #endif

        Group {
            if let error = t.error, displayList.isEmpty, t.items.isEmpty && echo == nil && sent.isEmpty {
                VStack(spacing: 8) {
                    Text(error).font(.footnote).foregroundStyle(Theme.danger)
                    Button("重试") { model.reloadTranscript(key) }.buttonStyle(.bordered)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                #if os(iOS)
                .contentShape(Rectangle())
                .iosDismissKeyboardOnTapAndSwipeDown(bridge: iosFocusBridge, enabled: canDismissKeyboard)
                #endif
            } else if !t.loaded && displayList.isEmpty && echo == nil && sent.isEmpty {
                Text("正在读取…").font(.footnote).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
                #if os(iOS)
                .contentShape(Rectangle())
                .iosDismissKeyboardOnTapAndSwipeDown(bridge: iosFocusBridge, enabled: canDismissKeyboard)
                #endif
            } else if displayList.isEmpty && echo == nil && sent.isEmpty && working == nil && !t.more {
                Text("暂无记录").font(.footnote).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
                #if os(iOS)
                .contentShape(Rectangle())
                .iosDismissKeyboardOnTapAndSwipeDown(bridge: iosFocusBridge, enabled: canDismissKeyboard)
                #endif
            } else {
                ScrollViewReader { proxy in
                    ZStack(alignment: .bottomTrailing) {
                        transcriptObservedScroll(
                            t: t,
                            display: display,
                            displayList: displayList,
                            echo: echo,
                            sent: sent,
                            queue: queue,
                            progress: progress,
                            progressBefore: progressBefore,
                            translatable: translatable,
                            revisable: revisable,
                            timelineTurns: timelineTurns,
                            working: working,
                            livePreview: live?.preview,
                            lastAssistantItem: lastAssistantItem,
                            lastItemCount: lastItemCount,
                            activeFindScrollID: activeFindScrollID,
                            findMatchedScrollIDs: findScrollHits,
                            proxy: proxy
                        )
                        #if os(macOS)
                        .onChange(of: "\(activeFindMatch?.id ?? "")|\(findNavTick)") { _, _ in
                            guard findOpen, let hit = activeFindMatch else { return }
                            follow.jump(
                                proxy, to: hit.scrollID, anchor: .center,
                                animation: reduceMotion ? nil : .easeOut(duration: 0.2))
                        }
                        #endif

                        if follow.showJump && !followPaused {
                            Button {
                                follow.latest(proxy, animation: reduceMotion ? nil : .easeOut(duration: 0.2))
                            } label: {
                                Image(systemName: "arrow.down")
                                    .font(.system(size: 13, weight: .semibold))
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .frame(width: 34, height: 34)
                                    .background(Theme.nexAgentSurface, in: Circle())
                                    .overlay(Circle().strokeBorder(Theme.nexAgentBorderStrong))
                                    .shadow(color: .black.opacity(0.12), radius: 6, y: 2)
                                    #if os(iOS)
                                    .overlay(alignment: .topLeading) {
                                        if follow.unseen > 0 {
                                            Text(follow.unseen > 99 ? "99+" : String(follow.unseen))
                                                .font(.caption2.monospacedDigit()).foregroundStyle(Theme.onInk)
                                                .padding(.horizontal, 5).background(Theme.ink, in: Capsule())
                                                .offset(x: -6, y: -4)
                                        }
                                    }
                                    #endif
                            }
                            .chatPress(.icon)
                            .padding(.trailing, 18).padding(.bottom, 12)
                            .accessibilityLabel(follow.unseen > 0 ? "\(follow.unseen) 条新消息，滚动到底部" : "滚动到底部")
                        }
                    }
                    .overlay(alignment: .trailing) {
                        AgentMessageTimeline(
                            sessionKey: key,
                            turns: timelineTurns,
                            turnIndices: display.turnIndices,
                            activeTurn: activeTurn
                        ) { turnID in
                            jumpToTurn(turnID, proxy: proxy)
                        }
                        .padding(.trailing, Self.timelineTrailingInset)
                    }
                    #if os(macOS)
                    .overlay(alignment: .topTrailing) {
                        if findOpen {
                            SessionFindBar(
                                query: $findQuery,
                                index: findIndex,
                                total: findMatches.count,
                                focusTrigger: findFocusTick,
                                activeSnippet: activeFindMatch?.snippet,
                                surface: .nexAgent,
                                hasOlder: t.more,
                                loadingOlder: t.loadingOlder,
                                onLoadOlder: { Task { await model.loadOlder(key) } },
                                onStep: { dir in
                                    guard !findMatches.isEmpty else { return }
                                    let next = (findIndex + dir + findMatches.count) % findMatches.count
                                    findSelectedID = findMatches[next].id
                                    findNavTick += 1
                                },
                                onClose: {
                                    findOpen = false
                                    findQuery = ""
                                    findSelectedID = nil
                                }
                            )
                            .padding(.top, 10)
                            .padding(.trailing, 16)
                        }
                    }
                    #endif
                }
            }
        }
        .chatFeedback(.send, trigger: pending.map(\.id)) { old, ids in
            guard let id = ids.last else { return false }
            return !old.contains(id)
        }
        .onChange(of: settledID, initial: true) { _, id in
            if let id { settledWaitID = id }
        }
        .onChange(of: display.target) { _, target in
            if let revision, revision.target != target { revision.expired = true }
        }
        .onChange(of: t.epoch) { _, _ in
            initialScrollSettled = false
            selectedMessageID = nil
        }
        .onChange(of: queue, initial: true) { _, snapshot in
            let entries = snapshot?.entries ?? []
            settleSubmissions(entries)
        }
        .onChange(of: pending.compactMap(\.outboxID)) { _, _ in settleSubmissions(queue?.entries ?? []) }
        .onChange(of: key) { _, _ in
            visibleTurns.ids.removeAll()
            activeTurn.id = nil
            flashTurnID = nil
            flashTask?.cancel()
            #if os(macOS)
            findOpen = false
            findQuery = ""
            findSelectedID = nil
            #endif
        }
        #if os(macOS)
        .onReceive(NotificationCenter.default.publisher(for: .nexSessionFind)) { _ in
            guard controlActiveState == .key, !executionVisible else { return }
            findOpen = true
            findFocusTick += 1
        }
        #endif
        .onDisappear { flashTask?.cancel() }
    }

    /// Several fields can change in the same stream frame. Follow the tail once per update.
    private struct FollowChange: Equatable {
        let rowID: String?
        let messageID: String?
        let working: String?
        let livePreview: String?
        let lastItemCount: Int?
    }

    @ViewBuilder
    private func transcriptObservedScroll(
        t: CliAgentsModel.Transcript,
        display: Presentation,
        displayList: [DisplayRow],
        echo: CliLaunchEcho?,
        sent: [AgentPendingSend],
        queue: CliSessionQueue?,
        progress: AgentWorkingRow?,
        progressBefore: String?,
        translatable: Set<String>,
        revisable: AgentRevisionTarget?,
        timelineTurns: [AgentTimelineTurn],
        working: String?,
        livePreview: String?,
        lastAssistantItem: CliItem?,
        lastItemCount: Int?,
        activeFindScrollID: String?,
        findMatchedScrollIDs: Set<String>,
        proxy: ScrollViewProxy
    ) -> some View {
        // A trailing dispatch card can keep the same identity as replies arrive above it.
        let messageID = display.rows.last(where: { $0.teamDispatch == nil })?.id
        transcriptScrollBase(
            t: t,
            display: display,
            displayList: displayList,
            echo: echo,
            sent: sent,
            queue: queue,
            progress: progress,
            progressBefore: progressBefore,
            translatable: translatable,
            revisable: revisable,
            timelineTurns: timelineTurns,
            activeFindScrollID: activeFindScrollID,
            findMatchedScrollIDs: findMatchedScrollIDs,
            proxy: proxy
        )
        .onChange(of: FollowChange(rowID: displayList.last?.id, messageID: messageID, working: working,
                                   livePreview: livePreview, lastItemCount: lastItemCount)) {
            follow.refresh(proxy)
        }
        .onChange(of: messageID) { previous, _ in
            if let previous { follow.received(newReplies(after: previous, in: display.rows)) }
        }
        .onChange(of: pending.map(\.id)) { old, ids in
            if let id = ids.last, !old.contains(id), editing == nil, revision == nil {
                selectedMessageID = nil
                follow.latest(proxy)
            }
        }
        .onChange(of: lastAssistantItem) { _, item in trackGuideStream(item) }
        .environment(\.openAgentImageGallery, AgentOpenImageGalleryAction { msgID, clickedPath, clickedData, clickedThumb in
            openSessionImageGallery(
                displayList: displayList,
                echo: echo,
                sent: sent,
                clickedMessageID: msgID,
                clickedPath: clickedPath,
                clickedData: clickedData,
                clickedThumbnail: clickedThumb
            )
        })
        .sheet(item: $imageGallery) { selection in
            AgentImageViewer(items: selection.items, initialIndex: selection.initialIndex)
        }
    }

    private func transcriptScrollBase(
        t: CliAgentsModel.Transcript,
        display: Presentation,
        displayList: [DisplayRow],
        echo: CliLaunchEcho?,
        sent: [AgentPendingSend],
        queue: CliSessionQueue?,
        progress: AgentWorkingRow?,
        progressBefore: String?,
        translatable: Set<String>,
        revisable: AgentRevisionTarget?,
        timelineTurns: [AgentTimelineTurn],
        activeFindScrollID: String?,
        findMatchedScrollIDs: Set<String>,
        proxy: ScrollViewProxy
    ) -> some View {
        let stack = transcriptStack(
            t: t,
            display: display,
            displayList: displayList,
            echo: echo,
            sent: sent,
            queue: queue,
            progress: progress,
            progressBefore: progressBefore,
            translatable: translatable,
            revisable: revisable,
            timelineTurns: timelineTurns,
            activeFindScrollID: activeFindScrollID,
            findMatchedScrollIDs: findMatchedScrollIDs,
            proxy: proxy
        )
        return Group {
            #if os(iOS)
            // During a push, a short transcript can receive both the initial bottom
            // offset and bottom alignment. Give it one viewport to align within.
            GeometryReader { viewport in
                ScrollView {
                    stack
                        .frame(minHeight: viewport.size.height, alignment: .bottom)
                        .contentShape(Rectangle())
                }
                .transcriptScroll(follow, proxy: proxy, paused: followPaused, anchorSizeChanges: true)
                .scrollDismissesKeyboard(.interactively)
                .iosDismissKeyboardOnTapAndSwipeDown(
                    bridge: iosFocusBridge,
                    enabled: canDismissKeyboard,
                    trailingExclusion: timelineTurns.count >= 2 ? 26 : 0
                )
            }
            #else
            ScrollView { stack }
                .transcriptScroll(follow, proxy: proxy, paused: followPaused)
                .onTapGesture { selectedMessageID = nil }
                .onKeyPress(.escape) {
                    guard selectedMessageID != nil else { return .ignored }
                    selectedMessageID = nil
                    return .handled
                }
            #endif
        }
        .onAppear {
            guard !followPaused, !follow.reading else { return }
            #if os(iOS)
            follow.refreshIfNeeded(proxy)
            #else
            follow.latest(proxy)
            #endif
        }
        .task(id: "\(t.epoch)|\(t.loaded)|\(!displayList.isEmpty || echo != nil || !sent.isEmpty)") {
            await settleInitialScroll(proxy: proxy, loaded: t.loaded, hasContent: !displayList.isEmpty || echo != nil || !sent.isEmpty)
        }
        .onChange(of: lastRegenerated) { _, _ in
            selectedMessageID = nil
            follow.latest(proxy)
        }
        #if os(macOS)
        .onChange(of: selectedMessageID) { _, id in
            if let id, let row = displayList.first(where: { $0.block?.id == id }) { follow.reveal(proxy, id: row.id) }
        }
        #endif
        .onChange(of: revision?.target) { _, target in
            if target != nil { follow.reveal(proxy, id: "revision-editor", anchor: .center) }
        }
        .onChange(of: editing?.id) { _, id in
            if let id, let row = displayList.first(where: { $0.queuedEntry?.id == id }) {
                selectedMessageID = nil
                follow.reveal(proxy, id: row.id, anchor: .center)
            }
        }
    }

    private func settleInitialScroll(proxy: ScrollViewProxy, loaded: Bool, hasContent: Bool) async {
        guard hasContent, !follow.reading, !followPaused else { return }
        let generation = follow.generation
        #if os(iOS)
        // Rely on the system bottom anchor and actual layout geometry instead of fixed-delay sleeps.
        if !follow.atBottom {
            follow.refreshIfNeeded(proxy)
        }
        await follow.waitForFrame()
        guard !Task.isCancelled, generation == follow.generation, !follow.reading, !followPaused else { return }
        if !follow.atBottom {
            follow.refreshIfNeeded(proxy)
            await follow.waitForFrame()
            guard !Task.isCancelled, generation == follow.generation, !follow.reading, !followPaused else { return }
        }
        if loaded && !initialScrollSettled { initialScrollSettled = true }
        #else
        let delays: [UInt64] = loaded ? [0, 50_000_000, 250_000_000] : [0, 50_000_000]
        for delay in delays {
            if delay == 0 {
                await Task.yield()
            } else {
                try? await Task.sleep(nanoseconds: delay)
            }
            // A gesture, search jump or edit owns the position from that point on.
            guard !Task.isCancelled, generation == follow.generation, !follow.reading, !followPaused else { return }
            follow.refresh(proxy)
        }
        if loaded { initialScrollSettled = true }
        #endif
    }

    @ViewBuilder
    private func transcriptStack(
        t: CliAgentsModel.Transcript,
        display: Presentation,
        displayList: [DisplayRow],
        echo: CliLaunchEcho?,
        sent: [AgentPendingSend],
        queue: CliSessionQueue?,
        progress: AgentWorkingRow?,
        progressBefore: String?,
        translatable: Set<String>,
        revisable: AgentRevisionTarget?,
        timelineTurns: [AgentTimelineTurn],
        activeFindScrollID: String?,
        findMatchedScrollIDs: Set<String>,
        proxy: ScrollViewProxy
    ) -> some View {
        let turnIndices = display.turnIndices
        LazyVStack(alignment: .leading, spacing: Self.turnSpacing) {
            if t.more {
                Button(t.loadingOlder ? "正在读取…" : t.olderError == nil ? "加载更早的记录" : "重试加载更早的记录") {
                    let anchor = displayList.first?.id
                    let generation = follow.generation
                    Task {
                        await model.loadOlder(key)
                        let next = model.transcript(key)
                        if let anchor, !Task.isCancelled, generation == follow.generation,
                           next.epoch == t.epoch, next.items.first?.id != t.items.first?.id {
                            follow.jump(proxy, to: anchor, anchor: .top)
                        }
                    }
                }
                    .chatPress().font(.caption).foregroundStyle(Theme.nexAgentAccent).disabled(t.loadingOlder)
                    .frame(maxWidth: .infinity)
                    .onAppear {
                        if t.view == nil && t.olderError == nil && (initialScrollSettled || follow.reading) { Task { await model.loadOlder(key) } }
                    }
                if let error = t.olderError {
                    Text(error).font(.caption).foregroundStyle(Theme.danger)
                        .frame(maxWidth: .infinity)
                }
            }
            ForEach(displayList) { entry in
                let userTurnID: String? = {
                    if case .user(let item) = entry.block { return item.id }
                    return nil
                }()
                let isFindActive = activeFindScrollID == entry.id
                let isFindHit = !isFindActive && findMatchedScrollIDs.contains(entry.id)
                // Keep a single unconditional container so closing a live turn never
                // swaps view branches and destroys AgentReplyText translation state.
                VStack(alignment: .leading, spacing: 8) {
                    if entry.id == progressBefore { progress }
                    if let message = entry.queuedMessage { queuedBubble(message) }
                    if entry.byline { AgentByline(engine: engine, ts: entry.ts) }
                    rendered(entry, conclusions: display.conclusions, translatable: translatable,
                             translate: t.loaded && t.translationEnabled && model.isSessionOpen(key), target: revisable)
                }
                .id(entry.id)
                .overlay {
                    if let userTurnID, flashTurnID == userTurnID {
                        RoundedRectangle(cornerRadius: 14, style: .continuous)
                            .strokeBorder(Theme.nexAgentAccent.opacity(0.65), lineWidth: 2)
                            .padding(-4)
                            .allowsHitTesting(false)
                    }
                    #if os(macOS)
                    if isFindActive {
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(Color.orange.opacity(0.85), lineWidth: 2)
                            .background(Color.orange.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                            .padding(-5)
                            .allowsHitTesting(false)
                    } else if isFindHit {
                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                            .strokeBorder(Color.orange.opacity(0.35), lineWidth: 1)
                            .padding(-4)
                            .allowsHitTesting(false)
                    }
                    #endif
                }
                .onAppear {
                    if let userTurnID, turnIndices[userTurnID] != nil, visibleTurns.ids.insert(userTurnID).inserted {
                        updateActiveTurn(using: turnIndices)
                    }
                }
                .onDisappear {
                    if let userTurnID, visibleTurns.ids.remove(userTurnID) != nil {
                        updateActiveTurn(using: turnIndices)
                    }
                }
            }
            if let echo { AgentEchoBubble(text: echo.text, messageID: "echo", localImages: echo.localImages, loadImage: model.downloadImage, loadOriginalImage: model.downloadOriginalImage, loadVideo: model.downloadVideo) }
            ForEach(sent) { AgentEchoBubble(text: $0.text, messageID: "sent:\($0.id.uuidString)", localImages: $0.localImages, loadImage: model.downloadImage, loadOriginalImage: model.downloadOriginalImage, loadVideo: model.downloadVideo) }
            if progressBefore == nil { progress }
            Color.clear.frame(height: 1).id(TranscriptFollow.bottom)
        }
        .frame(maxWidth: 820)
        .frame(maxWidth: .infinity)
        .padding(EdgeInsets(top: Self.padV, leading: Self.padH, bottom: Self.padV, trailing: Self.trailingPad(hasTimeline: timelineTurns.count >= 2)))
        #if os(iOS)
        .transcriptContent(follow, proxy: proxy, anchorSizeChanges: true)
        #else
        .transcriptContent(follow, proxy: proxy)
        #endif
    }

    private var claudeInbox: Bool { session.engine == .claude && session.sendVia == "inbox" && model.device(session.deviceId)?.cliAgents?.features.contains("inboxSteer") == true }
    private var canSetOnSend: Bool { session.engine == .claude && session.liveIn == .nexbot && session.terminal != nil }
    private var pendingRequests: [CliRequestRecord] { model.cards(session.key).filter { model.cardState($0) == .pending } }
    private var steerQuestionId: String? {
        guard canSetOnSend, session.state == .running || session.state == .waiting else { return nil }
        let pending = pendingRequests
        guard pending.count == 1, let question = pending.first?.view,
              question.kind == .question, question.tool == "AskUserQuestion" else { return nil }
        return question.id
    }
    private var interruptWaiting: Bool { canSetOnSend && session.state == .waiting && pendingRequests.isEmpty }
    private var canSteer: Bool {
        guard session.online, !model.compactBlocksMessages(key) else { return false }
        if steerQuestionId != nil || interruptWaiting { return true }
        guard pendingRequests.isEmpty else { return false }
        guard session.state == .running else { return false }
        return (session.liveIn == .nexbot && session.terminal != nil) || session.managedProtocol || claudeInbox
    }
    private var steerLabel: String { steerQuestionId != nil ? "取消提问并引导" : interruptWaiting ? "中断并引导" : "引导本轮" }

    private func trackGuideStream(_ item: CliItem?) {
        guard let item, item.kind == .assistant, item.replyPhase == nil,
              let index = sessionGuides.lastIndex(where: { $0.key == key }),
              let last = sessionGuides[index].continued ?? sessionGuides[index].tail,
              item.id == last.id, !last.text.hasPrefix(item.text) else { return }
        sessionGuides[index].continued = item
    }

    private func steerQueuedEntry(_ entry: CliQueuedEntry) {
        guard !sending, canSteer, !entry.isHiddenInQueue else { return }
        let items = model.transcript(session.key).items
        let at = Int(Date().timeIntervalSince1970 * 1000)
        let turn = CliTranscript.conversation(items, active: active).last
        let guide = AgentGuide(key: session.key, entry: entry, at: at, known: Set(items.map(\.id)),
                               tail: AgentGuide.capture(turn, id: entry.id, at: at, guides: guides))
        let questionId = steerQuestionId
        let interrupt = interruptWaiting
        sessionGuides.append(guide)
        queueAction {
            do {
                let sent = try await model.steerQueued(entry, in: guide.key, questionId: questionId, interruptWaiting: interrupt)
                if sent.status == "pending" || sent.status == "failed" || sent.status == "uncertain" { sessionGuides.removeAll { $0.id == entry.id } }
                else if let at = sessionGuides.firstIndex(where: { $0.id == entry.id }) { sessionGuides[at].deliveryStatus = sent.status }
            } catch {
                sessionGuides.removeAll { $0.id == entry.id && $0.key == guide.key }
                throw error
            }
        }
    }

    private func queueAction(_ action: @escaping @MainActor () async throws -> Void) {
        guard !sending else { return }
        sending = true
        queueError = ""
        Task {
            defer { sending = false }
            do { try await action() } catch { queueError = CliErrorText.text(for: error, fallback: "操作失败") }
        }
    }

    private func updateActiveTurn(using turnIndices: [String: Int]) {
        guard !turnIndices.isEmpty, !visibleTurns.ids.isEmpty else { return }
        var bestID: String?
        var bestIndex = Int.max
        for id in visibleTurns.ids {
            if let index = turnIndices[id], index < bestIndex {
                bestIndex = index
                bestID = id
            }
        }
        if let bestID, activeTurn.id != bestID {
            activeTurn.id = bestID
        }
    }

    private func jumpToTurn(_ turnID: String, proxy: ScrollViewProxy) {
        activeTurn.id = turnID
        follow.jump(proxy, to: turnID, anchor: .top, animation: reduceMotion ? nil : .easeOut(duration: 0.24))
        flashTask?.cancel()
        flashTurnID = turnID
        flashTask = Task {
            try? await Task.sleep(for: .milliseconds(1200))
            guard !Task.isCancelled else { return }
            if flashTurnID == turnID { flashTurnID = nil }
        }
    }

    private func newReplies(after previous: String, in rows: [DisplayRow]) -> Int {
        var count = 0
        for row in rows.reversed() {
            if row.id == previous { return count }
            if case .assistant = row.block { count += 1 }
        }
        return 0
    }

    // A guide or a new reply after a queued message starts a new stretch of output.
    private func firstTrailingPendingID(_ rows: [DisplayRow]) -> String? {
        var first: String?
        for row in rows.reversed() {
            guard row.queuedEntry?.status == "pending" else { break }
            first = row.id
        }
        return first
    }

    private func displayRows(_ rows: [DisplayRow], epoch: Int) -> [DisplayRow] {
        guard let revision, revision.target.key == key else { return rows }
        var result = rows
        let original = revision.original
        if epoch == revision.target.epoch, let index = result.firstIndex(where: { row in
            guard case .user(let item) = row.block else { return false }
            return item.id == original.id && item.turnId == original.turnId
        }) {
            let row = result[index]
            result[index] = DisplayRow(id: row.id, byline: row.byline, ts: row.ts, block: row.block,
                                       footer: row.footer, queuedEntry: row.queuedEntry, editingRevision: true)
        } else {
            // The stream can replace the page or even reuse an ID in a new epoch.
            // Keep the expired draft copyable without covering the new message.
            let index = result.firstIndex { ($0.ts ?? 0) > original.ts } ?? result.endIndex
            result.insert(DisplayRow(id: "edit:" + original.id, byline: false, ts: original.ts, block: nil, editingRevision: true), at: index)
        }
        return result
    }

    private func availableTarget(_ target: AgentRevisionTarget?, for session: CliSession) -> AgentRevisionTarget? {
        guard let target, target.key == key, target != lastRegenerated, editing == nil,
              model.connected, model.isSessionOpen(key), session.online, !model.compactBlocksMessages(key),
              model.queues[key]?.paused != true,
              model.device(session.deviceId)?.cliAgents?.features.contains("regenerate") == true,
              (session.liveIn == .nexbot && session.terminal?.isEmpty == false) || session.sendVia == "daemon" ||
                  (session.engine == .claude && session.sendVia == "inbox") || session.managedProtocol,
              model.queues[key]?.entries.contains(where: {
                  $0.revisesMessageId == target.messageID && ["pending", "claimed", "uncertain"].contains($0.status)
              }) != true else { return nil }
        return target
    }

    private func regenerate(_ edit: AgentRevision) {
        guard revision === edit, !sending, !edit.expired else { return }
        let message = edit.message
        guard !message.isEmpty, edit.validation == nil else { return }
        sending = true
        edit.issue = ""
        Task {
            defer { sending = false }
            // Re-read the live model, not the SwiftUI snapshot that rendered the button.
            guard revision === edit, !edit.expired, let current = model.sessions.first(where: { $0.key == key }) else { return }
            let transcript = model.transcript(key)
            let last = CliTranscript.conversation(transcript.items, active: current.state == .running || current.state == .waiting).last
            let target = AgentRevisionTarget(session: current, transcript: transcript, last: last)
            guard target == edit.target else { edit.expired = true; return }
            guard availableTarget(target, for: current) != nil else { edit.issue = "暂时无法重新生成"; return }
            do {
                try await model.send(key, text: message, revisesMessageId: edit.target.messageID,
                                     requestId: edit.requestID(for: message))
                guard revision === edit else { return }
                // The original turn and any work already done remain in native history.
                lastRegenerated = edit.target
                revision = nil
            } catch { edit.rejected(error) }
        }
    }

    private static func isLive(_ entry: CliQueuedEntry) -> Bool {
        ["pending", "claimed", "uncertain", "failed"].contains(entry.status)
    }

    private func settleSubmissions(_ entries: [CliQueuedEntry]) {
        let receipts = entries + (model.queueAnchors[key]?.values.map(\.entry) ?? [])
        let clients = Set(receipts.compactMap(\.clientMessageId))
        let ids = Set(receipts.map(\.id))
        pending.removeAll { $0.queueSubmission && (clients.contains($0.id.uuidString) || $0.outboxID.map(ids.contains) == true) }
    }

    /// Keep only delivered handoff bubbles in the transcript; active queued entries live in `AgentQueueTray` above the composer.
    private func queuedBubble(_ message: AgentQueuedMessage) -> some View {
        AgentQueuedBubble(message: message, model: model)
    }

    private func pausedQueue(_ queue: CliSessionQueue) -> some View {
        let reason = switch queue.pauseReason {
        case "stopped": "会话已停止，队列已暂停"
        case "uncertain": "投递结果待确认，队列已暂停"
        case "failed": "投递失败，队列已暂停"
        case "device_offline": "电脑离线，队列已暂停"
        default: "队列已暂停"
        }
        return HStack(spacing: 6) {
            Text(reason).foregroundStyle(Theme.approval)
            Button("继续队列") { queueAction { try await model.resumeQueue(key) } }
                .buttonStyle(.plain).foregroundStyle(Theme.nexAgentAccent)
                .disabled(sending || revision != nil || !session.online)
        }
        .font(.caption).frame(maxWidth: .infinity, alignment: .trailing)
    }

    private func openSessionImageGallery(
        displayList: [DisplayRow],
        echo: CliLaunchEcho?,
        sent: [AgentPendingSend],
        clickedMessageID: String?,
        clickedPath: String,
        clickedData: Data,
        clickedThumbnail: CGImage
    ) {
        var galleryItems: [AgentGalleryImage] = []
        var matchIndex = -1
        let load = model.downloadImage
        let loadOriginal = model.downloadOriginalImage

        func appendImages(messageID: String, text: String, localImages: [CliImageUpload] = []) {
            for local in localImages where !local.isVideo {
                let localPath = local.id.uuidString
                let isClicked = (clickedMessageID == nil || clickedMessageID == messageID) && localPath == clickedPath
                if isClicked && matchIndex < 0 { matchIndex = galleryItems.count }
                let bytes = local.data
                galleryItems.append(AgentGalleryImage(
                    id: "\(messageID):local:\(localPath)",
                    name: local.name,
                    path: localPath,
                    initialData: bytes,
                    initialThumbnail: isClicked ? clickedThumbnail : nil,
                    load: { _ in bytes }
                ))
            }
            let (_, images) = AgentImageMessage.contents(of: text)
            for item in images where !ChatAttachment.isVideoFileName(item.name) {
                let isClicked = (clickedMessageID == nil || clickedMessageID == messageID) && item.path == clickedPath
                if isClicked && matchIndex < 0 { matchIndex = galleryItems.count }
                galleryItems.append(AgentGalleryImage(
                    id: "\(messageID):\(item.path)",
                    name: item.name,
                    path: item.path,
                    initialData: isClicked ? clickedData : nil,
                    initialThumbnail: isClicked ? clickedThumbnail : nil,
                    load: load,
                    loadOriginal: loadOriginal
                ))
            }
        }

        for row in displayList {
            if let queued = row.queuedMessage {
                appendImages(messageID: "queue:\(queued.id)", text: queued.text, localImages: queued.localImages)
            }
            if let block = row.block {
                switch block {
                case .user(let item):
                    if CliTeamCard.parse(item.text) == nil {
                        appendImages(messageID: item.id, text: item.userMessageText)
                    }
                case .assistant(let item):
                    if CliTeamCard.parse(item.text) == nil {
                        appendImages(messageID: item.id, text: item.text)
                    }
                case .activity, .notice:
                    break
                }
            }
        }
        if let echo {
            appendImages(messageID: "echo", text: echo.text, localImages: echo.localImages)
        }
        for pendingItem in sent {
            appendImages(messageID: "sent:\(pendingItem.id.uuidString)", text: pendingItem.text, localImages: pendingItem.localImages)
        }

        if galleryItems.isEmpty {
            galleryItems.append(AgentGalleryImage(
                id: "\(clickedMessageID ?? ""):\(clickedPath)",
                name: "图片",
                path: clickedPath,
                initialData: clickedData,
                initialThumbnail: clickedThumbnail,
                load: load,
                loadOriginal: loadOriginal
            ))
            matchIndex = 0
        } else if matchIndex < 0 {
            matchIndex = galleryItems.firstIndex { $0.path == clickedPath } ?? 0
        }
        imageGallery = AgentImageGallerySelection(items: galleryItems, initialIndex: matchIndex)
    }

    #if os(macOS)
    private func searchEntries(from displayList: [DisplayRow]) -> [TranscriptSearchEntry] {
        displayList.compactMap { row in
            guard let block = row.block else { return nil }
            let text: String
            switch block {
            case .user(let item), .assistant(let item): text = item.text
            case .notice(_, _, let notice): text = notice
            case .activity: return nil
            }
            return TranscriptSearchEntry(id: block.id, scrollID: row.id, text: text)
        }
    }
    #endif

    @ViewBuilder
    private func rendered(_ row: DisplayRow, conclusions: Set<String>, translatable: Set<String>, translate: Bool,
                          target: AgentRevisionTarget?) -> some View {
        let footer = row.footer.map { data in
            AgentTurnFooter(pages: data.pages, duration: data.duration, target: data.target, open: data.target.map { target in
                { openExecution(target) }
            })
        }
        if row.editingRevision, let edit = revision {
            AgentRevisionEditor(edit: edit, model: model, available: target == edit.target, sending: sending,
                                cancel: { if !sending { revision = nil } }, submit: { regenerate(edit) })
        } else if let worker = row.teamDispatch {
            AgentTeamMessageCard(
                card: CliTeamCard.dispatch(for: worker, leadEngine: engine),
                liveStatus: worker.status,
                onSelectSession: onSelectSession
            )
        } else if let block = row.block {
            messageBlock(block, conclusions: conclusions, translatable: translatable, translate: translate, target: target, footer: footer)
                .id(block.id == row.id ? "content:" + block.id : block.id)
        } else if let footer { footer }
    }

    private func messageBlock(_ block: CliBlock, conclusions: Set<String>, translatable: Set<String>, translate: Bool,
                              target: AgentRevisionTarget?, footer: AgentTurnFooter?) -> some View {
        let guide = guides.first { "guide:" + $0.id == block.id }
        let guideStatus: String? = guide.map { guide in
            let state = model.queues[key]?.entries.first { $0.id == guide.id }?.status
            if state == "failed" { return "发送失败" }
            if state == "uncertain" || guide.deliveryStatus == "uncertain" { return "待确认" }
            return ["sent", "confirmed"].contains(guide.deliveryStatus) ? "已引导本轮" : "投递中"
        }
        let startRevision: (() -> Void)?
        if let target, case .user(let item) = block, !item.queued, item.id == target.messageID,
           revision == nil, !sending {
            startRevision = {
                guard !sending, editing == nil, revision == nil else { return }
                selectedMessageID = nil
                revision = AgentRevision(target: target, original: item)
            }
        } else { startRevision = nil }
        let canTranslate = translate && !block.id.hasPrefix("after-guide:") && !guides.contains(where: { $0.tail?.id == block.id })
        let settled = translatable.contains(block.id)
        let revisionTag: String? = startRevision != nil ? target.map { "\($0.key)|\($0.epoch)|\($0.turnID)|\($0.messageID)" } : nil
        return AgentBlockView(
            sessionKey: key,
            block: block,
            guideStatus: guideStatus,
            loadImage: model.downloadImage,
            loadOriginalImage: model.downloadOriginalImage,
            loadVideo: model.downloadVideo,
            translate: canTranslate ? { item, trigger in
                try await model.translateReplyOutcome(key, item: item, manual: trigger == .manual, settled: trigger == .settled)
            } : nil,
            persistedVerdict: model.transcripts[key]?.translationVerdicts[block.id],
            translationVersion: model.translationVersion,
            autoTranslate: settled,
            unsettledReply: !settled && running,
            actions: conclusions.contains(block.id),
            selectedMessageID: $selectedMessageID,
            isSelected: selectedMessageID == block.id,
            revisionTag: revisionTag,
            startRevision: startRevision,
            onSelectSession: onSelectSession,
            branching: branching,
            branch: conclusions.contains(block.id) ? branch : nil,
            footer: footer
        )
        .equatable()
    }
}

@MainActor private func copyAgentText(_ text: String) {
    #if os(macOS)
    NSPasteboard.general.clearContents()
    NSPasteboard.general.setString(text, forType: .string)
    #else
    UIPasteboard.general.string = text
    #endif
}

private struct AgentMessageActions: View {
    let text: String
    let startRevision: (() -> Void)?

    #if os(iOS)
    var body: some View {
        Button("复制", systemImage: "doc.on.doc") { copyAgentText(text) }
        if let startRevision {
            Button("编辑并重新生成", systemImage: "arrow.counterclockwise", action: startRevision)
        }
    }
    #else
    @State private var copied = false

    var body: some View {
        HStack(spacing: 0) {
            icon(copied ? "已复制" : "复制", copied ? "checkmark" : "doc.on.doc") {
                copyAgentText(text)
                copied = true
            }
            if let startRevision { icon("编辑并重新生成", "arrow.counterclockwise", startRevision) }
        }
        .foregroundStyle(Theme.nexAgentMuted)
        .task(id: copied) {
            guard copied else { return }
            try? await Task.sleep(for: .milliseconds(1500))
            if !Task.isCancelled { copied = false }
        }
    }

    private func icon(_ title: String, _ symbol: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: 15))
                .frame(width: 28, height: 36)
                .contentShape(Rectangle())
        }
        .chatPress().help(title).accessibilityLabel(title)
    }
    #endif
}

private struct AgentRevisionEditor: View {
    @Bindable var edit: AgentRevision
    let model: CliAgentsModel
    let available: Bool
    let sending: Bool
    let cancel: () -> Void
    let submit: () -> Void
    @FocusState private var focused: Bool
    @State private var copied = false

    var body: some View {
        let validation = edit.validation
        let unavailable = edit.expired || !available
        let showOriginal = !sending && (unavailable || !edit.issue.isEmpty)
        VStack(alignment: .trailing, spacing: 8) {
            if showOriginal || !edit.attachments.isEmpty {
                AgentImageMessage(text: showOriginal ? edit.original.userMessageText : edit.attachments, linkSentFiles: true,
                                  load: model.downloadImage, loadOriginal: model.downloadOriginalImage, loadVideo: model.downloadVideo)
            }
            VStack(alignment: .leading, spacing: 8) {
                TextEditor(text: $edit.draft)
                    .font(Theme.font(15)).foregroundStyle(Theme.nexAgentInk)
                    .scrollContentBackground(.hidden).frame(height: 82)
                    .focused($focused).accessibilityLabel("编辑消息")
                    .disabled(sending || edit.expired)
                    .onAppear { if !unavailable && !sending { focused = true } }
                    .onChange(of: edit.draft) { _, _ in copied = false; edit.issue = "" }
                if !sending {
                    Group {
                        if edit.expired { Text("回复已结束或已换轮，仍可复制草稿。") }
                        else if !edit.issue.isEmpty { Text(edit.issue).foregroundStyle(Theme.danger) }
                        else if !available { Text("暂时无法重新生成，仍可复制草稿。") }
                        else if let validation { Text(validation).foregroundStyle(Theme.danger) }
                    }
                    .font(.caption).foregroundStyle(Theme.nexAgentMuted)
                }
                HStack(spacing: 12) {
                    Spacer(minLength: 0)
                    if showOriginal {
                        Button(copied ? "已复制" : "复制草稿") {
                            copyAgentText(edit.draft.isEmpty ? edit.attachments : edit.draft)
                            copied = true
                        }
                        .chatPress().foregroundStyle(Theme.nexAgentAccent)
                    }
                    Button("取消", action: cancel).chatPress().keyboardShortcut(.cancelAction).disabled(sending)
                    Button(action: submit) {
                        HStack(spacing: 4) {
                            if sending { ProgressView().controlSize(.mini) }
                            Text("重新生成")
                        }
                        .padding(.horizontal, 12).padding(.vertical, 7)
                        .foregroundStyle(Theme.nexAgentSurface)
                        .background(Theme.nexAgentInk, in: RoundedRectangle(cornerRadius: 8))
                    }
                    .chatPress()
                    .disabled(sending || unavailable || edit.message.isEmpty || validation != nil)
                }
                .font(Theme.font(14, weight: .medium)).foregroundStyle(Theme.nexAgentInk)
            }
            .padding(12)
            .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 14))
            .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(Theme.nexAgentAccent).allowsHitTesting(false))
            .frame(maxWidth: 420)
            .id("revision-editor")
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
    }
}

private struct AgentReplyActionLabel: View {
    let title: String
    var symbol: String? = nil
    var busy = false
    var disclosure = false

    var body: some View {
        HStack(spacing: 4) {
            if busy {
                ProgressView().controlSize(.mini)
            } else if let symbol {
                #if os(iOS)
                Image(systemName: symbol).font(.footnote.weight(.medium))
                #else
                Image(systemName: symbol).font(.system(size: 11.5, weight: .medium))
                #endif
            }
            #if os(iOS)
            Text(title).fixedSize(horizontal: false, vertical: true)
            #else
            Text(title).lineLimit(1)
            #endif
            if disclosure { Image(systemName: "chevron.right").font(.system(size: 9, weight: .medium)) }
        }
        #if os(iOS)
        .font(.footnote)
        #else
        .font(Theme.font(12))
        #endif
        .padding(.horizontal, 4)
        #if os(macOS)
        .frame(minHeight: 24)
        #else
        .frame(minWidth: 44, minHeight: 44)
        #endif
        .contentShape(Rectangle())
    }
}

private struct AgentTurnFooter: View, Equatable {
    struct Identity: Equatable, Sendable {
        let pages: [String]
        let duration: String?
        let target: CliAgentsModel.ExecutionTarget?
        let hasOpen: Bool
    }

    let pages: [String]
    let duration: String?
    let open: (() -> Void)?
    let identity: Identity

    init(pages: [String], duration: String?, target: CliAgentsModel.ExecutionTarget? = nil, open: (() -> Void)?) {
        self.pages = pages
        self.duration = duration
        self.open = open
        self.identity = Identity(pages: pages, duration: duration, target: target, hasOpen: open != nil)
    }

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.identity == rhs.identity
    }

    var body: some View {
        if !pages.isEmpty { AgentPageCards(paths: pages) }
        durationLink
    }

    @ViewBuilder var durationLink: some View {
        if let open {
            Button(action: open) {
                #if os(iOS)
                AgentReplyActionLabel(title: duration.map { "执行详情 · \($0)" } ?? "执行详情", disclosure: true)
                #else
                AgentReplyActionLabel(title: duration ?? "执行详情", disclosure: true)
                #endif
            }
            .foregroundStyle(Theme.nexAgentMuted).chatPress()
            .help("执行详情").accessibilityLabel(duration.map { $0 + "，执行详情" } ?? "执行详情")
        } else if let duration {
            AgentReplyActionLabel(title: duration).foregroundStyle(Theme.nexAgentMuted)
        }
    }
}

private enum AgentTranslateTrigger: Equatable { case auto, settled, manual }

private struct AgentBlockView: View, Equatable {
    let sessionKey: CliSessionKey
    let block: CliBlock
    let guideStatus: String?
    let loadImage: (String) async throws -> Data
    let loadOriginalImage: ((String) async throws -> (data: Data, contentType: String?))?
    let loadVideo: ((String, String) async throws -> (url: URL, contentType: String?))?
    let translate: (@MainActor (CliItem, AgentTranslateTrigger) async throws -> CliTranslationResponse)?
    let persistedVerdict: CliTranslationVerdict?
    let translationVersion: Int
    let autoTranslate: Bool
    let unsettledReply: Bool
    let actions: Bool
    @Binding var selectedMessageID: String?
    let isSelected: Bool
    let revisionTag: String?
    let startRevision: (() -> Void)?
    let onSelectSession: ((CliSessionKey) -> Void)?
    let branching: Bool
    let branch: ((String) -> Void)?
    let footer: AgentTurnFooter?
    private let hasTranslate: Bool
    private let hasOnSelectSession: Bool
    private let hasBranch: Bool
    private let footerIdentity: AgentTurnFooter.Identity?

    init(
        sessionKey: CliSessionKey,
        block: CliBlock,
        guideStatus: String? = nil,
        loadImage: @escaping (String) async throws -> Data,
        loadOriginalImage: ((String) async throws -> (data: Data, contentType: String?))? = nil,
        loadVideo: ((String, String) async throws -> (url: URL, contentType: String?))? = nil,
        translate: (@MainActor (CliItem, AgentTranslateTrigger) async throws -> CliTranslationResponse)?,
        persistedVerdict: CliTranslationVerdict? = nil,
        translationVersion: Int = 0,
        autoTranslate: Bool = true,
        unsettledReply: Bool = false,
        actions: Bool = true,
        selectedMessageID: Binding<String?>,
        isSelected: Bool,
        revisionTag: String? = nil,
        startRevision: (() -> Void)?,
        onSelectSession: ((CliSessionKey) -> Void)?,
        branching: Bool = false,
        branch: ((String) -> Void)?,
        footer: AgentTurnFooter? = nil
    ) {
        self.sessionKey = sessionKey
        self.block = block
        self.guideStatus = guideStatus
        self.loadImage = loadImage
        self.loadOriginalImage = loadOriginalImage
        self.loadVideo = loadVideo
        self.translate = translate
        self.persistedVerdict = persistedVerdict
        self.translationVersion = translationVersion
        self.autoTranslate = autoTranslate
        self.unsettledReply = unsettledReply
        self.actions = actions
        self._selectedMessageID = selectedMessageID
        self.isSelected = isSelected
        self.revisionTag = revisionTag
        self.startRevision = startRevision
        self.onSelectSession = onSelectSession
        self.branching = branching
        self.branch = branch
        self.footer = footer
        self.hasTranslate = translate != nil
        self.hasOnSelectSession = onSelectSession != nil
        self.hasBranch = branch != nil
        self.footerIdentity = footer?.identity
    }

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.sessionKey == rhs.sessionKey
            && lhs.block == rhs.block
            && lhs.guideStatus == rhs.guideStatus
            && lhs.persistedVerdict == rhs.persistedVerdict
            && lhs.translationVersion == rhs.translationVersion
            && lhs.autoTranslate == rhs.autoTranslate
            && lhs.unsettledReply == rhs.unsettledReply
            && lhs.actions == rhs.actions
            && lhs.isSelected == rhs.isSelected
            && lhs.revisionTag == rhs.revisionTag
            && lhs.branching == rhs.branching
            && lhs.hasTranslate == rhs.hasTranslate
            && lhs.hasOnSelectSession == rhs.hasOnSelectSession
            && lhs.hasBranch == rhs.hasBranch
            && lhs.footerIdentity == rhs.footerIdentity
    }

    var body: some View {
        switch block {
        case .user(let item):
            if let teamCard = CliTeamCard.parse(item.text) {
                AgentTeamMessageCard(card: teamCard, onSelectSession: onSelectSession)
            } else {
                let sent = !item.queued && !item.id.hasPrefix("pending:") && !item.id.hasPrefix("guide:")
                let text = item.userMessageText
                let bubble = AgentImageMessage(text: text, linkSentFiles: sent, messageID: item.id, load: loadImage,
                                               loadOriginal: loadOriginalImage, loadVideo: loadVideo)
                HStack {
                    Spacer(minLength: 40)
                    VStack(alignment: .trailing, spacing: 2) {
                        if sent {
                            #if os(iOS)
                            bubble.contentShape(Rectangle())
                                .contextMenu {
                                    AgentMessageActions(text: text, startRevision: startRevision)
                                }
                            #else
                            let selected = isSelected
                            let toggle = { selectedMessageID = selected ? nil : item.id }
                            // Keep preview links, media buttons and text selection inside the bubble interactive.
                            bubble
                                .chatActionTrigger(item.id, active: $selectedMessageID)
                                .focusable()
                                .onKeyPress(.return) { toggle(); return .handled }
                                .onKeyPress(.space) { toggle(); return .handled }
                            if selected {
                                AgentMessageActions(text: text, startRevision: startRevision)
                            }
                            #endif
                        } else {
                            bubble
                        }
                        if let guideStatus { Text(guideStatus).font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                        if item.queued { Text("排队中").font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                    }
                }
            }
        case .assistant(let item):
            if let teamCard = CliTeamCard.parse(item.text) {
                AgentTeamMessageCard(card: teamCard, onSelectSession: onSelectSession)
                if let footer { footer }
            } else {
                AgentReplyText(
                    item: item, load: loadImage, loadOriginal: loadOriginalImage, loadVideo: loadVideo,
                    translate: translate, persistedVerdict: persistedVerdict, autoTranslate: autoTranslate,
                    unsettledReply: unsettledReply, actions: actions, branching: branching, branch: branch,
                    footer: footer
                )
                    .id(translationVersion)
            }
        case .activity: EmptyView()
        case .notice(_, let level, let text):
            if level == .error {
                FailureNotice(text: text).frame(maxWidth: .infinity)
            } else {
                Text(text).font(.caption).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, alignment: .center)
            }
        }
    }
}

private struct AgentReplyText: View {
    let item: CliItem
    let load: (String) async throws -> Data
    var loadOriginal: ((String) async throws -> (data: Data, contentType: String?))? = nil
    var loadVideo: ((String, String) async throws -> (url: URL, contentType: String?))? = nil
    var translate: (@MainActor (CliItem, AgentTranslateTrigger) async throws -> CliTranslationResponse)?
    var persistedVerdict: CliTranslationVerdict? = nil
    var autoTranslate = true
    var unsettledReply = false
    var actions = true
    var branching = false
    var branch: ((String) -> Void)?
    var footer: AgentTurnFooter? = nil
    @Environment(\.scenePhase) private var scenePhase
    @State private var responseSource = ""
    @State private var response: CliTranslationResponse?
    @State private var originalSource = ""
    @State private var statusSource = ""
    @State private var status: TranslationStatus = .idle
    @State private var manualSource = ""
    @State private var manualAttempt = 0
    @State private var completedManualAttempt = 0
    @State private var copied = false

    private enum TranslationMode: Equatable { case none, auto, debounce, manual }
    private enum TranslationStatus: Equatable { case idle, working, failed, empty }
    private struct Request: Equatable {
        let source: String
        let mode: TranslationMode
        let attempt: Int

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.mode == rhs.mode && lhs.attempt == rhs.attempt && lhs.source.utf8.elementsEqual(rhs.source.utf8)
        }
    }

    private var currentResponse: CliTranslationResponse? {
        translate != nil && responseSource.utf8.elementsEqual(item.text.utf8) ? response : nil
    }
    private var translation: String? {
        guard let text = currentResponse?.translation, !text.isEmpty, text != item.text else { return nil }
        return text
    }
    private var showingOriginal: Bool { originalSource == item.text }
    private var currentStatus: TranslationStatus { translate != nil && statusSource == item.text ? status : .idle }
    private var currentManualAttempt: Int { manualSource.utf8.elementsEqual(item.text.utf8) ? manualAttempt : 0 }
    private var displayedText: String { showingOriginal ? item.text : translation ?? item.text }
    private var resolvedOfferManual: Bool {
        if let outcome = currentResponse {
            if outcome.decision == "skip" { return false }
            if outcome.decision == "translate" { return outcome.offerManual == true }
            if outcome.offerManual == false { return false }
            return CliTranscript.canOfferManualTranslation(item.text)
        }
        guard !autoTranslate else { return false }
        if persistedVerdict?.skipsAutomaticTranslation(of: item.text, now: Int(Date().timeIntervalSince1970 * 1000)) == true { return false }
        return CliTranscript.canOfferManualTranslation(item.text)
    }
    private var taskMode: TranslationMode {
        guard translate != nil, scenePhase != .background else { return .none }
        if currentManualAttempt > 0 { return .manual }
        if autoTranslate { return .auto }
        return unsettledReply ? .debounce : .none
    }
    private var taskRequest: Request? {
        taskMode == .none ? nil : Request(source: item.text, mode: taskMode, attempt: currentManualAttempt)
    }

    private func triggerManual() {
        manualSource = item.text
        manualAttempt += 1
    }

    @ViewBuilder
    private var translationControl: some View {
        if translation != nil {
            Button {
                originalSource = showingOriginal ? "" : item.text
            } label: {
                AgentReplyActionLabel(title: showingOriginal ? "查看中文" : "查看原文", symbol: "globe")
            }
        } else if currentStatus == .working {
            AgentReplyActionLabel(title: "正在翻译…", busy: true)
        } else if currentStatus == .empty {
            AgentReplyActionLabel(title: "无需翻译")
        } else {
            Button(action: triggerManual) {
                AgentReplyActionLabel(title: currentStatus == .failed ? "重试翻译" : "翻译成中文", symbol: "globe")
            }
        }
    }

    @ViewBuilder
    private var conclusionActions: some View {
        Button {
            copyAgentText(displayedText)
            copied = true
            Task {
                try? await Task.sleep(for: .milliseconds(1500))
                copied = false
            }
        } label: {
            AgentReplyActionLabel(title: copied ? "已复制" : "复制", symbol: copied ? "checkmark" : "doc.on.doc")
                .foregroundStyle(copied ? Theme.nexAgentAccent : Theme.nexAgentMuted)
        }
        .help(copied ? "已复制" : "复制").accessibilityLabel("复制")
        if let branch {
            Button { branch(item.id) } label: {
                AgentReplyActionLabel(title: branching ? "分支中…" : "分支", symbol: "arrow.triangle.branch", busy: branching)
            }
            .disabled(branching)
            .help("分支到新会话").accessibilityLabel("分支到新会话")
        }
    }

    var body: some View {
        let showTranslation = translation != nil || currentStatus != .idle || (translate != nil && resolvedOfferManual)
        VStack(alignment: .leading, spacing: 4) {
            AgentImageMessage(
                text: displayedText, markdown: true, streaming: unsettledReply, messageID: item.id,
                load: load, loadOriginal: loadOriginal, loadVideo: loadVideo
            )
            .frame(maxWidth: .infinity, alignment: .leading)
            if let pages = footer?.pages, !pages.isEmpty { AgentPageCards(paths: pages) }
            if actions || showTranslation || footer?.open != nil || footer?.duration != nil {
                OutlineFlow(spacing: 8) {
                    if showTranslation { translationControl }
                    if actions { conclusionActions }
                    if let footer { footer.durationLink }
                }
                .chatPress()
                .foregroundStyle(Theme.nexAgentMuted)
                .padding(.top, 3)
            }
        }
        .task(id: taskRequest) {
            if let request = taskRequest { await refreshTranslation(request) }
        }
    }

    private func refreshTranslation(_ request: Request) async {
        guard let translate else { return }
        let manual = request.mode == .manual
        let trigger: AgentTranslateTrigger = manual ? .manual : request.mode == .debounce ? .settled : .auto
        var retryAt: Int?
        if manual {
            guard request.attempt != completedManualAttempt else { return }
            statusSource = request.source
            status = .working
        } else {
            guard CliTranscript.hasEnglishCandidate(request.source) else { return }
            let now = Int(Date().timeIntervalSince1970 * 1000)
            if let tag = persistedVerdict, tag.skipsAutomaticTranslation(of: request.source, now: now) {
                response = nil
                guard let due = tag.retryAt else { return }
                retryAt = due
            } else if request.mode == .debounce {
                do { try await Task.sleep(for: .milliseconds(1500)) } catch { return }
            }
        }
        while !Task.isCancelled {
            if let due = retryAt {
                // Clock skew or an already-expired server deadline must not turn into a hot loop.
                let remaining = max(0, due) - Int(Date().timeIntervalSince1970 * 1000)
                let wait = remaining > 0 ? min(max(remaining, 1_000), 3_600_000) : 60_000
                do { try await Task.sleep(for: .milliseconds(wait)) } catch { return }
            }
            do {
                let outcome = try await translate(item, trigger)
                guard !Task.isCancelled else { return }
                responseSource = request.source
                response = outcome
                if manual {
                    completedManualAttempt = request.attempt
                    status = translation == nil ? .empty : .idle
                    return
                }
                guard let due = outcome.retryAt else { return }
                retryAt = due
            } catch {
                guard !Task.isCancelled else { return }
                if manual {
                    completedManualAttempt = request.attempt
                    status = .failed
                } else if retryAt != nil {
                    response = nil
                }
                return
            }
        }
    }
}

private enum AgentToolKind {
    case shell, read, edit, search, mcp, message, think, other

    static func classify(_ name: String) -> Self {
        let lower = name.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if lower == "agentmessage" || lower == "agent_message" { return .message }
        if lower.hasPrefix("mcp__") || lower.hasPrefix("mcp.") || lower.contains("mcp_") || lower.hasPrefix("connector.") { return .mcp }
        if lower.contains("bash") || lower.contains("shell") || lower.contains("exec") || lower.contains("terminal") || lower.contains("command") { return .shell }
        if lower.contains("edit") || lower.contains("write") || lower.contains("patch") || lower.contains("replace") || lower.contains("create") { return .edit }
        if lower.contains("read") || lower.contains("view") || lower.contains("cat") || lower == "ls" || lower.contains("list") || lower == "glob" { return .read }
        if lower.contains("grep") || lower.contains("search") || lower.contains("find") || lower.contains("web") || lower.contains("fetch") || lower.contains("ripgrep") { return .search }
        return .other
    }

    var stepLabel: String {
        switch self {
        case .shell: "运行"
        case .read: "读取"
        case .edit: "编辑"
        case .search: "搜索"
        case .message: "消息"
        case .think: "思考"
        case .mcp, .other: ""
        }
    }

    var isMonoChip: Bool {
        switch self {
        case .shell, .read, .edit, .search: true
        case .mcp, .message, .think, .other: false
        }
    }

    var symbol: String {
        switch self {
        case .shell: "terminal"
        case .read: "doc.text"
        case .edit: "pencil.line"
        case .search: "magnifyingglass"
        case .mcp: "powerplug"
        case .message: "bubble.left"
        case .think: "brain"
        case .other: "wrench"
        }
    }

    var liveLabel: String {
        switch self {
        case .shell: "正在运行命令"
        case .read: "正在读取文件"
        case .edit: "正在修改文件"
        case .search: "正在搜索内容"
        case .mcp: "正在调用外部工具"
        case .message: "正在处理协作者消息"
        case .think: "正在思考"
        case .other: "正在执行工具"
        }
    }

    var requestVerb: String {
        switch self {
        case .shell: "请求执行"
        case .edit: "修改文件"
        case .read: "读取文件"
        case .mcp: "调用外部工具"
        default: "请求操作"
        }
    }

    var cardHeader: String {
        switch self {
        case .shell: "Shell"
        case .read: "Read"
        case .edit: "Edit"
        case .search: "Search"
        case .mcp: "MCP"
        case .message: "协作者消息"
        case .think: "Thinking"
        case .other: "Tool"
        }
    }
}

#if os(iOS)
/// Shared by the read-only peek and execution log. The enclosing page owns scrolling.
struct AgentReadingBlock: View {
    let title: String
    let text: String
    var lines = 6
    var compact = false
    var code = false
    var isError = false
    var time: String? = nil
    var onExpand: (() -> Void)? = nil

    @State private var expanded = false
    @State private var wraps = false
    @State private var copied = false
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        // Bound layout work on every stream update, including very long unbroken lines.
        let prefix = text.prefix(compact ? 360 : 1024)
        let clipped = prefix.endIndex != text.endIndex
        let content = rendered(expanded || !clipped ? text : String(prefix) + "…")
        VStack(alignment: .leading, spacing: compact ? 4 : 0) {
            HStack(spacing: 6) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: title)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(isError ? Theme.danger : Theme.nexAgentInk)
                        .fixedSize(horizontal: false, vertical: true)
                    if let time {
                        Text(time).font(.caption).monospacedDigit().foregroundStyle(Theme.nexAgentMuted)
                    }
                }
                Spacer(minLength: 0)
                if !compact {
                    if expanded || clipped || wraps {
                        Button {
                            expanded.toggle()
                            if expanded { onExpand?() }
                        } label: {
                            HStack(spacing: 4) {
                                if !typeSize.isAccessibilitySize { Text(expanded ? "收起" : "展开") }
                                Image(systemName: expanded ? "chevron.up" : "chevron.down")
                            }
                            .font(.footnote.weight(.medium))
                            .frame(minWidth: 44, minHeight: 44)
                            .contentShape(Rectangle())
                        }
                        .accessibilityLabel((expanded ? "收起" : "展开") + title)
                    }
                    Button {
                        copyAgentText(text)
                        copied = true
                    } label: {
                        Image(systemName: copied ? "checkmark" : "doc.on.doc")
                            .font(.subheadline)
                            .foregroundStyle(copied ? Theme.success : Theme.nexAgentMuted)
                            .frame(minWidth: 44, minHeight: 44)
                            .contentShape(Rectangle())
                    }
                    .accessibilityLabel(copied ? "已复制" : "复制全文，" + title)
                    .task(id: copied) {
                        guard copied else { return }
                        try? await Task.sleep(for: .milliseconds(1500))
                        if !Task.isCancelled { copied = false }
                    }
                }
            }
            .buttonStyle(.plain)
            .foregroundStyle(Theme.nexAgentMuted)

            content
                .lineLimit(expanded ? nil : lines)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background {
                    if !compact && !expanded && !clipped {
                        // Measure at most one extra line. This catches soft wrapping at
                        // the actual width and font size without a full hidden log.
                        GeometryReader { bounds in
                            let height = bounds.size.height
                            content.lineLimit(lines + 1)
                                .fixedSize(horizontal: false, vertical: true)
                                .hidden()
                                .onGeometryChange(for: Bool.self) { $0.size.height > height + 0.5 } action: {
                                    wraps = $0
                                }
                        }
                    }
                }
                .lineSpacing(code ? 2 : 4)
                .foregroundStyle(isError ? Theme.danger : Theme.nexAgentInk)
                .textSelection(.enabled)
        }
    }

    private func rendered(_ source: String) -> Text {
        let mono = Font.system(.footnote, design: .monospaced)
        if code { return Text(verbatim: source).font(mono) }
        let font = compact ? Font.subheadline : .callout
        // Preserve literal line breaks, indentation and incomplete streamed fences.
        // Avoid mounting the full transcript's media, file or link handlers in a peek.
        let fence = "```"
        guard source.contains(fence) else { return Text(verbatim: source).font(font) }
        var result = AttributedString()
        for (index, piece) in source.components(separatedBy: fence).enumerated() {
            if index > 0 {
                var marker = AttributedString(fence)
                marker.font = mono
                marker.foregroundColor = Theme.nexAgentMuted
                result.append(marker)
            }
            var part = AttributedString(piece)
            part.font = index.isMultiple(of: 2) ? font : mono
            result.append(part)
        }
        return Text(result)
    }
}
#endif

/// Mounted only while the right-hand tab / phone page is visible. The model reads a
/// revisioned HTTP log; a classic Core's already-delivered records stay local instead.
struct AgentExecutionDetails: View {
    let model: CliAgentsModel
    let session: CliSession
    let target: CliAgentsModel.ExecutionTarget
    @State private var query = ""
    @State private var following = true
    @State private var olderAnchor: String?
    #if os(macOS)
    @Environment(\.controlActiveState) private var controlActiveState
    @FocusState private var searchFocused: Bool
    #endif

    private var legacy: [CliItem]? {
        let t = model.transcript(target.key)
        guard t.loaded, t.view == nil, t.epoch == target.epoch else { return nil }
        return CliTranscript.conversation(t.items, active: session.state == .running || session.state == .waiting)
            .first { $0.id == target.turnId }?.localDetails
    }

    var body: some View {
        let detail = model.executionDetail(target)
        let items = detail?.items ?? legacy ?? []
        let needle = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let shown = items.filter { item in
            guard item.kind == .tool || (item.kind != .turn && !item.text.isEmpty) else { return false }
            return needle.isEmpty || [item.text, item.name, item.input, item.output ?? "", timestamp(item)].contains { $0.localizedCaseInsensitiveContains(needle) }
        }
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass").foregroundStyle(Theme.nexAgentMuted)
                TextField("搜索执行详情", text: $query).textFieldStyle(.plain)
                    #if os(macOS)
                    .focused($searchFocused)
                    .onReceive(NotificationCenter.default.publisher(for: .nexSessionFind)) { _ in
                        if controlActiveState == .key { searchFocused = true }
                    }
                    #endif
                if !query.isEmpty {
                    Button { query = "" } label: {
                        Image(systemName: "xmark.circle.fill")
                            #if os(iOS)
                            .frame(width: 44, height: 44).contentShape(Rectangle())
                            #endif
                    }
                        .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted).accessibilityLabel("清空搜索")
                }
            }
            #if os(iOS)
            .font(.body).padding(.leading, 12).frame(minHeight: 46)
            #else
            .font(Theme.font(13)).padding(10)
            #endif
            .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 9))
            .padding(12)
            if let error = detail?.error {
                HStack {
                    Text(error).foregroundStyle(Theme.danger)
                    Button("重试") { model.retryDetails(target) }.disabled(detail?.loading == true)
                }.font(.caption).padding(.bottom, 8)
            }
            ScrollViewReader { proxy in
                GeometryReader { viewport in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 14) {
                            if detail?.more == true {
                                Button {
                                    following = false
                                    olderAnchor = shown.first?.id
                                    model.loadOlderDetails(target)
                                } label: {
                                    Text("加载更早的记录")
                                        #if os(iOS)
                                        .font(.subheadline)
                                        .frame(maxWidth: .infinity, minHeight: 44).contentShape(Rectangle())
                                        #endif
                                }
                                .buttonStyle(.plain).font(.caption).foregroundStyle(Theme.nexAgentAccent)
                                .frame(maxWidth: .infinity).disabled(detail?.loading == true)
                            }
                            if shown.isEmpty && detail?.error == nil {
                                if detail?.loading == true {
                                    ProgressView().controlSize(.small).frame(maxWidth: .infinity)
                                } else {
                                    Text(needle.isEmpty ? "暂无执行记录" : "没有匹配的记录")
                                        .font(.caption).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity)
                                }
                            }
                            ForEach(shown) { item in
                                record(item).id(item.id)
                            }
                            Color.clear.frame(height: 1).id("execution-bottom")
                        }
                        .padding(.horizontal, 14).padding(.vertical, 10)
                        .background(GeometryReader { geo in
                            Color.clear.onChange(of: geo.frame(in: .named("execution-log"))) { old, frame in
                                // A growing row changes the content height, not the user's scroll intent.
                                guard needle.isEmpty, olderAnchor == nil else { return }
                                #if os(iOS)
                                if frame.maxY <= viewport.size.height + 24 {
                                    following = true
                                    return
                                }
                                #endif
                                guard abs(frame.minY - old.minY) > 0.5 else { return }
                                following = frame.maxY <= viewport.size.height + 24
                            }
                        })
                    }
                    .coordinateSpace(name: "execution-log")
                    .modifier(InitialBottomScrollModifier())
                    #if os(iOS)
                    .scrollDismissesKeyboard(.interactively)
                    #endif
                    .onChange(of: detail?.revision) { _, _ in
                        if following && needle.isEmpty { proxy.scrollTo("execution-bottom", anchor: .bottom) }
                    }
                    .onChange(of: items.last) { _, _ in
                        if detail == nil && following && needle.isEmpty { proxy.scrollTo("execution-bottom", anchor: .bottom) }
                    }
                    .onChange(of: detail?.loading) { _, loading in
                        if loading != true, let anchor = olderAnchor {
                            olderAnchor = nil
                            if shown.contains(where: { $0.id == anchor }) { proxy.scrollTo(anchor, anchor: .top) }
                        }
                    }
                    .onChange(of: needle) { _, next in
                        if next.isEmpty && following { proxy.scrollTo("execution-bottom", anchor: .bottom) }
                        else if let first = shown.first { proxy.scrollTo(first.id, anchor: .top) }
                    }
                    .overlay(alignment: .bottomTrailing) {
                        if !following && needle.isEmpty && !shown.isEmpty {
                            Button {
                                following = true
                                proxy.scrollTo("execution-bottom", anchor: .bottom)
                            } label: {
                                Image(systemName: "arrow.down")
                                    #if os(iOS)
                                    .frame(width: 44, height: 44)
                                    #else
                                    .frame(width: 34, height: 34)
                                    #endif
                                    .background(Theme.nexAgentSurface, in: Circle())
                                    .overlay(Circle().strokeBorder(Theme.nexAgentBorderStrong))
                            }
                            .buttonStyle(.plain).padding(12).accessibilityLabel("回到最新记录")
                        }
                    }
                }
            }
        }
        .foregroundStyle(Theme.nexAgentInk)
        .background(Theme.nexAgentNav)
        .task(id: model.streamRevision) { model.openDetails(target) }
        .onDisappear { model.closeDetails(target) }
    }

    private func timestamp(_ item: CliItem) -> String {
        guard item.ts > 0 else { return "—" }
        return Date(timeIntervalSince1970: Double(item.ts) / 1000).formatted(
            .dateTime.hour(.twoDigits(amPM: .omitted)).minute(.twoDigits).second(.twoDigits)
        )
    }

    @ViewBuilder
    private func record(_ item: CliItem) -> some View {
        let time = timestamp(item)
        switch item.kind {
        case .tool:
            AgentToolRow(item: item, timeLabel: time, onExpand: { following = false }).equatable()
        #if os(iOS)
        default:
            let title = switch item.kind {
            case .user: "你"
            case .assistant: session.engine.label
            case .thinking: "思考"
            default: item.level == .error ? "错误" : "提示"
            }
            AgentReadingBlock(title: title, text: item.text, lines: item.kind == .thinking ? 1 : 6,
                              isError: item.level == .error, time: time, onExpand: { following = false })
        #else
        case .thinking:
            AgentThinkingRow(text: item.text, timeLabel: time)
        default:
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(time)
                    .font(.caption2)
                    .monospacedDigit()
                    .foregroundStyle(Theme.nexAgentMuted)
                Text(verbatim: item.text)
                    .font(Theme.font(13))
                    .lineSpacing(3)
                    .textSelection(.enabled)
                    .foregroundStyle(item.level == .error ? Theme.danger : Theme.nexAgentInk)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        #endif
        }
    }
}

#if os(macOS)
private struct AgentThinkingRow: View {
    let text: String
    let timeLabel: String
    @State private var expanded = false
    var body: some View {
        let preview = CliTranscript.toolSummary(text)
        VStack(alignment: .leading, spacing: 4) {
            Button { withAnimation(.easeOut(duration: 0.15)) { expanded.toggle() } } label: {
                HStack(spacing: 6) {
                    Image(systemName: "brain").font(.system(size: 11)).foregroundStyle(Theme.nexAgentMuted)
                    Text("思考").font(Theme.font(12, weight: .medium)).foregroundStyle(Theme.nexAgentInk)
                    Text(preview.isEmpty ? "思考过程" : preview)
                        .font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                    Spacer(minLength: 4)
                    Text(timeLabel).font(.caption2).monospacedDigit().foregroundStyle(Theme.nexAgentMuted)
                    Image(systemName: "chevron.right").font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted.opacity(0.65))
                        .rotationEffect(.degrees(expanded ? 90 : 0))
                }
                .padding(.vertical, 3).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if expanded {
                Text(text).font(.caption).foregroundStyle(Theme.nexAgentMuted).textSelection(.enabled)
                    .padding(9)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.nexAgentBorder))
            }
        }
    }
}
#endif

private struct AgentToolRow: View, Equatable {
    let item: CliItem
    let timeLabel: String
    let onExpand: () -> Void
    @State private var open = false
    @Environment(\.agentOpenFile) private var openFile
    #if os(iOS)
    @Environment(\.dynamicTypeSize) private var typeSize
    #endif

    // The callback always pauses following in the same execution page. Keep unrelated
    // revisions from recomputing unchanged summaries and diffs in the lazy stack.
    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.item == rhs.item && lhs.timeLabel == rhs.timeLabel
    }

    private var kind: AgentToolKind { AgentToolKind.classify(item.name) }

    private func toggle() {
        #if os(iOS)
        open.toggle()
        if open { onExpand() }
        #else
        withAnimation(.easeOut(duration: 0.15)) { open.toggle() }
        #endif
    }

    /// A TodoWrite / update_plan call reads as its count, not as raw JSON (ported from `stepChip` in `ExecutionDetails.tsx`).
    private static func stepChip(_ line: String) -> String {
        guard line.range(of: #"^\{"(todos|plan)":\["#, options: .regularExpression) != nil else { return line }
        if let data = line.data(using: .utf8),
           let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let rows = (obj["todos"] ?? obj["plan"]) as? [Any] {
            return "\(rows.count) 项待办"
        }
        return "更新待办"
    }

    #if os(iOS)
    private func phoneHeading(_ title: String, summary: String?, diffs: CliToolDiffResult?) -> some View {
        let tint: Color = switch item.status {
        case .error: Theme.danger
        case .running: Theme.nexAgentInk
        case .ok: Theme.success
        }
        return Button(action: toggle) {
            HStack(spacing: 8) {
                Image(systemName: kind.symbol)
                    .font(.subheadline)
                    .foregroundStyle(item.status == .error ? Theme.danger : Theme.nexAgentMuted)
                    .frame(width: 22)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text(verbatim: title).font(.subheadline.weight(.semibold))
                            .lineLimit(typeSize.isAccessibilitySize ? 2 : 1)
                        Text(CliTranscript.toolStatusText(item.status))
                            .font(.caption.weight(.medium)).foregroundStyle(tint)
                            .layoutPriority(1)
                    }
                    if let summary, summary != title {
                        Text(verbatim: summary)
                            .font(kind.isMonoChip ? .system(.footnote, design: .monospaced) : .footnote)
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                            .truncationMode(kind == .edit || kind == .read ? .head : .tail)
                    }
                    if let diffs {
                        HStack(spacing: 5) {
                            Text("+\(diffs.files.reduce(0) { $0 + $1.added })").foregroundStyle(CodeBlockColors.add)
                            Text("−\(diffs.files.reduce(0) { $0 + $1.removed })").foregroundStyle(CodeBlockColors.del)
                        }
                        .font(.system(.caption, design: .monospaced))
                    }
                    if typeSize.isAccessibilitySize { phoneTime }
                }
                Spacer(minLength: 0)
                if !typeSize.isAccessibilitySize { phoneTime }
                Image(systemName: open ? "chevron.down" : "chevron.right")
                    .font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentMuted)
                    .accessibilityHidden(true)
            }
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityValue(open ? "已展开" : "已收起")
    }

    private var phoneTime: some View {
        Text(timeLabel).font(.caption).monospacedDigit().foregroundStyle(Theme.nexAgentMuted)
    }

    private func fileButton(_ ref: CliFileRef, action: AgentOpenFileAction) -> some View {
        Button { action.open(ref) } label: {
            HStack(spacing: 6) {
                Text(verbatim: ref.path).font(.system(.footnote, design: .monospaced))
                    .lineLimit(open ? nil : 1).truncationMode(.head)
                    .multilineTextAlignment(.leading)
                Image(systemName: "arrow.up.right").font(.caption)
            }
            .foregroundStyle(Theme.nexAgentInk)
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("打开 \(ref.path)")
        .contextMenu {
            Button("复制链接", systemImage: "link") { copyAgentText(ref.path) }
        }
    }
    #else
    private var chevron: some View {
        Image(systemName: "chevron.right").font(.system(size: 9, weight: .semibold))
            .foregroundStyle(Theme.nexAgentMuted.opacity(0.65))
            .rotationEffect(.degrees(open ? 90 : 0))
    }

    @ViewBuilder
    private var leadingMark: some View {
        if item.status == .running {
            ProgressView()
                .controlSize(.mini)
                .frame(width: 13, height: 13)
        } else {
            Image(systemName: kind.symbol)
                .font(.system(size: 11))
                .foregroundStyle(item.status == .error ? Theme.danger : Theme.nexAgentMuted)
                .frame(width: 13)
        }
    }

    @ViewBuilder
    private func trailingMeta(diffs: CliToolDiffResult?) -> some View {
        if let diffs {
            let added = diffs.files.reduce(0) { $0 + $1.added }
            let removed = diffs.files.reduce(0) { $0 + $1.removed }
            HStack(spacing: 4) {
                Text("+\(added)").foregroundStyle(CodeBlockColors.add)
                if removed > 0 {
                    Text("−\(removed)").foregroundStyle(CodeBlockColors.del)
                }
            }
            .font(.system(size: 11, design: .monospaced))
            .monospacedDigit()
            .fixedSize()
        }
        if item.status == .error {
            Text("失败").font(.caption2).foregroundStyle(Theme.danger).fixedSize()
        } else if item.status == .running {
            Text("运行中").font(.caption2).foregroundStyle(Theme.nexAgentAccent).fixedSize()
        }
        Text(timeLabel)
            .font(.caption2)
            .monospacedDigit()
            .foregroundStyle(Theme.nexAgentMuted)
            .fixedSize()
        chevron
    }
    #endif

    var body: some View {
        let isMessage = kind == .message
        let trimmedInput = item.input.trimmingCharacters(in: .whitespacesAndNewlines)
        let sender = trimmedInput.isEmpty ? "协作者" : trimmedInput
        let backgroundTitle = isMessage ? nil : CliTranscript.backgroundTaskTitle(item)
        let rawLine: String = {
            if isMessage {
                let preview = CliTranscript.toolSummary(item.output ?? "")
                return preview.isEmpty ? sender : "\(sender) · \(preview)"
            }
            if let backgroundTitle { return backgroundTitle }
            let s = CliTranscript.toolSummary(trimmedInput)
            return s.isEmpty ? item.name : s
        }()
        let chipText = Self.stepChip(rawLine)
        let actionLabel = kind.stepLabel.isEmpty ? item.name : kind.stepLabel
        let diffs = kind == .edit ? CliToolEdits.toolDiffs(edits: item.edits, output: item.output) : nil
        // a read or edit names its file: the path opens the file viewer, the rest of the row toggles
        let lineFile = isMessage || backgroundTitle != nil || openFile == nil ? nil : AgentFileTools.file(tool: item.name, input: item.input)
        let inputFiles = !open || isMessage || openFile == nil ? nil : AgentFileTools.files(tool: item.name, input: item.input)

        #if os(iOS)
        VStack(alignment: .leading, spacing: 0) {
            phoneHeading(actionLabel, summary: lineFile == nil ? chipText : nil, diffs: diffs)
            if let lineFile, let openFile, inputFiles == nil {
                fileButton(lineFile, action: openFile)
            }
            if open {
                VStack(alignment: .leading, spacing: 6) {
                    if !isMessage {
                        Text(verbatim: item.name)
                            .font(.footnote.weight(.medium)).foregroundStyle(Theme.nexAgentMuted)
                            .textSelection(.enabled)
                        if let inputFiles, let openFile {
                            ForEach(Array(inputFiles.enumerated()), id: \.offset) { _, ref in
                                fileButton(ref, action: openFile)
                            }
                        } else if !trimmedInput.isEmpty, trimmedInput != lineFile?.path {
                            AgentReadingBlock(title: kind == .shell ? "命令" : "输入",
                                              text: item.input, lines: 4, code: true, onExpand: onExpand)
                        }
                        if let diffs {
                            ForEach(Array(diffs.files.enumerated()), id: \.offset) { index, file in
                                DiffBlockView(
                                    file: file,
                                    note: diffs.clipped && index == diffs.files.count - 1 ? "内容较长，只显示了前一部分" : nil
                                )
                            }
                        }
                    }
                    if let output = item.output, !output.isEmpty, !(diffs != nil && TextDiff.looksLikePatch(output)) {
                        AgentReadingBlock(title: isMessage ? "来自 \(sender)" : "输出", text: output,
                                          code: !isMessage, isError: item.status == .error, onExpand: onExpand)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(12)
                .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .padding(.top, 4)
            }
        }
        #else
        VStack(alignment: .leading, spacing: 4) {
            if let lineFile, let openFile {
                HStack(spacing: 6) {
                    Button(action: toggle) {
                        HStack(spacing: 6) {
                            leadingMark
                            if !actionLabel.isEmpty {
                                Text(actionLabel)
                                    .font(Theme.font(12, weight: .medium))
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .fixedSize()
                            }
                        }
                        .padding(.vertical, 3)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    Button { openFile.open(lineFile) } label: {
                        Text(chipText)
                            .font(.system(size: 11.5, design: .monospaced))
                            .foregroundStyle(Theme.nexAgentAccent)
                            .lineLimit(1)
                            .truncationMode(.head)
                            .padding(.vertical, 3)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("打开 \(lineFile.path)")
                    .accessibilityLabel("打开 \(lineFile.path)")
                    #if os(macOS)
                    .contextMenu {
                        Button {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(lineFile.path, forType: .string)
                        } label: {
                            Label("复制链接", systemImage: "link")
                        }
                    }
                    #endif

                    Button(action: toggle) {
                        HStack(spacing: 6) {
                            Spacer(minLength: 4)
                            trailingMeta(diffs: diffs)
                        }
                        .padding(.vertical, 3)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(open ? "收起详情" : "展开详情")
                }
            } else {
                Button(action: toggle) {
                    HStack(spacing: 6) {
                        leadingMark
                        if !actionLabel.isEmpty {
                            Text(actionLabel)
                                .font(Theme.font(12, weight: .medium))
                                .foregroundStyle(Theme.nexAgentInk)
                                .fixedSize()
                        }
                        Text(chipText)
                            .font(kind.isMonoChip ? .system(size: 11.5, design: .monospaced) : Theme.font(12))
                            .foregroundStyle(open ? Theme.nexAgentInk : Theme.nexAgentMuted)
                            .lineLimit(1)
                            .truncationMode(kind == .read || kind == .edit ? .head : .tail)
                        Spacer(minLength: 4)
                        trailingMeta(diffs: diffs)
                    }
                    .padding(.vertical, 3)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }

            if open {
                VStack(alignment: .leading, spacing: 0) {
                    Text(isMessage ? "来自 \(sender)" : item.name)
                        .font(Theme.font(11, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                    Divider().overlay(Theme.nexAgentBorder)
                    if isMessage {
                        if let output = item.output, !output.isEmpty {
                            Text(output).font(Theme.font(12.5)).foregroundStyle(Theme.nexAgentInk)
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.horizontal, 10).padding(.vertical, 8)
                        }
                    } else {
                        VStack(alignment: .leading, spacing: 6) {
                            if !trimmedInput.isEmpty {
                                Text(kind == .shell ? "命令" : "输入").font(.caption2).foregroundStyle(Theme.nexAgentMuted)
                                    .padding(.horizontal, 10).padding(.top, 6)
                            }
                            if let inputFiles, let openFile {
                                // a Codex patch lists every changed path, one per line
                                VStack(alignment: .leading, spacing: 3) {
                                    ForEach(Array(inputFiles.enumerated()), id: \.offset) { _, ref in
                                        Button { openFile.open(ref) } label: {
                                            Text(verbatim: ref.path).font(.system(size: 11, design: .monospaced))
                                                .foregroundStyle(Theme.nexAgentAccent)
                                                .multilineTextAlignment(.leading)
                                        }
                                        .buttonStyle(.plain)
                                        .help("打开 \(ref.path)")
                                        #if os(macOS)
                                        .contextMenu {
                                            Button {
                                                NSPasteboard.general.clearContents()
                                                NSPasteboard.general.setString(ref.path, forType: .string)
                                            } label: {
                                                Label("复制链接", systemImage: "link")
                                            }
                                        }
                                        #endif
                                    }
                                }
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.horizontal, 10).padding(.bottom, 4)
                            } else if !trimmedInput.isEmpty {
                                ToolCodeBlock(text: kind == .shell ? "$ " + trimmedInput : trimmedInput)
                                    .foregroundStyle(Theme.nexAgentInk)
                            }
                            if let diffs {
                                VStack(alignment: .leading, spacing: 8) {
                                    ForEach(Array(diffs.files.enumerated()), id: \.offset) { index, file in
                                        DiffBlockView(
                                            file: file,
                                            note: diffs.clipped && index == diffs.files.count - 1 ? "内容较长，只显示了前一部分" : nil
                                        )
                                    }
                                }
                                .padding(.horizontal, 8)
                                .padding(.vertical, 4)
                            }
                            if let output = item.output, !output.isEmpty, !(diffs != nil && TextDiff.looksLikePatch(output)) {
                                Text("输出").font(.caption2).foregroundStyle(Theme.nexAgentMuted).padding(.horizontal, 10)
                                ToolCodeBlock(text: output)
                                    .foregroundStyle(Theme.nexAgentMuted)
                            }
                        }
                        Divider().overlay(Theme.nexAgentBorder)
                        HStack(spacing: 4) {
                            Spacer()
                            Image(systemName: item.status == .error ? "xmark" : item.status == .running ? "clock" : "checkmark")
                                .font(.system(size: 10, weight: .semibold))
                            Text(item.status == .error ? "失败" : item.status == .running ? "运行中" : "成功")
                                .font(Theme.font(11))
                        }
                        .foregroundStyle(item.status == .error ? Theme.danger : item.status == .running ? Theme.nexAgentAccent : Theme.done)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                    }
                }
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
            }
        }
        #endif
    }
}

// MARK: Requests — Floating Island

/// Request card type: long content ends in an ellipsis, and the phone uses a smaller size so more of it fits.
private enum AgentRequestType {
    #if os(iOS)
    static let questionLines = 4
    static let question: CGFloat = 12.5
    static let option: CGFloat = 12
    static let optionDetail: CGFloat = 11
    #else
    static let questionLines = 6
    static let question: CGFloat = 13.5
    static let option: CGFloat = 13
    static let optionDetail: CGFloat = 12
    #endif
}

struct AgentRequestMinimizedBar: View {
    let record: CliRequestRecord
    var queueCount = 1
    let onExpand: () -> Void

    private var summaryLabel: String {
        let request = record.view
        if request.kind == .question {
            let count = request.questions?.count ?? 0
            let prefix = count > 1 ? "Agent 提问 (\(count) 题)" : "Agent 提问"
            let title = request.questions?.first?.question ?? request.summary
            return title.isEmpty ? prefix : "\(prefix)：\(title)"
        }
        let verb = AgentToolKind.classify(request.tool).requestVerb
        return request.summary.isEmpty
            ? "待审批 · \(request.tool) \(verb)"
            : "待审批 · \(request.tool) \(verb)：\(request.summary)"
    }

    var body: some View {
        Button(action: onExpand) {
            HStack(spacing: 9) {
                Circle().fill(Theme.approval).frame(width: 8, height: 8)
                Text(summaryLabel)
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if queueCount > 1 {
                    Text("待审 1 / \(queueCount)")
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 7).padding(.vertical, 2)
                        .background(Theme.nexAgentInset, in: Capsule())
                }
                Text("去处理")
                    .font(Theme.font(11.5, weight: .semibold))
                    .foregroundStyle(Theme.onInk)
                    .padding(.horizontal, 10).padding(.vertical, 4)
                    .background(Theme.nexAgentSolid, in: Capsule())
            }
            .padding(.horizontal, 12).padding(.vertical, 9)
            .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("展开待处理请求：\(summaryLabel)")
    }
}

private struct RequestDetailItem: Identifiable {
    let id = UUID()
    let title: String
    let text: String
    let description: String?
    let mono: Bool
    let pickLabel: String?
}

struct AgentRequestCard: View {
    let model: CliAgentsModel
    let record: CliRequestRecord
    /// Total pending requests currently queued in this session (shows `待审 1 / N` when > 1).
    var queueCount = 1
    var isModal = false
    var onDiscuss: (() -> Void)? = nil
    var onGuidanceError: ((String) -> Void)? = nil
    var onMinimize: (() -> Void)? = nil
    var onRetry: (() -> Void)? = nil
    var onDismiss: (() -> Void)? = nil
    @State private var selection: CliRequestStore.Selection = [:]
    @State private var other: CliRequestStore.OtherAnswers = [:]
    @State private var step = 0
    @State private var busy: CliDecision?
    @State private var busyAlways = false
    @State private var error = ""
    @State private var detailItem: RequestDetailItem?
    #if os(macOS)
    @State private var keyMonitor = ToneRequestKeyMonitor()
    #endif

    private static let optionLetters = Array("ABCDEFGHIJKLMNOPQRSTUVWXYZ")
    private var request: CliRequest { record.view }

    var body: some View {
        let state = model.cardState(record)
        let open = state == .pending
        Group {
            if (request.kind == .secretFill || request.kind == .secretReveal), let card = request.secret {
                SecretCardPanel(card: card, client: model.currentClient, compact: true)
            } else if state == .expired, let onRetry {
                lapsedCard(onRetry: onRetry, onDismiss: onDismiss)
            } else if !open {
                resolvedPill(state)
            } else if request.kind == .question {
                questionIsland
            } else {
                permissionIsland
            }
        }
        .chatFeedback(.confirmation, trigger: busy != nil) { _, started in started }
        .onChange(of: request.id) { _, _ in
            step = 0
            selection = [:]
            other = [:]
            error = ""
            detailItem = nil
            #if os(macOS)
            installKeyMonitor()
            #endif
        }
        #if os(macOS)
        .background(ToneRequestKeyWindow(monitor: keyMonitor))
        .onAppear { installKeyMonitor() }
        .onDisappear { keyMonitor.remove() }
        #endif
        .sheet(item: $detailItem) { item in
            requestDetailSheet(item)
        }
    }

    private func requestDetailSheet(_ item: RequestDetailItem) -> some View {
        let questions = request.questions ?? []
        let multiQ = questions.count > 1
        let currentStep = min(step, max(0, questions.count - 1))
        let isLast = currentStep >= questions.count - 1
        let entry = questions.indices.contains(currentStep) ? questions[currentStep] : nil
        return VStack(spacing: 0) {
            HStack(spacing: 10) {
                Text(item.title)
                    .font(Theme.font(14.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                Spacer(minLength: 0)
                Button { detailItem = nil } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 28, height: 28)
                        .background(Theme.nexAgentInset, in: Circle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("关闭")
            }
            .padding(.horizontal, 16).padding(.vertical, 12)
            Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)

            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    if item.mono {
                        Text(item.text)
                            .font(.system(size: 12.5, design: .monospaced))
                            .foregroundStyle(Theme.nexAgentInk)
                            .textSelection(.enabled)
                            .padding(12)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    } else {
                        Text(item.text)
                            .font(Theme.font(14.5))
                            .foregroundStyle(Theme.nexAgentInk)
                            .textSelection(.enabled)
                        if let desc = item.description, !desc.isEmpty {
                            Text(desc)
                                .font(Theme.font(13))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .textSelection(.enabled)
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(16)
            }

            if let pickLabel = item.pickLabel, let entry {
                Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)
                HStack {
                    Spacer()
                    islandButton("选择此项", role: .primary) {
                        selection = CliRequestStore.toggle(selection, index: currentStep, label: pickLabel, multi: entry.multiSelect)
                        detailItem = nil
                        if !entry.multiSelect && multiQ && !isLast {
                            step = min(questions.count - 1, currentStep + 1)
                        }
                    }
                }
                .padding(.horizontal, 16).padding(.vertical, 12)
            }
        }
        .background(Theme.nexAgentSurface)
        #if os(iOS)
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.hidden)
        #else
        .frame(minWidth: 380, idealWidth: 460, minHeight: 220, idealHeight: 340)
        #endif
    }

    private func lapsedCard(onRetry: @escaping () -> Void, onDismiss: (() -> Void)?) -> some View {
        let isQuestion = request.kind == .question
        let title: String = {
            if isQuestion {
                let joined = request.questions?.map(\.question).filter { !$0.isEmpty }.joined(separator: " / ") ?? ""
                if !joined.isEmpty { return joined }
                return request.summary.isEmpty ? "Agent 的提问" : request.summary
            }
            return "\(request.tool) · \(AgentToolKind.classify(request.tool).requestVerb)"
        }()
        let shape = RoundedRectangle(cornerRadius: 14, style: .continuous)
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                Image(systemName: "clock")
                    .font(.system(size: 12, weight: .medium))
                Text("已过期 · Agent 没等到你的回复")
                    .font(Theme.font(12, weight: .medium))
                Spacer(minLength: 0)
            }
            .foregroundStyle(Theme.approval)
            .padding(.horizontal, 14)
            .padding(.vertical, 7)
            .background(Theme.approvalSoft)

            VStack(alignment: .leading, spacing: 4) {
                Text(title)
                    .font(Theme.font(13.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                if !isQuestion && !request.summary.isEmpty {
                    Text(request.summary)
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .lineLimit(1)
                }
            }
            .padding(.horizontal, 14)
            .padding(.top, 10)
            .padding(.bottom, 4)

            HStack(spacing: 6) {
                Spacer(minLength: 0)
                if let onDismiss {
                    Button("忽略", action: onDismiss)
                        .font(Theme.font(12.5, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 12)
                        .frame(height: 30)
                        .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                        .buttonStyle(.plain)
                }
                Button(action: onRetry) {
                    HStack(spacing: 5) {
                        Image(systemName: "arrow.counterclockwise")
                            .font(.system(size: 11.5, weight: .semibold))
                        Text("让它重试")
                            .font(Theme.font(12.5, weight: .medium))
                    }
                    .foregroundStyle(Theme.onInk)
                    .padding(.horizontal, 12)
                    .frame(height: 30)
                    .background(Theme.nexAgentSolid, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                    .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                }
                .buttonStyle(TonePressStyle(.button))
            }
            .padding(.horizontal, 10)
            .padding(.top, 6)
            .padding(.bottom, 10)
        }
        .frame(maxWidth: 560, alignment: .leading)
        .clipShape(shape)
        .cardSurface(shape, fill: Theme.nexAgentSurface)
        .accessibilityLabel(isQuestion ? "已过期的提问" : "\(request.tool) 的权限请求已过期")
    }

    private func resolvedPill(_ state: CliCardState) -> some View {
        let isOK = state == .allowed || state == .always || state == .answered
        let label = request.kind == .question
            ? (request.questions?.map(\.question).joined(separator: " / ") ?? (request.summary.isEmpty ? "提问" : request.summary))
            : request.tool
        return HStack(spacing: 8) {
            ZStack {
                Circle().fill(isOK ? Theme.done : (state == .denied ? Theme.danger.opacity(0.14) : Theme.nexAgentInset))
                if isOK {
                    Image(systemName: "checkmark")
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(Theme.onDone)
                } else if state == .denied {
                    Image(systemName: "xmark")
                        .font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(Theme.danger)
                } else {
                    Circle().fill(Theme.nexAgentMuted).frame(width: 5, height: 5)
                }
            }
            .frame(width: 18, height: 18)
            Text(label).font(Theme.font(12.5, weight: .medium)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
            Text("· \(state.text)").font(Theme.font(12.5)).foregroundStyle(Theme.nexAgentMuted)
        }
        .padding(.leading, 6).padding(.trailing, 14).padding(.vertical, 5)
        .raisedSurface(Capsule(), fill: Theme.nexAgentSurface)
    }

    @ViewBuilder
    private var queueBadge: some View {
        if queueCount > 1 {
            Text("待审 1 / \(queueCount)")
                .font(.system(size: 11, weight: .semibold, design: .monospaced))
                .foregroundStyle(Theme.nexAgentMuted)
                .padding(.horizontal, 7).padding(.vertical, 2)
                .background(Theme.nexAgentInset, in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.nexAgentBorder))
        }
    }

    private var permissionIsland: some View {
        let diffs = CliToolEdits.permissionDiffs(tool: request.tool, detail: request.detail)
        let showSummaryDetail = request.summary.count > 64
        let bodyContent = VStack(alignment: .leading, spacing: 10) {
            if !isModal {
                HStack(spacing: 4) {
                    Text(request.tool).font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.nexAgentAccent)
                    Text("· \(AgentToolKind.classify(request.tool).requestVerb)").font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted)
                    queueBadge
                }
            }
            if let diffs, !diffs.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(Array(diffs.enumerated()), id: \.offset) { _, file in
                        DiffBlockView(file: file)
                    }
                }
            } else if !request.summary.isEmpty {
                HStack(alignment: .center, spacing: 8) {
                    Text(request.summary)
                        .font(.system(size: 12.5, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(3)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 12).padding(.vertical, 10)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                    if showSummaryDetail {
                        Button("详情") {
                            detailItem = RequestDetailItem(title: "\(request.tool) 完整内容", text: request.summary, description: nil, mono: true, pickLabel: nil)
                        }
                        .font(Theme.font(12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 11).padding(.vertical, 10)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                        .buttonStyle(.plain)
                        .disabled(busy != nil)
                    }
                }
            }
            if !error.isEmpty { Text(error).font(.caption).foregroundStyle(Theme.danger) }
        }

        let actionBar = OutlineFlow(spacing: 4, trailing: true) {
            islandButton("先聊两句", role: .deny, spinning: busy == .discuss) { submit(.discuss) }
            islandButton("拒绝", role: .deny, keyHint: "Esc", spinning: busy == .deny) { submit(.deny) }
            if request.offersAlways {
                islandButton("总是", role: .secondary, spinning: busyAlways) { submit(.allow, always: true) }
                    .help("本会话总是允许")
                    .accessibilityLabel("本会话总是允许")
            }
            islandButton("允许", role: .primary, keyHint: "↩", spinning: busy == .allow && !busyAlways) { submit(.allow) }
        }
        .disabled(busy != nil)

        return Group {
            if isModal {
                modalFrame(
                    badge: "权限审批",
                    title: "\(request.tool) · \(AgentToolKind.classify(request.tool).requestVerb)",
                    body: { bodyContent },
                    footer: {
                        HStack {
                            Text("授权前不会执行").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                                .fixedSize()
                            actionBar
                        }
                    }
                )
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    bodyContent
                    actionBar
                }
                .padding(.horizontal, 16).padding(.vertical, 14)
                .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
            }
        }
    }

    private func modalFrame<BodyContent: View, FooterContent: View>(
        badge: String?,
        title: String,
        @ViewBuilder body: () -> BodyContent,
        @ViewBuilder footer: () -> FooterContent
    ) -> some View {
        #if os(iOS)
        let shape = UnevenRoundedRectangle(topLeadingRadius: ToneRadius.xl, bottomLeadingRadius: 0, bottomTrailingRadius: 0, topTrailingRadius: ToneRadius.xl, style: .continuous)
        #else
        let shape = RoundedRectangle(cornerRadius: ToneRadius.xl, style: .continuous)
        #endif
        return VStack(spacing: 0) {
            #if os(iOS)
            Capsule()
                .fill(Theme.nexAgentBorderStrong)
                .frame(width: 36, height: 4)
                .padding(.top, 8)
            #endif
            HStack(spacing: 8) {
                if let badge, !badge.isEmpty {
                    Text(badge)
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 7).padding(.vertical, 2)
                        .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                Text(title)
                    .font(Theme.font(13.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                queueBadge
                Spacer(minLength: 4)
                if let onMinimize {
                    Button("收起", action: onMinimize)
                        .font(Theme.font(12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                        .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 16).padding(.vertical, 11)
            Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)

            ScrollView {
                body()
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 16).padding(.vertical, 14)
            }
            #if os(iOS)
            .frame(maxHeight: 420)
            #endif

            Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)
            footer()
                .padding(.horizontal, 16).padding(.vertical, 11)
        }
        .cardSurface(shape, fill: Theme.nexAgentSurface)
        .shadow(color: Theme.shadowInk.opacity(0.14), radius: 22, y: 8)
    }

    private var questionIsland: some View {
        let questions = request.questions ?? []
        let multiQ = questions.count > 1
        let currentStep = min(step, max(0, questions.count - 1))
        let isFirst = currentStep == 0
        let isLast = currentStep >= questions.count - 1
        let entry = questions.indices.contains(currentStep) ? questions[currentStep] : nil
        let currentAnswered = entry.map { CliRequestStore.questionAnswered($0, index: currentStep, selection: selection, other: other) } ?? false
        let canAdvance = currentAnswered || (entry?.optional ?? false)
        let complete = CliRequestStore.answersComplete(questions, selection, other: other)
        let bodyContent = VStack(alignment: .leading, spacing: 12) {
            if let entry {
                questionSection(
                    currentStep,
                    entry,
                    multiQ: multiQ,
                    total: questions.count,
                    isLast: isLast,
                    canAdvance: canAdvance,
                    complete: complete
                )
            } else if !request.summary.isEmpty {
                Text(request.summary).font(.system(size: 12.5, design: .monospaced)).foregroundStyle(Theme.nexAgentInk)
            }
            if !error.isEmpty { Text(error).font(.caption).foregroundStyle(Theme.danger) }
        }
        let footerBar = HStack {
            if multiQ && !isFirst {
                islandButton("上一题", role: .deny) { step = max(0, currentStep - 1) }
                    .disabled(busy != nil)
            }
            OutlineFlow(spacing: 4, trailing: true) {
                islandButton("先聊两句", role: .deny, spinning: busy == .discuss) { submit(.discuss) }
                islandButton("跳过", role: .deny, spinning: busy == .skip) { submit(.skip) }
                    .help("跳过，按你的判断继续")
                // Esc does not answer a question for the user, so this button carries no key hint.
                islandButton("拒绝", role: .deny, spinning: busy == .deny) { submit(.deny) }
                if multiQ && !isLast {
                    islandButton((entry?.optional == true && !currentAnswered) ? "跳过本题" : "下一题", role: .primary, disabled: !canAdvance, keyHint: "↩") {
                        step = min(questions.count - 1, currentStep + 1)
                    }
                    .disabled(!canAdvance)
                } else {
                    islandButton("提交", role: .primary, disabled: !complete, keyHint: "↩", spinning: busy == .allow) { submit(.allow) }
                        .disabled(!complete)
                }
            }
            .disabled(busy != nil)
        }
        return Group {
            if isModal {
                modalFrame(
                    badge: multiQ ? "\(currentStep + 1) / \(questions.count)" : entry?.header,
                    title: "Agent 提问",
                    body: { bodyContent },
                    footer: { footerBar }
                )
            } else {
                VStack(alignment: .leading, spacing: 12) {
                    bodyContent
                    footerBar
                }
                .padding(16)
                .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
            }
        }
    }

    private func questionSection(
        _ index: Int,
        _ question: CliQuestion,
        multiQ: Bool,
        total: Int,
        isLast: Bool,
        canAdvance: Bool,
        complete: Bool
    ) -> some View {
        let chosen = selection[index] ?? []
        let otherOn = chosen.contains(CliRequestStore.otherChoice)
        let allowOther = request.tool != "TerminalPrompt" && question.allowOther
        let onTextSubmit = {
            guard busy == nil else { return }
            if multiQ && !isLast {
                if canAdvance { step = min(total - 1, index + 1) }
            } else if complete {
                submit(.allow)
            }
        }
        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                if !isModal && multiQ {
                    Text("\(index + 1) / \(total)")
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 6).padding(.vertical, 2)
                        .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                if (!isModal || multiQ), let header = question.header, !header.isEmpty {
                    Text(header)
                        .font(Theme.font(11, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 8).padding(.vertical, 2)
                        .background(Theme.nexAgentSoft, in: Capsule())
                }
                Text(question.question)
                    .font(Theme.font(AgentRequestType.question, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(isModal ? nil : AgentRequestType.questionLines)
                    .truncationMode(.tail)
                Spacer(minLength: 4)
                if question.optional { Text("可选").font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                if question.multiSelect { Text("可多选").font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                if !isModal { queueBadge }
            }

            if question.options.isEmpty {
                TextField(question.optional ? "输入回复（可选）…" : "输入回复…", text: otherBinding(index))
                    .textFieldStyle(.plain)
                    .font(Theme.font(13))
                    .padding(.horizontal, 10).padding(.vertical, 8)
                    .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                    .disabled(busy != nil)
                    .onSubmit(onTextSubmit)
            } else {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(Array(question.options.enumerated()), id: \.element.label) { optIndex, option in
                        let on = chosen.contains(option.label)
                        let letter = optIndex < Self.optionLetters.count ? String(Self.optionLetters[optIndex]) : "\(optIndex + 1)"
                        let needsDetail = option.label.count > 26 || (option.description?.count ?? 0) > 26
                        HStack(alignment: .center, spacing: 8) {
                            Button {
                                selection = CliRequestStore.toggle(selection, index: index, label: option.label, multi: question.multiSelect)
                                if !question.multiSelect && multiQ && !isLast {
                                    step = min(total - 1, index + 1)
                                }
                            } label: {
                                HStack(alignment: .center, spacing: 10) {
                                    optionBadge(selected: on, multi: question.multiSelect, marker: letter)
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(option.label)
                                            .font(Theme.font(AgentRequestType.option, weight: .medium))
                                            .foregroundStyle(Theme.nexAgentInk)
                                            .lineLimit(2)
                                        if let description = option.description, !description.isEmpty {
                                            Text(description)
                                                .font(Theme.font(AgentRequestType.optionDetail))
                                                .foregroundStyle(Theme.nexAgentMuted)
                                                .lineLimit(2)
                                        }
                                    }
                                    Spacer(minLength: 0)
                                }
                                .padding(.horizontal, 12).padding(.vertical, 9)
                                .background(on ? Theme.nexAgentSoft : Color.clear, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(on ? Theme.nexAgentAccent : Theme.nexAgentBorder))
                                .contentShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                            }
                            .chatPress(.row)
                            .disabled(busy != nil)

                            if needsDetail {
                                Button("详情") {
                                    detailItem = RequestDetailItem(
                                        title: "选项 \(letter) 完整内容",
                                        text: option.label,
                                        description: option.description,
                                        mono: false,
                                        pickLabel: option.label
                                    )
                                }
                                .font(Theme.font(12, weight: .medium))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .padding(.horizontal, 11).padding(.vertical, 10)
                                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                                .chatPress(.row)
                                .disabled(busy != nil)
                                .accessibilityLabel("查看选项 \(letter) 详情")
                            }
                        }
                    }

                    if allowOther {
                        VStack(alignment: .leading, spacing: 8) {
                            Button {
                                selection = CliRequestStore.toggle(selection, index: index, label: CliRequestStore.otherChoice, multi: question.multiSelect)
                            } label: {
                                HStack(spacing: 10) {
                                    optionBadge(selected: otherOn, multi: question.multiSelect, marker: "…")
                                    Text(question.multiSelect ? "其他补充" : "其他（自定义输入）")
                                        .font(Theme.font(13, weight: .medium))
                                        .foregroundStyle(Theme.nexAgentInk)
                                    Spacer(minLength: 0)
                                }
                                .contentShape(Rectangle())
                            }
                            .chatPress(.row)
                            .disabled(busy != nil)

                            if otherOn {
                                TextField(question.multiSelect ? "输入补充内容…" : "输入自定义回复…", text: otherBinding(index))
                                    .textFieldStyle(.plain)
                                    .font(Theme.font(13))
                                    .padding(.horizontal, 10).padding(.vertical, 7)
                                    .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                                    .padding(.leading, question.multiSelect ? 27 : 34)
                                    .disabled(busy != nil)
                                    .onSubmit(onTextSubmit)
                            }
                        }
                        .padding(.horizontal, 12).padding(.vertical, 9)
                        .background(otherOn ? Theme.nexAgentSoft : Color.clear, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(otherOn ? Theme.nexAgentAccent : Theme.nexAgentBorder))
                    }
                }
            }
        }
    }

    private func otherBinding(_ index: Int) -> Binding<String> {
        Binding(get: { other[index] ?? "" }, set: { other[index] = $0 })
    }

    @ViewBuilder
    private func optionBadge(selected: Bool, multi: Bool, marker: String) -> some View {
        if multi {
            ZStack {
                RoundedRectangle(cornerRadius: 5, style: .continuous)
                    .fill(selected ? Theme.nexAgentSolid : Color.clear)
                    .overlay(RoundedRectangle(cornerRadius: 5, style: .continuous).strokeBorder(selected ? Theme.nexAgentSolid : Theme.nexAgentBorderStrong, lineWidth: 1.5))
                if selected {
                    Image(systemName: "checkmark").font(.system(size: 10, weight: .semibold)).foregroundStyle(Theme.onInk)
                }
            }
            .frame(width: 17, height: 17)
        } else {
            ZStack {
                Circle().fill(selected ? Theme.nexAgentSolid : Theme.nexAgentInset)
                Text(selected ? "✓" : marker)
                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
                    .foregroundStyle(selected ? Theme.onInk : Theme.nexAgentMuted)
            }
            .frame(width: 24, height: 24)
        }
    }

    private enum IslandRole { case deny, secondary, primary }

    private func islandButton(
        _ title: String,
        role: IslandRole,
        disabled: Bool = false,
        keyHint: String? = nil,
        spinning: Bool = false,
        action: @escaping () -> Void
    ) -> some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        return Button(action: action) {
            HStack(spacing: 5) {
                Text(title)
                    .font(Theme.font(13, weight: role == .primary ? .semibold : .medium))
                #if os(macOS)
                if let keyHint {
                    Text(keyHint)
                        .font(Theme.font(11.5))
                        .opacity(0.55)
                }
                #endif
            }
            .foregroundStyle(role == .primary ? Theme.onInk : role == .deny ? Theme.nexAgentMuted : Theme.nexAgentInk)
            .opacity(spinning ? 0 : 1)
            .overlay {
                if spinning {
                    ProgressView().controlSize(.small).scaleEffect(0.72)
                }
            }
            .padding(.horizontal, role == .primary ? 12 : 8)
            .frame(height: 32)
            .background(role == .primary ? Theme.ink : Color.clear, in: shape)
            .contentShape(shape)
            .chatHitTarget()
        }
        .buttonStyle(TonePressStyle(.button))
        .opacity(disabled ? 0.42 : 1)
    }

    #if os(macOS)
    private func installKeyMonitor() {
        keyMonitor.install { code in handleKey(code) }
    }

    /// The monitor has already checked the window, the focus and that this card is the only one listening there.
    private func handleKey(_ code: UInt16) -> Bool {
        guard model.cardState(record) == .pending,
              request.kind != .secretFill,
              request.kind != .secretReveal,
              detailItem == nil,
              busy == nil else {
            return false
        }
        let isReturn = code == 36 || code == 76
        if code == 53 {
            // Esc declines a permission; it never answers a question for the user (Web minimizes instead).
            guard request.kind != .question else { return false }
            submit(.deny)
            return true
        }
        guard isReturn else { return false }
        if request.kind == .question {
            let questions = request.questions ?? []
            let multiQ = questions.count > 1
            let currentStep = min(step, max(0, questions.count - 1))
            let isLast = currentStep >= questions.count - 1
            let entry = questions.indices.contains(currentStep) ? questions[currentStep] : nil
            let currentAnswered = entry.map { CliRequestStore.questionAnswered($0, index: currentStep, selection: selection, other: other) } ?? false
            let canAdvance = currentAnswered || (entry?.optional ?? false)
            if multiQ && !isLast {
                guard canAdvance else { return false }
                step = min(questions.count - 1, currentStep + 1)
                return true
            }
            guard CliRequestStore.answersComplete(questions, selection, other: other) else { return false }
            submit(.allow)
            return true
        }
        submit(.allow)
        return true
    }
    #endif

    private func submit(_ decision: CliDecision, always: Bool = false) {
        guard busy == nil else { return }
        busy = decision
        busyAlways = always
        error = ""
        Task {
            do {
                try await model.answer(request, decision: decision, selection: selection, other: other, always: always)
                if decision == .discuss { onDiscuss?() }
            } catch {
                let message = CliAgentsModel.answerErrorText(error)
                self.error = message
                if (decision == .discuss || decision == .skip), CoreError.wrap(error).code == "unknown" {
                    onGuidanceError?(message)
                }
            }
            busy = nil; busyAlways = false
        }
    }
}

// MARK: Composer (Direct stopped typing, Inset Queue + Withdraw, Goal Mode, Files, Notes, Slash Skills)

struct AgentCompactStatus: View {
    let model: CliAgentsModel
    let session: CliSession
    let entry: CliQueuedEntry
    @Binding var error: String
    @State private var changing = false

    var body: some View {
        HStack(spacing: 10) {
            switch entry.status {
            case "pending":
                Text("本轮结束后压缩")
                action("撤销")
            case "claimed":
                Text("正在压缩上下文…")
            case "failed":
                Text(FailureText.message(entry.errorMessage ?? "", fallback: "压缩失败"))
                action("重试", retry: true).disabled(!model.supportsCompact(session))
                action("取消")
            case "uncertain":
                Text("压缩结果待确认")
                action("关闭")
            default: EmptyView()
            }
        }
        .font(.caption).foregroundStyle(Theme.nexAgentMuted)
        .lineLimit(1).buttonStyle(.plain).disabled(changing)
        .padding(.horizontal, 12).padding(.top, 6)
    }

    private func action(_ label: String, retry: Bool = false) -> some View {
        Button {
            guard !changing else { return }
            changing = true; error = ""
            Task {
                defer { changing = false }
                do {
                    if retry { try await model.compact(session, retry: entry) }
                    else { try await model.withdrawQueued(entry, in: session.key) }
                } catch { self.error = CliErrorText.text(for: error) }
            }
        } label: {
            Text(label).foregroundStyle(Theme.nexAgentAccent)
                #if os(iOS)
                .frame(minWidth: 44, minHeight: 44)
                #endif
                .contentShape(Rectangle())
        }
    }
}

private enum PastedCardAction: Equatable {
    case expand(UUID)
    case remove(UUID)
}

private struct AgentComposer: View {
    let client: CoreClient
    @StateObject private var dictation = DictationController()
    private var dictating: Bool { dictation.isActive }
    let model: CliAgentsModel
    let session: CliSession
    let telemetry: AgentComposerTelemetrySnapshot?
    let refreshQuotas: @MainActor () async -> Void
    let celebrateNonce: Int
    var autoFocus: Bool = false
    @Binding var pending: [AgentPendingSend]
    @Binding var sending: Bool
    @Binding var takingOver: Bool
    @Binding var notes: [CliNote]
    @Binding var guides: [AgentGuide]
    @Binding var editingQueue: CliQueuedEntry?
    @Binding var previewingPastedCard: PastedTextCard?
    @Binding var pastedCardAction: PastedCardAction?
    let onPreviewPastedCard: (PastedTextCard) -> Void
    let discussionFocusRequest: Int
    let editingRevision: Bool
    var onOpenInSide: ((String) -> Void)? = nil
    var onWillSend: (() -> Void)? = nil
    let focusBridge: IOSKeyboardDismissBridge
    let onKeyChange: (CliSessionKey) -> Void

    @AppStorage(NexAgentComposerPrefs.companionsKey) private var companionsEnabled = true
    @State private var localCelebrate = 0
    @State private var editedQueueText = ""
    @State private var queueError = ""
    @State private var draft = ""
    @State private var textCards: [PastedTextCard] = []
    #if os(macOS)
    @State private var suppressPasteDetect = false
    #endif
    @State private var pendingSendRetry: (key: CliSessionKey, payload: String, queued: Bool, clientMessageId: String, requestId: String)?
    @State private var error = ""
    @State private var images: [CliImageUpload] = []
    @State private var files: [CliFileUpload] = []
    @State private var goal: String? = nil
    @State private var effort: String?
    @State private var chosenModel = ""
    @State private var hydratedKey: CliSessionKey?
    @State private var showingSkills = false
    #if os(iOS)
    @MainActor
    private final class GeometryCache {
        var roomAbove: CGFloat = 0
    }

    /// The context window card, drawn above the box like Web's (Android, Windows) instead of an arrowed popover.
    @State private var contextOpen = false
    @State private var contextAccountID: String?
    /// How far the box's top is below the conversation's top: the card's room (only publishes while open).
    @State private var roomAbove: CGFloat = 0
    @State private var geometryCache = GeometryCache()
    #endif
    /// The picked skill as a removable chip (`/name`, Codex `$name`), sent ahead of the message as on Web.
    @State private var skill = ""
    @State private var skillQuery = ""
    @State private var slashSearch = false
    @State private var showingModels = false
    @State private var showingNotesPopover = false
    @State private var editingNoteId: String?
    @State private var editingNoteBody = ""
    @State private var catalog = CliModelCatalog(models: [])
    @State private var catalogScope = ""
    @State private var catalogState: CliCatalogLoadState = .unloaded
    @State private var modelLoadGeneration = 0
    @State private var modelSelectionVersion = 0
    @State private var chosenModelFromUser = false
    @State private var userExplicitlySelectedDefaultModel = false
    @State private var loadingModels = false
    @State private var modelError = ""
    @State private var permission: (mode: CliPermissionMode, pending: Bool)?
    @Environment(\.scenePhase) private var scenePhase
    #if os(macOS)
    @Environment(\.controlActiveState) private var controlActiveState
    #else
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    #endif
    @State private var reportedDraftKey: CliSessionKey?
    @State private var draftRenewTask: Task<Void, Never>?
    @State private var draftEditNonce = 0
    #if os(iOS)
    @State private var composerFocused = false
    #else
    @FocusState private var composerFocused: Bool
    #endif
    @State private var composerInput = ComposerInput()

    private static let draftActiveWindow: TimeInterval = 30
    private static let draftRenewInterval: TimeInterval = 10

    private struct DraftPresenceState: Equatable {
        let key: CliSessionKey
        let nonempty: Bool
        let ready: Bool
        let visible: Bool
        let editNonce: Int
    }

    private var composerVisible: Bool {
        #if os(macOS)
        scenePhase == .active && controlActiveState == .key
        #else
        scenePhase == .active
        #endif
    }

    private var features: [String] { model.device(session.deviceId)?.cliAgents?.features ?? [] }
    private var deviceOnline: Bool { model.device(session.deviceId)?.online ?? session.online }
    private var canListModels: Bool { features.contains("models") }
    private var catalogInvalidationGen: Int {
        model.catalogInvalidationGeneration(deviceId: session.deviceId, engine: session.engine)
    }
    private var canSetOnResume: Bool { features.contains("launchOptions") }
    private var canListSkills: Bool { features.contains("skills") && (session.engine != .agy || session.sendVia == "acp") }
    private var supportsCompact: Bool { model.supportsCompact(session) }
    private var compactInstructions: String? {
        CliCompact.instructions(in: draft, engine: session.engine)
    }
    private var compactDisabled: Bool { sending || takingOver || model.hasCompact(session.key) }
    private var canConfigureProtocol: Bool { (session.managedProtocol || session.canTakeOverProtocol) && session.state == .idle && canSetOnResume }
    private var composerMode: CliComposerMode { CliSessions.composerMode(session) }
    private var blockedTakeoverHint: String? {
        guard case .blocked(let hint) = composerMode,
              session.online,
              session.state != .stopped,
              !model.isTeamWorker(session),
              CliSessions.deviceBlocker(model.device(session.deviceId), engine: session.engine) == nil,
              let forkEngines = model.device(session.deviceId)?.cliAgents?.forkEngines,
              forkEngines.contains(session.engine) else { return nil }
        let meta = model.workbenchMeta
        if let parent = model.parentKey(of: session), meta[parent]?.parent != nil { return nil }
        return hint
    }
    private var showsQueue: Bool {
        switch composerMode {
        case .blocked: false
        case .stopped(let hint): hint == nil
        case .send: true
        }
    }
    private var canStop: Bool {
        if model.queues[session.key]?.compactEntry?.status == "claimed" { return false }
        if case .send(let running) = composerMode { return running }
        return false
    }
    private var activeAccountID: String? { model.workbenchMeta[session.key]?.activeAccountId ?? session.accountId }
    private var currentCatalogScope: String { "\(session.deviceId)\n\(session.engine.rawValue)\n\(activeAccountID ?? "")" }
    private var activeCatalog: CliModelCatalog {
        if catalogScope == currentCatalogScope { return catalog }
        return model.cachedModels(deviceId: session.deviceId, engine: session.engine, accountId: activeAccountID) ?? CliModelCatalog(models: [])
    }
    private var activeCatalogState: CliCatalogLoadState {
        if catalogScope == currentCatalogScope { return catalogState }
        if let cached = model.cachedModels(deviceId: session.deviceId, engine: session.engine, accountId: activeAccountID),
           !cached.models.isEmpty {
            return .loadedNonEmpty
        }
        return .unloaded
    }
    private var effectiveEffort: String? {
        hydratedKey == session.key ? effort : (AgentDrafts.savedEffort(for: session.key, launchedFrom: model.launchedFrom[session.key]) ?? effort)
    }
    private var effectiveChosenModel: String {
        hydratedKey == session.key ? chosenModel : (AgentDrafts.savedModel(for: session.key, launchedFrom: model.launchedFrom[session.key]) ?? chosenModel)
    }
    private var isDynamicCatalogEngine: Bool { session.engine == .agy || session.engine == .zcode }
    private var isDynamicChosenModelConfirmedUnavailable: Bool {
        let modelId = effectiveChosenModel
        guard isDynamicCatalogEngine, !modelId.isEmpty else { return false }
        switch activeCatalogState {
        case .loadedNonEmpty:
            return !activeCatalog.models.contains(where: { $0.id == modelId })
        case .loadedEmpty:
            return true
        case .unloaded, .failed:
            return false
        }
    }
    private var isDynamicChosenModelOmitted: Bool {
        if isDynamicChosenModelConfirmedUnavailable { return true }
        let modelId = effectiveChosenModel
        guard isDynamicCatalogEngine, !modelId.isEmpty else { return false }
        let userPicked = hydratedKey == session.key && chosenModelFromUser
        switch activeCatalogState {
        case .unloaded, .failed:
            return !userPicked
        case .loadedNonEmpty, .loadedEmpty:
            return false
        }
    }
    private var outboundChosenModel: String {
        isDynamicChosenModelOmitted ? "" : effectiveChosenModel
    }
    private var outboundEffort: String? {
        guard let current = effectiveEffort, !current.isEmpty else { return nil }
        let targetModel = outboundChosenModel
        let validEfforts = offeredEfforts(for: targetModel)
        if isDynamicCatalogEngine {
            let userPicked = hydratedKey == session.key && chosenModelFromUser
            switch activeCatalogState {
            case .loadedNonEmpty:
                guard !validEfforts.isEmpty, validEfforts.contains(current) else { return nil }
            case .loadedEmpty:
                return nil
            case .unloaded, .failed:
                if !userPicked && isDynamicChosenModelOmitted { return nil }
                if !validEfforts.isEmpty && !validEfforts.contains(current) { return nil }
            }
        }
        return CliLaunches.resolveEffort(engine: session.engine, offered: validEfforts, preferred: current)
    }
    private var canSetOnSend: Bool { session.engine == .claude && session.liveIn == .nexbot && session.terminal != nil }
    private var runningModel: String { session.model?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "" }
    private var fallbackModel: String { runningModel.isEmpty ? (activeCatalog.current ?? "") : runningModel }
    private func offeredEfforts(for modelId: String) -> [String] {
        let effectiveModel = modelId.isEmpty ? fallbackModel : modelId
        let explicit = activeCatalog.models.first { $0.id == effectiveModel }?.efforts
        if session.engine == .agy || session.engine == .zcode {
            return explicit ?? []
        }
        if let explicit, !explicit.isEmpty { return explicit }
        return CliLaunches.efforts[session.engine] ?? []
    }
    private var offered: [String] { offeredEfforts(for: effectiveChosenModel) }
    private func selectModel(_ nextModel: String) {
        modelSelectionVersion &+= 1
        chosenModel = nextModel
        chosenModelFromUser = true
        userExplicitlySelectedDefaultModel = nextModel.isEmpty
        let nextOffered = offeredEfforts(for: nextModel)
        if nextOffered.isEmpty {
            effort = nil
            AgentDrafts.efforts[session.key] = nil
        } else if session.engine == .agy || session.engine == .zcode {
            if !nextModel.isEmpty {
                let preferred = effectiveEffort ?? activeCatalog.currentEffort ?? "high"
                let calibrated = CliLaunches.resolveEffort(engine: session.engine, offered: nextOffered, preferred: preferred) ?? nextOffered.first
                effort = calibrated
                AgentDrafts.efforts[session.key] = calibrated
            } else if let current = effectiveEffort, !current.isEmpty, !nextOffered.contains(current) {
                effort = nil
                AgentDrafts.efforts[session.key] = nil
            }
        } else if let current = effectiveEffort, !current.isEmpty, !nextOffered.contains(current) {
            let calibrated = CliLaunches.resolveEffort(engine: session.engine, offered: nextOffered, preferred: activeCatalog.currentEffort ?? "high")
            effort = calibrated
            AgentDrafts.efforts[session.key] = calibrated
        }
    }
    private var effortLevels: [String] { session.engine == .agy || session.engine == .zcode ? offered : CliLaunches.reasoningLevels }
    private var selectedEffort: String {
        let preferred = effectiveEffort ?? activeCatalog.currentEffort
        if session.engine == .agy || session.engine == .zcode {
            return CliLaunches.resolveEffort(engine: session.engine, offered: offered, preferred: preferred ?? "high") ?? ""
        }
        return CliLaunches.reasoningChoice(preferred)
    }
    private var resolvedEffort: String? { CliLaunches.resolveEffort(engine: session.engine, offered: offered, preferred: selectedEffort) }

    private var effectivePermission: CliPermissionMode? {
        if permission?.pending == true { return permission?.mode }
        return session.permissions ?? permission?.mode
    }

    private var permissionChoice: AgentPermissionChoice? {
        let modes = CliPermissions.modes(engine: session.engine, features: features)
        guard !modes.isEmpty else { return nil }
        let takesNow = session.state == .stopped || session.managedProtocol || session.canTakeOverProtocol
        return AgentPermissionChoice(engine: session.engine, modes: modes, value: effectivePermission,
                                     pending: permission?.pending == true ? (takesNow ? "发送下一条消息时生效" : "会话下次启动时生效") : nil) { mode in
            let matchesActive: Bool
            if let active = session.permissions {
                matchesActive = (active == mode)
            } else {
                matchesActive = (permission?.pending != true && permission?.mode == mode)
            }
            let next = (mode, !matchesActive)
            permission = next
            AgentDrafts.permissions[session.key] = next
        }
    }
    private var pendingPermission: CliPermissionMode? { permission?.pending == true ? permission?.mode : nil }
    private func tookPermission(_ key: CliSessionKey, _ mode: CliPermissionMode) {
        permission = (mode, false)
        AgentDrafts.permissions[key] = (mode, false)
    }

    private struct ComposerSnapshot {
        let goalBlocked: Bool
        let hasCompact: Bool
        let compactIssue: String?
        let hasPayload: Bool
        let tooLong: Bool
        let canSend: Bool
    }

    private var pastedCardStyle: PastedTextCardStyle {
        #if os(iOS)
        .minimal
        #else
        .detailed
        #endif
    }

    private func skillPrefix() -> String? {
        guard !skill.isEmpty else { return nil }
        // Claude's native inbox does not expand slash skills; ask for the Skill tool instead, as Web does.
        return session.engine == .claude && session.sendVia == "inbox"
            ? "请调用 Skill 工具使用「\(skill.dropFirst())」技能。" : skill
    }

    private func extraComposedBytes(skillPrefix: String?, goal: String?, hasGoal: Bool, limit: Int) -> (bytes: Int, parts: Int) {
        var bytes = 0
        var parts = 0
        if let skillPrefix, !skillPrefix.isEmpty {
            parts += 1
            bytes += PastedTextCard.cappedUTF8Count(of: skillPrefix, limit: limit)
            if bytes > limit { return (bytes, parts) }
        }
        if hasGoal, let goal {
            parts += 1
            let trimmed = goal.trimmingCharacters(in: .whitespacesAndNewlines)
            bytes += "当前目标：".utf8.count + PastedTextCard.cappedUTF8Count(of: trimmed, limit: limit)
            if bytes > limit { return (bytes, parts) }
        }
        let wrapper = "引用「」\n注释：".utf8.count
        for note in notes {
            parts += 1
            bytes += wrapper
                + PastedTextCard.cappedUTF8Count(of: note.quote, limit: limit)
                + PastedTextCard.cappedUTF8Count(of: note.body, limit: limit)
            if bytes > limit { return (bytes, parts) }
        }
        return (bytes, parts)
    }

    private func evaluateComposer() -> ComposerSnapshot {
        let hasDraft = PastedTextCard.hasNonWhitespace(draft)
        let hasGoal = goal.map(PastedTextCard.hasNonWhitespace) ?? false
        let goalBlocked = goal != nil && !hasGoal
        let compact = hasDraft ? compactInstructions : nil
        let isCompact = compact != nil
        let compactIssue: String?
        if let instructions = compact {
            if !textCards.isEmpty || !images.isEmpty || !files.isEmpty || !notes.isEmpty || goal != nil {
                compactIssue = "请单独发送压缩命令"
            } else {
                compactIssue = model.compactBlocker(session, instructions: instructions)
            }
        } else {
            compactIssue = nil
        }
        let hasPayload = !images.isEmpty || !files.isEmpty || !textCards.isEmpty
            || !skill.isEmpty || !notes.isEmpty || hasGoal || hasDraft
        let limit = CoreClient.cliMaxSendBytes
        let extra = extraComposedBytes(skillPrefix: skillPrefix(), goal: goal, hasGoal: hasGoal, limit: limit)
        let tooLong = PastedTextCard.exceedsUTF8Limit(
            extraBytes: extra.bytes,
            extraParts: extra.parts,
            draft: draft,
            hasDraft: hasDraft,
            cards: textCards,
            limit: limit
        )
        let canSend = !dictating && hasPayload && !PastedTextCard.isBareSlash(draft)
            && !goalBlocked && !tooLong && !sending && !takingOver && compactIssue == nil
            && !editingRevision
        return ComposerSnapshot(
            goalBlocked: goalBlocked,
            hasCompact: isCompact,
            compactIssue: compactIssue,
            hasPayload: hasPayload,
            tooLong: tooLong,
            canSend: canSend
        )
    }

    private var composedText: String {
        let trimmedGoal = goal?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        var parts: [String] = []
        if let prefix = skillPrefix() {
            parts.append(prefix)
        }
        if !trimmedGoal.isEmpty { parts.append("当前目标：" + trimmedGoal) }
        let trimmed = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty { parts.append(textCards.isEmpty ? trimmed : draft) }
        for card in textCards {
            parts.append(card.text)
        }
        for n in notes {
            parts.append("引用「\(n.quote)」\n注释：\(n.body)")
        }
        return parts.joined(separator: "\n\n")
    }

    private func markProgrammaticDraftInsert() {
        composerInput.finishComposing()
        #if os(macOS)
        suppressPasteDetect = true
        #endif
    }

    private func setDraftProgrammatically(_ next: String) {
        if draft != next {
            markProgrammaticDraftInsert()
            draft = next
        }
    }

    private func expandPastedCardToInput(_ card: PastedTextCard) {
        guard !sending, !takingOver else { return }
        guard textCards.contains(where: { $0.id == card.id }) else {
            if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
            return
        }
        setDraftProgrammatically(PastedTextCard.appendToDraft(draft, cardText: card.text))
        textCards.removeAll { $0.id == card.id }
        if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
        composerFocused = true
    }

    private func removePastedCard(_ card: PastedTextCard) {
        guard !sending, !takingOver else { return }
        textCards.removeAll { $0.id == card.id }
        if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
    }

    private var queueSnapshot: CliSessionQueue? { model.queues[session.key] }
    private var trayMessages: [AgentQueuedMessage] {
        let guided = Set(guides.filter { $0.key == session.key }.map(\.id))
        let liveEntries = (queueSnapshot?.entries ?? []).filter {
            !$0.isHiddenInQueue
                && ($0.revisesMessageId == nil || $0.status != "claimed")
                && ["pending", "claimed", "uncertain", "failed"].contains($0.status)
                // Same as Web `isVisibleQueueEntry`: an in-flight direct send or team mail is not a queued message.
                && ($0.status != "claimed" || $0.delivery != "send")
                && !guided.contains($0.id)
        }
        var items = liveEntries.map(AgentQueuedMessage.init)
        if let editingQueue, !items.contains(where: { $0.entry?.id == editingQueue.id }) {
            items.append(AgentQueuedMessage(editingQueue))
        }
        let localQueue = pending.filter(\.queueSubmission)
        let matchedIDs = Set(liveEntries.compactMap(\.clientMessageId) + liveEntries.map(\.id))
        for local in localQueue {
            if matchedIDs.contains(local.id.uuidString) || (local.outboxID.map(matchedIDs.contains) == true) { continue }
            items.append(AgentQueuedMessage(local))
        }
        return items.sorted { ($0.at, $0.entry?.seq ?? Int.max) < ($1.at, $1.entry?.seq ?? Int.max) }
    }
    private var queuePausedNotice: Bool {
        guard let queue = queueSnapshot, queue.paused else { return false }
        if queue.compactEntry?.status == "uncertain" && queue.pauseReason == "uncertain" { return false }
        if queue.pauseReason == "uncertain" {
            return trayMessages.contains { $0.entry == nil || $0.entry?.status == "pending" } || queue.compactEntry?.status == "pending"
        }
        return !trayMessages.isEmpty || queue.compactEntry?.status == "pending"
    }
    private var hasQueueTray: Bool { !trayMessages.isEmpty || queuePausedNotice || !queueError.isEmpty }
    private var showCompanions: Bool { companionsEnabled && !hasQueueTray }

    private var trayPendingRequests: [CliRequestRecord] { model.cards(session.key).filter { model.cardState($0) == .pending } }
    private var traySteerQuestionId: String? {
        guard canSetOnSend, session.state == .running || session.state == .waiting else { return nil }
        guard trayPendingRequests.count == 1, let question = trayPendingRequests.first?.view,
              question.kind == .question, question.tool == "AskUserQuestion" else { return nil }
        return question.id
    }
    private var trayInterruptWaiting: Bool { canSetOnSend && session.state == .waiting && trayPendingRequests.isEmpty }
    private var trayCanSteer: Bool {
        guard session.online, !model.compactBlocksMessages(session.key), queueSnapshot?.paused != true else { return false }
        if traySteerQuestionId != nil || trayInterruptWaiting { return true }
        guard trayPendingRequests.isEmpty, session.state == .running else { return false }
        let claudeInbox = session.engine == .claude && session.sendVia == "inbox" && features.contains("inboxSteer")
        return (session.liveIn == .nexbot && session.terminal != nil) || session.managedProtocol || claudeInbox
    }
    private var traySteerLabel: String? {
        guard trayCanSteer else { return nil }
        return traySteerQuestionId != nil ? "取消提问并引导" : trayInterruptWaiting ? "中断并引导" : "引导"
    }

    private func runQueueAction(_ action: @escaping @MainActor () async throws -> Void) {
        guard !sending else { return }
        sending = true
        queueError = ""
        Task {
            defer { sending = false }
            do { try await action() } catch { queueError = CliErrorText.text(for: error, fallback: "操作失败") }
        }
    }

    private func steerQueuedFromTray(_ entry: CliQueuedEntry) {
        guard !sending, trayCanSteer, !entry.isHiddenInQueue else { return }
        let items = model.transcript(session.key).items
        let at = Int(Date().timeIntervalSince1970 * 1000)
        let turn = CliTranscript.conversation(items, active: session.state == .running || session.state == .waiting).last
        let sessionGuides = guides.filter { $0.key == session.key }
        let guide = AgentGuide(
            key: session.key,
            entry: entry,
            at: at,
            known: Set(items.map(\.id)),
            tail: AgentGuide.capture(turn, id: entry.id, at: at, guides: sessionGuides)
        )
        let questionId = traySteerQuestionId
        let interrupt = trayInterruptWaiting
        guides.append(guide)
        runQueueAction {
            do {
                let sent = try await model.steerQueued(entry, in: guide.key, questionId: questionId, interruptWaiting: interrupt)
                if sent.status == "pending" || sent.status == "failed" || sent.status == "uncertain" { guides.removeAll { $0.id == entry.id } }
                else if let index = guides.firstIndex(where: { $0.id == entry.id }) { guides[index].deliveryStatus = sent.status }
            } catch {
                guides.removeAll { $0.id == entry.id && $0.key == guide.key }
                throw error
            }
        }
    }

    private var composerMainStack: some View {
        let state = evaluateComposer()
        return VStack(alignment: .leading, spacing: 6) {
            VStack(spacing: 0) {
                if hasQueueTray {
                    AgentQueueTray(
                        messages: trayMessages,
                        queue: queueSnapshot,
                        pausedNotice: queuePausedNotice,
                        online: session.online,
                        codex: session.engine == .codex,
                        sending: sending,
                        revisionActive: editingRevision,
                        editing: $editingQueue,
                        editedText: $editedQueueText,
                        queueError: $queueError,
                        steerLabel: traySteerLabel,
                        onSteer: { steerQueuedFromTray($0) },
                        onSaveEdit: {
                            guard let original = editingQueue else { return }
                            let value = AgentQueuedMessage.composeEdit(draft: editedQueueText, original: original.text)
                            guard !value.isEmpty else { return }
                            guard CliCompact.instructions(in: value, engine: session.engine) == nil else {
                                queueError = "请在输入框单独发送压缩命令"
                                return
                            }
                            runQueueAction {
                                try await model.editQueued(original, text: value)
                                editingQueue = nil
                            }
                        },
                        onWithdraw: { target in
                            runQueueAction {
                                try await model.withdrawQueued(target, in: session.key)
                                if editingQueue?.id == target.id { editingQueue = nil }
                            }
                        },
                        onOpenInSide: onOpenInSide.map { openSide in
                            { target in
                                runQueueAction {
                                    try await model.withdrawQueued(target, in: session.key)
                                    if editingQueue?.id == target.id { editingQueue = nil }
                                    openSide(target.text)
                                }
                            }
                        },
                        onResume: {
                            runQueueAction { try await model.resumeQueue(session.key) }
                        }
                    )
                    .padding(.horizontal, 10)
                    .padding(.bottom, -14)
                    .zIndex(1)
                }
                composerCard(running: canStop, stopped: session.state == .stopped, state: state)
                    #if os(iOS)
                    .iosKeyboardDismissScope(bridge: focusBridge)
                    .onGeometryChange(for: CGFloat.self) { $0.frame(in: .named(AgentConversationSpace.name)).minY } action: { value in
                        let rounded = value.rounded()
                        geometryCache.roomAbove = rounded
                        if contextOpen, roomAbove != rounded {
                            roomAbove = rounded
                        }
                    }
                    .onChange(of: contextOpen) { _, open in
                        focusBridge.overlayOpen = open
                        if open, roomAbove != geometryCache.roomAbove {
                            roomAbove = geometryCache.roomAbove
                        }
                    }
                    .overlay(alignment: .topTrailing) { contextCard }
                    #endif
                    .zIndex(2)
            }
            let issue = sending || model.hasCompact(session.key) ? error : (state.compactIssue ?? error)
            if !issue.isEmpty {
                HStack(spacing: 8) {
                    Text(issue).font(.caption).foregroundStyle(Theme.danger)
                    if !error.isEmpty && state.compactIssue == nil && state.canSend {
                        Button("重试") { Task { await send() } }
                            .font(.caption.weight(.medium))
                            .buttonStyle(.plain)
                            .foregroundStyle(Theme.nexAgentAccent)
                    }
                }
                .padding(.horizontal, 4)
            }
        }
        .frame(maxWidth: 820)
        .frame(maxWidth: .infinity)
        #if os(macOS)
        .padding(.horizontal, 18).padding(.top, showCompanions ? 18 : 4).padding(.bottom, 14)
        #else
        .padding(.horizontal, 16).padding(.top, showCompanions ? 16 : 4).padding(.bottom, 10)
        #endif
    }

    private var composerWithDraftObservers: some View {
        composerMainStack
        .onAppear {
            #if os(iOS)
            focusBridge.register(owner: composerInput, input: composerInput) {
                composerInput.cancelPendingFocus()
                composerFocused = false
            }
            #endif
            AgentDrafts.adopt(from: model.launchedFrom[session.key], to: session.key)
            let scope = currentCatalogScope
            if catalogScope != scope {
                let cached = model.cachedModels(deviceId: session.deviceId, engine: session.engine, accountId: activeAccountID)
                catalog = cached ?? CliModelCatalog(models: [])
                catalogScope = scope
                catalogState = (cached?.models.isEmpty == false) ? .loadedNonEmpty : .unloaded
            }
            setDraftProgrammatically(AgentDrafts.texts[session.key] ?? "")
            textCards = AgentDrafts.textCards[session.key] ?? []
            effort = AgentDrafts.efforts[session.key]
            chosenModel = AgentDrafts.models[session.key] ?? ""
            chosenModelFromUser = false
            userExplicitlySelectedDefaultModel = false
            modelSelectionVersion &+= 1
            images = AgentDrafts.images[session.key] ?? []
            files = AgentDrafts.files[session.key] ?? []
            goal = AgentDrafts.goals[session.key]
            permission = AgentDrafts.permissions[session.key]
            hydratedKey = session.key
            if autoFocus { composerFocused = true }
        }
        .onChange(of: session.key) { _, nextKey in
            showingSkills = false
            skill = ""
            #if os(iOS)
            contextOpen = false
            #endif
            AgentDrafts.adopt(from: model.launchedFrom[nextKey], to: nextKey)
            effort = AgentDrafts.efforts[nextKey]
            chosenModel = AgentDrafts.models[nextKey] ?? ""
            chosenModelFromUser = false
            userExplicitlySelectedDefaultModel = false
            modelSelectionVersion &+= 1
            permission = AgentDrafts.permissions[nextKey]
            hydratedKey = nextKey
            pendingSendRetry = nil
        }
        .onChange(of: pastedCardAction) { _, requested in
            guard let requested else { return }
            pastedCardAction = nil
            guard !sending, !takingOver else { return }
            switch requested {
            case .expand(let id):
                if let card = textCards.first(where: { $0.id == id }) { expandPastedCardToInput(card) }
            case .remove(let id):
                if let card = textCards.first(where: { $0.id == id }) { removePastedCard(card) }
            }
        }
        .onChange(of: session.permissions) { _, active in
            if let active, permission?.pending == true, permission?.mode == active {
                tookPermission(session.key, active)
            }
        }
        .onChange(of: discussionFocusRequest) { _, _ in
            if !editingRevision { composerFocused = true }
        }
        .onChange(of: editingRevision) { _, editing in
            if editing { composerFocused = false }
        }
        .onChange(of: draft) { previous, text in
            let composing = composerFocused && composerInput.composing
            #if os(macOS)
            if suppressPasteDetect {
                suppressPasteDetect = false
            } else if !dictating, !composing, let pasted = PastedTextCard.detectInsertedPaste(old: previous, new: text) {
                suppressPasteDetect = true
                draft = previous
                textCards.append(PastedTextCard(text: pasted))
                return
            }
            #endif
            let stored = AgentDrafts.texts[session.key] ?? ""
            AgentDrafts.texts[session.key] = text
            if text != stored {
                AgentDrafts.editedAt[session.key] = text.isEmpty ? nil : Date()
                // Empty <-> non-empty flips `draftPresence.nonempty`; only bump the nonce to restart an expired renew task.
                let needsRenew = !text.isEmpty && !previous.isEmpty
                    && (reportedDraftKey != session.key || draftRenewTask == nil)
                    && model.attention != nil && model.connected
                    && !CliLaunches.isLaunchKey(session.key) && composerVisible
                if needsRenew {
                    draftEditNonce &+= 1
                }
            }
            if !composing && (canListSkills || !session.commands.isEmpty) && previous.isEmpty && text.hasPrefix("/") &&
                text.prefix(130).count <= 129 && !text.contains(where: \.isWhitespace) && !showingSkills && composerFocused {
                slashSearch = true
                skillQuery = String(text.dropFirst())
                showingSkills = true
            }
        }
        .onChange(of: textCards) { _, value in AgentDrafts.textCards[session.key] = value.isEmpty ? nil : value }
    }

    var body: some View {
        let draftPresence = DraftPresenceState(
            key: session.key,
            nonempty: !draft.isEmpty,
            ready: model.attention != nil && model.connected && !CliLaunches.isLaunchKey(session.key),
            visible: composerVisible,
            editNonce: draftEditNonce
        )
        composerWithDraftObservers
        .onChange(of: images) { _, value in AgentDrafts.images[session.key] = value.isEmpty ? nil : value }
        .onChange(of: files) { _, value in AgentDrafts.files[session.key] = value.isEmpty ? nil : value }
        .onChange(of: goal) { _, value in AgentDrafts.goals[session.key] = value }
        .onChange(of: queueSnapshot?.entries.map { "\($0.id):\($0.status)" } ?? []) { _, _ in
            guard let entries = queueSnapshot?.entries, !guides.isEmpty else { return }
            let dropped = Set(entries.filter { $0.status == "uncertain" || $0.status == "withdrawn" }.map(\.id))
            if !dropped.isEmpty {
                guides.removeAll { $0.key == session.key && dropped.contains($0.id) }
            }
        }
        .onChange(of: chosenModel) { _, name in
            guard hydratedKey == session.key else { return }
            AgentDrafts.models[session.key] = name.isEmpty ? nil : name
        }
        .onChange(of: notes.isEmpty) { _, empty in
            if empty {
                showingNotesPopover = false
                editingNoteId = nil
            }
        }
        .sheet(isPresented: $showingSkills) {
            ChatSkillPicker(
                load: {
                    guard canListSkills else { return [] }
                    let rows = try await model.skills(deviceId: session.deviceId, engine: session.engine, cwd: session.cwd, key: session.key)
                    return slashSearch ? rows : rows.filter { !$0.isCommand }
                },
                initialQuery: skillQuery,
                slash: slashSearch,
                commands: session.commands
            ) { picked in
                if picked.isCommand {
                    // a command is the message itself
                    setDraftProgrammatically(picked.adding(to: slashSearch ? "" : draft, engine: session.engine))
                } else {
                    skill = (session.engine == .codex ? "$" : "/") + picked.name
                    if slashSearch { setDraftProgrammatically("") }
                }
                skillQuery = ""
                composerFocused = true
            }
        }
        .task(id: "\(session.deviceId)\n\(session.engine.rawValue)\n\(canSetOnResume || canSetOnSend)\n\(activeAccountID ?? "")\n\(session.online)\n\(deviceOnline)\n\(canListModels)\n\(catalogInvalidationGen)") {
            await reloadModels()
        }
        .onChange(of: draftPresence, initial: true) { _, state in
            syncDraftPresence(state)
        }
        .onDisappear {
            #if os(iOS)
            focusBridge.unregister(owner: composerInput)
            #endif
            clearDraftPresence(sendFalse: model.attention != nil && model.connected)
        }
    }

    private var contextPanel: Binding<Bool>? {
        #if os(iOS)
        return $contextOpen
        #else
        return nil
        #endif
    }

    #if os(iOS)
    /// Web's context card (Android, Windows): no arrow, right edge on the box's right edge, just above the box, as wide
    /// as 448pt. Too tall for the room above the box (keyboard up), it scrolls. A touch anywhere above closes it, like a
    /// click outside does on Web.
    @ViewBuilder private var contextCard: some View {
        if contextOpen {
            let _ = roomAbove
            let room = max(200, geometryCache.roomAbove - 10)
            ZStack(alignment: .bottomTrailing) {
                Color.black.opacity(0.001)
                    .contentShape(Rectangle())
                    .gesture(DragGesture(minimumDistance: 0).onChanged { _ in contextOpen = false })
                    .accessibilityHidden(true)
                AgentTelemetryPopover(
                    usage: session.context,
                    modelName: effectiveChosenModel.isEmpty ? session.model : effectiveChosenModel,
                    telemetry: telemetry,
                    selectedAccountID: $contextAccountID,
                    refreshQuotas: refreshQuotas,
                    contextTitle: supportsCompact && session.engine == .claude ? "压缩窗口" : "上下文窗口",
                    onCompact: supportsCompact ? { Task { await requestCompact() } } : nil,
                    compactDisabled: compactDisabled,
                    onClose: { contextOpen = false }
                )
                .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(Theme.nexAgentBorderStrong))
                .shadow(color: .black.opacity(0.16), radius: 18, y: 8)
                .padding(.bottom, 8)
                .transition(.opacity.combined(with: .scale(scale: 0.97, anchor: .bottomTrailing)))
            }
            .frame(height: room, alignment: .bottomTrailing)
            .frame(maxWidth: .infinity, alignment: .bottomTrailing)
            // the whole layer sits on top of the box: its bottom edge on the box's top edge
            .alignmentGuide(.top) { $0[.bottom] }
        }
    }

    /// Anchored to the model chip like Web's menu: a popover on iPad, a sheet on iPhone.
    private var modelOptions: some View {
        let regular = horizontalSizeClass == .regular
        return VStack(spacing: 0) {
            AgentInspectorAccountRow(model: model, session: session)
                .padding(.horizontal, 16)
                .padding(.top, 12)
            AgentComposerModelOptions(
                catalog: activeCatalog,
                model: Binding(get: { chosenModel }, set: { selectModel($0) }),
                fallback: fallbackModel,
                hasRunningModel: !runningModel.isEmpty,
                dynamicCatalog: isDynamicCatalogEngine,
                catalogState: activeCatalogState,
                levels: effortLevels,
                selection: selectedEffort,
                chooseEffort: setEffort,
                isPopover: regular,
                loading: loadingModels,
                error: modelError,
                disabled: modelPickerDisabled,
                note: modelPickerNote,
                onRetry: { Task { await reloadModels() } }
            )
        }
        .frame(width: regular ? 316 : nil, alignment: .leading)
    }
    #endif

    private func syncDraftPresence(_ state: DraftPresenceState) {
        let remaining: TimeInterval = {
            guard state.ready, state.nonempty, state.visible,
                  let editedAt = AgentDrafts.editedAt[state.key] else { return 0 }
            return Self.draftActiveWindow - Date().timeIntervalSince(editedAt)
        }()
        if let previous = reportedDraftKey, previous != state.key || remaining <= 0 {
            clearDraftPresence(sendFalse: model.attention != nil && model.connected)
        }
        guard remaining > 0 else { return }
        if reportedDraftKey == state.key, draftRenewTask != nil { return }
        let targetKey = state.key
        reportedDraftKey = targetKey
        let client = self.client
        draftRenewTask?.cancel()
        draftRenewTask = Task {
            while !Task.isCancelled {
                let left = Self.draftActiveWindow - Date().timeIntervalSince(AgentDrafts.editedAt[targetKey] ?? .distantPast)
                if left <= 0 {
                    if reportedDraftKey == targetKey {
                        reportedDraftKey = nil
                        draftRenewTask = nil
                        if model.attention != nil && model.connected {
                            _ = try? await client.reportDraft(key: targetKey, active: false)
                        }
                    }
                    return
                }
                _ = try? await client.reportDraft(key: targetKey, active: true)
                let waitSec = min(Self.draftRenewInterval, left)
                do { try await Task.sleep(for: .seconds(waitSec)) } catch { return }
            }
        }
    }

    private func clearDraftPresence(sendFalse: Bool) {
        draftRenewTask?.cancel()
        draftRenewTask = nil
        guard let previous = reportedDraftKey else { return }
        reportedDraftKey = nil
        guard sendFalse else { return }
        let client = self.client
        Task { _ = try? await client.reportDraft(key: previous, active: false) }
    }

    private func composerCard(running: Bool, stopped: Bool, state: ComposerSnapshot) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            if let entry = model.queues[session.key]?.compactEntry {
                AgentCompactStatus(model: model, session: session, entry: entry, error: $error).disabled(sending)
            }
            // 1. Attachments first, as on Web: pasted text cards, images and videos, files
            if !textCards.isEmpty || !images.isEmpty || !files.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    PastedTextCardStrip(
                        cards: textCards,
                        surface: .nexAgent,
                        style: pastedCardStyle,
                        selectedID: previewingPastedCard?.id,
                        disabled: sending || takingOver,
                        onPreview: onPreviewPastedCard,
                        onShowInInput: expandPastedCardToInput,
                        onRemove: removePastedCard
                    )
                    AgentImageDrafts(images: $images)
                    if !files.isEmpty {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 6) {
                                ForEach(files) { file in
                                    HStack(spacing: 5) {
                                        Image(systemName: "paperclip").font(.system(size: 11)).foregroundStyle(Theme.nexAgentMuted)
                                        Text(file.name).font(Theme.font(11.5)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                                        Button { files.removeAll { $0.id == file.id } } label: {
                                            Image(systemName: "xmark").font(.system(size: 9.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                                        }
                                        .chatPress()
                                        .accessibilityLabel("移除附件")
                                    }
                                    .padding(.horizontal, 8).padding(.vertical, 5)
                                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                                }
                            }
                        }
                    }
                }
                .padding(.horizontal, 12).padding(.top, 8)
            }

            // 2. Goal Mode inset bar
            if let currentGoal = goal {
                HStack(spacing: 8) {
                    Image(systemName: "target").font(.system(size: 13)).foregroundStyle(Theme.nexAgentAccent)
                    Text("目标").font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.nexAgentAccent)
                    TextField("想持续完成什么？", text: Binding(get: { currentGoal }, set: { goal = $0 }))
                        .textFieldStyle(.plain)
                        .font(Theme.font(12.5))
                    Button { goal = nil } label: {
                        Image(systemName: "xmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                    }
                    .chatPress()
                    .accessibilityLabel("退出目标模式")
                }
                .padding(.horizontal, 10).padding(.vertical, 6)
                .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .padding(.horizontal, 10).padding(.top, 8)
            }

            // 3. Fork takeover bar for externally opened sessions
            if let hint = blockedTakeoverHint {
                HStack(spacing: 8) {
                    Image(systemName: "arrow.triangle.branch")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentAccent)
                    Text(hint)
                        .font(Theme.font(12.5))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(1)
                        .truncationMode(.tail)
                    Spacer(minLength: 4)
                    Button { Task { await takeover() } } label: {
                        Text(takingOver ? "接管中…" : "分叉接管")
                            .font(Theme.font(12, weight: .medium))
                            .foregroundStyle(Theme.onInk)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 4)
                            .background(Theme.nexAgentAccent, in: RoundedRectangle(cornerRadius: ToneRadius.sm, style: .continuous))
                    }
                    .chatPress()
                    .disabled(sending || takingOver || state.hasCompact)
                }
                .padding(.horizontal, 10).padding(.vertical, 6)
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                .padding(.horizontal, 10).padding(.top, 8)
            }

            // 4. Skill and notes chips right above the text, as on Web
            if !skill.isEmpty || !notes.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        if !skill.isEmpty {
                            Button { skill = "" } label: {
                                HStack(spacing: 5) {
                                    Text(skill).font(Theme.font(12.5, weight: .medium)).lineLimit(1)
                                    Image(systemName: "xmark").font(.system(size: 9.5, weight: .semibold))
                                }
                                .foregroundStyle(Theme.nexAgentAccent)
                                .padding(.horizontal, 10).frame(height: 28)
                                .background(Theme.nexAgentSoft, in: Capsule())
                                .contentShape(Capsule())
                            }
                            .chatPress()
                            .accessibilityLabel("移除技能 \(skill)")
                        }
                        if !notes.isEmpty {
                            HStack(spacing: 3) {
                                Button {
                                    editingNoteId = nil
                                    showingNotesPopover.toggle()
                                } label: {
                                    Label("\(notes.count) 条注释", systemImage: "text.bubble")
                                        .font(Theme.font(12.5, weight: .medium))
                                }
                                .popover(isPresented: $showingNotesPopover, arrowEdge: .bottom) { composerNotesPopover }
                                Button {
                                    clearComposerNotes()
                                } label: {
                                    Image(systemName: "xmark.circle.fill").frame(width: 26, height: 26)
                                }
                                .accessibilityLabel("清除待发送注释")
                                .help("清除待发送注释")
                            }
                            .chatPress()
                            .padding(.leading, 10).padding(.trailing, 2)
                            .background(Theme.nexAgentSurface, in: Capsule())
                            .overlay(Capsule().strokeBorder(Theme.nexAgentBorderStrong).allowsHitTesting(false))
                        }
                    }
                }
                .padding(.horizontal, 12).padding(.top, 8)
            }

            // Text input + action bar (morphs inline during voice dictation)
            DictationComposerMorph(controller: dictation, accent: Theme.nexAgentAccent, canSend: !sending && !state.tooLong) {
                VStack(spacing: 0) {
                    #if os(iOS)
                    IOSComposerTextView(
                        prompt: stopped ? "输入消息以继续会话…" : "发消息，或输入 / 选择命令和技能",
                        text: $draft,
                        isFocused: $composerFocused,
                        input: composerInput,
                        onSubmit: {
                            if !dictating && !composerInput.composing { Task { await send() } }
                        },
                        onPasteLongText: { longText in
                            textCards.append(PastedTextCard(text: longText))
                            return true
                        },
                        onPasteImage: { data, name in
                            AgentComposerAdd.append(name: name, bytes: data, to: &images, error: &error)
                        }
                    )
                        .padding(.horizontal, 14).padding(.vertical, 10)
                        .layoutPriority(1)
                        // typing closes the context card, as a click outside does on Web
                        .onChange(of: composerFocused) { _, focused in if focused { contextOpen = false } }
                        .dictationHoldField(
                            controller: dictation,
                            client: client,
                            draft: $draft,
                            focused: composerFocused,
                            disabled: sending || state.hasCompact,
                            onTapToType: { composerFocused = true },
                            onSend: { Task { await send() } },
                            onInsert: markProgrammaticDraftInsert,
                            onError: { error = $0 }
                        )
                    #else
                    ChatComposerField(
                        prompt: stopped ? "输入消息以继续会话…" : "发消息，或输入 / 选择命令和技能",
                        text: $draft, focus: $composerFocused, input: composerInput
                    )
                        .onSubmit {
                            if !composerInput.composing { Task { await send() } }
                        }
                        .onKeyPress(.return, phases: .down) { press in
                            guard !notes.isEmpty, press.modifiers.isEmpty, state.canSend,
                                  (NSApp.keyWindow?.firstResponder as? NSTextView)?.hasMarkedText() != true else { return .ignored }
                            Task { await send() }
                            return .handled
                        }
                        .dictationHoldField(
                            controller: dictation,
                            client: client,
                            draft: $draft,
                            focused: composerFocused,
                            disabled: sending || state.hasCompact,
                            onTapToType: { composerFocused = true },
                            onSend: { Task { await send() } },
                            onInsert: markProgrammaticDraftInsert,
                            onError: { error = $0 }
                        )
                        .agentImagePaste(active: composerFocused, images: $images, error: $error) { longText in
                            textCards.append(PastedTextCard(text: longText))
                        }
                    #endif

                    HStack(spacing: 2) {
                        AgentComposerAdd(
                            images: $images,
                            files: $files,
                            error: $error,
                            openSkills: canListSkills && session.engine != .agy ? { slashSearch = false; skillQuery = ""; showingSkills = true } : nil,
                            goalActive: goal != nil,
                            onToggleGoal: { goal = (goal == nil ? "" : nil) },
                            permissions: permissionChoice
                        )
                        .disabled(state.hasCompact)
                        // model beside the add button, as on Web, Windows and Android
                        modelChip
                            #if os(iOS)
                            .popover(isPresented: $showingModels, arrowEdge: .bottom) { modelOptions }
                            #endif
                        if state.tooLong { Text("内容太长").font(.caption).foregroundStyle(Theme.danger) }
                        Spacer(minLength: 8)
                        AgentTelemetryControl(
                            usage: session.context,
                            modelName: effectiveChosenModel.isEmpty ? session.model : effectiveChosenModel,
                            telemetry: telemetry,
                            onPulse: { localCelebrate += 1 },
                            refreshQuotas: refreshQuotas,
                            contextTitle: supportsCompact && session.engine == .claude ? "压缩窗口" : "上下文窗口",
                            onCompact: supportsCompact ? { Task { await requestCompact() } } : nil,
                            compactDisabled: compactDisabled,
                            panel: contextPanel
                        )
                        .id(session.key)
                        DictationButton(controller: dictation, client: client, draft: $draft, disabled: sending || state.hasCompact,
                                        onSend: { Task { await send() } },
                                        onInsert: markProgrammaticDraftInsert) { error = $0 }
                            .id(session.key)
                        let showStop = running && !sending && !state.hasPayload
                        let sendMode: ComposerSendButton.Mode = showStop
                            ? .stop
                            : (state.canSend ? .ready : .disabled)
                        ComposerSendButton(
                            mode: sendMode,
                            helpText: showStop ? "停止" : "发送 (Return)",
                            accessibilityLabelText: showStop ? "停止" : "发送"
                        ) {
                            if showStop { Task { await interrupt() } }
                            else { Task { await send() } }
                        }
                        #if os(macOS)
                        .padding(.leading, 4)
                        #endif
                    }
                    #if os(iOS)
                    .padding(.horizontal, 5).padding(.bottom, 3)
                    #else
                    .padding(.horizontal, 10).padding(.bottom, 9)
                    #endif
                }
            }
        }
        .messageComposerSurface(focused: composerFocused, dictation: dictation)
        .onChange(of: session.key) { dictation.cancel() }
        .overlay(alignment: .topTrailing) {
            if showCompanions {
                AgentPixelCompanions(running: running, celebrateNonce: celebrateNonce + localCelebrate)
                    .offset(x: -18, y: -22)
            }
        }
    }

    private var composerNotesPopover: some View {
        let rows = VStack(alignment: .leading, spacing: 0) {
            Button("清除待发送注释") { clearComposerNotes() }
                .padding(.horizontal, 16).padding(.top, 10)
            ForEach(Array(notes.enumerated()), id: \.element.id) { index, note in
                if index > 0 {
                    Divider().overlay(Theme.nexAgentBorder)
                }
                HStack(alignment: .top, spacing: 10) {
                    Text("\(index + 1).")
                        .font(Theme.font(13, weight: .medium).monospacedDigit())
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(minWidth: 18, alignment: .leading)
                    VStack(alignment: .leading, spacing: 2) {
                        Text("所选文本:")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.nexAgentMuted)
                        Text(note.quote)
                            .font(Theme.font(13.5))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(4)
                        Text("用户评论:")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .padding(.top, 8)
                        if editingNoteId == note.id {
                            HStack(spacing: 6) {
                                TextField("编辑注释", text: $editingNoteBody)
                                    .textFieldStyle(.plain)
                                    .font(Theme.font(13))
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 5)
                                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.nexAgentBorderStrong))
                                    .onSubmit { saveEditedNote(note) }
                                Button {
                                    saveEditedNote(note)
                                } label: {
                                    Image(systemName: "checkmark")
                                        .font(.system(size: 11, weight: .bold))
                                        .foregroundStyle(Theme.nexAgentSurface)
                                        .frame(width: 24, height: 24)
                                        .background(Theme.nexAgentInk, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                }
                                .buttonStyle(.plain)
                                .disabled(editingNoteBody.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                                .accessibilityLabel("保存注释")
                                Button {
                                    editingNoteId = nil
                                } label: {
                                    Image(systemName: "xmark")
                                        .font(.system(size: 11, weight: .medium))
                                        .foregroundStyle(Theme.nexAgentMuted)
                                        .frame(width: 24, height: 24)
                                }
                                .buttonStyle(.plain)
                                .accessibilityLabel("取消编辑")
                            }
                            .padding(.top, 2)
                        } else {
                            Text(note.body)
                                .font(Theme.font(13.5))
                                .foregroundStyle(Theme.nexAgentInk)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    HStack(spacing: 4) {
                        Button {
                            if editingNoteId == note.id {
                                editingNoteId = nil
                            } else {
                                editingNoteId = note.id
                                editingNoteBody = note.body
                            }
                        } label: {
                            Image(systemName: "pencil")
                                .font(.system(size: 13))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 26, height: 26)
                        }
                        .buttonStyle(.plain)
                        .help("编辑")
                        .accessibilityLabel("编辑注释 \(index + 1)")
                        Button {
                            deletePopoverNote(note)
                        } label: {
                            Image(systemName: "trash")
                                .font(.system(size: 13))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 26, height: 26)
                        }
                        .buttonStyle(.plain)
                        .help("删除")
                        .accessibilityLabel("删除注释 \(index + 1)")
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 14)
            }
        }
        return ViewThatFits(in: .vertical) {
            rows.fixedSize(horizontal: false, vertical: true)
            ScrollView { rows }
        }
        .frame(minWidth: 308, idealWidth: 360, maxWidth: 392)
        .frame(maxHeight: 360)
        .background(Theme.nexAgentSurface)
        .presentationCompactAdaptation(.popover)
    }

    private func saveEditedNote(_ note: CliNote) {
        let trimmed = editingNoteBody.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        if let idx = notes.firstIndex(where: { $0.id == note.id }) {
            notes[idx].body = trimmed
        }
        editingNoteId = nil
        showingNotesPopover = false
        composerFocused = true
    }

    private func clearComposerNotes() {
        notes = []
        showingNotesPopover = false
        editingNoteId = nil
    }

    private func deletePopoverNote(_ note: CliNote) {
        notes.removeAll { $0.id == note.id }
        if editingNoteId == note.id { editingNoteId = nil }
        if notes.isEmpty { showingNotesPopover = false }
    }

    private var modelTitle: String {
        let id = effectiveChosenModel.isEmpty ? fallbackModel : effectiveChosenModel
        guard !id.isEmpty else { return "默认模型" }
        return CliLaunches.modelDisplayLabel(activeCatalog.models, id: id)
    }

    private var modelChipBlocked: Bool {
        (session.engine == .agy || session.engine == .zcode) && session.state != .stopped && !canConfigureProtocol
    }

    private var modelChipBlockedNote: String {
        if !canSetOnResume {
            if model.device(session.deviceId)?.cliAgents == nil {
                return deviceOnline ? "正在同步电脑能力…" : "电脑当前离线"
            }
            return "电脑端版本过旧，升级后可用"
        }
        return (session.managedProtocol || session.canTakeOverProtocol) ? "会话空闲时可更改模型" : "当前无法更改模型"
    }

    private var modelPickerDisabled: Bool {
        (!canSetOnResume && !canSetOnSend) || modelChipBlocked
    }

    private var modelPickerNote: String {
        if modelChipBlocked { return modelChipBlockedNote }
        if !canSetOnResume && !canSetOnSend {
            if model.device(session.deviceId)?.cliAgents == nil {
                return deviceOnline ? "正在同步电脑能力…" : "电脑当前离线"
            }
            return "电脑端版本过旧，升级后可用"
        }
        return ""
    }

    private func reloadModels() async {
        modelLoadGeneration &+= 1
        let generation = modelLoadGeneration
        guard canSetOnResume || canSetOnSend || canListModels else {
            loadingModels = false
            return
        }
        let targetDevice = session.deviceId
        let targetEngine = session.engine
        let targetAccount = activeAccountID
        let scope = "\(targetDevice)\n\(targetEngine.rawValue)\n\(targetAccount ?? "")"
        if catalogScope != scope {
            let cached = model.cachedModels(deviceId: targetDevice, engine: targetEngine, accountId: targetAccount)
            catalog = cached ?? CliModelCatalog(models: [])
            catalogScope = scope
            catalogState = (cached?.models.isEmpty == false) ? .loadedNonEmpty : .unloaded
        }
        let previousError = modelError
        loadingModels = true
        modelError = ""
        defer {
            if modelLoadGeneration == generation && session.deviceId == targetDevice && session.engine == targetEngine && activeAccountID == targetAccount {
                loadingModels = false
            }
        }
        do {
            let options = try await model.loadModels(deviceId: targetDevice, engine: targetEngine, accountId: targetAccount)
            guard !Task.isCancelled, modelLoadGeneration == generation,
                  session.deviceId == targetDevice, session.engine == targetEngine, activeAccountID == targetAccount else { return }
            catalog = options
            catalogScope = scope
            catalogState = options.models.isEmpty ? .loadedEmpty : .loadedNonEmpty
            modelError = ""
            if isDynamicCatalogEngine && !chosenModel.isEmpty
                && (options.models.isEmpty || !options.models.contains(where: { $0.id == chosenModel })) {
                chosenModelFromUser = false
                if let currentEffort = effort, !currentEffort.isEmpty {
                    let fallbackEfforts = offeredEfforts(for: "")
                    if fallbackEfforts.isEmpty || !fallbackEfforts.contains(currentEffort) {
                        effort = nil
                        AgentDrafts.efforts[session.key] = nil
                    }
                }
            }
        } catch {
            if error is CancellationError || CoreError.wrap(error).kind == .cancelled || Task.isCancelled {
                if modelLoadGeneration == generation && session.deviceId == targetDevice && session.engine == targetEngine && activeAccountID == targetAccount && modelError.isEmpty {
                    modelError = previousError
                }
                return
            }
            guard modelLoadGeneration == generation,
                  session.deviceId == targetDevice, session.engine == targetEngine, activeAccountID == targetAccount else { return }
            if catalogScope != scope || catalog.models.isEmpty {
                catalog = CliModelCatalog(models: CliLaunches.fallbackModels[targetEngine] ?? [])
                catalogScope = scope
            }
            catalogState = .failed
            modelError = CliErrorText.text(for: error, fallback: "获取模型失败")
        }
    }

    private func retryModelsIfNeeded() {
        guard !loadingModels, canSetOnResume || canSetOnSend || canListModels,
              !modelError.isEmpty || activeCatalog.models.isEmpty || activeCatalogState == .loadedEmpty || activeCatalogState == .failed else { return }
        loadingModels = true
        Task { await reloadModels() }
    }

    private var canChangeEffort: Bool {
        (canSetOnSend || canConfigureProtocol || (session.state == .stopped && canSetOnResume)) && !effortLevels.isEmpty
    }

    @ViewBuilder private var modelChip: some View {
        if modelPickerDisabled {
            #if os(iOS)
            Button {
                showingModels.toggle()
                if showingModels { retryModelsIfNeeded() }
            } label: { modelChipLabel(interactive: false) }
                .chatPress()
                .accessibilityLabel("模型设置").accessibilityValue(modelPickerNote)
            #else
            MaxWidthCap(maxWidth: 260) {
                ComposerModelTriggerLabel(title: modelTitle, interactive: false)
            }
            .help(modelPickerNote)
            .accessibilityLabel("模型设置").accessibilityValue(modelPickerNote)
            #endif
        } else {
            #if os(iOS)
            Button {
                showingModels.toggle()
                if showingModels { retryModelsIfNeeded() }
            } label: { modelChipLabel(interactive: true) }
                .chatPress()
                .accessibilityLabel("模型设置").accessibilityValue(modelTitle)
            #else
            let effortText = (canChangeEffort && !selectedEffort.isEmpty) ? CliLaunches.effortLabel(selectedEffort) : nil
            MaxWidthCap(maxWidth: 280) {
                Button {
                    showingModels.toggle()
                    if showingModels { retryModelsIfNeeded() }
                } label: {
                    ComposerModelTriggerLabel(title: modelTitle, effort: effortText, open: showingModels)
                }
                .buttonStyle(.plain)
                .popover(isPresented: $showingModels, arrowEdge: .bottom) {
                    AgentMacModelPopover(
                        catalog: activeCatalog,
                        selection: Binding(get: { chosenModel }, set: { selectModel($0) }),
                        fallback: fallbackModel,
                        levels: canChangeEffort ? effortLevels : [],
                        selectedEffort: selectedEffort,
                        chooseEffort: setEffort,
                        onDismiss: { showingModels = false },
                        loading: loadingModels,
                        error: modelError,
                        onRetry: { Task { await reloadModels() } }
                    )
                }
            }
            .help(effortText.map { "\(modelTitle) · \($0)" } ?? modelTitle)
            .accessibilityLabel("模型设置")
            .accessibilityValue(effortText.map { "\(modelTitle) \($0)" } ?? modelTitle)
            #endif
        }
    }

    #if os(iOS)
    private func modelChipLabel(interactive: Bool) -> some View {
        HStack(spacing: 4) {
            Text(modelTitle).font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.nexAgentInk.opacity(interactive ? 0.78 : 0.45))
                .lineLimit(1).truncationMode(.tail)
            // Web shows the effort beside the model on wide screens and only the name on phones.
            if interactive && horizontalSizeClass == .regular && canChangeEffort && !selectedEffort.isEmpty {
                Text(CliLaunches.effortLabel(selectedEffort)).font(Theme.font(12.5)).foregroundStyle(Theme.nexAgentMuted).fixedSize()
            }
            if interactive && (canSetOnResume || canSetOnSend) {
                Image(systemName: "chevron.down").font(.system(size: 8.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
            }
        }
        .frame(maxWidth: horizontalSizeClass == .regular ? 240 : 130, alignment: .leading)
        .padding(.horizontal, 8)
        .frame(height: 34)
        .background(showingModels ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
    }
    #endif

    private func setEffort(_ level: String) {
        modelSelectionVersion &+= 1
        let value = level.isEmpty ? nil : level
        effort = value
        AgentDrafts.efforts[session.key] = value
    }

    private func uploadFiles(_ list: [CliFileUpload], to targetKey: CliSessionKey) async throws -> [String] {
        guard !list.isEmpty else { return [] }
        let supportsAttach = features.contains("attach")
        var refs: [String] = []
        for file in list {
            if supportsAttach {
                let path = try await model.attachTerminalFile(targetKey, name: file.name, data: file.data)
                refs.append("附件：\(file.name)\n\(path)")
            } else {
                if file.data.count <= CoreClient.cliMaxSendBytes,
                   let text = String(data: file.data, encoding: .utf8),
                   !text.unicodeScalars.contains(where: { ($0.value <= 0x08) || ($0.value >= 0x0E && $0.value <= 0x1F) }) {
                    refs.append("文件：\(file.name)\n\(text)")
                } else {
                    throw CoreError(kind: .http, message: "目前只能附加小型文本文件")
                }
            }
        }
        return refs
    }

    private static func storeDrafts(for key: CliSessionKey, text: String, images: [CliImageUpload], files: [CliFileUpload], cards: [PastedTextCard], notes: [CliNote]) {
        AgentDrafts.texts[key] = text.isEmpty ? nil : text
        if text.isEmpty { AgentDrafts.editedAt[key] = nil }
        AgentDrafts.images[key] = images.isEmpty ? nil : images
        AgentDrafts.files[key] = files.isEmpty ? nil : files
        AgentDrafts.textCards[key] = cards.isEmpty ? nil : cards
        AgentDrafts.notes[key] = notes.isEmpty ? nil : notes
    }

    private func takeover() async {
        let state = evaluateComposer()
        guard !sending, !takingOver, !state.hasCompact else { return }
        if state.hasPayload {
            if state.tooLong { error = "内容和附件内容超过可发送长度"; return }
            if state.goalBlocked { error = "请填写会话目标"; return }
        }
        let sourceKey = session.key
        let rawDraft = draft
        let submittedSkill = skill
        let submittedBody = state.hasPayload ? composedText : ""
        if state.hasPayload, submittedBody.utf8.count > CoreClient.cliMaxSendBytes {
            error = "内容和附件内容超过可发送长度"
            return
        }
        let submittedImages = images
        let submittedFiles = files
        let submittedTextCards = textCards
        let submittedNotes = notes
        let hasDraftPayload = state.hasPayload

        // Remove only the submitted snapshot from the source session so edits/cards added while waiting stay intact.
        func consumeSubmittedPayload() {
            let sentImageIds = Set(submittedImages.map(\.id))
            let sentFileIds = Set(submittedFiles.map(\.id))
            let sentCardIds = Set(submittedTextCards.map(\.id))
            let sentNoteIds = Set(submittedNotes.map(\.id))
            let remainingDraft = draft == rawDraft ? "" : draft
            let remainingImages = images.filter { !sentImageIds.contains($0.id) }
            let remainingFiles = files.filter { !sentFileIds.contains($0.id) }
            let remainingCards = textCards.filter { !sentCardIds.contains($0.id) }
            let remainingNotes = notes.filter { !sentNoteIds.contains($0.id) }
            if draft == rawDraft { setDraftProgrammatically("") }
            if skill == submittedSkill { skill = "" }
            images = remainingImages
            files = remainingFiles
            textCards = remainingCards
            notes = remainingNotes
            if let previewId = previewingPastedCard?.id, sentCardIds.contains(previewId) {
                previewingPastedCard = nil
            }
            Self.storeDrafts(for: sourceKey, text: remainingDraft, images: remainingImages, files: remainingFiles, cards: remainingCards, notes: remainingNotes)
        }

        takingOver = true; error = ""
        defer { takingOver = false }

        var forkedKey: CliSessionKey?
        do {
            let level = canSetOnResume ? resolvedEffort : nil
            let requestedModel = canSetOnResume && !chosenModel.isEmpty ? chosenModel : nil
            let mode = pendingPermission
            let targetKey = try await model.forkWorkbenchSession(session, model: requestedModel, effort: level, permissions: mode)
            forkedKey = targetKey
            if let mode { tookPermission(targetKey, mode) }
            AgentDrafts.efforts[targetKey] = effort
            AgentDrafts.appliedEfforts[targetKey] = level
            AgentDrafts.models[targetKey] = requestedModel
            AgentDrafts.appliedModels[targetKey] = requestedModel
            if let g = goal { AgentDrafts.goals[targetKey] = g }

            if hasDraftPayload {
                let preserveWS = !submittedTextCards.isEmpty
                let withImages = try await model.imageMessage(targetKey, text: submittedBody, images: submittedImages, preserveWhitespace: preserveWS)
                let fileRefs = try await uploadFiles(submittedFiles, to: targetKey)
                let message = ([withImages] + fileRefs).filter { !$0.isEmpty }.joined(separator: "\n\n")
                guard message.utf8.count <= CoreClient.cliMaxSendBytes else {
                    throw CoreError(kind: .http, message: "消息和附件内容超过可发送长度", status: 400, code: "too_large")
                }
                _ = try await model.send(targetKey, text: message, preserveWhitespace: preserveWS)
                consumeSubmittedPayload()
            }
            onKeyChange(targetKey)
        } catch {
            if let forkedKey {
                if hasDraftPayload, forkedKey != sourceKey {
                    Self.storeDrafts(for: forkedKey, text: rawDraft, images: submittedImages, files: submittedFiles, cards: submittedTextCards, notes: submittedNotes)
                    consumeSubmittedPayload()
                }
                onKeyChange(forkedKey)
            } else {
                self.error = CliErrorText.text(for: error, fallback: "没能接管会话")
            }
        }
    }

    /// Only a successful slash submission consumes text. A popover action never owns the draft.
    private func requestCompact(instructions: String? = nil) async {
        guard supportsCompact, !compactDisabled else { return }
        let submitted: String? = instructions == nil ? nil : draft
        sending = true; error = ""
        defer { sending = false }
        do {
            try await model.compact(session, instructions: instructions ?? "")
            if let submitted {
                if AgentDrafts.texts[session.key] == submitted {
                    AgentDrafts.texts[session.key] = nil
                    AgentDrafts.editedAt[session.key] = nil
                }
                if draft == submitted { draft = "" }
            }
        } catch { self.error = CliErrorText.text(for: error, fallback: "没能压缩上下文") }
    }

    private func send() async {
        let state = evaluateComposer()
        guard state.canSend else { return }
        #if os(iOS)
        contextOpen = false
        #endif
        onWillSend?()
        if state.hasCompact, let instructions = compactInstructions {
            await requestCompact(instructions: instructions)
            return
        }
        let keepKeyboard = composerFocused
        let rawDraft = draft
        let submittedSkill = skill
        let submittedBody = composedText
        guard submittedBody.utf8.count <= CoreClient.cliMaxSendBytes else {
            error = "内容和附件内容超过可发送长度"
            return
        }
        let submittedImages = images
        let submittedFiles = files
        let submittedTextCards = textCards
        let submittedNotes = notes
        let preserveWS = !submittedTextCards.isEmpty
        let wasStopped = session.state == .stopped
        let canDispatchQueued = showsQueue
        let compactPending = model.compactBlocksMessages(session.key)
        let queued = canDispatchQueued && !wasStopped
            && (compactPending || session.state == .running || session.state == .waiting || !trayMessages.isEmpty || pending.contains(where: { !$0.queueSubmission && !$0.waitCancelled }))
            && ((session.liveIn == .nexbot && session.terminal != nil) || (session.engine == .claude && session.sendVia == "inbox") || session.managedProtocol)

        let preview = ([CliLaunches.messagePreview(submittedBody, images: submittedImages)]
            + submittedFiles.map { "附件：" + $0.name })
            .filter { !$0.isEmpty }.joined(separator: "\n")
        let entry = AgentPendingSend(
            text: preview,
            localImages: submittedImages.filter { !$0.isVideo },
            uploading: !submittedImages.isEmpty || !submittedFiles.isEmpty,
            queueSubmission: queued,
            knownQueueIDs: queued ? Set(model.queues[session.key]?.entries.map(\.id) ?? []) : [],
            known: Set(model.transcript(session.key).items.map(\.id))
        )
        pending.append(entry)
        if keepKeyboard { composerFocused = true }
        sending = true; error = ""
        defer { sending = false }

        var targetKey = session.key
        var deferredUnavailableCleanup: (submittedKey: CliSessionKey, version: Int, chosenModel: String, effort: String?, clearEffort: Bool)?
        do {
            // Auto-continue stopped session on send!
            if wasStopped {
                let submittedKey = session.key
                let submittedSelectionVersion = modelSelectionVersion
                let submittedChosenModel = chosenModel
                let submittedEffort = effort
                let confirmedUnavailableDynamicModel = isDynamicChosenModelConfirmedUnavailable
                let activeModel = outboundChosenModel
                let level = canSetOnResume ? outboundEffort : nil
                let requestedModel = canSetOnResume && !activeModel.isEmpty ? activeModel : nil
                let mode = pendingPermission
                let continued = try await model.continueSessionDetailed(session.key, effort: level, model: requestedModel, permissions: mode)
                targetKey = continued.key
                if targetKey != session.key {
                    AgentDrafts.adopt(from: session.key, to: targetKey)
                }
                let selectionUnchanged = session.key == submittedKey
                    && modelSelectionVersion == submittedSelectionVersion
                    && chosenModel == submittedChosenModel
                    && effort == submittedEffort
                if confirmedUnavailableDynamicModel && selectionUnchanged {
                    chosenModel = ""
                    chosenModelFromUser = false
                    userExplicitlySelectedDefaultModel = false
                    AgentDrafts.models[submittedKey] = nil
                    AgentDrafts.models[targetKey] = nil
                    if level == nil {
                        effort = nil
                        AgentDrafts.efforts[submittedKey] = nil
                        AgentDrafts.efforts[targetKey] = nil
                    }
                }
                if continued.pendingHandoff != true {
                    if let mode { tookPermission(targetKey, mode) }
                    if let level {
                        AgentDrafts.appliedEfforts[targetKey] = level
                        if selectionUnchanged { AgentDrafts.efforts[targetKey] = level }
                    } else if confirmedUnavailableDynamicModel && selectionUnchanged {
                        AgentDrafts.appliedEfforts[submittedKey] = nil
                        AgentDrafts.appliedEfforts[targetKey] = nil
                    }
                    if let requestedModel {
                        AgentDrafts.appliedModels[targetKey] = requestedModel
                        if selectionUnchanged { AgentDrafts.models[targetKey] = requestedModel }
                    } else if confirmedUnavailableDynamicModel && selectionUnchanged {
                        AgentDrafts.appliedModels[submittedKey] = nil
                        AgentDrafts.appliedModels[targetKey] = nil
                    }
                    if userExplicitlySelectedDefaultModel && selectionUnchanged {
                        userExplicitlySelectedDefaultModel = false
                    }
                }
                if let g = goal { AgentDrafts.goals[targetKey] = g }
            }

            let withImages = try await model.imageMessage(targetKey, text: submittedBody, images: submittedImages, preserveWhitespace: preserveWS)
            let fileRefs = try await uploadFiles(submittedFiles, to: targetKey)
            let message = ([withImages] + fileRefs).filter { !$0.isEmpty }.joined(separator: "\n\n")
            guard message.utf8.count <= CoreClient.cliMaxSendBytes else {
                throw CoreError(kind: .http, message: "消息和附件内容超过可发送长度", status: 400, code: "too_large")
            }

            if ((canDispatchQueued && session.managedProtocol) || session.canTakeOverProtocol) && !wasStopped && canConfigureProtocol {
                let submittedKey = session.key
                let submittedSelectionVersion = modelSelectionVersion
                let submittedChosenModel = chosenModel
                let submittedEffort = effort
                let previousModel = AgentDrafts.appliedModels[targetKey]
                let omittedDynamicModel = isDynamicChosenModelOmitted
                let confirmedUnavailableDynamicModel = isDynamicChosenModelConfirmedUnavailable
                let activeModel = outboundChosenModel
                let requestedModel: String?
                if !activeModel.isEmpty {
                    requestedModel = activeModel
                } else if !omittedDynamicModel && userExplicitlySelectedDefaultModel && previousModel != nil {
                    requestedModel = activeCatalog.current
                } else {
                    requestedModel = nil
                }
                let level = outboundEffort
                let mode = pendingPermission
                if (requestedModel != nil && requestedModel != previousModel) || (level != nil && level != AgentDrafts.appliedEfforts[targetKey]) || mode != nil {
                    let continued = try await model.continueSessionDetailed(targetKey, effort: level, model: requestedModel, permissions: mode)
                    let selectionUnchanged = session.key == submittedKey
                        && modelSelectionVersion == submittedSelectionVersion
                        && chosenModel == submittedChosenModel
                        && effort == submittedEffort
                    if confirmedUnavailableDynamicModel && selectionUnchanged {
                        chosenModel = ""
                        chosenModelFromUser = false
                        userExplicitlySelectedDefaultModel = false
                        AgentDrafts.models[submittedKey] = nil
                        AgentDrafts.models[targetKey] = nil
                        if level == nil {
                            effort = nil
                            AgentDrafts.efforts[submittedKey] = nil
                            AgentDrafts.efforts[targetKey] = nil
                        }
                    }
                    if continued.pendingHandoff != true {
                        if let requestedModel {
                            AgentDrafts.appliedModels[targetKey] = requestedModel
                        } else if confirmedUnavailableDynamicModel && selectionUnchanged {
                            AgentDrafts.appliedModels[submittedKey] = nil
                            AgentDrafts.appliedModels[targetKey] = nil
                        }
                        if let level {
                            AgentDrafts.appliedEfforts[targetKey] = level
                        } else if confirmedUnavailableDynamicModel && selectionUnchanged {
                            AgentDrafts.appliedEfforts[submittedKey] = nil
                            AgentDrafts.appliedEfforts[targetKey] = nil
                        }
                        if let mode { tookPermission(targetKey, mode) }
                        if userExplicitlySelectedDefaultModel && selectionUnchanged {
                            userExplicitlySelectedDefaultModel = false
                        }
                    }
                } else if confirmedUnavailableDynamicModel {
                    deferredUnavailableCleanup = (submittedKey, submittedSelectionVersion, submittedChosenModel, submittedEffort, level == nil)
                }
            }
            if canDispatchQueued && !wasStopped && canSetOnSend && !compactPending && !model.compactBlocksMessages(targetKey) {
                let applied = AgentDrafts.appliedModels[targetKey]
                let activeModel = effectiveChosenModel
                let wanted = activeModel.isEmpty ? (applied == nil ? nil : activeCatalog.current) : activeModel
                let needModel = wanted != nil && wanted != applied
                let needEffort = effectiveEffort != nil && resolvedEffort != nil && AgentDrafts.appliedEfforts[targetKey] != resolvedEffort
                if model.workbenchMeta[targetKey]?.hasPendingHandoff == true && (needModel || needEffort || pendingPermission != nil) {
                    let continued = try await model.continueSessionDetailed(
                        targetKey,
                        effort: needEffort ? resolvedEffort : nil,
                        model: needModel ? wanted : nil,
                        permissions: pendingPermission
                    )
                    if continued.pendingHandoff != true {
                        if let wanted, needModel { AgentDrafts.appliedModels[targetKey] = wanted }
                        if let level = resolvedEffort, needEffort { AgentDrafts.appliedEfforts[targetKey] = level }
                        if let mode = pendingPermission { tookPermission(targetKey, mode) }
                    }
                } else {
                    if let wanted, needModel {
                        if queued {
                            _ = try await model.enqueue(targetKey, text: "/model " + wanted, clientMessageId: UUID(), requestId: UUID().uuidString)
                        } else {
                            try await model.send(targetKey, text: "/model " + wanted)
                        }
                        AgentDrafts.appliedModels[targetKey] = wanted
                        AgentDrafts.appliedEfforts[targetKey] = nil
                    }
                    if let level = resolvedEffort, needEffort {
                        if queued {
                            _ = try await model.enqueue(targetKey, text: "/effort " + level, clientMessageId: UUID(), requestId: UUID().uuidString)
                        } else {
                            try await model.send(targetKey, text: "/effort " + level)
                        }
                        AgentDrafts.appliedEfforts[targetKey] = level
                    }
                }
            }
            // Another client may have requested compaction while these files were uploaded.
            let compactNow = model.compactBlocksMessages(targetKey)
            if let index = pending.firstIndex(where: { $0.id == entry.id }) {
                pending[index].text = message
                pending[index].localImages = []
                pending[index].uploading = false
                pending[index].queueSubmission = queued || compactNow
            }

            let useQueue = queued || compactNow
            let sendIds: (clientMessageId: String, requestId: String)
            if let existing = pendingSendRetry,
               existing.key == targetKey,
               existing.payload == message,
               existing.queued == useQueue {
                sendIds = (existing.clientMessageId, existing.requestId)
            } else {
                let fresh = (entry.id.uuidString, UUID().uuidString)
                pendingSendRetry = (targetKey, message, useQueue, fresh.0, fresh.1)
                sendIds = fresh
            }

            if useQueue {
                let receipt = try await model.enqueue(targetKey, text: message, clientMessageId: sendIds.clientMessageId, requestId: sendIds.requestId)
                if let index = pending.firstIndex(where: { $0.id == entry.id }) {
                    pending[index].outboxID = receipt.messageId
                    if receipt.messageId == nil { pending[index].queueSubmission = false }
                }
            } else {
                let sent = try await model.send(
                    targetKey,
                    text: message,
                    clientMessageId: sendIds.clientMessageId,
                    requestId: sendIds.requestId,
                    preserveWhitespace: preserveWS
                )
                if session.engine == .codex && sent?.dispatched == false {
                    pending.removeAll { $0.id == entry.id }
                }
                if sent?.held == true {
                    if let index = pending.firstIndex(where: { $0.id == entry.id }) { pending[index].waitCancelled = true }
                    self.error = CliSendResult.heldNote
                }
            }
            pendingSendRetry = nil
            if let cleanup = deferredUnavailableCleanup {
                let selectionUnchanged = session.key == cleanup.submittedKey
                    && modelSelectionVersion == cleanup.version
                    && chosenModel == cleanup.chosenModel
                    && effort == cleanup.effort
                if selectionUnchanged {
                    chosenModel = ""
                    chosenModelFromUser = false
                    userExplicitlySelectedDefaultModel = false
                    AgentDrafts.models[cleanup.submittedKey] = nil
                    AgentDrafts.models[targetKey] = nil
                    AgentDrafts.appliedModels[cleanup.submittedKey] = nil
                    AgentDrafts.appliedModels[targetKey] = nil
                    if cleanup.clearEffort {
                        effort = nil
                        AgentDrafts.efforts[cleanup.submittedKey] = nil
                        AgentDrafts.efforts[targetKey] = nil
                        AgentDrafts.appliedEfforts[cleanup.submittedKey] = nil
                        AgentDrafts.appliedEfforts[targetKey] = nil
                    }
                }
            }
            // Clear only the accepted draft/attachments/cards so any new typing while sending stays intact.
            let sourceKey = session.key
            let remainingDraft = draft == rawDraft ? "" : draft
            if draft == rawDraft { setDraftProgrammatically("") }
            if skill == submittedSkill { skill = "" }
            let sentImageIds = Set(submittedImages.map(\.id))
            let remainingImages = images.filter { !sentImageIds.contains($0.id) }
            images = remainingImages
            let sentFileIds = Set(submittedFiles.map(\.id))
            let remainingFiles = files.filter { !sentFileIds.contains($0.id) }
            files = remainingFiles
            let sentCardIds = Set(submittedTextCards.map(\.id))
            let remainingCards = textCards.filter { !sentCardIds.contains($0.id) }
            textCards = remainingCards
            if let previewId = previewingPastedCard?.id, sentCardIds.contains(previewId) {
                previewingPastedCard = nil
            }
            let sentNoteIds = Set(submittedNotes.map(\.id))
            let remainingNotes = notes.filter { !sentNoteIds.contains($0.id) }
            notes = remainingNotes
            if targetKey != sourceKey {
                Self.storeDrafts(for: sourceKey, text: remainingDraft, images: remainingImages, files: remainingFiles, cards: remainingCards, notes: remainingNotes)
                onKeyChange(targetKey)
            }
        } catch {
            pending.removeAll { $0.id == entry.id }
            if let status = CoreError.wrap(error).status, (400..<500).contains(status) {
                pendingSendRetry = nil
            }
            if targetKey != session.key {
                // Stopped session promoted to targetKey before send failed: carry unsent draft & cards to targetKey.
                AgentDrafts.texts[targetKey] = draft
                AgentDrafts.images[targetKey] = images.isEmpty ? nil : images
                AgentDrafts.files[targetKey] = files.isEmpty ? nil : files
                AgentDrafts.textCards[targetKey] = textCards.isEmpty ? nil : textCards
            }
            self.error = CliErrorText.text(for: error, fallback: "没能发送")
        }
    }

    private func interrupt() async {
        error = ""
        let interrupted = pending.last(where: { !$0.queueSubmission })?.id
        do {
            try await model.interrupt(session.key)
            if let interrupted, let index = pending.firstIndex(where: { $0.id == interrupted }) {
                pending[index].waitCancelled = true
            }
        } catch { self.error = CliErrorText.text(for: error) }
    }
}

/// How full the session's context is: a ring that fills with the share of the window the last request used (amber from
/// 70%, red from 90%); dashed while nothing is known. Tapping shows the numbers.
struct AgentContextRing: View {
    let usage: CliContextUsage?
    @State private var open = false

    private var color: Color {
        switch CliContext.level(usage) {
        case .full: Color(hex: 0xC2410C)
        case .high: Theme.approval
        default: Theme.success
        }
    }

    var body: some View {
        Button { open.toggle() } label: {
            ZStack {
                if let share = CliContext.share(usage) {
                    Circle().stroke(Theme.nexAgentBorder, lineWidth: 2.2)
                    Circle().trim(from: 0, to: min(1, max(0.04, share))).stroke(color, style: StrokeStyle(lineWidth: 2.2, lineCap: .round)).rotationEffect(.degrees(-90))
                } else {
                    Circle().stroke(Theme.nexAgentMuted, style: StrokeStyle(lineWidth: 1.4, dash: [2, 2]))
                }
            }
            .frame(width: 16, height: 16).padding(5).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(CliContext.summary(usage))
        .accessibilityLabel(CliContext.summary(usage))
        .popover(isPresented: $open, arrowEdge: .bottom) {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("上下文").font(Theme.font(13, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                    Spacer()
                    if let share = CliContext.share(usage) { Text("\(Int((share * 100).rounded()))%").font(Theme.font(15, weight: .semibold)).monospacedDigit() }
                }
                if let share = CliContext.share(usage) {
                    GeometryReader { geo in
                        ZStack(alignment: .leading) {
                            Capsule().fill(Theme.nexAgentInset)
                            Capsule().fill(color).frame(width: max(4, geo.size.width * min(1, share)))
                        }
                    }
                    .frame(height: 6)
                }
                Text(detail).font(.caption).foregroundStyle(Theme.nexAgentMuted).monospacedDigit()
            }
            .padding(14).frame(width: 240)
            .background(Theme.nexAgentSurface)
            #if os(iOS)
            .presentationCompactAdaptation(.popover)
            #endif
        }
    }

    private var detail: String {
        guard let usage else { return "暂无记录" }
        guard let window = usage.window else { return "已用 \(CliContext.tokens(usage.used)) tokens" }
        return "已用 \(CliContext.tokens(usage.used)) / \(CliContext.tokens(window)) tokens"
    }
}

/// Starts long transcripts scrolled to the bottom on iOS 18+/macOS 15+ without pushing short conversations to the bottom edge.
private struct InitialBottomScrollModifier: ViewModifier {
    func body(content: Content) -> some View {
        if #available(iOS 18.0, macOS 15.0, *) {
            content.defaultScrollAnchor(.bottom, for: .initialOffset)
        } else {
            content
        }
    }
}
