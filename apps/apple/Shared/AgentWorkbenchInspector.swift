#if os(macOS)
import AppKit
#endif
import SwiftUI
import NexClientKit

/// Right-hand inspector tabs of the NexAgent workbench: Git workspace info, session notes/annotations, and side chats.
enum AgentWorkbenchTab: String, CaseIterable, Identifiable {
    case git = "信息"
    case notes = "笔记"
    case sideChats = "侧聊"
    case execution = "执行详情"
    var id: String { rawValue }
    var icon: String {
        switch self {
        case .git: "arrow.triangle.branch"
        case .notes: "note.text"
        case .sideChats: "bubble.left.and.bubble.right"
        case .execution: "clock.arrow.circlepath"
        }
    }
}

/// Draft pre-filled when the user clicks "记笔记" on a reply in the transcript.
struct AgentNoteDraft: Equatable {
    var messageId: String
    var quote: String
}

/// Collapsible right-hand inspector for a NexAgent session (Git status & live activity, notes/annotations, and side chats).
struct AgentWorkbenchInspector: View {
    let model: CliAgentsModel
    let session: CliSession
    @Binding var tab: AgentWorkbenchTab
    @Binding var noteDraft: AgentNoteDraft?
    @Binding var notes: [CliNote]
    @Binding var sideChatPrefill: String?
    var onNoteSaved: () -> Void = {}
    var executionTarget: CliAgentsModel.ExecutionTarget? = nil
    var onOpenTerminal: (() -> Void)? = nil
    let onClose: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 6) {
                ForEach(AgentWorkbenchTab.allCases.filter { $0 != .execution || executionTarget != nil }) { item in
                    Button { tab = item } label: {
                        HStack(spacing: 4) {
                            Image(systemName: item.icon).font(.system(size: 11))
                            Text(item.rawValue).font(Theme.font(12, weight: tab == item ? .semibold : .regular))
                            if item == .notes && !notes.isEmpty {
                                Text("\(notes.count)").font(Theme.font(10, weight: .semibold))
                                    .foregroundStyle(Theme.nexAgentAccent)
                            }
                        }
                        .padding(.horizontal, 8).padding(.vertical, 5)
                        .foregroundStyle(tab == item ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                        .background(tab == item ? Theme.nexAgentSoft : .clear, in: RoundedRectangle(cornerRadius: 7))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
                Spacer()
                Button(action: onClose) {
                    Image(systemName: "xmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 24, height: 24).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("关闭面板")
            }
            .padding(.horizontal, 12).padding(.vertical, 10)
            .background(Theme.nexAgentSurface)
            Divider().overlay(Theme.nexAgentBorder)

            Group {
                switch tab {
                case .git:
                    AgentGitInfoPane(model: model, session: session, onOpenTerminal: onOpenTerminal)
                case .notes:
                    AgentNotesPane(model: model, session: session, draft: $noteDraft, notes: $notes, onSaved: onNoteSaved)
                case .sideChats:
                    AgentSideChatsPane(model: model, session: session, prefill: $sideChatPrefill)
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

// MARK: - Git Info & Live Activity Pane

private struct AgentGitInfoPane: View {
    let model: CliAgentsModel
    let session: CliSession
    var onOpenTerminal: (() -> Void)? = nil
    @State private var summary: CliSessionSummary?
    private struct SummaryQuery: Equatable { let key: String; let revision: Int }
    @State private var summaryKey: String?
    @State private var git: CliGitInfo?
    @State private var loading = false
    @State private var error = ""
    @State private var filesExpanded = true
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
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                if let summary, summaryKey == session.key {
                    VStack(alignment:.leading,spacing:5) {
                        Text("会话摘要").font(.subheadline.bold())
                        Text(summary.lines.joined(separator:"\n")).font(.caption)
                    }.frame(maxWidth:.infinity,alignment:.leading).padding(10)
                        .background(Theme.nexAgentSurface, in:RoundedRectangle(cornerRadius:10))
                }
                if CliSessions.canAttach(session), let onOpenTerminal {
                    Button(action: onOpenTerminal) {
                        HStack(spacing: 7) {
                            Image(systemName: "terminal").font(.system(size: 13, weight: .semibold))
                            Text("打开远程终端").font(Theme.font(13, weight: .semibold))
                            Spacer()
                            Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold)).opacity(0.7)
                        }
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 12).padding(.vertical, 9)
                        .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentAccent.opacity(0.32)))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }

                HStack {
                    Label("Git 工作区", systemImage: "arrow.triangle.branch")
                        .font(Theme.font(13, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentInk)
                    Spacer()
                    Button { Task { await load() } } label: {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.nexAgentMuted)
                    }
                    .buttonStyle(.plain)
                    .disabled(loading)
                    .help("刷新 Git 状态")
                }

                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 6) {
                        Text("设备").font(.caption).foregroundStyle(Theme.nexAgentMuted).frame(width: 56, alignment: .leading)
                        Circle()
                            .fill(deviceOnline ? Theme.success : Theme.offline)
                            .frame(width: 7, height: 7)
                        Text(deviceName.isEmpty ? "—" : deviceName)
                            .font(Theme.font(12.5, weight: .medium))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .help(deviceName)
                        if !deviceOnline {
                            Text("离线")
                                .font(.caption)
                                .foregroundStyle(Theme.nexAgentMuted)
                        }
                        Spacer(minLength: 0)
                    }
                    infoRow(label: "运行工具", value: agentName(session.engine))
                    infoRow(label: "目录", value: CliSessions.folderLabel(session.cwd), help: session.cwd)
                    HStack(spacing: 6) {
                        Text("分支").font(.caption).foregroundStyle(Theme.nexAgentMuted).frame(width: 56, alignment: .leading)
                        Text(branchName).font(Theme.font(12.5, weight: .medium)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                        if let head = git?.head, !head.isEmpty {
                            Text(head).font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .padding(.horizontal, 5).padding(.vertical, 1)
                                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 4))
                        }
                    }
                    infoRow(label: "工作树", value: worktreeLabel, help: git?.worktree ?? session.cwd)
                }
                .padding(10)
                .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10))
                .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Theme.nexAgentBorder))

                if loading {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text("正在读取 Git 状态…").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                    }
                } else if !error.isEmpty {
                    Text(error).font(.caption).foregroundStyle(Theme.nexAgentMuted)
                } else if let git {
                    VStack(alignment: .leading, spacing: 6) {
                        Button { filesExpanded.toggle() } label: {
                            HStack(spacing: 6) {
                                Image(systemName: filesExpanded ? "chevron.down" : "chevron.right").font(.system(size: 9, weight: .semibold))
                                Text("更改").font(Theme.font(12.5, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                                Text("\(git.files.count) 个文件").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                                Spacer()
                                if let added = git.added { Text("+\(added)").font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.success) }
                                if let removed = git.removed { Text("−\(removed)").font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.danger) }
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)

                        if filesExpanded {
                            if git.files.isEmpty {
                                Text("工作树干净").font(.caption).foregroundStyle(Theme.nexAgentMuted).padding(.top, 2)
                            } else {
                                VStack(alignment: .leading, spacing: 4) {
                                    ForEach(git.files, id: \.self) { file in
                                        // Git lists paths from the top of the working tree
                                        let resolvedPath = CliFileRefs.resolve(base: git.worktree ?? session.cwd, path: file)
                                        Button { openFile?.open(CliFileRef(path: resolvedPath)) } label: {
                                            Text(file)
                                                .font(.system(size: 11.5, design: .monospaced))
                                                .foregroundStyle(Theme.nexAgentInk)
                                                .lineLimit(1)
                                                .truncationMode(.middle)
                                                .frame(maxWidth: .infinity, alignment: .leading)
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
                                .padding(.top, 4)
                            }
                        }
                    }
                    .padding(10)
                    .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10))
                    .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Theme.nexAgentBorder))
                }

                let visibleActivity = activity
                if !visibleActivity.todos.isEmpty {
                    activityCard(title: "待办", symbol: "checklist", entries: visibleActivity.todos)
                }
                if !visibleActivity.agents.isEmpty {
                    activityCard(title: "子代理", symbol: "person.2", entries: visibleActivity.agents)
                }
                if !visibleActivity.jobs.isEmpty {
                    activityCard(title: "后台任务", symbol: "bolt.horizontal", entries: visibleActivity.jobs)
                }
            }
            .padding(12)
        }
        .task(id: session.key) { await load() }
        .onChange(of: latestActivity, initial: true) { _, query in watchActivity(query) }
        .onDisappear { watchActivity(nil) }
        .task(id: SummaryQuery(key:session.key, revision:model.summarySettingsRevision)) {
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

    private func activityCard(title: String, symbol: String, entries: [CliSessionActivity.Entry]) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Label("\(title) (\(entries.count))", systemImage: symbol)
                .font(Theme.font(12.5, weight: .semibold))
                .foregroundStyle(Theme.nexAgentInk)
            ForEach(entries) { entry in
                HStack(alignment: .top, spacing: 6) {
                    if entry.state == "已完成" {
                        ZStack {
                            Circle().fill(Theme.done)
                            Image(systemName: "checkmark")
                                .font(.system(size: 8, weight: .semibold))
                                .foregroundStyle(Theme.onDone)
                        }
                        .frame(width: 14, height: 14)
                        .padding(.top, 1)
                    }
                    Text(entry.title)
                        .font(.caption)
                        .foregroundStyle(entry.state == "已完成" ? Theme.nexAgentMuted : Theme.nexAgentInk)
                        .strikethrough(entry.state == "已完成")
                        .lineLimit(2)
                    Spacer(minLength: 4)
                    Text(entry.state)
                        .font(Theme.font(10, weight: .medium))
                        .foregroundStyle(entry.state == "失败" ? Theme.danger : entry.state == "已完成" ? Theme.nexAgentMuted : Theme.nexAgentAccent)
                        .padding(.horizontal, 6).padding(.vertical, 1.5)
                        .background((entry.state == "失败" ? Theme.danger : entry.state == "已完成" ? Theme.nexAgentMuted : Theme.nexAgentAccent).opacity(0.12), in: Capsule())
                }
            }
        }
        .padding(10)
        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Theme.nexAgentBorder))
    }

    private func infoRow(label: String, value: String, help: String? = nil) -> some View {
        HStack(spacing: 6) {
            Text(label).font(.caption).foregroundStyle(Theme.nexAgentMuted).frame(width: 56, alignment: .leading)
            Text(value).font(Theme.font(12.5, weight: .medium)).foregroundStyle(Theme.nexAgentInk).lineLimit(1).truncationMode(.middle)
                .help(help ?? value)
            Spacer(minLength: 0)
        }
    }

    private func load() async {
        loading = true; error = ""
        defer { loading = false }
        do {
            let result = try await model.gitInfo(for: session.key)
            if result.source == "none" {
                git = nil; error = "当前目录没有 Git 信息"
            } else if result.source == "failed" {
                git = nil; error = result.error ?? "Git 状态读取失败"
            } else {
                git = result
            }
        } catch {
            git = nil; self.error = CliErrorText.text(for: error, fallback: "Git 状态读取失败")
        }
    }
}

