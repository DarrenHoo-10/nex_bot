import SwiftUI
import UniformTypeIdentifiers
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// Drafts survive switching between sessions.
struct AgentRestoredAttachment: Identifiable, Equatable {
    let id: String
    let name: String
    let reference: String
    let imagePath: String?
    let isVideo: Bool
}

@MainActor
enum AgentDrafts {
    static var texts: [CliSessionKey: String] = [:]
    static var images: [CliSessionKey: [CliImageUpload]] = [:]
    static var files: [CliSessionKey: [CliFileUpload]] = [:]
    static var restored: [CliSessionKey: [AgentRestoredAttachment]] = [:]
    static var textCards: [CliSessionKey: [PastedTextCard]] = [:]
    static var goals: [CliSessionKey: String] = [:]
    static var models: [CliSessionKey: String] = [:]
    static var appliedModels: [CliSessionKey: String] = [:]
    static var efforts: [CliSessionKey: String] = [:]
    static var appliedEfforts: [CliSessionKey: String] = [:]
    /// The permission mode picked in the + menu, and whether the CLI still has to take it.
    static var permissions: [CliSessionKey: (mode: CliPermissionMode, pending: Bool)] = [:]

    /// What was typed while a session was being started follows it to the session it became.
    static func adopt(from launch: CliSessionKey?, to key: CliSessionKey) {
        guard let launch, launch != key else { return }
        func move<Value>(_ drafts: inout [CliSessionKey: Value]) {
            if let value = drafts.removeValue(forKey: launch), drafts[key] == nil { drafts[key] = value }
        }
        move(&texts); move(&images); move(&files); move(&restored); move(&textCards)
        move(&goals); move(&models); move(&efforts); move(&permissions)
    }

    struct SentRecord {
        let key: CliSessionKey
        let body: String
        let images: [CliImageUpload]
        let files: [CliFileUpload]
        let restored: [AgentRestoredAttachment]
    }
    private static var sentRecords: [SentRecord] = []

    private static func plain(_ text: String) -> String {
        text.components(separatedBy: .whitespacesAndNewlines).filter { !$0.isEmpty }.joined(separator: " ")
    }

    static func rememberSent(key: CliSessionKey, body: String, images: [CliImageUpload], files: [CliFileUpload], restored: [AgentRestoredAttachment]) {
        guard !images.isEmpty || !files.isEmpty || !restored.isEmpty else { return }
        sentRecords.append(SentRecord(key: key, body: body, images: images, files: files, restored: restored))
        if sentRecords.count > 40 { sentRecords.removeFirst() }
    }

    static func recallSent(key: CliSessionKey, text: String) -> SentRecord? {
        let recorded = plain(text)
        for entry in sentRecords.reversed() {
            guard entry.key == key else { continue }
            let imagesMatch = entry.images.allSatisfy { recorded.contains($0.name) || recorded.contains("/api/cli-agents/images/") }
            let filesMatch = entry.files.allSatisfy { recorded.contains($0.name) }
            let restoredMatch = entry.restored.allSatisfy { recorded.contains($0.name) || recorded.contains(plain($0.reference)) }
            guard imagesMatch && filesMatch && restoredMatch else { continue }
            if entry.body.isEmpty || recorded.hasPrefix(plain(entry.body)) {
                return entry
            }
        }
        return nil
    }
}

