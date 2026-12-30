#if os(macOS)
import AppKit
#endif
import SwiftUI
import NexClientKit

/// Right-hand inspector modes of the NexAgent workbench on iPad/Mac: side chats and execution details.
/// Workspace info (`Git 工作区`) uses `AgentSessionInfoCard` as a top-right floating card matching Android/Web.
enum AgentWorkbenchTab: String, CaseIterable, Identifiable {
    case sideChats = "侧聊"
    case execution = "执行详情"
    var id: String { rawValue }
    var icon: String {
        switch self {
        case .sideChats: "bubble.left.and.bubble.right"
        case .execution: "clock.arrow.circlepath"
        }
    }
}

/// Right-hand side pane for execution details or existing side chats on iPad/Mac (no notes, no standalone workspace tabs).
struct AgentWorkbenchInspector: View {
    let model: CliAgentsModel
    let session: CliSession
    @Binding var tab: AgentWorkbenchTab
    @Binding var sideChatPrefill: String?
    var sideChatQuote: Binding<String?> = .constant(nil)
    var executionTarget: CliAgentsModel.ExecutionTarget? = nil
    let onClose: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 6) {
                Label(tab.rawValue, systemImage: tab.icon)
                    .font(Theme.font(13, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                Spacer()
                Button(action: onClose) {
                    Image(systemName: "xmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 24, height: 24).contentShape(Rectangle()).hitSlop()
                }
                .buttonStyle(.plain)
                .help("关闭面板")
            }
            .padding(.horizontal, 12).padding(.vertical, 10)
            .background(Theme.nexAgentSurface)
            Divider().overlay(Theme.nexAgentBorder)

            Group {
                switch tab {
                case .sideChats:
                    AgentSideChatsPane(model: model, session: session, prefill: $sideChatPrefill, quote: sideChatQuote)
                case .execution:
                    if let executionTarget {
                        AgentExecutionDetails(model: model, session: session, target: executionTarget)
                            .id(executionTarget)
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Theme.nexAgentNav)
        }
        .agentFileLinks(model: model, key: session.key)
    }
}

// MARK: - Top-Right Floating Session Info Card (aligned with Android/Web SessionInfoCard)

struct AgentSessionInfoCard: View {
    let model: CliAgentsModel
    let session: CliSession
    var canOpenTerminal = false
    var onOpenTerminal: (() -> Void)? = nil
    var onAfterOpenFile: (() -> Void)? = nil

    @State private var summary: CliSessionSummary?
    private struct SummaryQuery: Equatable { let key: String; let revision: Int }
    @State private var summaryKey: String?
    @Environment(\.scenePhase) private var scenePhase
    private struct GitQuery: Equatable {
        let key: CliSessionKey
        let active: Bool
        let revision: Int
    }
    @State private var git: CliGitInfo?
    @State private var gitRevision = 0
    @State private var branchExpanded = false
    @State private var loading = false
    @State private var error = ""
    @State private var filesExpanded = false
    @State private var todosExpanded = true
    @State private var agentsExpanded = false
    @State private var jobsExpanded = false
    @Environment(\.agentOpenFile) private var openFile

    private struct ActivityScope: Equatable {
        let key: CliSessionKey
        let epoch: Int
        let stream: Int
    }
    private struct ActivityQuery: Equatable {
        let scope: ActivityScope
        let turn: String?
        let revision: String?
        let state: CliSessionState
    }
    @State private var activityQuery: ActivityQuery?
    @State private var activityTask: Task<Void, Never>?
    @State private var remoteActivity = CliSessionActivity.empty

    private var latestActivity: ActivityQuery? {
        let t = model.transcript(session.key)
        guard t.loaded, t.view == "conversation", session.online, session.state != .stopped else { return nil }
        let last = t.items.last { $0.turnInfo != nil }
        let scope = ActivityScope(key: session.key, epoch: t.epoch, stream: model.streamRevision)
        return ActivityQuery(scope: scope, turn: last?.turnId, revision: last?.turnInfo?.revision, state: session.state)
    }

    private var activity: CliSessionActivity {
        let t = model.transcript(session.key)
        if t.view == nil { return CliSessionActivity.extract(items: t.items, state: session.state, online: session.online) }
        guard let latest = latestActivity, latest.scope == activityQuery?.scope else { return .empty }
        return remoteActivity
    }

    private func watchActivity(_ query: ActivityQuery?) {
        let first = query?.scope != activityQuery?.scope
        if first || query == nil {
            activityTask?.cancel(); activityTask = nil
            remoteActivity = .empty
        }
        activityQuery = query
        guard query != nil, activityTask == nil else { return }
        // Don't restart the throttle for each tool. Sample the latest revision once the
        // interval has elapsed and allow at most one additional read after an in-flight one.
        activityTask = Task { @MainActor in
            if !first { try? await Task.sleep(for: .milliseconds(800)) }
            guard !Task.isCancelled, let request = activityQuery else { return }
            let value = await model.sessionActivity(request.scope.key, epoch: request.scope.epoch)
            guard !Task.isCancelled, request.scope == activityQuery?.scope else { return }
            if let value { remoteActivity = value }
            activityTask = nil
            if request != activityQuery { watchActivity(activityQuery) }
        }
    }

    private var device: CliDevice? {
        model.devices.first { $0.id == session.deviceId }
    }

    private var deviceName: String {
        let name = (device?.name ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return name.isEmpty ? session.deviceId : name
    }

    private var deviceOnline: Bool {
        device?.online ?? session.online
    }

    private var branchName: String {
        let b = (git?.branch ?? session.gitBranch ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return b.isEmpty ? "—" : b
    }

    private func normalizedPath(_ path: String) -> String {
        CliSessions.normalizePath(path)
    }

    /// Compares the actual working tree (`git.worktree ?? session.cwd`) against the main repo root (`session.repoRoot`),
    /// preferring the user's named worktree alias when present.
    private var worktreeLabel: String {
        if let alias = git?.worktreeName?.trimmingCharacters(in: .whitespacesAndNewlines), !alias.isEmpty {
            return alias
        }
        let currentTree = git?.worktree ?? session.cwd
        if let mainRoot = session.repoRoot, !mainRoot.isEmpty, !currentTree.isEmpty {
            if normalizedPath(mainRoot) == normalizedPath(currentTree) {
                return "主工作树"
            }
            return CliSessions.worktreeName(currentTree) ?? CliSessions.folderLabel(currentTree)
        }
        if let wtName = CliSessions.worktreeName(currentTree) { return wtName }
        return currentTree.isEmpty ? "—" : CliSessions.folderLabel(currentTree)
    }

    var body: some View {
        ViewThatFits(in: .vertical) {
            cardContent
                .fixedSize(horizontal: false, vertical: true)
            ScrollView {
                cardContent
            }
        }
        .background(Theme.nexAgentSurface)
        .task(id: GitQuery(key: session.key, active: scenePhase == .active && deviceOnline, revision: gitRevision)) {
            guard scenePhase == .active, deviceOnline else {
                if !deviceOnline { git = nil }
                error = ""
                loading = false
                return
            }
            while !Task.isCancelled {
                await load()
                do { try await Task.sleep(for: .seconds(10)) } catch { return }
            }
        }
        .onChange(of: branchName) { _, _ in branchExpanded = false }
        .onChange(of: latestActivity, initial: true) { _, query in watchActivity(query) }
        .onDisappear { watchActivity(nil) }
        .task(id: SummaryQuery(key: session.key, revision: model.summarySettingsRevision)) {
            var enabled = false
            while !Task.isCancelled {
                do {
                    if !enabled {
                        let settings = try await model.currentClient.cliTranslationSettings(summary: true)
                        guard !Task.isCancelled else { return }
                        enabled = settings.available
                        if !enabled { summary = nil; return }
                    }
                    let value = try await model.currentClient.sessionSummary(key: session.key)
                    guard !Task.isCancelled else { return }
                    summary = value
                    summaryKey = session.key
                } catch {
                    guard !Task.isCancelled else { return }
                    summary = nil
                    if (error as? CoreError)?.status == 404 { return }
                }
                do { try await Task.sleep(for: .seconds(30)) } catch { return }
            }
        }
    }

    private var cardContent: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let summary, summaryKey == session.key {
                VStack(alignment: .leading, spacing: 6) {
                    Text("会话摘要")
                        .font(Theme.font(14, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentInk)
                    Text(summary.lines.joined(separator: "\n"))
                        .font(Theme.font(12.5))
                        .foregroundStyle(Theme.nexAgentInk)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(15)
                Divider().overlay(Theme.nexAgentBorder)
            }

            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: 8) {
                    Image(systemName: "arrow.triangle.branch")
                        .font(.system(size: 13.5))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 16, alignment: .center)
                    Text("Git 工作区")
                        .font(Theme.font(14, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentInk)
                    Spacer(minLength: 4)
                    Text(agentName(session.engine))
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.nexAgentMuted)
                    Button { gitRevision += 1 } label: {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 12.5))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .rotationEffect(.degrees(loading ? 360 : 0))
                            .frame(width: 26, height: 26)
                            .contentShape(Rectangle()).hitSlop()
                    }
                    .buttonStyle(.plain)
                    .disabled(loading || !deviceOnline)
                    .help(loading ? "正在读取…" : "刷新 Git 状态")
                    .accessibilityLabel("刷新 Git 状态")
                }
                .padding(.bottom, 10)

                // 设备
                HStack(spacing: 8) {
                    Image(systemName: "desktopcomputer")
                        .font(.system(size: 13.5))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 16, alignment: .center)
                    Text("设备")
                        .font(Theme.font(13))
                        .foregroundStyle(Theme.nexAgentInk)
                    Spacer(minLength: 8)
                    HStack(spacing: 6) {
                        Circle()
                            .fill(deviceOnline ? Theme.success : Theme.nexAgentMuted.opacity(0.65))
                            .frame(width: 7, height: 7)
                        Text(deviceName.isEmpty ? "—" : deviceName)
                            .font(Theme.font(13, weight: .medium))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .help(deviceName)
                    }
                    if !deviceOnline {
                        Text("离线")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.nexAgentMuted)
                    }
                }
                .frame(minHeight: 31)

                // 账号 (only shown when > 1 accounts exist for this engine)
                AgentInspectorAccountRow(model: model, session: session, cardStyle: true)

                // 分支
                HStack(spacing: 8) {
                    Image(systemName: "arrow.triangle.branch")
                        .font(.system(size: 13.5))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 16, alignment: .center)
                    Text("分支")
                        .font(Theme.font(13))
                        .foregroundStyle(Theme.nexAgentInk)
                    Spacer(minLength: 8)
                    Button { branchExpanded.toggle() } label: {
                        Text(branchName)
                            .font(Theme.font(13, weight: .medium))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(branchExpanded ? nil : 1)
                            .truncationMode(.middle)
                            .multilineTextAlignment(.trailing)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .buttonStyle(.plain)
                    .disabled(branchName == "—")
                    .help(branchName)
                    if let head = git?.head, !head.isEmpty {
                        Text(head)
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                }
                .frame(minHeight: 31)

                // 工作树
                HStack(spacing: 8) {
                    Image(systemName: "square.3.layers.3d")
                        .font(.system(size: 13.5))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 16, alignment: .center)
                    Text("工作树")
                        .font(Theme.font(13))
                        .foregroundStyle(Theme.nexAgentInk)
                    Spacer(minLength: 8)
                    Text(worktreeLabel)
                        .font(Theme.font(13, weight: .medium))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .help(git?.worktree ?? session.cwd)
                }
                .frame(minHeight: 31)

                // 更改 (collapsible, default collapsed — matches Android/Web `<details className="na-diff">`)
                if let git {
                    VStack(alignment: .leading, spacing: 0) {
                        Button {
                            withAnimation(.easeOut(duration: 0.14)) { filesExpanded.toggle() }
                        } label: {
                            HStack(spacing: 8) {
                                Image(systemName: "doc.text")
                                    .font(.system(size: 13.5))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                    .frame(width: 16, alignment: .center)
                                Text("更改")
                                    .font(Theme.font(13))
                                    .foregroundStyle(Theme.nexAgentInk)
                                Spacer(minLength: 8)
                                Text("\(git.files.count) 个文件")
                                    .font(Theme.font(13, weight: .medium))
                                    .foregroundStyle(Theme.nexAgentInk)
                                if let added = git.added {
                                    Text("+\(added)")
                                        .font(.system(size: 12, design: .monospaced))
                                        .foregroundStyle(Theme.success)
                                }
                                if let removed = git.removed {
                                    Text("−\(removed)")
                                        .font(.system(size: 12, design: .monospaced))
                                        .foregroundStyle(Theme.danger)
                                }
                            }
                            .frame(minHeight: 31)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)

                        if filesExpanded {
                            if git.files.isEmpty {
                                Text("工作树干净")
                                    .font(Theme.font(12))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                    .padding(.leading, 24)
                                    .padding(.top, 2)
                                    .padding(.bottom, 6)
                            } else {
                                VStack(alignment: .leading, spacing: 2) {
                                    ForEach(git.files, id: \.self) { file in
                                        let resolvedPath = CliFileRefs.resolve(base: git.worktree ?? session.cwd, path: file)
                                        Button {
                                            openFile?.open(CliFileRef(path: resolvedPath))
                                            onAfterOpenFile?()
                                        } label: {
                                            Text(file)
                                                .font(.system(size: 12, design: .monospaced))
                                                .foregroundStyle(openFile != nil ? Theme.nexAgentAccent : Theme.nexAgentInk)
                                                .lineLimit(2)
                                                .truncationMode(.middle)
                                                .frame(maxWidth: .infinity, alignment: .leading)
                                                .padding(.vertical, 3)
                                                .contentShape(Rectangle())
                                        }
                                        .buttonStyle(.plain)
                                        .disabled(openFile == nil)
                                        .help(file)
                                        #if os(macOS)
                                        .contextMenu {
                                            Button {
                                                NSPasteboard.general.clearContents()
                                                NSPasteboard.general.setString(resolvedPath, forType: .string)
                                            } label: {
                                                Label("复制链接", systemImage: "link")
                                            }
                                        }
                                        #endif
                                    }
                                }
                                .padding(.leading, 22)
                                .padding(.vertical, 4)
                            }
                        }
                    }
                } else {
                    HStack(spacing: 8) {
                        Image(systemName: "doc.text")
                            .font(.system(size: 13.5))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .frame(width: 16, alignment: .center)
                        Text("更改")
                            .font(Theme.font(13))
                            .foregroundStyle(Theme.nexAgentInk)
                        Spacer(minLength: 8)
                        Text(loading ? "正在读取…" : (error.isEmpty ? "—" : error))
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                    .frame(minHeight: 31)
                }

                // Live activity groups (collapsible, matching Android/Web `ActivityGroup`)
                let visibleActivity = activity
                if !visibleActivity.todos.isEmpty || !visibleActivity.agents.isEmpty || !visibleActivity.jobs.isEmpty {
                    Divider().overlay(Theme.nexAgentBorder)
                        .padding(.top, 8)
                        .padding(.bottom, 7)

                    VStack(alignment: .leading, spacing: 2) {
                        if !visibleActivity.todos.isEmpty {
                            activityGroup(
                                title: "待办",
                                symbol: "checklist",
                                entries: visibleActivity.todos,
                                expanded: $todosExpanded,
                                showDoneRatio: true,
                                compact: false
                            )
                        }
                        if !visibleActivity.agents.isEmpty {
                            activityGroup(
                                title: "子代理",
                                symbol: "person.2",
                                entries: visibleActivity.agents,
                                expanded: $agentsExpanded,
                                showDoneRatio: false,
                                compact: false
                            )
                        }
                        if !visibleActivity.jobs.isEmpty {
                            activityGroup(
                                title: "后台任务",
                                symbol: "bolt.horizontal",
                                entries: visibleActivity.jobs,
                                expanded: $jobsExpanded,
                                showDoneRatio: false,
                                compact: true
                            )
                        }
                    }
                }

                if canOpenTerminal, let onOpenTerminal {
                    Divider().overlay(Theme.nexAgentBorder)
                        .padding(.top, 8)
                        .padding(.bottom, 7)

                    Button(action: onOpenTerminal) {
                        HStack(spacing: 7) {
                            Image(systemName: "terminal")
                                .font(.system(size: 13.5))
                            Text("打开远程终端")
                                .font(Theme.font(13, weight: .medium))
                        }
                        .foregroundStyle(Theme.nexAgentInk)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 7)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("连接当前会话的终端")
                }
            }
            .padding(15)
        }
    }

    private func activityGroup(
        title: String,
        symbol: String,
        entries: [CliSessionActivity.Entry],
        expanded: Binding<Bool>,
        showDoneRatio: Bool,
        compact: Bool
    ) -> some View {
        let doneCount = entries.filter { $0.state == "已完成" }.count
        let countLabel = showDoneRatio ? "\(doneCount)/\(entries.count)" : "\(entries.count)"
        return VStack(alignment: .leading, spacing: 0) {
            Button {
                withAnimation(.easeOut(duration: 0.14)) { expanded.wrappedValue.toggle() }
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: symbol)
                        .font(.system(size: 13.5))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 16, alignment: .center)
                    Text(title)
                        .font(Theme.font(13, weight: .medium))
                        .foregroundStyle(Theme.nexAgentInk)
                    Spacer(minLength: 8)
                    Text(countLabel)
                        .font(Theme.font(12).monospacedDigit())
                        .foregroundStyle(Theme.nexAgentMuted)
                    Image(systemName: "chevron.down")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .rotationEffect(.degrees(expanded.wrappedValue ? 180 : 0))
                }
                .frame(minHeight: 31)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)

            if expanded.wrappedValue {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(entries) { entry in
                        HStack(alignment: .top, spacing: 6) {
                            Image(systemName: entry.state == "已完成" ? "checkmark.circle.fill" : "circle")
                                .font(.system(size: 11.5))
                                .foregroundStyle(entry.state == "已完成" ? Theme.done : Theme.nexAgentMuted)
                                .padding(.top, 2)
                            Text(entry.title)
                                .font(Theme.font(12))
                                .foregroundStyle(entry.state == "已完成" ? Theme.nexAgentMuted : Theme.nexAgentInk)
                                .strikethrough(entry.state == "已完成")
                                .lineLimit(compact ? 1 : 2)
                                .truncationMode(.tail)
                                .help(compact ? entry.title : "")
                            Spacer(minLength: 6)
                            Text(entry.state)
                                .font(Theme.font(11))
                                .foregroundStyle(entry.state == "失败" ? Theme.danger : entry.state == "已完成" ? Theme.nexAgentMuted : Theme.nexAgentAccent)
                        }
                        .padding(.vertical, 2)
                    }
                }
                .padding(.leading, 22)
                .padding(.bottom, 6)
            }
        }
    }

    private func load() async {
        loading = true
        do {
            let result = try await model.gitInfo(for: session.key)
            guard !Task.isCancelled else { return }
            if result.source == "none" {
                git = nil; error = "当前目录没有 Git 信息"
            } else if result.source == "failed" {
                git = nil; error = result.error ?? "Git 状态读取失败"
            } else {
                git = result; error = ""
            }
        } catch {
            guard !Task.isCancelled else { return }
            git = nil; self.error = CliErrorText.text(for: error, fallback: "Git 状态读取失败")
        }
        loading = false
    }
}

