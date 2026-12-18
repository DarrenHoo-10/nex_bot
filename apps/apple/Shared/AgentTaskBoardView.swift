import SwiftUI
import NexClientKit

/// Agent area phase 3: Task overview ("任务") showing Bot dispatches and multi-agent collaboration runs,
/// shared between macOS and iOS.
struct AgentTaskBoardView: View {
    let model: CliAgentsModel
    let onOpenSession: (CliSessionKey) -> Void
    var onPeekSession: ((CliSessionKey) -> Void)? = nil
    var onOpenSideSession: ((CliSessionKey) -> Void)? = nil
    // Callers may pass actions; otherwise the Agent area injects them (AgentPinnedSessions.swift).
    @Environment(\.agentPeekSession) private var envPeek
    @Environment(\.agentPinSession) private var envPin
    private var peekAction: ((CliSessionKey) -> Void)? { onPeekSession ?? envPeek.map { action in { key in action(key) } } }
    private var pinAction: ((CliSessionKey) -> Void)? { onOpenSideSession ?? envPin.map { action in { key in action(key) } } }

    @State private var tab: CliBoardTab = .open
    @State private var supervisionOpen = false
    @State private var expandedDispatches: Set<String> = []
    @State private var confirmingCancelDispatch: CliBoardDispatch?
    @State private var dispatchError: String?
    @State private var acceptingDispatches: Set<String> = []
    #if os(macOS)
    private enum BoardFocusRow: Hashable {
        case dispatch(String, CliSessionKey)
        case run(String, CliSessionKey)
        case task(String, String, CliSessionKey)

        var sessionKey: CliSessionKey {
            switch self {
            case .dispatch(_, let key), .run(_, let key), .task(_, _, let key): key
            }
        }
    }
    @FocusState private var focusedRow: BoardFocusRow?
    #endif

    private var nowMs: Int {
        if let at = model.board?.at, at > 0 { return at }
        return model.now
    }