// MARK: - Notes / Annotations Pane

private struct AgentNotesPane: View {
    let model: CliAgentsModel
    let session: CliSession
    @Binding var draft: AgentNoteDraft?
    @Binding var notes: [CliNote]
    let onSaved: () -> Void

    @State private var loading = false
    @State private var error = ""
    @State private var newQuote = ""
    @State private var newBody = ""
    @State private var newMessageId = ""
    @State private var pendingNote: (id: String, messageId: String, quote: String, body: String)?
    @State private var saving = false
    @State private var editing: CliNote?
    @State private var editBody = ""
    @State private var conflictRemoteBody: String?

    private var latestRealMessage: CliItem? {
        model.transcript(session.key).items.last { ($0.kind == .assistant || $0.kind == .user) && !$0.id.isEmpty }
    }

    private var effectiveMessageId: String {
        if !newMessageId.isEmpty { return newMessageId }
        return latestRealMessage?.id ?? ""
    }

    private var canSaveNew: Bool {
        !saving
            && !effectiveMessageId.isEmpty
            && !newQuote.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && !newBody.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    if !error.isEmpty {
                        Text(error).font(.caption).foregroundStyle(Theme.danger)
                    }
                    if loading && notes.isEmpty {
                        ProgressView().frame(maxWidth: .infinity).padding(.top, 20)
                    } else if notes.isEmpty {
                        Text("还没有会话笔记，请在回复下方点击「记笔记」或填写引用内容后保存；保存的笔记会自动附带在下次发送中。")
                            .font(.caption).foregroundStyle(Theme.nexAgentMuted)
                            .padding(.top, 12)
                    } else {
                        ForEach(Array(notes.enumerated()), id: \.element.id) { index, note in
                            noteCard(note, index: index + 1)
                        }
                    }
                }
                .padding(12)
            }

            Divider().overlay(Theme.nexAgentBorder)

            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    TextField("引用片段（必填，或在消息上点「记笔记」自动带入）", text: $newQuote)
                        .textFieldStyle(.plain)
                        .font(.caption)
                    if !newQuote.isEmpty {
                        Button { newQuote = ""; newMessageId = "" } label: {
                            Image(systemName: "xmark.circle.fill").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                        }.buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 8).padding(.vertical, 5)
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 6))

                TextField("添加批注或笔记…", text: $newBody, axis: .vertical)
                    .textFieldStyle(.plain)
                    .font(Theme.font(12.5))
                    .lineLimit(2...5)
                    .onSubmit { if canSaveNew { Task { await saveNew() } } }
                    .padding(8)
                    .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 8))
                    .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Theme.nexAgentBorder))

                HStack {
                    if effectiveMessageId.isEmpty {
                        Text("暂无可批注的对话消息").font(.caption2).foregroundStyle(Theme.nexAgentMuted)
                    }
                    Spacer()
                    Button(saving ? "保存中…" : "保存笔记") { Task { await saveNew() } }
                        .buttonStyle(.borderedProminent)
                        .tint(Theme.brand)
                        .controlSize(.small)
                        .disabled(!canSaveNew)
                }
            }
            .padding(12)
            .background(Theme.nexAgentSurface)
        }
        .task(id: session.key) { await load() }
        .onChange(of: draft, initial: true) { _, next in
            guard let next else { return }
            newMessageId = next.messageId
            let clean = next.quote.trimmingCharacters(in: .whitespacesAndNewlines)
            newQuote = String(clean.prefix(180))
            draft = nil
        }
    }

    private func noteCard(_ note: CliNote, index: Int) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Text("\(index).")
                .font(Theme.font(12.5, weight: .semibold).monospacedDigit())
                .foregroundStyle(Color(hex: 0x0B84FF))
                .frame(minWidth: 18, alignment: .leading)
            VStack(alignment: .leading, spacing: 3) {
                if !note.quote.isEmpty {
                    Text("所选文本:")
                        .font(Theme.font(11.5))
                        .foregroundStyle(Theme.nexAgentMuted)
                    Text(note.quote)
                        .font(Theme.font(13))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(3)
                }
                Text("用户评论:")
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .padding(.top, note.quote.isEmpty ? 0 : 6)
                if editing?.id == note.id {
                    if let remote = conflictRemoteBody {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("远端最新版本：").font(.caption2.weight(.semibold)).foregroundStyle(Theme.approval)
                            Text(remote).font(.caption).foregroundStyle(Theme.nexAgentMuted)
                        }
                        .padding(6)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 6))
                    }
                    TextField("编辑注释", text: $editBody, axis: .vertical)
                        .textFieldStyle(.plain)
                        .font(Theme.font(13))
                        .padding(7)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8))
                    HStack {
                        Spacer()
                        Button("取消") { editing = nil; conflictRemoteBody = nil }.buttonStyle(.plain).font(.caption).foregroundStyle(Theme.nexAgentMuted)
                        Button("保存") { Task { await saveEdit(note) } }
                            .buttonStyle(.borderedProminent).tint(Theme.brand).controlSize(.mini)
                            .disabled(editBody.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                } else {
                    Text(note.body).font(Theme.font(13)).foregroundStyle(Theme.nexAgentInk)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            HStack(spacing: 4) {
                Button {
                    editing = note; editBody = note.body
                } label: { Image(systemName: "pencil").font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted) }
                .buttonStyle(.plain)
                Button {
                    Task { await remove(note) }
                } label: { Image(systemName: "trash").font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted) }
                .buttonStyle(.plain)
            }
        }
        .padding(12)
        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.nexAgentBorder))
    }

    private func load() async {
        loading = true; error = ""
        defer { loading = false }
        do { notes = try await model.notes(for: session.key) }
        catch { self.error = CliErrorText.text(for: error, fallback: "笔记读取失败") }
    }

    private func saveNew() async {
        let rawQuote = newQuote
        let rawBody = newBody
        let quote = rawQuote.trimmingCharacters(in: .whitespacesAndNewlines)
        let body = rawBody.trimmingCharacters(in: .whitespacesAndNewlines)
        let msgId = effectiveMessageId
        guard !saving, !quote.isEmpty, !body.isEmpty, !msgId.isEmpty else { return }
        saving = true; error = ""
        let noteId: String
        if let existing = pendingNote, existing.messageId == msgId, existing.quote == quote, existing.body == body {
            noteId = existing.id
        } else {
            noteId = UUID().uuidString
            pendingNote = (noteId, msgId, quote, body)
        }
        defer { saving = false }
        let nextNum = (notes.map(\.num).max() ?? 0) + 1
        do {
            let saved = try await model.createNote(key: session.key, id: noteId, message: msgId, quote: quote, body: body, num: nextNum)
            if let idx = notes.firstIndex(where: { $0.id == saved.id }) { notes[idx] = saved } else { notes.append(saved) }
            pendingNote = nil
            if saved.quote == quote && saved.body == body {
                let unchanged = newBody == rawBody && newQuote == rawQuote
                if newBody == rawBody { newBody = "" }
                if newQuote == rawQuote { newQuote = ""; newMessageId = "" }
                if unchanged { onSaved() }
            }
        } catch {
            self.error = CliErrorText.text(for: error, fallback: "笔记保存失败")
        }
    }

    private func isConflict(_ error: Error) -> Bool {
        let wrapped = CoreError.wrap(error)
        return wrapped.status == 409 || wrapped.code == "conflict"
    }

    private func saveEdit(_ note: CliNote) async {
        let body = editBody.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !body.isEmpty else { return }
        error = ""
        do {
            let updated = try await model.updateNote(id: note.id, expectedVersion: note.version, body: body)
            if let idx = notes.firstIndex(where: { $0.id == note.id }) { notes[idx] = updated }
            editing = nil
            conflictRemoteBody = nil
        } catch {
            if isConflict(error) {
                if let latest = try? await model.notes(for: session.key) {
                    notes = latest
                    if let remote = latest.first(where: { $0.id == note.id }) {
                        editing = remote
                        conflictRemoteBody = remote.body
                    }
                }
                self.error = "笔记已在其他端更新，请对照上方远端内容后再次保存"
            } else {
                self.error = CliErrorText.text(for: error, fallback: "笔记更新失败")
            }
        }
    }

    private func remove(_ note: CliNote) async {
        error = ""
        do {
            try await model.deleteNote(id: note.id, expectedVersion: note.version)
            notes.removeAll { $0.id == note.id }
            if editing?.id == note.id { editing = nil }
        } catch {
            if isConflict(error) {
                if let latest = try? await model.notes(for: session.key) { notes = latest }
                self.error = "笔记已在其他端更新，已刷新列表，请再次确认删除"
            } else {
                self.error = CliErrorText.text(for: error, fallback: "笔记删除失败")
            }
        }
    }
}