// MARK: - Side Chats Pane

private struct AgentSideChatsPane: View {
    let model: CliAgentsModel
    let session: CliSession
    @Binding var prefill: String?
    @Binding var quote: String?

    @State private var selectedSideKey: CliSessionKey?
    @State private var awaitingNewSideKey: CliSessionKey?
    @State private var pendingCreateRequestId: String?
    @State private var creating = false
    @State private var drafts: [CliSessionKey: String] = [:]
    @State private var quotes: [CliSessionKey: String] = [:]
    @State private var focusRequestNonce = 0
    @State private var pendingSendIds: [CliSessionKey: (text: String, clientMessageId: String, requestId: String)] = [:]
    @State private var sendingKey: CliSessionKey?
    @State private var error = ""

    private var sides: [CliSession] { model.sideSessions(of: session.key) }

    private var activeSide: CliSession? {
        guard let selectedSideKey else { return nil }
        return sides.first { $0.key == selectedSideKey }
    }

    private var sideBlocker: String? {
        CliSessions.deviceBlocker(model.device(session.deviceId), engine: session.engine)
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 6) {
                if sides.count > 1, let key = selectedSideKey {
                    Picker("侧聊", selection: Binding(get: { key }, set: { selectedSideKey = $0 })) {
                        ForEach(sides) { s in Text(model.displayTitle(for: s)).tag(s.key) }
                    }
                    .labelsHidden()
                } else {
                    Text(activeSide.map { model.displayTitle(for: $0) } ?? "侧边私聊")
                        .font(Theme.font(12.5, weight: .semibold)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                }
                Spacer()
                Button { Task { await createSide() } } label: {
                    Label(creating ? "创建中…" : "新建侧聊", systemImage: "plus")
                        .font(Theme.font(11.5, weight: .medium))
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(creating || sideBlocker != nil)
                .help(sideBlocker ?? "基于当前会话开启独立侧边私聊")
            }
            .padding(.horizontal, 12).padding(.vertical, 8)
            .background(Theme.nexAgentSurface)
            Divider().overlay(Theme.nexAgentBorder)

            if !error.isEmpty {
                Text(error).font(.caption).foregroundStyle(Theme.danger).padding(.horizontal, 12).padding(.top, 6)
            }

            if let side = activeSide {
                let draftBinding = Binding<String>(
                    get: { drafts[side.key] ?? "" },
                    set: { drafts[side.key] = $0 }
                )
                let quoteBinding = Binding<String?>(
                    get: { quotes[side.key] },
                    set: { next in
                        if let next, !next.isEmpty { quotes[side.key] = next }
                        else { quotes.removeValue(forKey: side.key) }
                    }
                )
                AgentSideChatBody(
                    model: model,
                    side: side,
                    draft: draftBinding,
                    quote: quoteBinding,
                    focusRequestNonce: focusRequestNonce,
                    error: $error,
                    sending: sendingKey == side.key,
                    onSend: { Task { await sendSide(side) } }
                )
                .id(side.key)
            } else if selectedSideKey != nil {
                VStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("正在启动侧聊…").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .padding(16)
            } else {
                VStack(spacing: 8) {
                    Text("还没有侧边私聊").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                    if let blocker = sideBlocker {
                        Text(blocker).font(.caption2).foregroundStyle(Theme.nexAgentMuted)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .padding(16)
            }
        }
        .onAppear {
            if selectedSideKey == nil { selectedSideKey = sides.first?.key }
            consumeIncoming()
        }
        .onChange(of: prefill) { _, _ in
            consumeIncoming()
        }
        .onChange(of: quote) { _, _ in
            consumeIncoming()
        }
        .onChange(of: session.key) { _, _ in
            selectedSideKey = sides.first?.key
            awaitingNewSideKey = nil
            pendingCreateRequestId = nil
            error = ""
        }
        .onChange(of: sides.map(\.key)) { _, keys in
            if let awaiting = awaitingNewSideKey, keys.contains(awaiting) {
                awaitingNewSideKey = nil
            }
            if selectedSideKey == nil {
                selectedSideKey = keys.first
            } else if let current = selectedSideKey,
                      current != awaitingNewSideKey,
                      current != sendingKey,
                      !keys.contains(current) {
                selectedSideKey = keys.first
            }
        }
    }

    private func consumeIncoming() {
        if let text = prefill?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty {
            prefill = nil
            Task { await createSide(prefill: text) }
            return
        }
        if let q = quote?.trimmingCharacters(in: .whitespacesAndNewlines), !q.isEmpty {
            quote = nil
            Task { await createSide(quote: q) }
        }
    }

    private func createSide(prefill initialText: String? = nil, quote initialQuote: String? = nil) async {
        creating = true; error = ""
        let reqId = pendingCreateRequestId ?? UUID().uuidString
        pendingCreateRequestId = reqId
        defer { creating = false }
        do {
            let titleSource = initialQuote ?? initialText
            let title = titleSource.map { String($0.prefix(24)) } ?? "侧聊"
            let key = try await model.forkWorkbenchSession(session, title: title, kind: .side, requestId: reqId)
            pendingCreateRequestId = nil
            awaitingNewSideKey = key
            selectedSideKey = key
            if let initialText { drafts[key] = initialText }
            if let initialQuote { quotes[key] = initialQuote }
            focusRequestNonce += 1
        } catch {
            if let status = CoreError.wrap(error).status, (400..<500).contains(status) {
                pendingCreateRequestId = nil
            }
            self.error = CliErrorText.text(for: error, fallback: "创建侧聊失败")
        }
    }

    private func sendSide(_ side: CliSession) async {
        var targetKey = side.key
        let raw = drafts[targetKey] ?? ""
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, sendingKey == nil else { return }
        sendingKey = targetKey; error = ""
        defer { sendingKey = nil }
        if let instructions = CliCompact.instructions(in: text, engine: side.engine) {
            do {
                try await model.compact(side, instructions: instructions)
                if drafts[targetKey] == raw { drafts[targetKey] = "" }
            } catch { self.error = CliErrorText.text(for: error, fallback: "没能压缩上下文") }
            return
        }
        let rawQuote = quotes[targetKey]
        let attachedQuote = rawQuote?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let payloadText = attachedQuote.isEmpty ? text : "引用「\(attachedQuote)」\n\n\(text)"
        let ids: (text: String, clientMessageId: String, requestId: String)
        if let existing = pendingSendIds[targetKey], existing.text == payloadText {
            ids = existing
        } else {
            ids = (payloadText, UUID().uuidString, UUID().uuidString)
            pendingSendIds[targetKey] = ids
        }
        let wasStopped = side.state == .stopped
        do {
            // Auto-continue a stopped side chat while keeping the side-chat pane open and pinned to the promoted key.
            if wasStopped {
                let nextKey = try await model.continueSession(targetKey)
                if nextKey != targetKey {
                    let oldKey = targetKey
                    awaitingNewSideKey = nextKey
                    selectedSideKey = nextKey
                    if drafts[nextKey] == nil { drafts[nextKey] = drafts[oldKey] ?? raw }
                    drafts[oldKey] = nil
                    if quotes[nextKey] == nil, let q = quotes[oldKey] { quotes[nextKey] = q }
                    quotes[oldKey] = nil
                    pendingSendIds[nextKey] = ids
                    pendingSendIds[oldKey] = nil
                    targetKey = nextKey
                    sendingKey = nextKey
                }
            }
            let result = try await model.sendIdempotent(targetKey, text: payloadText, clientMessageId: ids.clientMessageId, requestId: ids.requestId)
            if result.dispatched || result.enqueued {
                pendingSendIds[targetKey] = nil
                if drafts[targetKey] == raw { drafts[targetKey] = "" }
                if quotes[targetKey] == rawQuote { quotes[targetKey] = nil }
                selectedSideKey = targetKey
            } else {
                pendingSendIds[targetKey] = nil
                self.error = "发送失败，请重试"
            }
        } catch {
            if let status = CoreError.wrap(error).status, (400..<500).contains(status) {
                pendingSendIds[targetKey] = nil
            }
            self.error = CliErrorText.text(for: error, fallback: "发送失败")
        }
    }
}

/// Dedicated per-side-chat view keyed with `.id(side.key)` so `openSession` / `closeSession` always pair cleanly.
private struct AgentSideChatBody: View {
    let model: CliAgentsModel
    let side: CliSession
    @Binding var draft: String
    @Binding var quote: String?
    var focusRequestNonce: Int = 0
    @Binding var error: String
    let sending: Bool
    let onSend: () -> Void
    @State private var following = true
    @State private var quoteExpanded = false
    @FocusState private var composerFocused: Bool

    #if os(iOS)
    @State private var keyboardDismissBridge = IOSKeyboardDismissBridge()
    #endif

    private var isActiveTurn: Bool {
        side.online && (side.state == .running || side.state == .waiting)
    }

    private static func activeTurnStartIndex(in items: [CliItem]) -> Int {
        for index in items.indices.reversed() {
            let item = items[index]
            if item.kind == .turn {
                if item.phase == .started { return index }
                return items.count
            }
        }
        if let lastUser = items.lastIndex(where: { $0.kind == .user && !$0.queued && !$0.id.hasPrefix("guide:") }) {
            return lastUser
        }
        return 0
    }

    private static func latestStreamingItem(in activeItems: ArraySlice<CliItem>) -> CliItem? {
        for item in activeItems.reversed() {
            switch item.kind {
            case .user, .turn:
                continue
            case .assistant:
                if !item.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return item }
            case .tool:
                return item
            case .thinking:
                return item
            case .notice:
                if !item.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return item }
            }
        }
        return nil
    }