    private var hasSessionMenuActions: Bool {
        if peekAction != nil { return true }
        #if os(macOS)
        if pinAction != nil { return true }
        #endif
        return false
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider().overlay(Theme.nexAgentBorder)
            if let error = dispatchError ?? model.boardError, !error.isEmpty {
                errorRow(error)
            }
            content
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Theme.nexAgentCanvas)
        #if os(iOS)
        .navigationTitle("任务")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                Button("自动处理") { supervisionOpen = true }
                Button(model.automationPaused ? "恢复" : "全部暂停") {
                    toggleAutomationPause()
                }
                .disabled(model.automationPauseBusy)
            }
        }
        #else
        .agentListKeyboard(
            active: peekAction != nil && focusedRow != nil && confirmingCancelDispatch == nil && !supervisionOpen,
            onSpace: {
                guard let key = focusedRow?.sessionKey, let peekAction else { return false }
                peekAction(key)
                return true
            },
            onEscape: { false }
        )
        #endif
        .sheet(isPresented: $supervisionOpen) {
            AgentSupervisionSheet(model: model)
        }
        .alert(
            "取消派活",
            isPresented: Binding(get: { confirmingCancelDispatch != nil }, set: { if !$0 { confirmingCancelDispatch = nil } }),
            presenting: confirmingCancelDispatch
        ) { target in
            Button("取消", role: .cancel) { confirmingCancelDispatch = nil }
            Button("确认", role: .destructive) {
                confirmingCancelDispatch = nil
                Task {
                    dispatchError = nil
                    do { try await model.cancelDispatch(id: target.id) }
                    catch { dispatchError = CliErrorText.text(for: error, fallback: "取消派活失败") }
                }
            }
        } message: { target in
            let title = target.title.isEmpty ? (sessionTitle(for: target.sessionKey) ?? "当前派活") : target.title
            Text("取消派活「\(title)」？")
        }
        .onAppear { model.boardVisible = true }
        .onDisappear { model.boardVisible = false }
    }

    // MARK: - Header

    private var segmentedPicker: some View {
        Picker("任务状态", selection: $tab) {
            ForEach(CliBoardTab.allCases, id: \.self) { item in
                Text(item.label).tag(item)
            }
        }
        .pickerStyle(.segmented)
        .labelsHidden()
    }

    private var header: some View {
        #if os(macOS)
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 10) {
                titleCluster
                Spacer(minLength: 8)
                segmentedPicker.frame(width: 156)
                supervisionButton
                pauseButton
            }
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) {
                    titleCluster
                    Spacer(minLength: 8)
                    supervisionButton
                    pauseButton
                }
                segmentedPicker.frame(maxWidth: 180)
            }
        }
        .workspaceHeaderRow()
        #else
        HStack(spacing: 10) {
            segmentedPicker
                .frame(maxWidth: 180)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        #endif
    }

    #if os(macOS)
    private var titleCluster: some View {
        Text("任务")
            .font(Theme.font(15, weight: .semibold))
            .foregroundStyle(Theme.nexAgentInk)
    }

    private var supervisionButton: some View {
        Button { supervisionOpen = true } label: {
            Label("自动处理", systemImage: "slider.horizontal.3")
                .font(Theme.font(12, weight: .medium))
                .foregroundStyle(Theme.nexAgentInk)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help("自动处理设置")
    }

    private var pauseButton: some View {
        let paused = model.automationPaused
        return Button { toggleAutomationPause() } label: {
            Text(paused ? "恢复" : "全部暂停")
                .font(Theme.font(12, weight: .medium))
                .foregroundStyle(paused ? Theme.approval : Theme.nexAgentInk)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(paused ? Theme.approval.opacity(0.14) : Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(paused ? Theme.approval.opacity(0.35) : Theme.nexAgentBorder))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(model.automationPauseBusy)
    }
    #endif

    private func toggleAutomationPause() {
        let target = !model.automationPaused
        Task {
            dispatchError = nil
            do { try await model.setAutomationPaused(target) }
            catch { dispatchError = CliErrorText.text(for: error, fallback: target ? "全部暂停失败" : "恢复失败") }
        }
    }

    // MARK: - Error / Body

    private func errorRow(_ text: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.system(size: 12))
                .foregroundStyle(Theme.danger)
            Text(text)
                .font(.caption)
                .foregroundStyle(Theme.danger)
                .lineLimit(2)
            Spacer(minLength: 4)
            Button("重试") {
                dispatchError = nil
                Task { await model.refreshBoard() }
            }
            .font(.caption.weight(.medium))
            .buttonStyle(.plain)
            .foregroundStyle(Theme.nexAgentAccent)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
        .background(Theme.nexAgentInset)
        .overlay(alignment: .bottom) {
            Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)
        }
    }

    @ViewBuilder
    private var content: some View {
        if let board = model.board {
            let section = board.section(for: tab)
            if section.isEmpty {
                VStack(spacing: 8) {
                    Image(systemName: "checklist")
                        .font(.system(size: 24))
                        .foregroundStyle(Theme.nexAgentMuted.opacity(0.7))
                    Text(tab == .open ? "没有进行中的任务" : "24 小时内没有结束的任务")
                        .font(Theme.font(13.5))
                        .foregroundStyle(Theme.nexAgentMuted)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .padding(24)
            } else {
                let dispatchByRunId = board.dispatchByTeamRunId()
                ScrollView {
                    VStack(alignment: .leading, spacing: 18) {
                        if !section.dispatches.isEmpty {
                            dispatchesSection(section.dispatches)
                        }
                        if !section.runs.isEmpty {
                            runsSection(section.runs, dispatchByRunId: dispatchByRunId)
                        }
                    }
                    .frame(maxWidth: 860, alignment: .leading)
                    .padding(16)
                    .frame(maxWidth: .infinity, alignment: .top)
                }
                .refreshable {
                    await model.refreshBoard()
                }
            }
        } else if model.boardError == nil {
            ProgressView()
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            Spacer(minLength: 0)
        }
    }

    // MARK: - Dispatches ("派活")

    private func dispatchesSection(_ dispatches: [CliBoardDispatch]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            sectionHeader("派活", count: dispatches.count)
            VStack(spacing: 0) {
                ForEach(Array(dispatches.enumerated()), id: \.element.id) { index, dispatch in
                    dispatchRow(dispatch)
                    if index < dispatches.count - 1 {
                        Divider().overlay(Theme.nexAgentBorder)
                    }
                }
            }
            .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.nexAgentBorder))
        }
    }

    private func dispatchRow(_ dispatch: CliBoardDispatch) -> some View {
        let expanded = expandedDispatches.contains(dispatch.id)
        let titleText = dispatch.title.isEmpty ? (sessionTitle(for: dispatch.sessionKey) ?? "派活") : dispatch.title
        let subtitle = dispatchSubtitle(dispatch)
        return VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .top, spacing: 10) {
                Button { onOpenSession(dispatch.sessionKey) } label: {
                    HStack(alignment: .top, spacing: 10) {
                        Circle()
                            .fill(dispatchDotColor(dispatch.status))
                            .frame(width: 8, height: 8)
                            .padding(.top, 5)
                            .accessibilityLabel(dispatch.status.label)
                        VStack(alignment: .leading, spacing: 3) {
                            Text(titleText)
                                .font(Theme.font(13.5, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentInk)
                                .lineLimit(1)
                            if !subtitle.isEmpty {
                                Text(subtitle)
                                    .font(Theme.font(12))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                    .lineLimit(1)
                            }
                            ForEach(Array(dispatch.checks.enumerated()), id: \.offset) { _, check in
                                Text(check.label)
                                    .font(Theme.font(12))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            if dispatch.status == .needsUser, let question = dispatch.question, !question.isEmpty {
                                Text(question)
                                    .font(Theme.font(12.5))
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .lineLimit(2)
                                    .fixedSize(horizontal: false, vertical: true)
                                    .padding(.top, 2)
                            }
                        }
                        Spacer(minLength: 4)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                #if os(macOS)
                .focusable()
                .focusEffectDisabled()
                .focused($focusedRow, equals: .dispatch(dispatch.id, dispatch.sessionKey))
                #endif

                if !dispatch.doneWhen.isEmpty {
                    Button {
                        withAnimation(.easeOut(duration: 0.16)) {
                            if expanded { expandedDispatches.remove(dispatch.id) }
                            else { expandedDispatches.insert(dispatch.id) }
                        }
                    } label: {
                        HStack(spacing: 3) {
                            Text("完成标准")
                                .font(Theme.font(11.5, weight: .medium))
                            Image(systemName: expanded ? "chevron.down" : "chevron.right")
                                .font(.system(size: 9.5, weight: .semibold))
                        }
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 3)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .fixedSize()
                    .accessibilityAddTraits(expanded ? .isSelected : [])
                }

                if dispatch.isOpen && dispatch.status != .needsUser {
                    dispatchButton("取消派活", color: Theme.nexAgentMuted) { confirmingCancelDispatch = dispatch }
                }
            }

            if dispatch.status == .needsUser {
                HStack(spacing: 6) {
                    dispatchButton("算完成", color: Theme.nexAgentAccent) {
                        acceptingDispatches.insert(dispatch.id)
                        dispatchError = nil
                        Task {
                            defer { acceptingDispatches.remove(dispatch.id) }
                            do { try await model.acceptDispatch(id: dispatch.id) }
                            catch { dispatchError = CliErrorText.text(for: error, fallback: "验收派活失败") }
                        }
                    }
                    dispatchButton("取消这一单", color: Theme.nexAgentMuted) { confirmingCancelDispatch = dispatch }
                }
                .padding(.leading, 18)
                .disabled(acceptingDispatches.contains(dispatch.id))
            }

            if expanded, !dispatch.doneWhen.isEmpty {
                VStack(alignment: .leading, spacing: 3) {
                    ForEach(Array(dispatch.doneWhen.enumerated()), id: \.offset) { _, item in
                        HStack(alignment: .top, spacing: 6) {
                            Text("•")
                                .font(Theme.font(12))
                                .foregroundStyle(Theme.nexAgentMuted)
                            Text(item)
                                .font(Theme.font(12.5))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
                .padding(.leading, 18)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 11)
        .modifier(SessionContextMenu(
            sessionKey: dispatch.sessionKey,
            enabled: hasSessionMenuActions || dispatch.isOpen,
            onPeekSession: peekAction,
            onOpenSideSession: pinAction,
            onCancelDispatch: dispatch.isOpen ? { confirmingCancelDispatch = dispatch } : nil
        ))
    }

    private func dispatchButton(_ title: String, color: Color, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(Theme.font(11.5, weight: .medium))
                .foregroundStyle(color)
                .padding(.horizontal, 6)
                .padding(.vertical, 3)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .fixedSize()
    }

    private func dispatchSubtitle(_ dispatch: CliBoardDispatch) -> String {
        var parts: [String] = []
        if !dispatch.botName.isEmpty { parts.append(dispatch.botName) }
        if let title = sessionTitle(for: dispatch.sessionKey), !title.isEmpty { parts.append(title) }
        if dispatch.reworkCount > 0 { parts.append("返工 \(dispatch.reworkCount)/2") }
        let relative = CliBoard.relativeTime(dispatch.updatedAt, now: nowMs)
        if !relative.isEmpty { parts.append(relative) }
        return parts.joined(separator: " · ")
    }

    private func dispatchDotColor(_ status: CliBoardDispatchStatus) -> Color {
        switch status {
        case .running: Theme.nexAgentInk
        case .reviewing: Theme.nexAgentMuted
        case .needsUser: Theme.approval
        case .accepted: Theme.success
        case .cancelled: Theme.offline
        }
    }

    // MARK: - Collaboration Runs ("协作")

    private func runsSection(_ runs: [CliBoardRun], dispatchByRunId: [String: CliBoardDispatch]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            sectionHeader("协作", count: runs.count)
            VStack(spacing: 10) {
                ForEach(runs) { run in
                    runCard(run, drivingDispatch: dispatchByRunId[run.id])
                }
            }
        }
    }

    private func runCard(_ run: CliBoardRun, drivingDispatch: CliBoardDispatch?) -> some View {
        let leadName = sessionTitle(for: run.leadKey) ?? "主会话"
        let relative = CliBoard.relativeTime(run.finishedAt ?? run.updatedAt, now: nowMs)
        return VStack(alignment: .leading, spacing: 0) {
            Button { onOpenSession(run.leadKey) } label: {
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 8) {
                        Text(run.title)
                            .font(Theme.font(13.5, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(1)
                        Spacer(minLength: 6)
                        teamStatusPill(run.status.label, tone: runStatusTone(run.status))
                    }
                    HStack(spacing: 4) {
                        LucideIcon(glyph: .network, size: 11)
                        Text(leadName)
                            .lineLimit(1)
                        if let held = run.heldCount, held > 0 {
                            Text("·")
                            Text("\(held) 项等待启动")
                                .foregroundStyle(Theme.approval)
                        }
                        Spacer(minLength: 4)
                        if !relative.isEmpty {
                            Text(relative)
                                .monospacedDigit()
                        }
                    }
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.nexAgentMuted)

                    if let driving = drivingDispatch {
                        Text("来自 \(driving.botName) 派活「\(driving.title)」")
                            .font(Theme.font(11.5))
                            .foregroundStyle(Theme.nexAgentAccent)
                            .lineLimit(1)
                    }
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 11)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            #if os(macOS)
            .focusable()
            .focusEffectDisabled()
            .focused($focusedRow, equals: .run(run.id, run.leadKey))
            #endif
            .modifier(SessionContextMenu(
                sessionKey: run.leadKey,
                enabled: hasSessionMenuActions,
                onPeekSession: peekAction,
                onOpenSideSession: pinAction,
                onCancelDispatch: nil
            ))

            if !run.tasks.isEmpty {
                Divider().overlay(Theme.nexAgentBorder)
                VStack(spacing: 0) {
                    ForEach(Array(run.tasks.enumerated()), id: \.element.id) { index, task in
                        taskRow(task, in: run)
                        if index < run.tasks.count - 1 {
                            Divider().overlay(Theme.nexAgentBorder.opacity(0.6)).padding(.leading, 36)
                        }
                    }
                }
            }

            if !run.isLive, let summary = run.summary, !summary.isEmpty {
                let brief = CliTeamBriefing.buildReportBrief(
                    brief: nil,
                    body: summary,
                    findings: [],
                    isReview: false,
                    outcome: nil
                ).brief
                if !brief.isEmpty {
                    Divider().overlay(Theme.nexAgentBorder)
                    Text(brief)
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .lineLimit(2)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 10)
                }
            }
        }
        .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
    }

    @ViewBuilder
    private func taskRow(_ task: CliBoardTask, in run: CliBoardRun) -> some View {
        let rowBody = VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 8) {
                Group {
                    if task.status == .succeeded {
                        Image(systemName: "checkmark.circle.fill")
                            .symbolRenderingMode(.palette)
                            .foregroundStyle(Theme.onDone, Theme.done)
                    } else {
                        Image(systemName: taskSymbol(task.status))
                            .foregroundStyle(taskColor(task.status))
                    }
                }
                    .font(.system(size: 12.5))
                    .frame(width: 16)
                    .accessibilityLabel(task.status.label)
                Text(task.title)
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                Spacer(minLength: 6)
                taskAssignee(task)
            }

            if let waiting = run.waitingText(for: task) {
                Text(waiting)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .lineLimit(2)
                    .padding(.leading, 24)
            }

            if (task.status == .failed || task.status == .blocked), let note = task.note, !note.isEmpty {
                Text(note)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.danger)
                    .lineLimit(3)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.leading, 24)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .contentShape(Rectangle())

        if let key = task.sessionKey {
            Button { onOpenSession(key) } label: { rowBody }
                .buttonStyle(.plain)
                #if os(macOS)
                .focusable()
                .focusEffectDisabled()
                .focused($focusedRow, equals: .task(run.id, task.id, key))
                #endif
                .modifier(SessionContextMenu(
                    sessionKey: key,
                    enabled: hasSessionMenuActions,
                    onPeekSession: peekAction,
                    onOpenSideSession: pinAction,
                    onCancelDispatch: nil
                ))
        } else {
            rowBody
        }
    }

    @ViewBuilder
    private func taskAssignee(_ task: CliBoardTask) -> some View {
        if let worker = task.workerName, !worker.isEmpty {
            HStack(spacing: 4) {
                if let role = task.role, !role.isEmpty {
                    Text(role)
                        .font(Theme.font(11))
                    Text("·")
                        .font(Theme.font(11))
                }
                Text(worker)
                    .font(.system(size: 11, design: .monospaced))
            }
            .foregroundStyle(Theme.nexAgentMuted)
            .lineLimit(1)
        } else if let role = task.role, !role.isEmpty {
            Text(role)
                .font(Theme.font(11))
                .foregroundStyle(Theme.nexAgentMuted)
                .lineLimit(1)
        }
    }

    private func taskSymbol(_ status: CliBoardTaskStatus) -> String {
        switch status {
        case .waiting: "clock"
        case .ready: "circle"
        case .running: "circle.dotted"
        case .succeeded: "checkmark.circle.fill"
        case .failed: "xmark.circle.fill"
        case .blocked: "nosign"
        case .cancelled: "minus.circle"
        }
    }

    private func taskColor(_ status: CliBoardTaskStatus) -> Color {
        switch status {
        case .waiting, .ready, .cancelled: Theme.nexAgentMuted
        case .running: Theme.nexAgentInk
        case .succeeded: Theme.done
        case .failed, .blocked: Theme.danger
        }
    }

    private func runStatusTone(_ status: CliTeamRunStatus) -> TeamStatusTone {
        switch status {
        case .active: .running
        case .paused: .paused
        case .finished: .reported
        case .cancelled: .stopped
        }
    }

    // MARK: - Helpers

    private func sectionHeader(_ title: String, count: Int) -> some View {
        HStack(spacing: 6) {
            Text(title)
                .font(Theme.font(12, weight: .semibold))
                .foregroundStyle(Theme.nexAgentMuted)
            Text("\(count)")
                .font(.caption)
                .foregroundStyle(Theme.nexAgentMuted)
                .monospacedDigit()
        }
        .padding(.horizontal, 2)
    }

    private func sessionTitle(for key: CliSessionKey) -> String? {
        guard let session = model.displaySessions.first(where: { $0.key == key }) else { return nil }
        let title = model.displayTitle(for: session).trimmingCharacters(in: .whitespacesAndNewlines)
        return title.isEmpty ? nil : title
    }
}

private struct SessionContextMenu: ViewModifier {
    let sessionKey: CliSessionKey
    let enabled: Bool
    let onPeekSession: ((CliSessionKey) -> Void)?
    let onOpenSideSession: ((CliSessionKey) -> Void)?
    var onCancelDispatch: (() -> Void)? = nil

    private var hasSessionItems: Bool {
        #if os(macOS)
        return onPeekSession != nil || onOpenSideSession != nil
        #else
        return onPeekSession != nil
        #endif
    }

    @ViewBuilder
    func body(content: Content) -> some View {
        if enabled {
            content.contextMenu {
                if let onPeekSession {
                    Button { onPeekSession(sessionKey) } label: {
                        Label("速览", systemImage: "eye")
                    }
                }
                #if os(macOS)
                if let onOpenSideSession {
                    Button { onOpenSideSession(sessionKey) } label: {
                        Label("在右侧打开", systemImage: "sidebar.right")
                    }
                }
                #endif
                if let onCancelDispatch {
                    if hasSessionItems {
                        Divider()
                    }
                    Button(role: .destructive) { onCancelDispatch() } label: {
                        Label("取消派活", systemImage: "xmark.circle")
                    }
                }
            }
        } else {
            content
        }
    }
}