// MARK: - Side Chats Pane

private struct AgentSideChatsPane: View {
    let model: CliAgentsModel
    let session: CliSession
    @Binding var prefill: String?

    @State private var selectedSideKey: CliSessionKey?
    @State private var awaitingNewSideKey: CliSessionKey?
    @State private var pendingCreateRequestId: String?
    @State private var creating = false
    @State private var drafts: [CliSessionKey: String] = [:]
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
                AgentSideChatBody(
                    model: model,
                    side: side,
                    draft: draftBinding,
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
            consumePrefill()
        }
        .onChange(of: prefill) { _, _ in
            consumePrefill()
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

    private func consumePrefill() {
        guard let text = prefill?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty else { return }
        prefill = nil
        Task { await createSide(prefill: text) }
    }

    private func createSide(prefill initialText: String? = nil) async {
        creating = true; error = ""
        let reqId = pendingCreateRequestId ?? UUID().uuidString
        pendingCreateRequestId = reqId
        defer { creating = false }
        do {
            let title = initialText.map { String($0.prefix(24)) } ?? "侧聊"
            let key = try await model.forkWorkbenchSession(session, title: title, kind: .side, requestId: reqId)
            pendingCreateRequestId = nil
            awaitingNewSideKey = key
            selectedSideKey = key
            if let initialText { drafts[key] = initialText }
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
        let ids: (text: String, clientMessageId: String, requestId: String)
        if let existing = pendingSendIds[targetKey], existing.text == text {
            ids = existing
        } else {
            ids = (text, UUID().uuidString, UUID().uuidString)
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
                    pendingSendIds[nextKey] = ids
                    pendingSendIds[oldKey] = nil
                    targetKey = nextKey
                    sendingKey = nextKey
                }
            }
            let result = try await model.sendIdempotent(targetKey, text: text, clientMessageId: ids.clientMessageId, requestId: ids.requestId)
            if result.dispatched || result.enqueued {
                pendingSendIds[targetKey] = nil
                if drafts[targetKey] == raw { drafts[targetKey] = "" }
                selectedSideKey = targetKey
            } else {
                pendingSendIds[targetKey] = nil
                self.error = "发送结果待确认，可重试发送"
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
    @Binding var error: String
    let sending: Bool
    let onSend: () -> Void
    @State private var following = true
    @State private var dismissedRequests: Set<String> = []
    @FocusState private var composerFocused: Bool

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
        let cards = model.shownCards(side.key).filter { !dismissedRequests.contains($0.view.id) }
        let dismissLapsed: () -> Void = {
            for record in cards where model.cardState(record) == .expired {
                dismissedRequests.insert(record.view.id)
            }
        }
        let isEmpty = completedItems.isEmpty && activeUsers.isEmpty && liveItem == nil && !isActiveTurn
        let scrollToken = "\(all.count)|\(all.last?.id ?? "")|\(all.last?.text.count ?? 0)|\(activeTurn?.info.revision ?? "")|\(isActiveTurn)"

        VStack(spacing: 0) {
            ScrollViewReader { proxy in
                ZStack(alignment: .bottomTrailing) {
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 10) {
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
                    }
                    .defaultScrollAnchor(.bottom)
                    .onAppear { following = true; proxy.scrollTo("side-bottom", anchor: .bottom) }
                    .onChange(of: scrollToken) { _, _ in
                        if following { proxy.scrollTo("side-bottom", anchor: .bottom) }
                    }

                    if !following && !isEmpty {
                        Button {
                            following = true
                            withAnimation(.easeOut(duration: 0.2)) { proxy.scrollTo("side-bottom", anchor: .bottom) }
                        } label: {
                            Image(systemName: "arrow.down")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentInk)
                                .frame(width: 30, height: 30)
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
                                onGuidanceError: { error = $0 },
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
                                    dismissedRequests.insert(record.view.id)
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
            if let issue, !sending, !model.hasCompact(side.key) { Text(issue).font(.caption).foregroundStyle(Theme.danger) }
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
        }
        .agentFileLinks(model: model, key: side.key)
        .onAppear { model.openSession(side.key) }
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