    private static func toolActivityLabel(_ item: CliItem) -> String {
        let lower = item.name.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let verb: String
        if lower.contains("bash") || lower.contains("shell") || lower.contains("exec") || lower.contains("terminal") || lower.contains("command") {
            verb = "运行命令"
        } else if lower.contains("edit") || lower.contains("write") || lower.contains("patch") || lower.contains("replace") || lower.contains("create") {
            verb = "修改文件"
        } else if lower.contains("read") || lower.contains("view") || lower.contains("cat") || lower == "ls" || lower.contains("list") {
            verb = "读取文件"
        } else if lower.contains("grep") || lower.contains("glob") || lower.contains("search") || lower.contains("find") || lower.contains("web") || lower.contains("fetch") {
            verb = "搜索内容"
        } else {
            verb = item.name.isEmpty ? "执行工具" : item.name
        }
        let summary = CliTranscript.toolSummary(item.input)
        return summary.isEmpty ? verb : "\(verb) · \(summary)"
    }

    private static func thinkingPreview(_ text: String) -> String {
        for line in text.split(whereSeparator: \.isNewline).reversed() {
            let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty { return trimmed }
        }
        return ""
    }

    var body: some View {
        let issue = CliCompact.instructions(in: draft, engine: side.engine).flatMap { model.compactBlocker(side, instructions: $0) }
        let canSend = !sending && issue == nil && !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let transcript = model.transcript(side.key)
        let all = transcript.items
        let turns = CliTranscript.conversation(all, active: isActiveTurn)
        let activeTurn = isActiveTurn && turns.last?.showsProgress == true ? turns.last : nil
        let completedTurns = activeTurn != nil ? Array(turns.dropLast()) : turns
        let completedItems = completedTurns.flatMap(\.items).filter {
            $0.kind == .user || $0.kind == .assistant || ($0.kind == .notice && !$0.text.isEmpty)
        }
        let activeUsers = activeTurn?.items.filter { $0.kind == .user } ?? []
        let liveItem: CliItem? = {
            guard isActiveTurn else { return nil }
            if let activeTurn {
                if let reply = activeTurn.items.last(where: { $0.kind == .assistant && !$0.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }) {
                    return reply
                }
                if let details = activeTurn.localDetails, let item = Self.latestStreamingItem(in: details[...]) {
                    return item
                }
                if let preview = activeTurn.preview {
                    return CliItem(id: "preview:" + activeTurn.id, ts: activeTurn.info.startedAt, kind: .assistant, text: preview, turnId: activeTurn.id)
                }
                return nil
            }
            let activeStart = Self.activeTurnStartIndex(in: all)
            return activeStart < all.count ? Self.latestStreamingItem(in: all[activeStart...]) : nil
        }()
        let liveActivityLabel: String? = {
            guard let activity = activeTurn?.info.activity, !activity.isEmpty else { return nil }
            return activity
        }()
        let pages = Dictionary(uniqueKeysWithValues: completedTurns.compactMap { turn -> (String, [String])? in
            guard transcript.loaded, let reply = turn.items.last(where: { $0.kind == .assistant }) else { return nil }
            return (reply.id, AgentFileTools.pages(for: turn))
        })
        let cards = model.shownCards(side.key)
        let dismissLapsed: () -> Void = {
            model.dismissRequests(side.key, ids: cards.filter { model.cardState($0) == .expired }.map(\.view.id))
        }
        let isEmpty = completedItems.isEmpty && activeUsers.isEmpty && liveItem == nil && !isActiveTurn
        let scrollToken = "\(all.count)|\(all.last?.id ?? "")|\(all.last?.text.count ?? 0)|\(activeTurn?.info.revision ?? "")|\(isActiveTurn)"

        VStack(spacing: 0) {
            ScrollViewReader { proxy in
                ZStack(alignment: .bottomTrailing) {
                    let sideContent = LazyVStack(alignment: .leading, spacing: 10) {
                        if isEmpty {
                            Text("侧聊已就绪，在这里提问不会干扰主会话。")
                                .font(.caption).foregroundStyle(Theme.nexAgentMuted).padding(.top, 12)
                        } else {
                            ForEach(completedItems) { item in
                                if item.kind == .notice {
                                    Text(item.text)
                                        .font(.caption)
                                        .foregroundStyle(item.level == .error ? Theme.danger : Theme.nexAgentMuted)
                                        .frame(maxWidth: .infinity, alignment: .center)
                                } else if item.kind == .user {
                                    sideUserBubble(item)
                                } else {
                                    sideAssistantCard(item: item, pages: pages[item.id], pending: false)
                                }
                            }

                            ForEach(activeUsers) { item in
                                sideUserBubble(item)
                            }

                            if isActiveTurn {
                                liveStreamingView(liveItem, activityLabel: liveActivityLabel)
                            }
                        }
                        Color.clear.frame(height: 1).id("side-bottom")
                            .onAppear { following = true }
                            .onDisappear { following = false }
                    }
                    .padding(12)

                    #if os(iOS)
                    GeometryReader { viewport in
                        ScrollView {
                            sideContent
                                .frame(minHeight: viewport.size.height, alignment: isEmpty ? .top : .bottom)
                                .contentShape(Rectangle())
                        }
                        .defaultScrollAnchor(.bottom)
                        .scrollDismissesKeyboard(.interactively)
                        .iosDismissKeyboardOnTapAndSwipeDown(bridge: keyboardDismissBridge) {
                            composerFocused = false
                        }
                        .onAppear { following = true; proxy.scrollTo("side-bottom", anchor: .bottom) }
                        .onChange(of: scrollToken) { _, _ in
                            if following { proxy.scrollTo("side-bottom", anchor: .bottom) }
                        }
                    }
                    #else
                    ScrollView {
                        sideContent
                    }
                    .defaultScrollAnchor(.bottom)
                    .onAppear { following = true; proxy.scrollTo("side-bottom", anchor: .bottom) }
                    .onChange(of: scrollToken) { _, _ in
                        if following { proxy.scrollTo("side-bottom", anchor: .bottom) }
                    }
                    #endif

                    if !following && !isEmpty {
                        Button {
                            following = true
                            withAnimation(.easeOut(duration: 0.2)) { proxy.scrollTo("side-bottom", anchor: .bottom) }
                        } label: {
                            Image(systemName: "arrow.down")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentInk)
                                .frame(width: 30, height: 30).hitSlop()
                                .background(Theme.nexAgentSurface, in: Circle())
                                .overlay(Circle().strokeBorder(Theme.nexAgentBorderStrong))
                                .shadow(color: .black.opacity(0.12), radius: 5, y: 2)
                        }
                        .buttonStyle(.plain)
                        .padding(.trailing, 12)
                        .padding(.bottom, 10)
                        .accessibilityLabel("滚动到底部")
                    }
                }
            }

            if !cards.isEmpty {
                let pendingCards = cards.filter { model.cardState($0) == .pending }
                let visibleCards: [CliRequestRecord] = pendingCards.isEmpty
                    ? cards
                    : [pendingCards[0]] + cards.filter { model.cardState($0) != .pending && $0.view.kind == .secretReveal }
                Divider().overlay(Theme.nexAgentBorder)
                ScrollView {
                    VStack(spacing: 6) {
                        ForEach(visibleCards) { record in
                            AgentRequestCard(
                                model: model,
                                record: record,
                                queueCount: model.cardState(record) == .pending ? pendingCards.count : 1,
                                onDiscuss: { composerFocused = true },
                                onRetry: {
                                    dismissLapsed()
                                    let retryText = "刚才的请求过期了，我没来得及处理。请重新发起。"
                                    // A stopped side chat has to continue first; the pane's own send does that and follows
                                    // the continued session's key. It sends the draft, so only while the draft is empty.
                                    if side.state == .stopped, draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                                        draft = retryText
                                        onSend()
                                        return
                                    }
                                    Task {
                                        do {
                                            _ = try await model.send(side.key, text: retryText)
                                        } catch {
                                            self.error = CliErrorText.text(for: error, fallback: "发送失败")
                                        }
                                    }
                                },
                                onDismiss: {
                                    model.dismissRequests(side.key, ids: [record.view.id])
                                }
                            )
                        }
                    }
                    .padding(10)
                }
                .frame(maxHeight: 220)
            }