private func extractAgentRestoredAttachments(from rawText: String) -> (body: String, attachments: [AgentRestoredAttachment]) {
    var attachments: [AgentRestoredAttachment] = []
    var seenPaths = Set<String>()
    let mediaRegex = try! NSRegularExpression(
        pattern: #"!\[([^\]\n]*)\]\(\s*(?:https?://[^/\s()]+)?(/api/cli-agents/images/[0-9a-f-]+)(?:\?[^)\s]*)?\s*\)"#,
        options: [.caseInsensitive]
    )
    let standaloneMediaRegex = try! NSRegularExpression(
        pattern: #"^\s*(?:https?://[^/\s()]+)?(/api/cli-agents/images/[0-9a-f-]+)(?:\?[^\s)]+)?\s*$"#,
        options: [.caseInsensitive]
    )
    let fileBlockRegex = try! NSRegularExpression(
        pattern: #"(?:^|\n)附件：([^\n]+)\n([^\n]+)(?=\n|$)"#
    )
    let videoExtensions = Set(["mp4", "m4v", "webm", "mov"])
    var keptLines: [String] = []
    for rawLine in rawText.replacingOccurrences(of: "\r\n", with: "\n").split(omittingEmptySubsequences: false, whereSeparator: \.isNewline) {
        let line = String(rawLine)
        let fullRange = NSRange(line.startIndex..., in: line)
        if let match = standaloneMediaRegex.firstMatch(in: line, range: fullRange),
           let pathRange = Range(match.range(at: 1), in: line) {
            let path = String(line[pathRange])
            if seenPaths.insert(path).inserted {
                attachments.append(AgentRestoredAttachment(
                    id: "restored-media-\(attachments.count)-\(path)",
                    name: "图片.png",
                    reference: "![图片.png](\(path))",
                    imagePath: path,
                    isVideo: false
                ))
            }
            continue
        }
        let matches = mediaRegex.matches(in: line, range: fullRange)
        if !matches.isEmpty {
            var mutable = line
            for match in matches.reversed() {
                let alt = Range(match.range(at: 1), in: line).map { String(line[$0]).trimmingCharacters(in: .whitespaces) } ?? ""
                let path = Range(match.range(at: 2), in: line).map { String(line[$0]) } ?? ""
                if !path.isEmpty && seenPaths.insert(path).inserted {
                    let ext = (alt as NSString).pathExtension.lowercased()
                    let isVideo = videoExtensions.contains(ext)
                    let name = alt.isEmpty ? (isVideo ? "视频.mp4" : "图片.png") : alt
                    attachments.append(AgentRestoredAttachment(
                        id: "restored-media-\(attachments.count)-\(path)",
                        name: name,
                        reference: "![\(name)](\(path))",
                        imagePath: path,
                        isVideo: isVideo
                    ))
                }
                if let r = Range(match.range, in: mutable) {
                    mutable.replaceSubrange(r, with: "")
                }
            }
            keptLines.append(mutable)
        } else {
            keptLines.append(line)
        }
    }
    var remaining = keptLines.joined(separator: "\n")
    let fileMatches = fileBlockRegex.matches(in: remaining, range: NSRange(remaining.startIndex..., in: remaining))
    for match in fileMatches.reversed() {
        let name = Range(match.range(at: 1), in: remaining).map { String(remaining[$0]).trimmingCharacters(in: .whitespaces) } ?? ""
        let path = Range(match.range(at: 2), in: remaining).map { String(remaining[$0]).trimmingCharacters(in: .whitespaces) } ?? ""
        if !name.isEmpty && !path.isEmpty {
            attachments.append(AgentRestoredAttachment(
                id: "restored-file-\(attachments.count)-\(name)",
                name: name,
                reference: "附件：\(name)\n\(path)",
                imagePath: nil,
                isVideo: false
            ))
            if let r = Range(match.range, in: remaining) {
                remaining.replaceSubrange(r, with: "")
            }
        }
    }
    let body = remaining
        .replacingOccurrences(of: #"\n{3,}"#, with: "\n\n", options: .regularExpression)
        .trimmingCharacters(in: .whitespacesAndNewlines)
    return (body, attachments)
}

private enum AgentSidePaneMode: Hashable {
    case terminal
    case inspector
    case pastedText
}

/// A message sent from this screen that the session's records do not hold yet: it shows at once, with the dots under it.
struct AgentPendingSend: Identifiable, Equatable {
    let id = UUID()
    var text: String
    var localImages: [CliImageUpload] = []
    var uploading = false
    var at: Int = Int(Date().timeIntervalSince1970 * 1000)
    /// the items the transcript held when it was sent
    let known: Set<String>

    private static let staleToleranceMs = 5_000

    private func tailSlice(in items: [CliItem]) -> ArraySlice<CliItem> {
        guard let lastKnown = items.lastIndex(where: { known.contains($0.id) }) else { return items[...] }
        return items[(lastKnown + 1)...]
    }

    private func isFreshItem(_ item: CliItem) -> Bool {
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

    func awaitingAgent(in items: [CliItem]) -> Bool {
        !tailSlice(in: items).contains { isFreshItem($0) && Self.isAgentRecord($0) }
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

private struct AgentRevision: Equatable {
    let messageId: String
    let text: String
}

/// One session: Conversation on the left (default open, composer strictly inside conversation),
/// plus an optional Right Side Pane holding the live Remote Terminal (kept mounted once opened)
/// or the Workspace Inspector (Git / Activity / Notes / Side Chats). Aligned to Windows/Web.
struct AgentSessionDetail: View {
    @Environment(\.scenePhase) private var scenePhase
    let model: CliAgentsModel
    let workspace: WorkspaceStore
    let key: CliSessionKey
    var autoFocusComposer: Bool = false
    let openAssistant: (String) -> Void
    /// The session continues under another key (or user navigates to a lead/worker session).
    let onKeyChange: (CliSessionKey) -> Void

    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue
    @State private var forking = false
    @State private var statsOverview: CliStatsOverviewResponse?
    @State private var statsQuotas: CliStatsQuotasResponse?
    @State private var celebrateNonce = 0
    @State private var prevSessionState: CliSessionState?
    @State private var forkItemId: String?
    @State private var branchedChat: CliForkResult?
    @State private var guides: [AgentGuide] = []
    @State private var pending: [AgentPendingSend] = []
    @State private var revision: AgentRevision?
    @State private var hiddenMessageIds: Set<String> = []
    @State private var failure: String?
    @State private var branchingSession = false
    @State private var branchError: String?
    @State private var failuresSeen: Set<String>?
    @State private var openedAt = Date()
    @State private var expandedActivities: Set<String> = []

    // Right side pane & Team panel state
    @State private var sidePaneOpen = false
    @State private var sidePaneMode: AgentSidePaneMode = .inspector
    /// Once opened for this session, the terminal view stays mounted (hidden when closed) so PTY survives tab/panel toggles.
    @State private var terminalMounted = false
    @State private var inspectorTab: AgentWorkbenchTab = .git
    @State private var noteDraft: AgentNoteDraft?
    @State private var notes: [CliNote] = []
    @State private var previewingPastedCard: PastedTextCard?
    @State private var expandPastedCardRequest: PastedTextCard?
    @State private var teamPanelOpen = false
    @State private var minimizedRequestID: String?

    /// A session being started shows as itself at once; the computer starts it in the background.
    private var launch: CliLaunch? { model.launches.first { $0.key == key } }
    private var session: CliSession? { model.sessions.first { $0.key == key && !model.isDeleted($0) } ?? launch.map(CliLaunches.row) }

    private static func launchStatus(_ launch: CliLaunch) -> String? {
        switch launch.phase {
        case .starting: "正在启动"
        case .sending: launch.request.engine == .codex ? nil : "正在发送"
        case .sent: launch.request.engine == .codex ? nil : "等待会话同步"
        case .failed: launch.target == nil ? "未启动" : "发送失败"
        }
    }

    var body: some View {
        let _ = nexAgentSkinRaw
        Group {
            if let session {
                content(session)
            } else {
                Text("会话不存在").foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Theme.nexAgentCanvas)
            }
        }
        .onAppear {
            model.openSession(key)
        }
        .onDisappear { model.closeSession(key) }
        .task(id: key) {
            guard !CliLaunches.isLaunchKey(key) else { return }
            notes = (try? await model.notes(for: key)) ?? []
        }
        .task(id: "\(key)|\(scenePhase == .active)") {
            guard scenePhase == .active else { return }
            await refreshTelemetry()
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(60)) } catch { return }
                let quotas = try? await workspace.client.cliStatsQuotas()
                if !Task.isCancelled { statsQuotas = quotas }
            }
        }
        .onChange(of: session?.state) { oldState, newState in
            let previous = oldState ?? prevSessionState
            prevSessionState = newState
            if previous == .running && newState == .idle {
                celebrateNonce += 1
                Task { await refreshTelemetry() }
            }
        }
        .onChange(of: key) { previous, next in
            // Launch promotion retains this view's identity and does not fire onAppear again.
            model.closeSession(previous)
            model.openSession(next)
            pending = []
            failuresSeen = nil
            openedAt = Date()
            revision = nil
            hiddenMessageIds = []
            terminalMounted = false
            previewingPastedCard = nil
            if sidePaneMode == .terminal || sidePaneMode == .pastedText {
                sidePaneOpen = false
            }
            teamPanelOpen = false
        }
        .onChange(of: model.transcript(key).items) { _, items in noteFailures(items) }
        .alert("模型调用失败", isPresented: Binding(get: { failure != nil }, set: { if !$0 { failure = nil } })) {
            Button("知道了", role: .cancel) { failure = nil }
        } message: {
            Text(failure ?? "")
        }
        .alert("分支会话启动失败", isPresented: Binding(get: { branchError != nil }, set: { if !$0 { branchError = nil } })) {
            Button("知道了", role: .cancel) { branchError = nil }
        } message: {
            Text(branchError ?? "")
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

    private func openTerminalPane() {
        terminalMounted = true
        sidePaneMode = .terminal
        sidePaneOpen = true
        teamPanelOpen = false
    }

    private func openInspector(_ tab: AgentWorkbenchTab) {
        inspectorTab = tab
        sidePaneMode = .inspector
        sidePaneOpen = true
        teamPanelOpen = false
    }

    private func openPastedTextPreview(_ card: PastedTextCard) {
        previewingPastedCard = card
        #if os(macOS)
        sidePaneMode = .pastedText
        sidePaneOpen = true
        teamPanelOpen = false
        #endif
    }

    private func refreshTelemetry() async {
        let client = workspace.client
        async let todayTask = try? client.cliStatsOverview(range: "today")
        async let quotasTask = try? client.cliStatsQuotas()
        let (today, quotas) = await (todayTask, quotasTask)
        guard !Task.isCancelled else { return }
        if let quotas { statsQuotas = quotas }
        let hasToday = today?.configured == true && (today?.summary?.cacheHitRate.value != nil || today?.summary?.outputTps.value != nil)
        if hasToday {
            statsOverview = today
        } else if today?.configured == true {
            let fallback = try? await client.cliStatsOverview(range: "7d")
            guard !Task.isCancelled else { return }
            statsOverview = fallback ?? today
        }
    }

    private func content(_ session: CliSession) -> some View {
        let attach = CliSessions.canAttach(session)
        let launch = self.launch
        let launchFailure: String? = {
            guard let launch, case .failed(let reason) = launch.phase else { return nil }
            return reason
        }()
        let cards = model.shownCards(launch?.target ?? key)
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

        let pendingCards = cards.filter { model.cardState($0) == .pending }
        let visibleCards: [CliRequestRecord] = pendingCards.isEmpty
            ? cards
            : [pendingCards[0]] + cards.filter { model.cardState($0) != .pending && $0.view.kind == .secretReveal }
        let activeModalCard: CliRequestRecord? = visibleCards.first { record in
            model.cardState(record) == .pending && record.view.kind != .secretFill && record.view.kind != .secretReveal
        }
        let inlineCards = visibleCards.filter { $0.view.id != activeModalCard?.view.id }
        let modalMinimized = activeModalCard.map { minimizedRequestID == $0.view.id } ?? false

        let conversationColumn = ZStack {
        VStack(spacing: 0) {
            #if os(macOS)
            macHeader(session, attach: attach, teamRuns: teamRuns, sideCount: sideCount, status: launch.flatMap(Self.launchStatus))
            #endif
            if let workerBinding {
                AgentTeamWorkerBanner(
                    binding: workerBinding,
                    leadTitle: leadTitle,
                    session: session,
                    pendingCount: model.pendingCounts[key] ?? 0,
                    onOpenLead: { onKeyChange($0) }
                )
            }
            AgentTranscript(
                model: model,
                key: key,
                expandedActivities: $expandedActivities,
                guides: guides.filter { $0.key == key },
                engine: session.engine,
                active: session.state == .running || session.state == .waiting,
                running: session.state == .running,
                working: launchFailure == nil && session.online && session.state == .running ? "执行中" : nil,
                suppressWaiting: launchFailure != nil,
                pending: pending,
                hiddenIds: hiddenMessageIds,
                onSelectSession: { onKeyChange($0) },
                onEdit: { messageId, text in
                    if let prev = revision, prev.messageId != messageId { hiddenMessageIds.remove(prev.messageId) }
                    hiddenMessageIds.insert(messageId)
                    revision = AgentRevision(messageId: messageId, text: text)
                    if session.state == .running || session.state == .waiting {
                        Task { try? await model.interrupt(session.key, requestId: nil) }
                    }
                },
                branching: branchingSession,
                branch: canForkCliSession ? { _ in
                    guard !branchingSession else { return }
                    branchingSession = true
                    Task {
                        defer { branchingSession = false }
                        do {
                            let forkedKey = try await model.forkWorkbenchSession(session, title: "", kind: .fork, requestId: UUID().uuidString)
                            onKeyChange(forkedKey)
                        } catch {
                            branchError = CliErrorText.text(for: error, fallback: "分支会话启动失败")
                        }
                    }
                } : nil,
                onNote: { item in
                    noteDraft = AgentNoteDraft(messageId: item.id, quote: item.text)
                    openInspector(.notes)
                }
            )
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .agentFileLinks(model: model, key: key)
            .onChange(of: workspace.cliTranslationEnabled, initial: true) { _, enabled in
                if let enabled { model.applyTranslationEnabled(enabled) }
            }

            if !inlineCards.isEmpty {
                ScrollView {
                    VStack(spacing: 8) {
                        ForEach(inlineCards) { record in
                            AgentRequestCard(
                                model: model,
                                record: record,
                                queueCount: model.cardState(record) == .pending ? pendingCards.count : 1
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
                    overview: statsOverview,
                    quotas: statsQuotas,
                    isRunning: session.online && session.state == .running,
                    engine: session.engine,
                    deviceId: session.deviceId,
                    sessionTelemetry: model.telemetries[key] ?? session.telemetry
                ),
                celebrateNonce: celebrateNonce,
                autoFocus: autoFocusComposer,
                pending: $pending,
                guides: $guides,
                notes: $notes,
                revision: $revision,
                previewingPastedCard: $previewingPastedCard,
                expandPastedCardRequest: $expandPastedCardRequest,
                onPreviewPastedCard: { openPastedTextPreview($0) },
                onCancelRevision: {
                    if let rev = revision { hiddenMessageIds.remove(rev.messageId) }
                    revision = nil
                },
                onOpenNotes: { openInspector(.notes) },
                onKeyChange: { next in onKeyChange(next) }
            )
        }
        .background(Theme.nexAgentCanvas)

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

        #if os(macOS)
        let sidePaneVisible: Bool = {
            guard sidePaneOpen else { return false }
            switch sidePaneMode {
            case .terminal: return attach && terminalMounted
            case .inspector: return true
            case .pastedText: return previewingPastedCard != nil
            }
        }()
        return GeometryReader { geo in
            let wide = geo.size.width >= 900
            let paneWidth: CGFloat = wide
                ? (sidePaneMode == .terminal ? min(max(420, geo.size.width * 0.48), 680) : sidePaneMode == .pastedText ? min(max(340, geo.size.width * 0.36), 520) : 312)
                : (sidePaneMode == .terminal ? min(geo.size.width - 40, 560) : min(geo.size.width - 40, 360))
            let showWidePane = wide && sidePaneVisible
            let showOverlay = !wide && sidePaneVisible
            ZStack(alignment: .trailing) {
                HStack(spacing: 0) {
                    conversationColumn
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
                sidePaneContent(session, attach: attach)
                    .frame(width: paneWidth, height: geo.size.height)
                    .shadow(color: showOverlay ? .black.opacity(0.18) : .clear, radius: showOverlay ? 16 : 0, x: showOverlay ? -4 : 0)
                    .opacity(sidePaneVisible ? 1 : 0)
                    .allowsHitTesting(sidePaneVisible)
                    .accessibilityHidden(!sidePaneVisible)
            }
        }
        #else
        return ZStack {
            conversationColumn
                .navigationTitle(model.displayTitle(for: session))
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItemGroup(placement: .topBarTrailing) {
                        let activeRun = teamRuns.first(where: { $0.status.isLive })
                        let visibleWorkers = activeRun?.visibleWorkers ?? []
                        let hasVisibleHistory = teamRuns.contains { $0.id != activeRun?.id && !$0.visibleWorkers.isEmpty }
                        if activeRun != nil || hasVisibleHistory {
                            Button { teamPanelOpen = true } label: {
                                HStack(spacing: 4) {
                                    Image(systemName: "network")
                                    if !visibleWorkers.isEmpty { Text("\(visibleWorkers.count)").font(.caption.weight(.semibold)) }
                                }
                                .foregroundStyle(Theme.nexAgentAccent)
                            }
                            .accessibilityLabel("协作")
                        }
                        if attach {
                            Button { openTerminalPane() } label: {
                                Image(systemName: "terminal")
                                    .foregroundStyle(sidePaneOpen && sidePaneMode == .terminal ? Theme.nexAgentAccent : Theme.nexAgentInk)
                            }
                            .accessibilityLabel("远程终端")
                        }
                        Button { openInspector(.git) } label: {
                            Image(systemName: "sidebar.right")
                                .foregroundStyle(Theme.nexAgentInk)
                        }
                        .accessibilityLabel("工作区面板")
                        if !workspace.bots.isEmpty {
                            Menu {
                                Button("交给助手", systemImage: "arrow.triangle.branch") { forking = true }
                            } label: { Image(systemName: "ellipsis.circle") }
                        }
                    }
                }

            // Full-screen overlay for Remote Terminal on iOS keeps PTY alive once opened!
            if attach && terminalMounted {
                VStack(spacing: 0) {
                    HStack {
                        Label("远程终端", systemImage: "terminal").font(.subheadline.weight(.semibold)).foregroundStyle(Theme.nexAgentInk)
                        Spacer()
                        Button("返回对话") { sidePaneOpen = false }
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(Theme.nexAgentAccent)
                    }
                    .padding(.horizontal, 14).padding(.vertical, 10)
                    .background(Theme.nexAgentSurface)
                    Divider().overlay(Theme.nexAgentBorder)
                    AgentTerminalPane(model: model, key: key, onClose: { sidePaneOpen = false })
                }
                .background(Theme.nexAgentCanvas)
                .opacity(sidePaneOpen && sidePaneMode == .terminal ? 1 : 0)
                .allowsHitTesting(sidePaneOpen && sidePaneMode == .terminal)
                .accessibilityHidden(!(sidePaneOpen && sidePaneMode == .terminal))
            }
        }
        .sheet(isPresented: Binding(get: { sidePaneOpen && sidePaneMode == .inspector }, set: { if !$0 { sidePaneOpen = false } })) {
            AgentWorkbenchInspector(
                model: model,
                session: session,
                tab: $inspectorTab,
                noteDraft: $noteDraft,
                notes: $notes,
                onOpenTerminal: attach ? { openTerminalPane() } : nil,
                onClose: { sidePaneOpen = false }
            )
        }
        .sheet(item: $previewingPastedCard) { card in
            PastedTextPreviewPane(
                card: card,
                surface: .nexAgent,
                onShowInInput: {
                    expandPastedCardRequest = card
                    previewingPastedCard = nil
                },
                onClose: { previewingPastedCard = nil }
            )
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
        }
        .sheet(isPresented: $teamPanelOpen) {
            NavigationStack {
                AgentTeamPanel(
                    runs: teamRuns,
                    selectedKey: key,
                    onOpenSession: { next in teamPanelOpen = false; onKeyChange(next) },
                    onPause: { try await model.pauseTeam($0) },
                    onResume: { try await model.resumeTeam($0) },
                    onCancel: { try await model.cancelTeam($0) },
                    onStopWorker: { try await model.stopTeamWorker(runId: $0, workerName: $1) }
                )
                .navigationTitle("协作")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar { ToolbarItem(placement: .confirmationAction) { Button("完成") { teamPanelOpen = false } } }
            }
            .presentationDetents([.medium, .large])
        }
        #endif
    }

    #if os(macOS)
    private func sidePaneContent(_ session: CliSession, attach: Bool) -> some View {
        ZStack {
            if attach && terminalMounted {
                VStack(spacing: 0) {
                    HStack(spacing: 6) {
                        sideTabPill("终端", icon: "terminal", active: sidePaneMode == .terminal) { sidePaneMode = .terminal }
                        sideTabPill("工作区", icon: "sidebar.right", active: sidePaneMode == .inspector) { sidePaneMode = .inspector }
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
                    AgentTerminalPane(model: model, key: key, onClose: { sidePaneOpen = false })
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
                    noteDraft: $noteDraft,
                    notes: $notes,
                    onOpenTerminal: attach ? { openTerminalPane() } : nil,
                    onClose: { sidePaneOpen = false }
                )
            }

            if sidePaneOpen && sidePaneMode == .pastedText, let card = previewingPastedCard {
                PastedTextPreviewPane(
                    card: card,
                    surface: .nexAgent,
                    onShowInInput: {
                        expandPastedCardRequest = card
                        previewingPastedCard = nil
                        sidePaneOpen = false
                    },
                    onClose: {
                        previewingPastedCard = nil
                        sidePaneOpen = false
                    }
                )
            }
        }
    }

    private func sideTabPill(_ title: String, icon: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 4) {
                Image(systemName: icon).font(.system(size: 11))
                Text(title).font(.system(size: 12, weight: active ? .semibold : .regular))
            }
            .padding(.horizontal, 8).padding(.vertical, 5)
            .foregroundStyle(active ? Theme.nexAgentAccent : Theme.nexAgentMuted)
            .background(active ? Theme.nexAgentSoft : .clear, in: RoundedRectangle(cornerRadius: 7))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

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
                AgentEngineIcon(engine: session.engine, tone: tone, size: 20)
                Text(model.displayTitle(for: session))
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                    .help(metaText)
                if let branch = session.gitBranch, !branch.isEmpty {
                    Text(branch)
                        .font(.system(size: 11, weight: .medium))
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
                        teamPanelOpen.toggle()
                    } label: {
                        HStack(spacing: 5) {
                            Image(systemName: "network").font(.system(size: 12))
                            Text(activeTeamRun != nil && workerCount > 0 ? "协作 \(workerCount)" : "协作")
                                .font(.system(size: 12, weight: .medium))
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
                            onStopWorker: { try await model.stopTeamWorker(runId: $0, workerName: $1) }
                        )
                        .frame(width: 360, height: 420)
                    }
                }

                if sideCount > 0 {
                    Button { openInspector(.sideChats) } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "bubble.left.and.bubble.right").font(.system(size: 11.5))
                            Text("\(sideCount)").font(.system(size: 11.5, weight: .medium))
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
                        Image(systemName: "arrow.triangle.branch")
                            .font(.system(size: 13))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .frame(width: 28, height: 28)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("交给助手")
                    .accessibilityLabel("交给助手")
                }

                Button {
                    if sidePaneOpen && sidePaneMode == .inspector { sidePaneOpen = false }
                    else { openInspector(inspectorTab) }
                } label: {
                    Image(systemName: "sidebar.right")
                        .font(.system(size: 13.5))
                        .foregroundStyle(sidePaneOpen && sidePaneMode == .inspector ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                        .frame(width: 28, height: 28)
                        .background(sidePaneOpen && sidePaneMode == .inspector ? Theme.nexAgentSoft : .clear, in: RoundedRectangle(cornerRadius: 7))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help(sidePaneOpen && sidePaneMode == .inspector ? "收起工作区面板" : "展开 Git 工作区 / 笔记 / 侧聊")
                .accessibilityLabel("Git 工作区")
            }
            .padding(.horizontal, 18).padding(.vertical, 10)
            .background(Theme.nexAgentCanvas)
            Divider().overlay(Theme.nexAgentBorder)
        }
    }
    #endif

    private func noteFailures(_ items: [CliItem]) {
        let failures = items.compactMap { item -> (id: String, ts: Int, reason: String)? in
            guard item.kind == .notice, item.level == .error, let reason = CliTranscript.modelFailureReason(item.text) else { return nil }
            return (item.id, item.ts, reason)
        }
        if failuresSeen == nil {
            guard !items.isEmpty else { return }
            let opened = Int(openedAt.timeIntervalSince1970 * 1000) - 5_000
            failuresSeen = Set(failures.filter { $0.ts < opened }.map(\.id))
        }
        let fresh = failures.filter { !(failuresSeen?.contains($0.id) ?? false) }
        for entry in fresh { failuresSeen?.insert(entry.id) }
        if let last = fresh.last { failure = last.reason }
    }
}

// MARK: Terminal (with FindBar, OSC 52, Mac shortcuts & Context Menu)

private struct AgentTerminalPane: View {
    let model: CliAgentsModel
    let key: CliSessionKey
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

    private var style: CliTerminalStyle {
        CliTerminalStyle(
            theme: CliTermThemeID.named(themeRaw),
            fontSize: CGFloat(fontSize),
            cursorStyle: CliTermCursorStyle.named(cursorStyleRaw),
            cursorBlink: cursorBlink,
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
                        control: controller.wantsControl,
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
                        disabled: controller.status != .controlling,
                        isDark: palette.isDark,
                        shortcuts: CliTermShortcuts.decode(shortcutsJSON),
                        onSendKey: { keyName in controller.sendKey(keyName, appCursor: actions.isAppCursor) },
                        onSendBare: { keyName in controller.sendKey(keyName, appCursor: actions.isAppCursor) },
                        onTypeCommand: { text, run in controller.sendText(run ? text + "\r" : text) },
                        onCopy: {
                            if actions.copySelection() { showToast("已复制到剪贴板") }
                            else { showToast("请先选中终端文本", error: true) }
                        },
                        onPaste: { pasteClipboard(controller) },
                        onPickFile: { pickingFile = true },
                        onOpenSettings: { showSettings = true },
                        onToggleKeyboard: { actions.toggleKeyboard() }
                    )
                    .padding(.horizontal, 10).padding(.bottom, 8)
                }
            } else {
                Text("正在连接").font(.footnote).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .onAppear { create() }
        .onChange(of: model.connected) { _, _ in create() }
        .onChange(of: model.streamRevision) { _, _ in recreate() }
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
            switch result {
            case .failure(let cause): showToast(cause.localizedDescription, error: true)
            case .success(let urls): Task { await uploadURLs(urls, controller: controller) }
            }
        }
        .alert("粘贴多行内容？", isPresented: Binding(get: { pendingPaste != nil }, set: { if !$0 { pendingPaste = nil } })) {
            Button("取消", role: .cancel) { pendingPaste = nil }
            Button("粘贴") {
                if let text = pendingPaste, let controller {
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
                    .font(.system(size: 12.5))
                    .focused($findFocused)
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
                    Text("Aa").font(.system(size: 11, weight: .semibold))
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
                    .buttonStyle(.plain).font(.system(size: 10.5, weight: .medium)).foregroundStyle(Theme.nexAgentAccent)
                }
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 6)
        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.nexAgentBorder))
        .padding(.horizontal, 10).padding(.bottom, 6)
    }

    private func create() {
        guard controller == nil, let made = model.makeTerminal(key: key, mode: .control) else { return }
        controller = made
        model.attach(made)
    }

    private func recreate() {
        let previousMode: CliTermMode = controller?.wantsControl == false ? .observe : .control
        controller?.stop()
        model.attach(nil)
        controller = nil
        guard let made = model.makeTerminal(key: key, mode: previousMode) else { return }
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
        let mode = Binding<CliTermMode>(get: { controller.wantsControl ? .control : .observe }, set: { controller.setMode($0) })
        let status = controller.status
        let dims = controller.state.cols > 0 && controller.state.rows > 0 ? "\(controller.state.cols)×\(controller.state.rows)" : ""
        return HStack(spacing: 8) {
            PillTabs(items: [CliTermMode.control, .observe], title: { $0 == .control ? "控制" : "只看" }, selection: mode)
                .frame(maxWidth: 112)

            HStack(spacing: 5) {
                Circle().fill(statusColor(status)).frame(width: 7, height: 7)
                Text(status.text).font(.caption).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                if !dims.isEmpty {
                    Text(dims).font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.nexAgentMuted.opacity(0.85)).lineLimit(1)
                }
            }

            Spacer(minLength: 4)

            HStack(spacing: 3) {
                toolbarIcon("magnifyingglass", label: "查找 (⌘F)", active: findOpen) {
                    if findOpen { findOpen = false; actions.focus() } else { openFindBar() }
                }
                toolbarIcon("keyboard", label: showKeyBar ? "隐藏快捷键栏" : "显示快捷键栏", active: showKeyBar) {
                    showKeyBar.toggle()
                }
                toolbarIcon("slider.horizontal.3", label: "终端设置", active: showSettings) {
                    showSettings = true
                }
                toolbarIcon("arrow.clockwise", label: "重新连接", active: false) {
                    controller.reconnect()
                }
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 7)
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
        .buttonStyle(.plain)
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
            bannerRow("暂未取得终端控制权", tone: .warn, button: "重新接管") { controller.reconnect(mode: .control) }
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
                    .foregroundStyle(.white)
                    .padding(.horizontal, 9).padding(.vertical, 4)
                    .background(Theme.nexAgentSolid, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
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
        guard controller.status == .controlling else {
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
        guard controller.status == .controlling else { showToast("请先切换到控制模式再上传文件", error: true); return }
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
        guard controller.status == .controlling else { showToast("终端控制已结束，文件未填入", error: true); return }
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

private struct AgentGuide {
    let key: CliSessionKey
    let id: String
    let text: String
    let at: Int
    let known: Set<String>
    let after: String?
    let tail: CliItem?
    var uncertain = false

    static func timeline(_ items: [CliItem], _ guides: [Self]) -> [CliItem] {
        guard let first = guides.first else { return items }
        var echoes = Set<String>()
        var rows: [(item: CliItem, rank: Int)] = []
        for (index, guide) in guides.enumerated() {
            let boundary = guide.after.flatMap { id in items.firstIndex { $0.id == id } } ?? -1
            let echo = items.dropFirst(boundary + 1).first { $0.kind == .user && $0.text == guide.text && !guide.known.contains($0.id) && !echoes.contains($0.id) }
            if let echo { echoes.insert(echo.id) }
            var row = echo ?? CliItem(id: "guide:" + guide.id, ts: guide.at, kind: .user, text: guide.text)
            row.ts = guide.at
            row.queued = false
            rows.append((row, 2 * index + 1))
        }
        for item in items where !echoes.contains(item.id) {
            var rank = 2 * (guides.firstIndex { $0.known.contains(item.id) } ?? guides.count)
            guard item.kind == .assistant else { rows.append((item, rank)); continue }
            var part = item
            var offset = item.text.startIndex
            var startAt = Int.min
            for (index, guide) in guides.enumerated() {
                guard let tail = guide.tail, tail.id == item.id, item.text.hasPrefix(tail.text) else { continue }
                let cut = item.text.index(item.text.startIndex, offsetBy: tail.text.count)
                guard cut >= offset else { continue }
                if cut > offset {
                    part.ts = min(guide.at, max(startAt, tail.ts))
                    part.text = String(item.text[offset..<cut])
                    rows.append((part, rank))
                }
                offset = cut
                part.id = "after-guide:" + guide.id
                startAt = guide.at
                part.ts = max(item.ts, guide.at)
                rank = 2 * index + 2
            }
            if offset < item.text.endIndex {
                part.text = String(item.text[offset...])
                rows.append((part, rank))
            }
        }
        var before: [CliItem] = []
        var after: [(item: CliItem, rank: Int)] = []
        for row in rows {
            if row.item.ts < first.at || first.known.contains(row.item.id) { before.append(row.item) }
            else { after.append(row) }
        }
        return before + after.sorted { ($0.item.ts, $0.rank) < ($1.item.ts, $1.rank) }.map(\.item)
    }
}

/// Non-observable reference box so scrolling visibility updates do not re-evaluate `AgentTranscript.body`
/// unless `activeTurnID` actually changes.
private final class AgentVisibleTurnsBox {
    var ids: Set<String> = []
}

private struct AgentTranscript: View {
    let model: CliAgentsModel
    let key: CliSessionKey
    @Binding var expandedActivities: Set<String>
    var guides: [AgentGuide] = []
    var engine: CliEngine = .claude
    var active = false
    var running = false
    var working: String?
    var suppressWaiting = false
    var pending: [AgentPendingSend] = []
    var hiddenIds: Set<String> = []
    var onSelectSession: ((CliSessionKey) -> Void)?
    var onEdit: ((String, String) -> Void)?
    var branching = false
    var branch: ((String) -> Void)?
    var onNote: ((CliItem) -> Void)?
    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue
    @State private var following = true
    @State private var visibleTurns = AgentVisibleTurnsBox()
    @State private var activeTurnID: String?
    @State private var flashTurnID: String?
    @State private var flashTask: Task<Void, Never>?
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

    private static func liveWorkingCommand(in items: [CliItem]) -> String? {
        var latestItem: CliItem?
        for item in items.reversed() {
            if item.kind == .user { break }
            if latestItem == nil { latestItem = item }
            if item.kind == .tool && item.status == .running {
                let kind = AgentToolKind.classify(item.name)
                let summary = CliTranscript.toolSummary(kind == .message ? (item.output ?? item.input) : item.input)
                switch kind {
                case .shell: return summary.isEmpty ? "运行命令" : "运行 \(summary)"
                case .read: return summary.isEmpty ? "读取文件" : "读取 \(summary)"
                case .edit: return summary.isEmpty ? "编辑文件" : "编辑 \(summary)"
                case .search: return summary.isEmpty ? "搜索内容" : "搜索 \(summary)"
                case .message:
                    let sender = item.input.trimmingCharacters(in: .whitespacesAndNewlines)
                    let who = sender.isEmpty ? "协作者" : sender
                    return summary.isEmpty ? "接收 \(who) 消息" : "\(who) · \(summary)"
                default:
                    return summary.isEmpty ? item.name : "\(item.name) · \(summary)"
                }
            }
        }
        if latestItem?.kind == .thinking { return "正在思考…" }
        return nil
    }

    var body: some View {
        let _ = nexAgentSkinRaw
        let t = model.transcript(key)
        let sent = pending.filter { $0.waiting(in: t.items) }
        let echo = model.echoes[key].flatMap { launch in
            let recorded = t.items.contains { $0.kind == .user || (launch.nativeQueued && AgentPendingSend.isAgentRecord($0)) }
            return recorded ? nil : launch
        }
        let uploading = sent.contains(where: \.uploading)
        let awaitingCodexReply = engine == .codex && !active && pending.last?.awaitingAgent(in: t.items) == true
        let progress = self.working ?? (!sent.isEmpty || echo != nil || awaitingCodexReply ? "等待回复" : nil)
        let working = suppressWaiting || uploading ? nil : progress.map { engine == .codex ? "输出中" : $0 }
        let baseItems: [CliItem] = {
            let inline = pending.filter { $0.inlineIn(t.items) }
            guard !inline.isEmpty else { return t.items }
            var merged = t.items
            for entry in inline {
                let synthetic = CliItem(id: "pending:" + entry.id.uuidString, ts: entry.at, kind: .user, text: entry.text)
                if let index = entry.insertIndex(in: merged) {
                    merged.insert(synthetic, at: index)
                } else {
                    merged.append(synthetic)
                }
            }
            return merged
        }()
        let timeline = AgentGuide.timeline(baseItems, guides).filter { !hiddenIds.contains($0.id) }
        let blocks = CliTranscript.group(timeline)
        let rows = CliTranscript.rows(timeline, active: active)
        let timelineTurns = AgentTimelineBuilder.turns(from: blocks)
        let completed = CliTranscript.completedReplies(baseItems, active: active)
        let translatable = t.loaded ? CliTranscript.translatableReplies(baseItems, running: running) : Set<String>()
        let tails = CliTranscript.replyTails(blocks)
        let conclusions = t.loaded ? tails.intersection(completed) : Set<String>()
        let turnPages = AgentFileTools.pagesByReply(blocks, tails: tails)
        let lastUserId = t.loaded ? timeline.last(where: { $0.kind == .user && !$0.queued })?.id : nil
        let displayState = displayRows(from: rows)
        let displayList = displayState.rows
        let hasAssistantInCurrentTurn = displayState.seenAssistant
        let liveCommand = working != nil ? Self.liveWorkingCommand(in: baseItems) : nil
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

        Group {
            if let error = t.error, t.items.isEmpty && echo == nil && sent.isEmpty {
                VStack(spacing: 8) {
                    Text(error).font(.footnote).foregroundStyle(Theme.danger)
                    Button("重试") { model.reloadTranscript(key) }.buttonStyle(.bordered)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if !t.loaded && blocks.isEmpty && echo == nil && sent.isEmpty {
                Text("正在读取…").font(.footnote).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if blocks.isEmpty && echo == nil && sent.isEmpty {
                Text("暂无记录").font(.footnote).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollViewReader { proxy in
                    ZStack(alignment: .bottomTrailing) {
                        ScrollView {
                            LazyVStack(alignment: .leading, spacing: Self.turnSpacing) {
                                if t.more {
                                    Button(t.loadingOlder ? "正在读取…" : t.olderError == nil ? "加载更早的记录" : "重试加载更早的记录") { Task { await model.loadOlder(key) } }
                                        .buttonStyle(.plain).font(.caption).foregroundStyle(Theme.nexAgentAccent).disabled(t.loadingOlder)
                                        .frame(maxWidth: .infinity)
                                        .onAppear { if t.olderError == nil { Task { await model.loadOlder(key) } } }
                                    if let error = t.olderError {
                                        Text(error).font(.caption).foregroundStyle(Theme.danger)
                                            .frame(maxWidth: .infinity)
                                    }
                                }
                                ForEach(displayList) { entry in
                                    let userTurnID: String? = {
                                        if case .user = entry.block { return entry.id }
                                        return nil
                                    }()
                                    #if os(macOS)
                                    let forceOpenProgress = findOpen && entry.progress != nil && activeFindMatch?.progressID == entry.progress?.id
                                    let isFindActive = findOpen && activeFindMatch?.scrollID == entry.id
                                    let isFindHit = findOpen && !isFindActive && findMatchedScrollIDs.contains(entry.id)
                                    #endif
                                    // Keep a single unconditional container so closing a live turn never
                                    // swaps view branches and destroys AgentReplyText translation state.
                                    VStack(alignment: .leading, spacing: 8) {
                                        if entry.byline { AgentByline(engine: engine, ts: entry.ts) }
                                        if let progress = entry.progress {
                                            #if os(macOS)
                                            MoreContent(durationMs: progress.durationMs, initialExpanded: progress.expandedByDefault, forceOpen: forceOpenProgress) {
                                                ForEach(progress.blocks) { block in rendered(block, conclusions: [], translatable: translatable, translate: t.translationEnabled, lastUserId: nil) }
                                            }
                                            #else
                                            MoreContent(durationMs: progress.durationMs, initialExpanded: progress.expandedByDefault) {
                                                ForEach(progress.blocks) { block in rendered(block, conclusions: [], translatable: translatable, translate: t.translationEnabled, lastUserId: nil) }
                                            }
                                            #endif
                                        }
                                        if let block = entry.block {
                                            rendered(block, conclusions: conclusions, translatable: translatable, translate: t.translationEnabled, lastUserId: lastUserId, pages: turnPages[block.id])
                                        }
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
                                        if let userTurnID {
                                            visibleTurns.ids.insert(userTurnID)
                                            updateActiveTurn(from: timelineTurns)
                                        }
                                    }
                                    .onDisappear {
                                        if let userTurnID {
                                            visibleTurns.ids.remove(userTurnID)
                                            updateActiveTurn(from: timelineTurns)
                                        }
                                    }
                                }
                                if let echo { AgentEchoBubble(text: echo.text, localImages: echo.localImages, loadImage: model.downloadImage, loadOriginalImage: model.downloadOriginalImage, loadVideo: model.downloadVideo) }
                                ForEach(sent) { AgentEchoBubble(text: $0.text, localImages: $0.localImages, loadImage: model.downloadImage, loadOriginalImage: model.downloadOriginalImage, loadVideo: model.downloadVideo) }
                                if uploading { Text("正在上传附件").font(.caption).foregroundStyle(Theme.nexAgentMuted) }
                                if let working { AgentWorkingRow(engine: engine, label: working, command: liveCommand, byline: echo != nil || !sent.isEmpty || !hasAssistantInCurrentTurn) }
                                Color.clear.frame(height: 1).id("bottom")
                                    .onAppear { following = true }
                                    .onDisappear { following = false }
                            }
                            .frame(maxWidth: 820)
                            .frame(maxWidth: .infinity)
                            .padding(EdgeInsets(top: Self.padV, leading: Self.padH, bottom: Self.padV, trailing: Self.trailingPad(hasTimeline: timelineTurns.count >= 2)))
                        }
                        .defaultScrollAnchor(.bottom)
                        #if os(iOS)
                        .scrollDismissesKeyboard(.interactively)
                        #endif
                        .onAppear { following = true; proxy.scrollTo("bottom", anchor: .bottom) }
                        .onChange(of: blocks.last?.id) { _, _ in if following { proxy.scrollTo("bottom", anchor: .bottom) } }
                        .onChange(of: working) { _, _ in if following { proxy.scrollTo("bottom", anchor: .bottom) } }
                        .onChange(of: sent.count) { _, _ in following = true; proxy.scrollTo("bottom", anchor: .bottom) }
                        .onChange(of: t.items.last?.text.count) { _, _ in if following { proxy.scrollTo("bottom", anchor: .bottom) } }
                        #if os(macOS)
                        .onChange(of: "\(activeFindMatch?.id ?? "")|\(findNavTick)") { _, _ in
                            guard findOpen, let hit = activeFindMatch else { return }
                            if let activityID = hit.activityID {
                                expandedActivities.insert(activityID)
                            }
                            following = false
                            withAnimation(.easeOut(duration: 0.2)) {
                                proxy.scrollTo(hit.scrollID, anchor: .center)
                            }
                        }
                        #endif

                        if !following {
                            Button {
                                following = true
                                withAnimation(.easeOut(duration: 0.2)) { proxy.scrollTo("bottom", anchor: .bottom) }
                            } label: {
                                Image(systemName: "arrow.down")
                                    .font(.system(size: 13, weight: .semibold))
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .frame(width: 34, height: 34)
                                    .background(Theme.nexAgentSurface, in: Circle())
                                    .overlay(Circle().strokeBorder(Theme.nexAgentBorderStrong))
                                    .shadow(color: .black.opacity(0.12), radius: 6, y: 2)
                            }
                            .buttonStyle(.plain)
                            .padding(.trailing, 18).padding(.bottom, 12)
                            .accessibilityLabel("滚动到底部")
                        }
                    }
                    .overlay(alignment: .trailing) {
                        AgentMessageTimeline(
                            sessionKey: key,
                            turns: timelineTurns,
                            activeTurnID: activeTurnID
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
        .onChange(of: key) { _, _ in
            visibleTurns.ids.removeAll()
            activeTurnID = nil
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
            guard controlActiveState == .key else { return }
            findOpen = true
            findFocusTick += 1
        }
        #endif
        .onDisappear { flashTask?.cancel() }
    }

    private func updateActiveTurn(from turns: [AgentTimelineTurn]) {
        if let firstVisible = turns.first(where: { visibleTurns.ids.contains($0.id) }), activeTurnID != firstVisible.id {
            activeTurnID = firstVisible.id
        }
    }

    private func jumpToTurn(_ turnID: String, proxy: ScrollViewProxy) {
        following = false
        activeTurnID = turnID
        withAnimation(.easeOut(duration: 0.24)) {
            proxy.scrollTo(turnID, anchor: .top)
        }
        flashTask?.cancel()
        flashTurnID = turnID
        flashTask = Task {
            try? await Task.sleep(for: .milliseconds(1200))
            guard !Task.isCancelled else { return }
            if flashTurnID == turnID { flashTurnID = nil }
        }
    }

    private struct DisplayRow: Identifiable {
        let id: String
        let byline: Bool
        let ts: Int?
        let progress: (id: String, blocks: [CliBlock], durationMs: Int?, expandedByDefault: Bool)?
        let block: CliBlock?
    }

    private func firstTs(_ block: CliBlock?) -> Int? {
        guard let block else { return nil }
        switch block {
        case .user(let i), .assistant(let i): return i.ts > 0 ? i.ts : nil
        case .activity(_, let items): return items.first(where: { $0.ts > 0 })?.ts
        case .notice: return nil
        }
    }

    #if os(macOS)
    private func searchEntries(from displayList: [DisplayRow]) -> [TranscriptSearchEntry] {
        var out: [TranscriptSearchEntry] = []
        func appendBlock(_ block: CliBlock, scrollID: String, progressID: String?) {
            switch block {
            case .user(let item):
                let trimmed = item.text.trimmingCharacters(in: .whitespacesAndNewlines)
                if !trimmed.isEmpty {
                    out.append(TranscriptSearchEntry(id: block.id, scrollID: scrollID, progressID: progressID, text: item.text))
                }
            case .assistant(let item):
                let trimmed = item.text.trimmingCharacters(in: .whitespacesAndNewlines)
                if !trimmed.isEmpty {
                    out.append(TranscriptSearchEntry(id: block.id, scrollID: scrollID, progressID: progressID, text: item.text))
                }
            case .activity(let actID, let items):
                var parts: [String] = []
                for item in items {
                    if item.kind == .thinking {
                        if !item.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { parts.append(item.text) }
                    } else {
                        let pieces = [item.name, item.input, item.output ?? ""].filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
                        if !pieces.isEmpty { parts.append(pieces.joined(separator: "\n")) }
                    }
                }
                if !parts.isEmpty {
                    out.append(TranscriptSearchEntry(id: block.id, scrollID: scrollID, progressID: progressID, activityID: actID, text: parts.joined(separator: "\n")))
                }
            case .notice(_, _, let text):
                if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    out.append(TranscriptSearchEntry(id: block.id, scrollID: scrollID, progressID: progressID, text: text))
                }
            }
        }
        for row in displayList {
            if let progress = row.progress {
                for block in progress.blocks { appendBlock(block, scrollID: row.id, progressID: progress.id) }
            }
            if let block = row.block {
                appendBlock(block, scrollID: row.id, progressID: nil)
            }
        }
        return out
    }
    #endif

    private func displayRows(from rows: [CliTranscriptRow]) -> (rows: [DisplayRow], seenAssistant: Bool) {
        var heads: Set<String> = []
        var replying = false
        for row in rows {
            guard case .block(let block) = row else { continue }
            switch block {
            case .user: replying = false
            case .assistant where !replying:
                heads.insert(block.id)
                replying = true
            default: break
            }
        }
        var out: [DisplayRow] = []
        var seenAssistant = false
        for (index, row) in rows.enumerated() {
            switch row {
            case .progress(let id, let parts, let durationMs, let expandedByDefault):
                guard !parts.isEmpty else { continue }
                if index + 1 < rows.count, case .block(let next) = rows[index + 1], case .assistant = next, heads.contains(next.id) {
                    continue
                }
                let showByline = !seenAssistant
                seenAssistant = true
                out.append(DisplayRow(id: id, byline: showByline, ts: firstTs(parts.first), progress: (id, parts, durationMs, expandedByDefault), block: nil))
            case .block(let block):
                if case .user = block { seenAssistant = false }
                var attached: (id: String, blocks: [CliBlock], durationMs: Int?, expandedByDefault: Bool)?
                let showByline: Bool
                if case .activity = block {
                    showByline = !seenAssistant
                    seenAssistant = true
                } else if case .assistant = block {
                    showByline = !seenAssistant
                    if heads.contains(block.id), index > 0, case .progress(let pid, let parts, let durationMs, let expandedByDefault) = rows[index - 1], !parts.isEmpty {
                        attached = (pid, parts, durationMs, expandedByDefault)
                    }
                    seenAssistant = true
                } else {
                    showByline = false
                }
                out.append(DisplayRow(id: block.id, byline: showByline, ts: firstTs(block), progress: attached, block: block))
            }
        }
        return (out, seenAssistant)
    }

    /// `pages`: the HTML pages the turn wrote, as cards under its final reply (not inside folded progress).
    private func rendered(_ block: CliBlock, conclusions: Set<String>, translatable: Set<String>, translate: Bool, lastUserId: String?, pages: [String]? = nil) -> some View {
        let guide = guides.first { "guide:" + $0.id == block.id }
        let state = guide.flatMap { guide in model.queues[key]?.entries.first { $0.id == guide.id }?.status }
        let canEditUser: Bool = {
            guard case .user(let item) = block, let onEdit, item.id == lastUserId, !item.queued, !item.id.hasPrefix("guide:"), !item.id.hasPrefix("pending:") else { return false }
            _ = onEdit
            let ageMs = model.now - item.ts
            return active || (item.ts > 0 && ageMs >= 0 && ageMs <= 20_000)
        }()
        let canTranslate = translate && !guides.contains(where: { $0.tail?.id == block.id })
        let settled = translatable.contains(block.id)
        return AgentBlockView(
            block: block,
            guideStatus: state == "failed" ? "发送失败" : (state == "uncertain" || guide?.uncertain == true ? "待确认" : nil),
            expandedActivities: $expandedActivities,
            loadImage: model.downloadImage,
            loadOriginalImage: model.downloadOriginalImage,
            loadVideo: model.downloadVideo,
            translate: canTranslate ? { item, trigger in
                try await model.translateReplyOutcome(key, item: item, manual: trigger == .manual, settled: trigger == .settled)
            } : nil,
            persistedVerdict: model.transcripts[key]?.translationVerdicts[block.id],
            autoTranslate: settled,
            debounceTranslate: !settled && running,
            actions: conclusions.contains(block.id),
            canEditUser: canEditUser,
            onEditUser: onEdit,
            onSelectSession: onSelectSession,
            branching: branching,
            branch: conclusions.contains(block.id) ? branch : nil,
            onNote: conclusions.contains(block.id) ? onNote : nil,
            pages: pages
        )
    }
}

private enum AgentTranslateTrigger: Equatable { case auto, settled, manual }

private struct AgentBlockView: View {
    let block: CliBlock
    var guideStatus: String? = nil
    @Binding var expandedActivities: Set<String>
    let loadImage: (String) async throws -> Data
    var loadOriginalImage: ((String) async throws -> (data: Data, contentType: String?))? = nil
    var loadVideo: ((String, String) async throws -> (url: URL, contentType: String?))? = nil
    var translate: (@MainActor (CliItem, AgentTranslateTrigger) async throws -> CliTranslationResponse)?
    var persistedVerdict: CliTranslationVerdict? = nil
    var autoTranslate = true
    var debounceTranslate = false
    var actions = true
    var canEditUser = false
    var onEditUser: ((String, String) -> Void)?
    var onSelectSession: ((CliSessionKey) -> Void)?
    var branching = false
    var branch: ((String) -> Void)?
    var onNote: ((CliItem) -> Void)?
    var pages: [String]? = nil

    var body: some View {
        switch block {
        case .user(let item):
            if let teamCard = CliTeamCard.parse(item.text) {
                AgentTeamMessageCard(card: teamCard, onSelectSession: onSelectSession)
            } else {
                let fullUserText = ([item.text] + item.images.filter { $0.hasPrefix("/api/cli-agents/images/") && !item.text.contains($0) }).filter { !$0.isEmpty }.joined(separator: "\n")
                HStack {
                    Spacer(minLength: 40)
                    VStack(alignment: .trailing, spacing: 3) {
                        AgentImageMessage(text: fullUserText, load: loadImage, loadOriginal: loadOriginalImage, loadVideo: loadVideo)
                        HStack(spacing: 8) {
                            if canEditUser, let onEditUser {
                                Button { onEditUser(item.id, fullUserText) } label: {
                                    Label("编辑重发", systemImage: "pencil").font(.caption2)
                                }
                                .buttonStyle(.plain)
                                .foregroundStyle(Theme.nexAgentMuted)
                            }
                            if let guideStatus { Text(guideStatus).font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                            if item.queued { Text("排队中").font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                        }
                    }
                }
            }
        case .assistant(let item):
            if let teamCard = CliTeamCard.parse(item.text) {
                AgentTeamMessageCard(card: teamCard, onSelectSession: onSelectSession)
            } else {
                AgentReplyText(item: item, load: loadImage, loadOriginal: loadOriginalImage, loadVideo: loadVideo, translate: translate, persistedVerdict: persistedVerdict, autoTranslate: autoTranslate, debounceTranslate: debounceTranslate, actions: actions, branching: branching, branch: branch, onNote: onNote, pages: pages)
            }
        case .activity(let id, let items):
            AgentActivity(items: items, open: Binding(get: { expandedActivities.contains(id) }, set: { open in
                if open { expandedActivities.insert(id) }
                else { expandedActivities.remove(id) }
            }))
        case .notice(_, let level, let text):
            Text(text).font(.caption).foregroundStyle(level == .error ? Theme.danger : Theme.nexAgentMuted).frame(maxWidth: .infinity, alignment: .center)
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
    var debounceTranslate = false
    var actions = true
    var branching = false
    var branch: ((String) -> Void)?
    var onNote: ((CliItem) -> Void)?
    var pages: [String]? = nil
    @State private var translatedSource = ""
    @State private var translatedText: String?
    @State private var checkedSource = ""
    @State private var verdictSource = ""
    @State private var serverOfferManual: Bool?
    @State private var originalSource = ""
    @State private var statusSource = ""
    @State private var status: TranslationStatus = .idle
    @State private var manualSource = ""
    @State private var manualAttempt = 0
    @State private var copied = false

    private enum TranslationMode: Equatable { case none, auto, debounce, manual }
    private enum TranslationStatus: Equatable { case idle, working, failed, empty }
    private struct Request: Equatable {
        let source: String
        let mode: TranslationMode
        let attempt: Int
    }

    private var translation: String? { translatedSource == item.text ? translatedText : nil }
    private var showingOriginal: Bool { originalSource == item.text }
    private var currentStatus: TranslationStatus { statusSource == item.text ? status : .idle }
    private var currentManualAttempt: Int { manualSource == item.text ? manualAttempt : 0 }
    private var displayedText: String { showingOriginal ? item.text : translation ?? item.text }
    private var resolvedOfferManual: Bool {
        if verdictSource == item.text, let serverOfferManual { return serverOfferManual }
        if let persistedVerdict { return persistedVerdict.offerManual }
        return CliTranscript.canOfferManualTranslation(item.text)
    }
    private var taskMode: TranslationMode {
        guard translate != nil else { return .none }
        if currentManualAttempt > 0 { return .manual }
        if autoTranslate { return .auto }
        return debounceTranslate ? .debounce : .none
    }
    private var taskRequest: Request? {
        taskMode == .none ? nil : Request(source: item.text, mode: taskMode, attempt: currentManualAttempt)
    }

    private func triggerManual() {
        let next = manualSource == item.text ? manualAttempt + 1 : 1
        manualSource = item.text
        manualAttempt = next
    }

    @ViewBuilder
    private var translationControl: some View {
        if translation != nil {
            Button {
                originalSource = showingOriginal ? "" : item.text
            } label: {
                Label(showingOriginal ? "查看中文" : "查看原文", systemImage: "globe")
            }
            .buttonStyle(.plain).font(.caption).foregroundStyle(Theme.nexAgentAccent)
        } else if currentStatus == .working {
            HStack(spacing: 4) {
                ProgressView().controlSize(.mini)
                Text("正在翻译…")
            }
            .font(.caption).foregroundStyle(Theme.nexAgentMuted)
        } else if currentStatus == .failed {
            Button {
                triggerManual()
            } label: {
                Label("重试翻译", systemImage: "globe")
            }
            .buttonStyle(.plain).font(.caption).foregroundStyle(Theme.nexAgentAccent)
        } else if currentStatus == .empty {
            Text("无需翻译")
                .font(.caption).foregroundStyle(Theme.nexAgentMuted)
        } else if translate != nil && resolvedOfferManual {
            Button {
                triggerManual()
            } label: {
                Label("翻译成中文", systemImage: "globe")
            }
            .buttonStyle(.plain).font(.caption).foregroundStyle(Theme.nexAgentAccent)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            AgentImageMessage(text: displayedText, markdown: true, load: load, loadOriginal: loadOriginal, loadVideo: loadVideo)
                .frame(maxWidth: .infinity, alignment: .leading)
            translationControl
            if let pages, !pages.isEmpty { AgentPageCards(paths: pages) }
            if actions {
                HStack(spacing: 14) {
                    Button {
                        #if os(macOS)
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(displayedText, forType: .string)
                        #else
                        UIPasteboard.general.string = displayedText
                        #endif
                        copied = true
                        Task {
                            try? await Task.sleep(for: .milliseconds(1500))
                            copied = false
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: copied ? "checkmark" : "doc.on.doc")
                                .font(.system(size: 11.5, weight: .medium))
                            Text(copied ? "已复制" : "复制")
                        }
                        .foregroundStyle(copied ? Theme.nexAgentAccent : Theme.nexAgentMuted.opacity(0.78))
                    }
                    .help(copied ? "已复制" : "复制")
                    .accessibilityLabel("复制")
                    if let branch {
                        Button { branch(item.id) } label: {
                            HStack(spacing: 4) {
                                if branching {
                                    ProgressView().controlSize(.mini)
                                } else {
                                    Image(systemName: "arrow.triangle.branch")
                                        .font(.system(size: 11.5, weight: .medium))
                                }
                                Text(branching ? "分支中…" : "分支")
                            }
                            .foregroundStyle(Theme.nexAgentMuted.opacity(0.78))
                        }
                        .disabled(branching)
                        .help("分支到新会话").accessibilityLabel("分支到新会话")
                    }
                    if let onNote {
                        Button { onNote(item) } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "note.text.badge.plus")
                                    .font(.system(size: 11.5, weight: .medium))
                                Text("笔记")
                            }
                            .foregroundStyle(Theme.nexAgentMuted.opacity(0.78))
                        }
                        .help("添加到会话笔记").accessibilityLabel("记笔记")
                    }
                }
                .buttonStyle(.borderless).font(.system(size: 12))
                .padding(.top, 5)
            }
        }
        .task(id: taskRequest) {
            guard let request = taskRequest, let translate else { return }
            let manual = request.mode == .manual
            let debounced = request.mode == .debounce
            if !manual && persistedVerdict?.verdict == "chinese" { return }
            if !manual && checkedSource == request.source { return }
            if translatedSource == request.source, translatedText != nil { return }
            if !manual && !CliTranscript.hasEnglishCandidate(request.source) { return }
            if manual && request.source.range(of: "[A-Za-z]{3,}", options: .regularExpression) == nil {
                statusSource = request.source
                status = .empty
                return
            }
            if debounced {
                do { try await Task.sleep(for: .milliseconds(1500)) } catch { return }
            }
            statusSource = request.source
            status = .working
            do {
                let trigger: AgentTranslateTrigger = manual ? .manual : debounced ? .settled : .auto
                let outcome = try await translate(item, trigger)
                guard !Task.isCancelled else { return }
                if let result = outcome.translation, !result.isEmpty, result != request.source {
                    translatedSource = request.source
                    translatedText = result
                    checkedSource = request.source
                    statusSource = request.source
                    status = .idle
                } else {
                    if outcome.verdict != nil {
                        checkedSource = request.source
                        verdictSource = request.source
                        serverOfferManual = outcome.offerManual == true
                    }
                    statusSource = request.source
                    status = manual ? .empty : .idle
                }
            } catch {
                guard !Task.isCancelled else { return }
                statusSource = request.source
                status = .failed
            }
        }
    }
}

private enum AgentToolKind {
    case shell, read, edit, search, mcp, message, think, other

    static func classify(_ name: String) -> Self {
        let lower = name.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if lower == "agentmessage" || lower == "agent_message" { return .message }
        if lower.hasPrefix("mcp__") || lower.hasPrefix("mcp.") || lower.contains("mcp_") { return .mcp }
        if lower.contains("bash") || lower.contains("shell") || lower.contains("exec") || lower.contains("terminal") || lower.contains("command") { return .shell }
        if lower.contains("edit") || lower.contains("write") || lower.contains("patch") || lower.contains("replace") || lower.contains("create") { return .edit }
        if lower.contains("read") || lower.contains("view") || lower.contains("cat") || lower == "ls" || lower.contains("list") { return .read }
        if lower.contains("grep") || lower.contains("glob") || lower.contains("search") || lower.contains("find") || lower.contains("web") || lower.contains("fetch") { return .search }
        return .other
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

    var pastLabel: String {
        switch self {
        case .shell: "运行了命令"
        case .read: "读取了文件"
        case .edit: "修改了文件"
        case .search: "搜索了内容"
        case .mcp: "调用了外部工具"
        case .message: "收到协作者消息"
        case .think: "思考了片刻"
        case .other: "执行了工具"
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

private struct AgentActivity: View {
    let items: [CliItem]
    @Binding var open: Bool

    private var summary: (symbol: String, text: String, failed: Int, running: Bool) {
        let tools = items.filter { $0.kind == .tool }
        let failed = tools.filter { $0.status == .error }.count
        let activeTool = tools.last { $0.status == .running }
        if let activeTool {
            let k = AgentToolKind.classify(activeTool.name)
            return (k.symbol, k.liveLabel, failed, true)
        }
        if tools.isEmpty { return (AgentToolKind.think.symbol, "思考了片刻", 0, false) }
        let kinds = tools.map { AgentToolKind.classify($0.name) }
        let unique = Set(kinds)
        if tools.count == 1, let only = kinds.first { return (only.symbol, only.pastLabel, failed, false) }
        if unique.count == 1, let only = unique.first { return (only.symbol, "\(only.pastLabel) · \(tools.count) 项", failed, false) }
        return (kinds.first?.symbol ?? "wrench", "执行了 \(tools.count) 项操作", failed, false)
    }

    var body: some View {
        let info = summary
        VStack(alignment: .leading, spacing: 4) {
            Button { withAnimation(.easeOut(duration: 0.16)) { open.toggle() } } label: {
                HStack(spacing: 6) {
                    if info.running {
                        ProgressView().controlSize(.mini)
                    } else {
                        Image(systemName: info.symbol).font(.system(size: 11.5)).foregroundStyle(Theme.nexAgentMuted)
                    }
                    Text(info.text).font(.system(size: 12.5)).foregroundStyle(info.running ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                    if info.failed > 0 {
                        Text("· \(info.failed) 项失败").font(.system(size: 11.5)).foregroundStyle(Theme.danger)
                    }
                    Image(systemName: "chevron.right").font(.system(size: 9, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted.opacity(0.7))
                        .rotationEffect(.degrees(open ? 90 : 0))
                }
                .padding(.vertical, 2)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if open {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(items) { item in
                        if item.kind == .tool {
                            AgentToolRow(item: item)
                        } else {
                            AgentThinkingRow(text: item.text)
                        }
                    }
                }
                .padding(.leading, 12)
                .overlay(alignment: .leading) {
                    Rectangle().fill(Theme.nexAgentBorder).frame(width: 1).padding(.vertical, 2)
                }
                .padding(.leading, 5)
                .frame(maxWidth: 660, alignment: .leading)
            }
        }
    }
}

private struct AgentThinkingRow: View {
    let text: String
    @State private var expanded = false
    var body: some View {
        let preview = text.split(whereSeparator: \.isNewline).first.map(String.init) ?? ""
        VStack(alignment: .leading, spacing: 4) {
            Button { withAnimation(.easeOut(duration: 0.15)) { expanded.toggle() } } label: {
                HStack(spacing: 6) {
                    Image(systemName: "brain").font(.system(size: 11)).foregroundStyle(Theme.nexAgentMuted)
                    Text(expanded ? "思考过程" : (preview.isEmpty ? "思考过程" : preview))
                        .font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                    Spacer(minLength: 4)
                    Image(systemName: "chevron.right").font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted.opacity(0.65))
                        .rotationEffect(.degrees(expanded ? 90 : 0))
                }
                .padding(.vertical, 2).contentShape(Rectangle())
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

private struct AgentToolRow: View {
    let item: CliItem
    @State private var open = false
    @Environment(\.agentOpenFile) private var openFile

    private var kind: AgentToolKind { AgentToolKind.classify(item.name) }

    private func toggle() { withAnimation(.easeOut(duration: 0.15)) { open.toggle() } }

    private var chevron: some View {
        Image(systemName: "chevron.right").font(.system(size: 9, weight: .semibold))
            .foregroundStyle(Theme.nexAgentMuted.opacity(0.65))
            .rotationEffect(.degrees(open ? 90 : 0))
    }

    var body: some View {
        let isMessage = kind == .message
        let sender = item.input.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "协作者" : item.input
        let backgroundTitle = isMessage ? nil : CliTranscript.backgroundTaskTitle(item)
        let lineText: String = {
            if isMessage {
                let preview = CliTranscript.toolSummary(item.output ?? "")
                return preview.isEmpty ? sender : "\(sender) · \(preview)"
            }
            if let backgroundTitle { return backgroundTitle }
            let s = CliTranscript.toolSummary(item.input)
            return s.isEmpty ? item.name : s
        }()
        // a read or edit names its file: the path opens the file viewer, the rest of the row toggles
        let lineFile = isMessage || backgroundTitle != nil || openFile == nil ? nil : AgentFileTools.file(tool: item.name, input: item.input)
        let inputFiles = isMessage || openFile == nil ? nil : AgentFileTools.files(tool: item.name, input: item.input)
        VStack(alignment: .leading, spacing: 4) {
            if let lineFile, let openFile {
                HStack(spacing: 6) {
                    Button { openFile.open(lineFile) } label: {
                        HStack(spacing: 6) {
                            Image(systemName: kind.symbol).font(.system(size: 11))
                                .foregroundStyle(item.status == .error ? Theme.danger : Theme.nexAgentMuted)
                            Text(lineText).font(.system(size: 12, design: .monospaced))
                                .foregroundStyle(Theme.nexAgentAccent)
                                .lineLimit(1)
                        }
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
                        HStack(spacing: 0) {
                            Spacer(minLength: 4)
                            chevron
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
                        Image(systemName: kind.symbol).font(.system(size: 11))
                            .foregroundStyle(item.status == .error ? Theme.danger : Theme.nexAgentMuted)
                        Text(lineText).font(isMessage ? .system(size: 12) : .system(size: 12, design: .monospaced))
                            .foregroundStyle(open ? Theme.nexAgentInk : Theme.nexAgentMuted)
                            .lineLimit(1)
                        Spacer(minLength: 4)
                        chevron
                    }
                    .padding(.vertical, 3)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }

            if open {
                VStack(alignment: .leading, spacing: 0) {
                    Text(isMessage ? "来自 \(sender)" : kind.cardHeader).font(.system(size: 11, weight: .medium)).foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                    Divider().overlay(Theme.nexAgentBorder)
                    if isMessage {
                        if let output = item.output, !output.isEmpty {
                            Text(output).font(.system(size: 12.5)).foregroundStyle(Theme.nexAgentInk)
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.horizontal, 10).padding(.vertical, 8)
                        }
                    } else {
                        VStack(alignment: .leading, spacing: 6) {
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
                                .padding(8)
                            } else if !item.input.isEmpty {
                                ToolCodeBlock(text: kind == .shell ? "$ " + item.input : item.input)
                                    .foregroundStyle(Theme.nexAgentInk)
                            }
                            if let output = item.output, !output.isEmpty {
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
                                .font(.system(size: 11))
                        }
                        .foregroundStyle(item.status == .error ? Theme.danger : item.status == .running ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                    }
                }
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
            }
        }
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
                    .font(.system(size: 12.5, weight: .medium))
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
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 10).padding(.vertical, 4)
                    .background(Theme.nexAgentSolid, in: Capsule())
            }
            .padding(.horizontal, 12).padding(.vertical, 9)
            .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.approval.opacity(0.45)))
            .shadow(color: Theme.shadowInk.opacity(0.06), radius: 8, y: 2)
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
    var onMinimize: (() -> Void)? = nil
    @State private var selection: CliRequestStore.Selection = [:]
    @State private var other: CliRequestStore.OtherAnswers = [:]
    @State private var step = 0
    @State private var busy: CliDecision?
    @State private var busyAlways = false
    @State private var error = ""
    @State private var detailItem: RequestDetailItem?

    private static let optionLetters = Array("ABCDEFGHIJKLMNOPQRSTUVWXYZ")
    private var request: CliRequest { record.view }

    var body: some View {
        let state = model.cardState(record)
        let open = state == .pending
        Group {
            if (request.kind == .secretFill || request.kind == .secretReveal), let card = request.secret {
                SecretCardPanel(card: card, client: model.currentClient, compact: true)
            } else if !open {
                resolvedPill(state)
            } else if request.kind == .question {
                questionIsland
            } else {
                permissionIsland
            }
        }
        .onChange(of: request.id) { _, _ in
            step = 0
            selection = [:]
            other = [:]
            error = ""
            detailItem = nil
        }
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
                    .font(.system(size: 14.5, weight: .semibold))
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
                            .font(.system(size: 14.5))
                            .foregroundStyle(Theme.nexAgentInk)
                            .textSelection(.enabled)
                        if let desc = item.description, !desc.isEmpty {
                            Text(desc)
                                .font(.system(size: 13))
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

    private func resolvedPill(_ state: CliCardState) -> some View {
        let dotColor: Color = switch state {
        case .denied: Theme.danger
        case .allowed, .always, .answered: Theme.nexAgentAccent
        default: Theme.nexAgentMuted
        }
        let label = request.kind == .question
            ? (request.questions?.map(\.question).joined(separator: " / ") ?? (request.summary.isEmpty ? "提问" : request.summary))
            : request.tool
        return HStack(spacing: 7) {
            Circle().fill(dotColor).frame(width: 7, height: 7)
            Text(label).font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
            Text("· \(state.text)").font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted)
        }
        .padding(.horizontal, 14).padding(.vertical, 6)
        .background(Theme.nexAgentSurface, in: Capsule())
        .overlay(Capsule().strokeBorder(Theme.nexAgentBorder))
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
        let showSummaryDetail = request.summary.count > 64
        let bodyContent = VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 4) {
                Text(request.tool).font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.nexAgentAccent)
                Text("· \(AgentToolKind.classify(request.tool).requestVerb)").font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted)
                if !isModal { queueBadge }
            }
            if !request.summary.isEmpty {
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
                        .font(.system(size: 12, weight: .medium))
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

        let actionBar = HStack(spacing: 3) {
            islandButton(busy == .deny ? "拒绝中…" : "拒绝", role: .deny) { submit(.deny) }
            if request.offersAlways {
                islandButton(busyAlways ? "处理中…" : "总是", role: .secondary) { submit(.allow, always: true) }
                    .help("本会话总是允许")
                    .accessibilityLabel("本会话总是允许")
            }
            islandButton(busy == .allow && !busyAlways ? "允许中…" : "允许", role: .primary) { submit(.allow) }
        }
        .padding(4)
        .background(Theme.nexAgentInset, in: Capsule())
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
                            Spacer(minLength: 8)
                            actionBar
                        }
                    }
                )
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    bodyContent
                    HStack { Spacer(); actionBar }
                }
                .padding(.horizontal, 14).padding(.vertical, 12)
                .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Theme.nexAgentBorderStrong))
                .shadow(color: Theme.shadowInk.opacity(0.05), radius: 8, y: 2)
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
        let shape = UnevenRoundedRectangle(topLeadingRadius: 22, bottomLeadingRadius: 0, bottomTrailingRadius: 0, topTrailingRadius: 22, style: .continuous)
        #else
        let shape = RoundedRectangle(cornerRadius: 20, style: .continuous)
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
                    .font(.system(size: 13.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                queueBadge
                Spacer(minLength: 4)
                if let onMinimize {
                    Button("收起", action: onMinimize)
                        .font(.system(size: 12, weight: .medium))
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
        .background(Theme.nexAgentSurface, in: shape)
        .overlay(shape.strokeBorder(Theme.nexAgentBorderStrong))
        .shadow(color: Theme.shadowInk.opacity(0.18), radius: 24, y: 6)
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
                    .padding(4)
                    .background(Theme.nexAgentInset, in: Capsule())
                    .disabled(busy != nil)
            }
            Spacer()
            HStack(spacing: 3) {
                islandButton(busy == .deny ? "拒绝中…" : "拒绝", role: .deny) { submit(.deny) }
                if multiQ && !isLast {
                    islandButton((entry?.optional == true && !currentAnswered) ? "跳过" : "下一题", role: .primary, disabled: !canAdvance) {
                        step = min(questions.count - 1, currentStep + 1)
                    }
                    .disabled(!canAdvance)
                } else {
                    islandButton(busy == .allow ? "提交中…" : "提交", role: .primary, disabled: !complete) { submit(.allow) }
                        .disabled(!complete)
                }
            }
            .padding(4)
            .background(Theme.nexAgentInset, in: Capsule())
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
                .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Theme.nexAgentBorderStrong))
                .shadow(color: Theme.shadowInk.opacity(0.05), radius: 8, y: 2)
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
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 8).padding(.vertical, 2)
                        .background(Theme.nexAgentSoft, in: Capsule())
                }
                Text(question.question)
                    .font(.system(size: AgentRequestType.question, weight: .semibold))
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
                    .font(.system(size: 13))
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
                                            .font(.system(size: AgentRequestType.option, weight: .medium))
                                            .foregroundStyle(Theme.nexAgentInk)
                                            .lineLimit(2)
                                        if let description = option.description, !description.isEmpty {
                                            Text(description)
                                                .font(.system(size: AgentRequestType.optionDetail))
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
                            .buttonStyle(.plain)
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
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .padding(.horizontal, 11).padding(.vertical, 10)
                                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                                .buttonStyle(.plain)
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
                                        .font(.system(size: 13, weight: .medium))
                                        .foregroundStyle(Theme.nexAgentInk)
                                    Spacer(minLength: 0)
                                }
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .disabled(busy != nil)

                            if otherOn {
                                TextField(question.multiSelect ? "输入补充内容…" : "输入自定义回复…", text: otherBinding(index))
                                    .textFieldStyle(.plain)
                                    .font(.system(size: 13))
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
                    Image(systemName: "checkmark").font(.system(size: 10, weight: .bold)).foregroundStyle(Color.white)
                }
            }
            .frame(width: 17, height: 17)
        } else {
            ZStack {
                Circle().fill(selected ? Theme.nexAgentSolid : Theme.nexAgentInset)
                Text(selected ? "✓" : marker)
                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
                    .foregroundStyle(selected ? Color.white : Theme.nexAgentMuted)
            }
            .frame(width: 24, height: 24)
        }
    }

    private enum IslandRole { case deny, secondary, primary }

    private func islandButton(_ title: String, role: IslandRole, disabled: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 12, weight: role == .primary ? .semibold : .medium))
                .foregroundStyle(role == .primary ? Color.white : role == .deny ? Theme.nexAgentMuted : Theme.nexAgentInk)
                .padding(.horizontal, role == .primary ? 15 : 11)
                .padding(.vertical, 6)
                .background(role == .primary ? Theme.nexAgentSolid : Color.clear, in: Capsule())
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .opacity(disabled ? 0.42 : 1)
    }

    private func submit(_ decision: CliDecision, always: Bool = false) {
        busy = decision; busyAlways = always; error = ""
        Task {
            do { try await model.answer(request, decision: decision, selection: selection, other: other, always: always) }
            catch { self.error = CliAgentsModel.answerErrorText(error) }
            busy = nil; busyAlways = false
        }
    }
}

// MARK: Composer (Direct stopped typing, Inset Queue + Withdraw, Goal Mode, Files, Notes, Edit-Resend, Slash Skills)

private struct AgentComposer: View {
    let client: CoreClient
    @StateObject private var dictation = DictationController()
    private var dictating: Bool { dictation.isActive }
    let model: CliAgentsModel
    let session: CliSession
    let telemetry: AgentComposerTelemetrySnapshot?
    let celebrateNonce: Int
    var autoFocus: Bool = false
    @Binding var pending: [AgentPendingSend]
    @Binding var guides: [AgentGuide]
    @Binding var notes: [CliNote]
    @Binding var revision: AgentRevision?
    @Binding var previewingPastedCard: PastedTextCard?
    @Binding var expandPastedCardRequest: PastedTextCard?
    let onPreviewPastedCard: (PastedTextCard) -> Void
    let onCancelRevision: () -> Void
    let onOpenNotes: () -> Void
    let onKeyChange: (CliSessionKey) -> Void

    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue
    @AppStorage(NexAgentComposerPrefs.companionsKey) private var companionsEnabled = true
    @State private var localCelebrate = 0
    @State private var editing: CliQueuedEntry?
    @State private var editedText = ""
    @State private var draft = ""
    @State private var textCards: [PastedTextCard] = []
    @State private var suppressPasteDetect = false
    @State private var pendingSendRetry: (key: CliSessionKey, payload: String, revisesMessageId: String?, clientMessageId: String, requestId: String)?
    @State private var sending = false
    @State private var takingOver = false
    @State private var error = ""
    @State private var images: [CliImageUpload] = []
    @State private var files: [CliFileUpload] = []
    @State private var restoredAttachments: [AgentRestoredAttachment] = []
    @State private var goal: String? = nil
    @State private var showingEffort = false
    @State private var effort: String?
    @State private var chosenModel = ""
    @State private var showingSkills = false
    @State private var skillQuery = ""
    @State private var showingModels = false
    @State private var showingNotesPopover = false
    @State private var editingNoteId: String?
    @State private var editingNoteBody = ""
    @State private var notesActionError = ""
    @State private var clearingNotes = false
    @State private var catalog = CliModelCatalog(models: [])
    @State private var permission: (mode: CliPermissionMode, pending: Bool)?
    @FocusState private var composerFocused: Bool

    private var features: [String] { model.device(session.deviceId)?.cliAgents?.features ?? [] }
    private var canSetOnResume: Bool { features.contains("launchOptions") }
    private var canListSkills: Bool { features.contains("skills") && (session.engine == .claude || session.engine == .codex || session.engine == .zcode) }
    private var claudeInbox: Bool { session.engine == .claude && session.sendVia == "inbox" && features.contains("inboxSteer") }
    private var managedProtocol: Bool { (session.engine == .agy && session.sendVia == "acp") || (session.engine == .zcode && session.sendVia == "host" && session.liveIn == .background) }
    private var canConfigureProtocol: Bool { managedProtocol && session.state == .idle && canSetOnResume }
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
        guard session.online else { return false }
        if steerQuestionId != nil || interruptWaiting { return true }
        guard session.state == .running else { return false }
        return (session.liveIn == .nexbot && session.terminal != nil) || managedProtocol || claudeInbox
    }
    private var steerLabel: String { steerQuestionId != nil ? "取消提问并引导" : interruptWaiting ? "中断并引导" : "引导" }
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
        if case .send(let running) = composerMode { return running }
        return false
    }
    private var canSetOnSend: Bool { session.engine == .claude && session.liveIn == .nexbot && session.terminal != nil }
    private var offered: [String] {
        let effectiveModel = chosenModel.isEmpty ? session.model ?? catalog.current ?? "" : chosenModel
        let explicit = catalog.models.first { $0.id == effectiveModel }?.efforts
        if let explicit, !explicit.isEmpty { return explicit }
        return CliLaunches.efforts[session.engine] ?? []
    }
    private var effortLevels: [String] { session.engine == .agy || session.engine == .zcode ? offered : CliLaunches.reasoningLevels }
    private var selectedEffort: String { CliLaunches.reasoningChoice(effort ?? catalog.currentEffort) }
    private var resolvedEffort: String? { CliLaunches.resolveEffort(engine: session.engine, offered: offered, preferred: selectedEffort) }

    private var effectivePermission: CliPermissionMode? {
        if permission?.pending == true { return permission?.mode }
        return session.permissions ?? permission?.mode
    }

    private var permissionChoice: AgentPermissionChoice? {
        let modes = CliPermissions.modes(engine: session.engine, features: features)
        guard !modes.isEmpty else { return nil }
        let takesNow = session.state == .stopped || managedProtocol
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

    private var composedText: String {
        let trimmedGoal = goal?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        var parts: [String] = []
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

    private var tooLong: Bool { composedText.utf8.count > CoreClient.cliMaxSendBytes }
    private var goalBlocked: Bool { goal != nil && (goal?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true) }
    private var hasPayload: Bool { !composedText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !images.isEmpty || !files.isEmpty || !restoredAttachments.isEmpty || !textCards.isEmpty }
    private var canSend: Bool { !dictating && hasPayload && !goalBlocked && !tooLong && !sending && !takingOver }

    private func setDraftProgrammatically(_ next: String) {
        if draft != next {
            suppressPasteDetect = true
            draft = next
        }
    }

    private func expandPastedCardToInput(_ card: PastedTextCard) {
        setDraftProgrammatically(PastedTextCard.appendToDraft(draft, cardText: card.text))
        textCards.removeAll { $0.id == card.id }
        if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
        composerFocused = true
    }

    private func removePastedCard(_ card: PastedTextCard) {
        textCards.removeAll { $0.id == card.id }
        if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
    }

    var body: some View {
        let _ = nexAgentSkinRaw
        VStack(alignment: .leading, spacing: 6) {
            composerCard(running: canStop, stopped: session.state == .stopped)
            if !error.isEmpty {
                HStack(spacing: 8) {
                    Text(error).font(.caption).foregroundStyle(Theme.danger)
                    if canSend {
                        Button("重试") { Task { await send() } }
                            .font(.caption.weight(.medium))
                            .buttonStyle(.plain)
                            .foregroundStyle(Theme.nexAgentAccent)
                    }
                }
                .padding(.horizontal, 4)
            }
        }
        #if os(macOS)
        .frame(maxWidth: 820)
        .frame(maxWidth: .infinity)
        .padding(.horizontal, 18).padding(.top, companionsEnabled ? 18 : 4).padding(.bottom, 14)
        #else
        .padding(.horizontal, 12).padding(.top, companionsEnabled ? 16 : 4).padding(.bottom, 10)
        #endif
        .onAppear {
            AgentDrafts.adopt(from: model.launchedFrom[session.key], to: session.key)
            setDraftProgrammatically(AgentDrafts.texts[session.key] ?? "")
            textCards = AgentDrafts.textCards[session.key] ?? []
            effort = AgentDrafts.efforts[session.key]
            chosenModel = AgentDrafts.models[session.key] ?? ""
            images = AgentDrafts.images[session.key] ?? []
            files = AgentDrafts.files[session.key] ?? []
            restoredAttachments = AgentDrafts.restored[session.key] ?? []
            goal = AgentDrafts.goals[session.key]
            permission = AgentDrafts.permissions[session.key]
            if autoFocus { composerFocused = true }
        }
        .onChange(of: session.key) { _, nextKey in
            AgentDrafts.adopt(from: model.launchedFrom[nextKey], to: nextKey)
            permission = AgentDrafts.permissions[nextKey]
            pendingSendRetry = nil
        }
        .onChange(of: expandPastedCardRequest) { _, requested in
            guard let requested else { return }
            expandPastedCardRequest = nil
            expandPastedCardToInput(requested)
        }
        .onChange(of: session.permissions) { _, active in
            if let active, permission?.pending == true, permission?.mode == active {
                tookPermission(session.key, active)
            }
        }
        .onChange(of: revision) { _, next in
            guard let next else { return }
            if let recalled = AgentDrafts.recallSent(key: session.key, text: next.text) {
                setDraftProgrammatically(recalled.body)
                images = recalled.images
                files = recalled.files
                restoredAttachments = recalled.restored
            } else {
                let extracted = extractAgentRestoredAttachments(from: next.text)
                setDraftProgrammatically(extracted.body)
                images = []
                files = []
                restoredAttachments = extracted.attachments
            }
            composerFocused = true
        }
        .onChange(of: draft) { oldText, text in
            if suppressPasteDetect {
                suppressPasteDetect = false
            } else if !dictating, let pasted = PastedTextCard.detectInsertedPaste(old: oldText, new: text) {
                suppressPasteDetect = true
                draft = oldText
                textCards.append(PastedTextCard(text: pasted))
                return
            }
            AgentDrafts.texts[session.key] = text
            if text.isEmpty && revision != nil && images.isEmpty && files.isEmpty && restoredAttachments.isEmpty && textCards.isEmpty {
                onCancelRevision()
            }
            // Inline "/" slash trigger for skills (aligned with Web Composer.tsx:379)
            if canListSkills && text.hasPrefix("/") && !text.contains(" ") && !text.contains("\n") && text.count <= 24 {
                skillQuery = String(text.dropFirst())
                if !showingSkills && text.count == 1 { showingSkills = true }
            }
        }
        .onChange(of: textCards) { _, value in AgentDrafts.textCards[session.key] = value.isEmpty ? nil : value }
        .onChange(of: images) { _, value in AgentDrafts.images[session.key] = value.isEmpty ? nil : value }
        .onChange(of: files) { _, value in AgentDrafts.files[session.key] = value.isEmpty ? nil : value }
        .onChange(of: restoredAttachments) { _, value in AgentDrafts.restored[session.key] = value.isEmpty ? nil : value }
        .onChange(of: goal) { _, value in AgentDrafts.goals[session.key] = value }
        .onChange(of: chosenModel) { _, name in AgentDrafts.models[session.key] = name }
        .onChange(of: notes.isEmpty) { _, empty in
            if empty {
                showingNotesPopover = false
                editingNoteId = nil
            }
        }
        .sheet(isPresented: $showingSkills) {
            ChatSkillPicker(
                load: { try await model.skills(deviceId: session.deviceId, engine: session.engine, cwd: session.cwd, key: session.key) },
                initialQuery: skillQuery
            ) { skill in
                let baseDraft = draft.hasPrefix("/") && !draft.contains(" ") ? "" : draft
                let next = session.engine == .claude && session.sendVia == "inbox"
                    ? "请调用 Skill 工具使用「\(skill.name)」技能。\n" + baseDraft
                    : skill.adding(to: baseDraft, engine: session.engine)
                setDraftProgrammatically(next)
                skillQuery = ""
                composerFocused = true
            }
        }
        .task(id: canSetOnResume || canSetOnSend) {
            guard canSetOnResume || canSetOnSend else { return }
            let options = await model.models(deviceId: session.deviceId, engine: session.engine)
            if !Task.isCancelled { catalog = options }
        }
        #if os(iOS)
        .sheet(isPresented: $showingModels) {
            AgentComposerModelOptions(catalog: catalog, model: $chosenModel, levels: effortLevels, selection: selectedEffort, chooseEffort: setEffort)
        }
        #endif
    }

    private func composerCard(running: Bool, stopped: Bool) -> some View {
        let queue = model.queues[session.key]
        return VStack(alignment: .leading, spacing: 6) {
            // 0. Fork takeover bar for externally opened sessions
            if let hint = blockedTakeoverHint {
                HStack(spacing: 8) {
                    Image(systemName: "arrow.triangle.branch")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentAccent)
                    Text(hint)
                        .font(.system(size: 12.5))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(1)
                        .truncationMode(.tail)
                    Spacer(minLength: 4)
                    Button { Task { await takeover() } } label: {
                        Text(takingOver ? "接管中…" : "分叉接管")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(Color.white)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 4)
                            .background(Theme.nexAgentAccent, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .disabled(sending || takingOver)
                }
                .padding(.horizontal, 10).padding(.vertical, 6)
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                .padding(.horizontal, 10).padding(.top, 8)
            }

            // 1. Inset queue cards (aligned with Web Composer.tsx)
            if showsQueue, let queue {
                insetQueueSection(queue)
            }

            // 2. Edit-and-resend banner
            if revision != nil {
                HStack(spacing: 6) {
                    Image(systemName: "pencil").font(.system(size: 11)).foregroundStyle(Theme.nexAgentAccent)
                    Text("正在编辑并重发消息").font(.caption.weight(.medium)).foregroundStyle(Theme.nexAgentAccent)
                    Spacer()
                    Button("取消") { setDraftProgrammatically(""); images = []; files = []; restoredAttachments = []; textCards = []; onCancelRevision() }
                        .buttonStyle(.plain).font(.caption).foregroundStyle(Theme.nexAgentMuted)
                }
                .padding(.horizontal, 12).padding(.top, 8)
            }

            // 3. Goal Mode inset bar
            if let currentGoal = goal {
                HStack(spacing: 8) {
                    Image(systemName: "target").font(.system(size: 13)).foregroundStyle(Theme.nexAgentAccent)
                    Text("目标").font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.nexAgentAccent)
                    TextField("想持续完成什么？", text: Binding(get: { currentGoal }, set: { goal = $0 }))
                        .textFieldStyle(.plain)
                        .font(.system(size: 12.5))
                    Button { goal = nil } label: {
                        Image(systemName: "xmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("退出目标模式")
                }
                .padding(.horizontal, 10).padding(.vertical, 6)
                .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .padding(.horizontal, 10).padding(.top, 8)
            }

            // 4. Draft images & files + restored attachments + pasted text cards + notes chip
            if !textCards.isEmpty || !images.isEmpty || !files.isEmpty || !restoredAttachments.isEmpty || !notes.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    PastedTextCardStrip(
                        cards: textCards,
                        surface: .nexAgent,
                        selectedID: previewingPastedCard?.id,
                        disabled: sending,
                        onPreview: onPreviewPastedCard,
                        onShowInInput: expandPastedCardToInput,
                        onRemove: removePastedCard
                    )
                    AgentImageDrafts(images: $images)
                    if !files.isEmpty || !restoredAttachments.isEmpty || !notes.isEmpty {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 6) {
                                ForEach(restoredAttachments) { att in
                                    HStack(spacing: 5) {
                                        Image(systemName: att.isVideo ? "film" : (att.imagePath != nil ? "photo" : "paperclip"))
                                            .font(.system(size: 11)).foregroundStyle(Theme.nexAgentMuted)
                                        Text(att.name).font(.system(size: 11.5)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                                        Button {
                                            restoredAttachments.removeAll { $0.id == att.id }
                                            if draft.isEmpty && revision != nil && images.isEmpty && files.isEmpty && restoredAttachments.isEmpty {
                                                onCancelRevision()
                                            }
                                        } label: {
                                            Image(systemName: "xmark").font(.system(size: 9.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                                        }
                                        .buttonStyle(.plain)
                                    }
                                    .padding(.horizontal, 8).padding(.vertical, 4)
                                    .background(Theme.nexAgentInset, in: Capsule())
                                    .overlay(Capsule().strokeBorder(Theme.nexAgentBorder))
                                }
                                ForEach(files) { file in
                                    HStack(spacing: 5) {
                                        Image(systemName: "paperclip").font(.system(size: 11)).foregroundStyle(Theme.nexAgentMuted)
                                        Text(file.name).font(.system(size: 11.5)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                                        Button { files.removeAll { $0.id == file.id } } label: {
                                            Image(systemName: "xmark").font(.system(size: 9.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                                        }
                                        .buttonStyle(.plain)
                                    }
                                    .padding(.horizontal, 8).padding(.vertical, 4)
                                    .background(Theme.nexAgentInset, in: Capsule())
                                    .overlay(Capsule().strokeBorder(Theme.nexAgentBorder))
                                }
                                if !notes.isEmpty {
                                    HStack(spacing: 3) {
                                        Button {
                                            editingNoteId = nil
                                            notesActionError = ""
                                            showingNotesPopover.toggle()
                                        } label: {
                                            Label("\(notes.count) 条注释", systemImage: "text.bubble")
                                                .font(.system(size: 12.5, weight: .medium))
                                        }
                                        .popover(isPresented: $showingNotesPopover, arrowEdge: .bottom) { composerNotesPopover }
                                        Button {
                                            Task { await clearComposerNotes() }
                                        } label: {
                                            Image(systemName: "xmark.circle.fill").frame(width: 26, height: 26)
                                        }
                                        .accessibilityLabel("清除待发送注释")
                                        .help("清除待发送注释")
                                    }
                                    .buttonStyle(.plain)
                                    .disabled(clearingNotes)
                                    .padding(.leading, 10).padding(.trailing, 2)
                                    .background(Theme.nexAgentSurface, in: Capsule())
                                    .overlay(Capsule().strokeBorder(Theme.nexAgentBorderStrong).allowsHitTesting(false))
                                }
                            }
                        }
                    }
                }
                .padding(.horizontal, 12).padding(.top, 8)
            }

            // 5. Text input + 6. Action bar (morphs inline during voice dictation)
            DictationComposerMorph(controller: dictation, accent: Theme.nexAgentAccent, canSend: !sending && !clearingNotes && !tooLong) {
                VStack(spacing: 0) {
                    TextField(stopped ? "输入消息以继续会话…" : "发消息，或输入 / 使用技能", text: $draft, axis: .vertical)
                        .lineLimit(2...6)
                        .textFieldStyle(.plain)
                        .font(.system(size: 14))
                        .focused($composerFocused)
                        .frame(minHeight: 34, alignment: .topLeading)
                        .padding(.horizontal, 14).padding(.top, 10).padding(.bottom, 2)
                        .onSubmit { if canSend { Task { await send() } } }
                        .dictationHoldField(
                            controller: dictation,
                            client: client,
                            draft: $draft,
                            focused: composerFocused,
                            disabled: sending,
                            onTapToType: { composerFocused = true },
                            onSend: { Task { await send() } },
                            onError: { error = $0 }
                        )
                        #if os(macOS)
                        .agentImagePaste(active: composerFocused, images: $images, error: $error) { longText in
                            textCards.append(PastedTextCard(text: longText))
                        }
                        #endif

                    HStack(spacing: 8) {
                        AgentComposerAdd(
                            images: $images,
                            files: $files,
                            error: $error,
                            openSkills: canListSkills ? { skillQuery = ""; showingSkills = true } : nil,
                            goalActive: goal != nil,
                            onToggleGoal: { goal = (goal == nil ? "" : nil) },
                            permissions: permissionChoice
                        )
                        if tooLong { Text("内容太长").font(.caption).foregroundStyle(Theme.danger) }
                        Spacer(minLength: 8)
                        modelChip
                        #if os(macOS)
                        if (canSetOnSend || canConfigureProtocol || (stopped && canSetOnResume)) && !effortLevels.isEmpty && catalog.models.count <= 8 {
                            effortButton
                        }
                        #endif
                        AgentTelemetryControl(
                            usage: session.context,
                            modelName: chosenModel.isEmpty ? session.model : chosenModel,
                            telemetry: telemetry,
                            onPulse: { localCelebrate += 1 }
                        )
                        DictationButton(controller: dictation, client: client, draft: $draft, disabled: sending,
                                        onSend: { Task { await send() } }) { error = $0 }
                            .id([session.key, revision?.messageId ?? ""])
                        if running && !sending && !hasPayload {
                            Button { Task { await interrupt() } } label: {
                                Image(systemName: "stop.circle.fill").font(.system(size: 26))
                            }
                            .buttonStyle(.plain).foregroundStyle(Theme.nexAgentInk).accessibilityLabel("停止")
                        } else {
                            Button { Task { await send() } } label: {
                                Image(systemName: "arrow.up.circle.fill").font(.system(size: 26))
                            }
                            .buttonStyle(.plain).foregroundStyle(canSend ? Theme.nexAgentSolid : Theme.offline)
                            .disabled(!canSend || clearingNotes).accessibilityLabel("发送")
                        }
                    }
                    .padding(.horizontal, 10).padding(.bottom, 8)
                }
            }
            .padding(.horizontal, dictating ? 10 : 0)
            .padding(.vertical, dictating ? 8 : 0)
        }
        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 18, style: .continuous)
                .strokeBorder(composerFocused && !dictating ? Theme.nexAgentAccent.opacity(0.65) : Theme.nexAgentBorderStrong, lineWidth: 1)
        )
        .dictationComposerChrome(controller: dictation, accent: Theme.nexAgentAccent, cornerRadius: 18)
        .onChange(of: [session.key, revision?.messageId ?? ""]) { dictation.cancel() }
        .overlay(alignment: .topTrailing) {
            if companionsEnabled {
                AgentPixelCompanions(running: running, celebrateNonce: celebrateNonce + localCelebrate)
                    .offset(x: -16, y: -22)
            }
        }
        .shadow(color: Theme.shadowInk.opacity(composerFocused && !dictating ? 0.06 : 0.035), radius: composerFocused && !dictating ? 8 : 5, y: 2)
    }

    private var composerNotesPopover: some View {
        let rows = VStack(alignment: .leading, spacing: 0) {
            Button("清除待发送注释") { Task { await clearComposerNotes() } }
                .disabled(clearingNotes).padding(.horizontal, 16).padding(.top, 10)
            if !notesActionError.isEmpty {
                Text(notesActionError)
                    .font(.caption)
                    .foregroundStyle(Theme.danger)
                    .padding(.horizontal, 16)
                    .padding(.top, 10)
            }
            ForEach(Array(notes.enumerated()), id: \.element.id) { index, note in
                if index > 0 {
                    Divider().overlay(Theme.nexAgentBorder)
                }
                HStack(alignment: .top, spacing: 10) {
                    Text("\(index + 1).")
                        .font(.system(size: 13, weight: .medium).monospacedDigit())
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(minWidth: 18, alignment: .leading)
                    VStack(alignment: .leading, spacing: 2) {
                        Text("所选文本:")
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.nexAgentMuted)
                        Text(note.quote)
                            .font(.system(size: 13.5))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(4)
                        Text("用户评论:")
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .padding(.top, 8)
                        if editingNoteId == note.id {
                            HStack(spacing: 6) {
                                TextField("编辑注释", text: $editingNoteBody)
                                    .textFieldStyle(.plain)
                                    .font(.system(size: 13))
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 5)
                                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.nexAgentBorderStrong))
                                    .onSubmit { Task { await saveEditedNote(note) } }
                                Button {
                                    Task { await saveEditedNote(note) }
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
                                .font(.system(size: 13.5))
                                .foregroundStyle(Theme.nexAgentInk)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    HStack(spacing: 4) {
                        Button {
                            if editingNoteId == note.id {
                                editingNoteId = nil
                            } else {
                                notesActionError = ""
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
                            Task { await deletePopoverNote(note) }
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

    private func saveEditedNote(_ note: CliNote) async {
        let trimmed = editingNoteBody.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        notesActionError = ""
        do {
            let updated = try await model.updateNote(id: note.id, expectedVersion: note.version, body: trimmed)
            if let idx = notes.firstIndex(where: { $0.id == note.id }) { notes[idx] = updated }
            editingNoteId = nil
        } catch {
            let wrapped = CoreError.wrap(error)
            if wrapped.status == 409 || wrapped.code == "conflict",
               let latest = try? await model.notes(for: session.key) {
                notes = latest
                notesActionError = "注释已在其他端更新，请重新编辑"
            } else {
                notesActionError = CliErrorText.text(for: error, fallback: "注释更新失败")
            }
        }
    }

    private func clearComposerNotes() async {
        guard !clearingNotes else { return }
        clearingNotes = true
        defer { clearingNotes = false }
        for note in notes {
            await deletePopoverNote(note)
            if !notesActionError.isEmpty { showingNotesPopover = true; return }
        }
        showingNotesPopover = false
        editingNoteId = nil
    }

    private func deletePopoverNote(_ note: CliNote) async {
        notesActionError = ""
        do {
            try await model.deleteNote(id: note.id, expectedVersion: note.version)
            notes.removeAll { $0.id == note.id }
            if editingNoteId == note.id { editingNoteId = nil }
            if notes.isEmpty { showingNotesPopover = false }
        } catch {
            let wrapped = CoreError.wrap(error)
            if wrapped.status == 409 || wrapped.code == "conflict",
               let latest = try? await model.notes(for: session.key) {
                notes = latest
                notesActionError = "注释已在其他端更新，已刷新列表"
            } else {
                notesActionError = CliErrorText.text(for: error, fallback: "注释删除失败")
            }
        }
    }

    @ViewBuilder
    private func insetQueueSection(_ queue: CliSessionQueue) -> some View {
        let hidden = Set(guides.filter { $0.key == session.key }.map(\.id))
        let visible = queue.entries.filter { !hidden.contains($0.id) && ["pending", "claimed", "uncertain", "failed"].contains($0.status) }
        if !visible.isEmpty {
            VStack(alignment: .leading, spacing: 6) {
                if queue.paused && visible.contains(where: { $0.status == "pending" }) {
                    let reason: String = switch queue.pauseReason {
                    case "stopped": "（已停止）"
                    case "uncertain": "（结果待确认）"
                    case "failed": "（有失败条目）"
                    case "device_offline": "（电脑离线）"
                    default: ""
                    }
                    HStack(spacing: 8) {
                        Text("队列已暂停\(reason)").font(.caption.weight(.medium)).foregroundStyle(Theme.approval)
                        Spacer()
                        Button("继续队列") { queueAction { try await model.resumeQueue(session.key) } }
                            .font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentAccent).buttonStyle(.plain)
                    }
                    .padding(.horizontal, 10).padding(.vertical, 6)
                    .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                }

                ForEach(Array(visible.enumerated()), id: \.element.id) { index, entry in
                    VStack(alignment: .leading, spacing: 6) {
                        if let original = editing, original.id == entry.id, (entry.status == "pending" || entry.status == "failed") {
                            HStack(spacing: 6) {
                                Text("排队 \(index + 1)").font(.caption2.weight(.semibold)).foregroundStyle(Theme.nexAgentAccent)
                                TextField("编辑排队消息", text: $editedText)
                                    .textFieldStyle(.plain)
                                    .font(.caption)
                                    .padding(.horizontal, 7).padding(.vertical, 4)
                                    .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 6))
                                Button("取消") { editing = nil }.buttonStyle(.plain).font(.caption).foregroundStyle(Theme.nexAgentMuted)
                                Button("保存") {
                                    queueAction { try await model.editQueued(original, text: editedText); editing = nil }
                                }
                                .buttonStyle(.plain).font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentAccent)
                                .disabled(editedText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                            }
                        } else {
                            HStack(spacing: 8) {
                                Label("排队 \(index + 1)", systemImage: "list.number")
                                    .font(.system(size: 11, weight: .semibold))
                                    .foregroundStyle(Theme.nexAgentAccent)
                                    .fixedSize()
                                Text(entry.text).font(.caption).foregroundStyle(Theme.nexAgentInk).lineLimit(2)
                                Spacer(minLength: 4)
                                if entry.status == "uncertain" {
                                    Text("待确认").font(.caption2).foregroundStyle(Theme.approval)
                                } else if entry.status == "claimed" {
                                    Text("投递中").font(.caption2).foregroundStyle(Theme.nexAgentMuted)
                                } else if entry.status == "failed" {
                                    Text(session.engine == .codex && entry.errorCode == "read_only" ? "请检查 Codex 终端" : "发送失败")
                                        .font(.caption2).foregroundStyle(Theme.danger)
                                }
                                if entry.status == "pending" || entry.status == "failed" {
                                    HStack(spacing: 8) {
                                        if entry.status == "pending" && canSteer && queue.pauseReason != "stopped" {
                                            Button(steerLabel) { steerQueuedEntry(entry) }
                                                .buttonStyle(.plain).font(.caption.weight(.medium)).foregroundStyle(Theme.nexAgentAccent)
                                        }
                                        Button {
                                            editing = entry; editedText = entry.text
                                        } label: { Image(systemName: "pencil").font(.system(size: 11.5)).foregroundStyle(Theme.nexAgentMuted) }
                                        .buttonStyle(.plain).help("编辑")
                                        Button {
                                            queueAction { try await model.withdrawQueued(entry) }
                                        } label: { Image(systemName: "arrow.uturn.backward").font(.system(size: 11.5)).foregroundStyle(Theme.nexAgentMuted) }
                                        .buttonStyle(.plain).help("撤销")
                                    }
                                }
                            }
                        }
                    }
                    .padding(.horizontal, 10).padding(.vertical, 7)
                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                }
            }
            .padding(.horizontal, 10).padding(.top, 10)
            .disabled(sending)
        }
    }

    private func steerQueuedEntry(_ entry: CliQueuedEntry) {
        let items = model.transcript(session.key).items
        let guide = AgentGuide(key: session.key, id: entry.id, text: entry.text,
                               at: Int(Date().timeIntervalSince1970 * 1000), known: Set(items.map(\.id)),
                               after: items.last?.id, tail: items.last { $0.kind == .assistant })
        guides.append(guide)
        queueAction {
            do {
                let sent = try await model.steerQueued(entry, questionId: steerQuestionId, interruptWaiting: interruptWaiting)
                if sent.status == "pending", steerQuestionId != nil || interruptWaiting { guides.removeAll { $0.id == entry.id } }
                if sent.status == "uncertain", let at = guides.firstIndex(where: { $0.id == entry.id }) { guides[at].uncertain = true }
            } catch {
                let failure = CoreError.wrap(error)
                if failure.kind == .network || failure.code == "unknown" || (failure.status ?? 0) >= 500 {
                    if let at = guides.firstIndex(where: { $0.id == entry.id }) { guides[at].uncertain = true }
                } else { guides.removeAll { $0.id == entry.id } }
                throw error
            }
        }
    }

    private func queueAction(_ action: @escaping @MainActor () async throws -> Void) {
        sending = true
        Task {
            defer { sending = false }
            do { try await action() } catch { self.error = CliErrorText.text(for: error, fallback: "操作失败") }
        }
    }

    private var modelTitle: String {
        let id = chosenModel.isEmpty ? (session.model ?? catalog.current ?? "") : chosenModel
        guard !id.isEmpty else { return "默认模型" }
        return CliLaunches.modelDisplayLabel(catalog.models, id: id)
    }

    @ViewBuilder private var modelChip: some View {
        if (session.engine == .agy || session.engine == .zcode) && session.state != .stopped && !canConfigureProtocol {
            modelChipLabel
        } else if canSetOnResume || canSetOnSend {
            #if os(iOS)
            Button { showingModels = true } label: { modelChipLabel }
                .buttonStyle(.plain)
                .accessibilityLabel("模型设置").accessibilityValue(modelTitle)
            #else
            if catalog.models.count > 8 {
                Button { showingModels.toggle() } label: { modelChipLabel }
                    .buttonStyle(.plain)
                    .popover(isPresented: $showingModels, arrowEdge: .top) {
                        AgentMacModelPopover(
                            catalog: catalog,
                            selection: $chosenModel,
                            fallback: session.model ?? catalog.current ?? "",
                            levels: (canSetOnSend || canConfigureProtocol || (session.state == .stopped && canSetOnResume)) ? effortLevels : [],
                            selectedEffort: selectedEffort,
                            chooseEffort: setEffort,
                            onDismiss: { showingModels = false }
                        )
                    }
                    .frame(maxWidth: 190)
                    .accessibilityLabel("模型设置").accessibilityValue(modelTitle)
            } else {
                Menu {
                    AgentMacModelMenuContent(catalog: catalog, selection: $chosenModel, fallback: session.model ?? catalog.current ?? "")
                } label: { modelChipLabel }
                    .menuStyle(.borderlessButton).menuIndicator(.hidden)
                    .frame(maxWidth: 180)
                    .accessibilityLabel("模型设置").accessibilityValue(modelTitle)
            }
            #endif
        }
    }

    private var modelChipLabel: some View {
        HStack(spacing: 3) {
            Text(modelTitle).font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted)
                .lineLimit(1).truncationMode(.tail)
            #if os(macOS)
            if canSetOnResume || canSetOnSend {
                Image(systemName: "chevron.down").font(.system(size: 8.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted.opacity(0.8))
            }
            #endif
        }
        #if os(iOS)
        .frame(maxWidth: 110, alignment: .trailing)
        .frame(height: 34)
        #else
        .padding(.horizontal, 6).frame(height: 28)
        #endif
        .contentShape(Rectangle())
    }

    private func setEffort(_ level: String) {
        effort = level
        AgentDrafts.efforts[session.key] = level
    }

    #if os(macOS)
    private var effortButton: some View {
        Button { showingEffort.toggle() } label: {
            HStack(spacing: 3) {
                Text(CliLaunches.effortLabel(selectedEffort))
                Image(systemName: "chevron.down").font(.system(size: 8.5, weight: .semibold))
            }
            .font(.system(size: 12))
            .foregroundStyle(Theme.nexAgentMuted)
            .padding(.horizontal, 7).frame(height: 28)
            .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 7))
        }
        .buttonStyle(.plain)
        .accessibilityLabel("思考强度")
        .accessibilityValue(CliLaunches.effortLabel(selectedEffort))
        .popover(isPresented: $showingEffort, arrowEdge: .bottom) {
            ChatEffortChoices(levels: effortLevels, selection: selectedEffort, label: CliLaunches.effortLabel, tint: Theme.nexAgentAccent, choose: setEffort)
                .padding(12).frame(width: 305)
        }
    }
    #endif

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

    private func takeover() async {
        guard !sending, !takingOver else { return }
        if hasPayload {
            if tooLong { error = "内容和附件内容超过可发送长度"; return }
            if goalBlocked { error = "请填写会话目标"; return }
        }
        let rawDraft = draft
        let submittedBody = composedText
        let submittedImages = images
        let submittedFiles = files
        let submittedRestored = restoredAttachments
        let submittedTextCards = textCards
        let submittedNotes = notes
        let hasDraftPayload = hasPayload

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
                let message = ([withImages] + submittedRestored.map(\.reference) + fileRefs).filter { !$0.isEmpty }.joined(separator: "\n\n")
                guard message.utf8.count <= CoreClient.cliMaxSendBytes else {
                    throw CoreError(kind: .http, message: "消息和附件内容超过可发送长度", status: 400, code: "too_large")
                }
                AgentDrafts.rememberSent(key: targetKey, body: submittedBody, images: submittedImages, files: submittedFiles, restored: submittedRestored)
                _ = try await model.send(targetKey, text: message, preserveWhitespace: preserveWS)
                if draft == rawDraft { setDraftProgrammatically("") }
                images = []; files = []; restoredAttachments = []; textCards = []; notes = []
                previewingPastedCard = nil
                AgentDrafts.texts[session.key] = nil
                AgentDrafts.images[session.key] = nil
                AgentDrafts.files[session.key] = nil
                AgentDrafts.restored[session.key] = nil
                AgentDrafts.textCards[session.key] = nil
                for note in submittedNotes {
                    try? await model.deleteNote(id: note.id, expectedVersion: note.version)
                }
            }
            onKeyChange(targetKey)
        } catch {
            if let forkedKey {
                if hasDraftPayload {
                    AgentDrafts.texts[forkedKey] = rawDraft
                    AgentDrafts.images[forkedKey] = submittedImages.isEmpty ? nil : submittedImages
                    AgentDrafts.files[forkedKey] = submittedFiles.isEmpty ? nil : submittedFiles
                    AgentDrafts.restored[forkedKey] = submittedRestored.isEmpty ? nil : submittedRestored
                    AgentDrafts.textCards[forkedKey] = submittedTextCards.isEmpty ? nil : submittedTextCards
                    setDraftProgrammatically(""); images = []; files = []; restoredAttachments = []; textCards = []
                    AgentDrafts.texts[session.key] = nil
                    AgentDrafts.textCards[session.key] = nil
                }
                onKeyChange(forkedKey)
            } else {
                self.error = CliErrorText.text(for: error, fallback: "没能接管会话")
            }
        }
    }

    private func send() async {
        guard canSend else { return }
        let keepKeyboard = composerFocused
        let rawDraft = draft
        let submittedBody = composedText
        let submittedImages = images
        let submittedFiles = files
        let submittedRestored = restoredAttachments
        let submittedTextCards = textCards
        let submittedNotes = notes
        let preserveWS = !submittedTextCards.isEmpty
        let currentRevision = revision
        let wasStopped = session.state == .stopped
        let canDispatchQueued = showsQueue

        let preview = ([CliLaunches.messagePreview(submittedBody, images: submittedImages)]
            + submittedRestored.map(\.reference)
            + submittedFiles.map { "附件：" + $0.name })
            .filter { !$0.isEmpty }.joined(separator: "\n")
        let entry = AgentPendingSend(
            text: preview,
            localImages: submittedImages.filter { !$0.isVideo },
            uploading: !submittedImages.isEmpty || !submittedFiles.isEmpty,
            known: Set(model.transcript(session.key).items.map(\.id))
        )
        pending.append(entry)
        if keepKeyboard { composerFocused = true }
        sending = true; error = ""
        defer { sending = false }

        var targetKey = session.key
        do {
            // Auto-continue stopped session on send!
            if wasStopped {
                let level = canSetOnResume ? resolvedEffort : nil
                let requestedModel = canSetOnResume && !chosenModel.isEmpty ? chosenModel : nil
                let mode = pendingPermission
                targetKey = try await model.continueSession(session.key, effort: level, model: requestedModel, permissions: mode)
                if let mode { tookPermission(targetKey, mode) }
                AgentDrafts.efforts[targetKey] = effort
                AgentDrafts.appliedEfforts[targetKey] = level
                AgentDrafts.models[targetKey] = requestedModel
                AgentDrafts.appliedModels[targetKey] = requestedModel
                if let g = goal { AgentDrafts.goals[targetKey] = g }
            }

            let withImages = try await model.imageMessage(targetKey, text: submittedBody, images: submittedImages, preserveWhitespace: preserveWS)
            let fileRefs = try await uploadFiles(submittedFiles, to: targetKey)
            let message = ([withImages] + submittedRestored.map(\.reference) + fileRefs).filter { !$0.isEmpty }.joined(separator: "\n\n")
            guard message.utf8.count <= CoreClient.cliMaxSendBytes else {
                throw CoreError(kind: .http, message: "消息和附件内容超过可发送长度", status: 400, code: "too_large")
            }
            AgentDrafts.rememberSent(key: targetKey, body: submittedBody, images: submittedImages, files: submittedFiles, restored: submittedRestored)

            if canDispatchQueued && !wasStopped && canConfigureProtocol {
                let previousModel = AgentDrafts.appliedModels[targetKey]
                let requestedModel = chosenModel.isEmpty ? (previousModel == nil ? nil : catalog.current) : chosenModel
                let level = effort == nil ? nil : resolvedEffort
                let mode = pendingPermission
                if (requestedModel != nil && requestedModel != previousModel) || (level != nil && level != AgentDrafts.appliedEfforts[targetKey]) || mode != nil {
                    _ = try await model.continueSession(targetKey, effort: level, model: requestedModel, permissions: mode)
                    AgentDrafts.appliedModels[targetKey] = requestedModel
                    AgentDrafts.appliedEfforts[targetKey] = level
                    if let mode { tookPermission(targetKey, mode) }
                }
            }
            if canDispatchQueued && !wasStopped && canSetOnSend {
                let applied = AgentDrafts.appliedModels[targetKey]
                let wanted = chosenModel.isEmpty ? (applied == nil ? nil : catalog.current) : chosenModel
                if let wanted, wanted != applied {
                    try await model.send(targetKey, text: "/model " + wanted)
                    AgentDrafts.appliedModels[targetKey] = wanted
                    AgentDrafts.appliedEfforts[targetKey] = nil
                }
                if effort != nil, let level = resolvedEffort, AgentDrafts.appliedEfforts[targetKey] != level {
                    try await model.send(targetKey, text: "/effort " + level)
                    AgentDrafts.appliedEfforts[targetKey] = level
                }
            }
            if let index = pending.firstIndex(where: { $0.id == entry.id }) {
                pending[index].text = message
                pending[index].localImages = []
                pending[index].uploading = false
            }

            // Edit-and-resend interrupts a running turn without pausing the existing queue (requestId: nil).
            if canDispatchQueued && currentRevision != nil && session.state == .running {
                try? await model.interrupt(targetKey, requestId: nil)
            }
            let queued = canDispatchQueued && currentRevision == nil && !wasStopped
                && (session.state == .running || session.state == .waiting)
                && ((session.liveIn == .nexbot && session.terminal != nil) || (session.engine == .claude && session.sendVia == "inbox") || managedProtocol)

            let revisesId = canDispatchQueued || wasStopped ? currentRevision?.messageId : nil
            let sendIds: (clientMessageId: String, requestId: String)
            if let existing = pendingSendRetry,
               existing.key == targetKey,
               existing.payload == message,
               existing.revisesMessageId == revisesId {
                sendIds = (existing.clientMessageId, existing.requestId)
            } else {
                let fresh = (UUID().uuidString, UUID().uuidString)
                pendingSendRetry = (targetKey, message, revisesId, fresh.0, fresh.1)
                sendIds = fresh
            }

            if queued {
                try await model.enqueue(targetKey, text: message, clientMessageId: sendIds.clientMessageId, requestId: sendIds.requestId)
                pending.removeAll { $0.id == entry.id }
            } else {
                let sent = try await model.send(
                    targetKey,
                    text: message,
                    revisesMessageId: revisesId,
                    clientMessageId: sendIds.clientMessageId,
                    requestId: sendIds.requestId,
                    preserveWhitespace: preserveWS
                )
                if session.engine == .codex && sent?.dispatched == false {
                    pending.removeAll { $0.id == entry.id }
                }
                if sent?.held == true { self.error = CliSendResult.heldNote }
            }
            pendingSendRetry = nil
            // Clear only the accepted draft/attachments/cards so any new typing while sending stays intact.
            if draft == rawDraft { setDraftProgrammatically("") }
            let sentImageIds = Set(submittedImages.map(\.id))
            images.removeAll { sentImageIds.contains($0.id) }
            let sentFileIds = Set(submittedFiles.map(\.id))
            files.removeAll { sentFileIds.contains($0.id) }
            let sentRestoredIds = Set(submittedRestored.map(\.id))
            restoredAttachments.removeAll { sentRestoredIds.contains($0.id) }
            let sentCardIds = Set(submittedTextCards.map(\.id))
            textCards.removeAll { sentCardIds.contains($0.id) }
            if let previewId = previewingPastedCard?.id, sentCardIds.contains(previewId) {
                previewingPastedCard = nil
            }
            let sentNoteIds = Set(submittedNotes.map(\.id))
            notes.removeAll { sentNoteIds.contains($0.id) }
            if currentRevision != nil { revision = nil }
            if targetKey != session.key {
                AgentDrafts.texts[session.key] = nil
                AgentDrafts.images[session.key] = nil
                AgentDrafts.files[session.key] = nil
                AgentDrafts.restored[session.key] = nil
                AgentDrafts.textCards[session.key] = nil
            }
            // Delete notes that were consumed in this send (best-effort)
            for note in submittedNotes {
                try? await model.deleteNote(id: note.id, expectedVersion: note.version)
            }
            if targetKey != session.key { onKeyChange(targetKey) }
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
                AgentDrafts.restored[targetKey] = restoredAttachments.isEmpty ? nil : restoredAttachments
                AgentDrafts.textCards[targetKey] = textCards.isEmpty ? nil : textCards
            }
            self.error = CliErrorText.text(for: error, fallback: "没能发送")
        }
    }

    private func interrupt() async {
        error = ""
        do { try await model.interrupt(session.key) } catch { self.error = CliErrorText.text(for: error) }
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
                    Circle().trim(from: 0, to: max(0.04, share)).stroke(color, style: StrokeStyle(lineWidth: 2.2, lineCap: .round)).rotationEffect(.degrees(-90))
                } else {
                    Circle().stroke(Theme.nexAgentMuted, style: StrokeStyle(lineWidth: 1.4, dash: [2, 2]))
                }
            }
            .frame(width: 16, height: 16).padding(5).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(CliContext.summary(usage))
        .accessibilityLabel(CliContext.summary(usage))
        .popover(isPresented: $open, arrowEdge: .top) {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("上下文").font(.system(size: 13, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                    Spacer()
                    if let share = CliContext.share(usage) { Text("\(Int((share * 100).rounded()))%").font(.system(size: 15, weight: .semibold)).monospacedDigit() }
                }
                if let share = CliContext.share(usage) {
                    GeometryReader { geo in
                        ZStack(alignment: .leading) {
                            Capsule().fill(Theme.nexAgentInset)
                            Capsule().fill(color).frame(width: max(4, geo.size.width * share))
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