            Divider().overlay(Theme.nexAgentBorder)
            if let entry = model.queues[side.key]?.compactEntry {
                AgentCompactStatus(model: model, session: side, entry: entry, error: $error).disabled(sending)
            }
            if let answerError = model.answerError(for: side.key), !answerError.isEmpty {
                HStack(spacing: 6) {
                    Text(answerError)
                        .font(.caption)
                        .foregroundStyle(Theme.danger)
                    Spacer(minLength: 4)
                    Button {
                        model.clearAnswerError(side.key)
                    } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentMuted)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
            }
            if let issue, !sending, !model.hasCompact(side.key) { Text(issue).font(.caption).foregroundStyle(Theme.danger) }
            if let activeQuote = quote, !activeQuote.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 6) {
                        Button {
                            withAnimation(.easeOut(duration: 0.14)) { quoteExpanded.toggle() }
                        } label: {
                            HStack(spacing: 5) {
                                Image(systemName: quoteExpanded ? "chevron.down" : "chevron.right")
                                    .font(.system(size: 10, weight: .semibold))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                Image(systemName: "text.bubble")
                                    .font(.system(size: 12))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                Text("1 个已选文本片段")
                                    .font(Theme.font(12, weight: .medium))
                                    .foregroundStyle(Theme.nexAgentInk)
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        Spacer(minLength: 4)
                        Button {
                            quote = nil
                            quoteExpanded = false
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 20, height: 20)
                                .contentShape(Rectangle()).hitSlop()
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("移除引用片段")
                    }
                    if quoteExpanded {
                        Text(activeQuote)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(6)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.leading, 9)
                            .overlay(alignment: .leading) {
                                RoundedRectangle(cornerRadius: 1, style: .continuous)
                                    .fill(Theme.nexAgentBorderStrong)
                                    .frame(width: 2)
                            }
                    }
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .padding(.horizontal, 10)
                .padding(.top, 8)
                .background(Theme.nexAgentSurface)
            }
            HStack(spacing: 6) {
                TextField(side.state == .stopped ? "输入消息以继续侧聊…" : "在侧聊中提问…", text: $draft, axis: .vertical)
                    .focused($composerFocused)
                    .textFieldStyle(.plain)
                    .font(Theme.font(12.5))
                    .lineLimit(1...4)
                    .padding(8)
                    .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 9))
                    .overlay(RoundedRectangle(cornerRadius: 9).strokeBorder(Theme.nexAgentBorder))
                    .onSubmit { if canSend { dismissLapsed(); onSend() } }
                ComposerSendButton(
                    mode: canSend ? .ready : .disabled,
                    accessibilityLabelText: "发送",
                    size: 28
                ) {
                    dismissLapsed()
                    onSend()
                }
            }
            .padding(10)
            .background(Theme.nexAgentSurface)
            #if os(iOS)
            .iosKeyboardDismissScope(bridge: keyboardDismissBridge)
            #endif
        }
        .agentFileLinks(model: model, key: side.key)
        .onAppear {
            model.openSession(side.key)
            if let q = quote, !q.isEmpty {
                composerFocused = true
            }
        }
        .onChange(of: focusRequestNonce) { _, _ in
            composerFocused = true
        }
        .onDisappear { model.closeSession(side.key) }
    }

    private func sideUserBubble(_ item: CliItem) -> some View {
        HStack {
            Spacer(minLength: 28)
            Text(ChatLinks.sentFileText(item.text, enabled: !item.queued))
                .font(Theme.font(13))
                .foregroundStyle(Theme.nexAgentInk)
                .textSelection(.enabled)
                .padding(.horizontal, 12).padding(.vertical, 8)
                .background(Theme.nexAgentUserBubble, in: Bubble.user)
                .overlay(Bubble.user.strokeBorder(Theme.nexAgentUserBubbleBorder))
        }
    }

    private func sideAssistantCard(item: CliItem, pages: [String]?, pending: Bool) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                AgentByline(engine: side.engine, ts: item.ts)
                if pending {
                    ProgressView().controlSize(.mini)
                }
            }
            MarkdownText(source: item.text, fontSize: 13, pending: pending)
            if let pages, !pages.isEmpty { AgentPageCards(paths: pages) }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
    }

    @ViewBuilder
    private func liveStreamingView(_ item: CliItem?, activityLabel: String? = nil) -> some View {
        if let item {
            switch item.kind {
            case .assistant:
                sideAssistantCard(item: item, pages: nil, pending: true)
            case .tool:
                HStack(spacing: 7) {
                    ProgressView().controlSize(.mini)
                    Text(Self.toolActivityLabel(item))
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .lineLimit(2)
                        .truncationMode(.tail)
                }
                .padding(.horizontal, 10).padding(.vertical, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
            case .thinking:
                let preview = Self.thinkingPreview(item.text)
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.mini)
                        Text("正在思考…")
                            .font(Theme.font(12, weight: .medium))
                            .foregroundStyle(Theme.nexAgentAccent)
                    }
                    if !preview.isEmpty {
                        Text(preview)
                            .font(.caption)
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(2)
                    }
                }
                .padding(.horizontal, 10).padding(.vertical, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
            case .notice:
                Text(item.text)
                    .font(.caption)
                    .foregroundStyle(item.level == .error ? Theme.danger : Theme.nexAgentMuted)
            case .user, .turn:
                EmptyView()
            }
        } else {
            HStack(spacing: 7) {
                ProgressView().controlSize(.mini)
                Text(activityLabel ?? (side.state == .waiting ? "等待处理…" : "执行中…"))
                    .font(Theme.font(12))
                    .foregroundStyle(Theme.nexAgentMuted)
            }
            .padding(.horizontal, 10).padding(.vertical, 8)
        }
    }
}
