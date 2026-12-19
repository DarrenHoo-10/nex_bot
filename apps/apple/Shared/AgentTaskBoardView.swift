import SwiftUI
import NexClientKit

/// Agent area phase 3: Activity overview ("动态") showing Bot dispatches and multi-agent collaboration runs,
/// shared between macOS and iOS.
struct AgentTaskBoardView: View {
    let model: CliAgentsModel
    var storageScope: String? = nil
    let onOpenSession: (CliSessionKey) -> Void
    var onPeekSession: ((CliSessionKey) -> Void)? = nil
    var onOpenSideSession: ((CliSessionKey) -> Void)? = nil
    // Callers may pass actions; otherwise the Agent area injects them (AgentPinnedSessions.swift).
    @Environment(\.agentPeekSession) private var envPeek
    @Environment(\.agentPinSession) private var envPin
    private var peekAction: ((CliSessionKey) -> Void)? { onPeekSession ?? envPeek.map { action in { key in action(key) } } }
    private var pinAction: ((CliSessionKey) -> Void)? { onOpenSideSession ?? envPin.map { action in { key in action(key) } } }

    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var width
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Namespace private var filterSelection
    private var isPhoneLayout: Bool { width != .regular || UIDevice.current.userInterfaceIdiom == .phone }
    #endif

    @State private var tab: CliBoardTab = .open
    @State private var supervisionOpen = false
    @State private var expandedDispatches: Set<String> = []
    @State private var expandedWaiting: Set<String> = []
    @State private var expandedRuns: Set<String> = []
    @State private var snoozedWaiting: [String: CliBoardWaitingSnooze.Entry] = [:]
    @State private var busyWaiting: [String: String] = [:]
    @State private var waitingErrors: [String: String] = [:]
    @State private var confirmingCancelDispatch: CliBoardDispatch?
    @State private var dispatchError: String?
    @State private var acceptingDispatches: Set<String> = []
    #if os(macOS)
    private enum BoardFocusRow: Hashable {
        case waiting(String, CliSessionKey)
        case dispatch(String, CliSessionKey)
        case run(String, CliSessionKey)
        case task(String, String, CliSessionKey)

        var sessionKey: CliSessionKey {
            switch self {
            case .waiting(_, let key), .dispatch(_, let key), .run(_, let key), .task(_, _, let key): key
            }
        }
    }
    @FocusState private var focusedRow: BoardFocusRow?
    #endif

    private func currentLocalMs() -> Int {
        Int(Date().timeIntervalSince1970 * 1000)
    }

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
            #if os(iOS)
            if isPhoneLayout, let board = model.board {
                PhoneTaskList(
                    model: model, board: board, tab: tab, snoozed: snoozedWaiting,
                    busy: busyWaiting, errors: waitingErrors, accepting: acceptingDispatches,
                    open: onOpenSession, peek: peekAction, snooze: snoozeWaiting, restore: restoreWaiting,
                    answer: answerWaiting, accept: acceptDispatch, cancel: { confirmingCancelDispatch = $0 }
                )
                .id(storageScope)
            } else {
                content
            }
            #else
            content
            #endif
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Theme.nexAgentCanvas)
        #if os(iOS)
        .navigationTitle("动态")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if isPhoneLayout {
                ToolbarItem(placement: .principal) {
                    HStack(spacing: 6) {
                        Image(systemName: "waveform.path.ecg")
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(Theme.nexAgentAccent)
                            .accessibilityHidden(true)
                        Text("动态").font(.headline).foregroundStyle(Theme.ink)
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityAddTraits(.isHeader)
                }
            }
            ToolbarItemGroup(placement: .topBarTrailing) {
                if isPhoneLayout {
                    Menu {
                        Button { supervisionOpen = true } label: { Label("自动处理", systemImage: "slider.horizontal.3") }
                        Button { toggleAutomationPause() } label: {
                            Label(model.automationPaused ? "恢复自动处理" : "全部暂停",
                                  systemImage: model.automationPaused ? "play" : "pause")
                        }
                        .disabled(model.automationPauseBusy)
                    } label: {
                        Image(systemName: "ellipsis").chatHitTarget()
                    }
                    .accessibilityLabel("动态设置与自动处理")
                } else {
                    Button("自动处理") { supervisionOpen = true }
                    Button(model.automationPaused ? "恢复" : "全部暂停") { toggleAutomationPause() }
                        .disabled(model.automationPauseBusy)
                }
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
            Button("保留派活", role: .cancel) { confirmingCancelDispatch = nil }
            Button("确认取消", role: .destructive) {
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
        .onAppear {
            model.boardVisible = true
            snoozedWaiting = CliBoardWaitingSnooze.load(scope: storageScope, now: currentLocalMs())
        }
        .onChange(of: storageScope) { _, nextScope in
            snoozedWaiting = CliBoardWaitingSnooze.load(scope: nextScope, now: currentLocalMs())
            expandedWaiting.removeAll()
            expandedDispatches.removeAll()
            expandedRuns.removeAll()
            waitingErrors.removeAll()
            confirmingCancelDispatch = nil
            dispatchError = nil
        }
        .onDisappear { model.boardVisible = false }
    }

    // MARK: - Header

    private var segmentedPicker: some View {
        Picker("动态状态", selection: $tab) {
            ForEach(CliBoardTab.allCases, id: \.self) { item in
                Text(item.label).tag(item)
            }
        }
        .pickerStyle(.segmented)
        .labelsHidden()
    }

    @ViewBuilder private var header: some View {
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
        if isPhoneLayout {
            HStack(spacing: 24) {
                ForEach(CliBoardTab.allCases, id: \.self) { item in
                    let selected = tab == item
                    Button { tab = item } label: {
                        Text(item.label)
                            .font(.subheadline.weight(selected ? .semibold : .medium))
                            .foregroundStyle(selected ? Theme.ink : Theme.muted)
                            .frame(minWidth: 44, minHeight: 44)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .overlay(alignment: .bottom) {
                        if selected {
                            Capsule().fill(Theme.ink).frame(width: 22, height: 2.5)
                                .matchedGeometryEffect(id: "filter", in: filterSelection)
                        }
                    }
                    .accessibilityAddTraits(selected ? .isSelected : [])
                }
                Spacer(minLength: 0)
            }
            .animation(reduceMotion ? nil : .snappy(duration: 0.2), value: tab)
            .chatFeedback(.selection, trigger: tab)
            .padding(.horizontal, 18)
        } else {
            segmentedPicker
                .frame(maxWidth: 180, minHeight: 44)
                .chatFeedback(.selection, trigger: tab)
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
        }
        #endif
    }

    #if os(macOS)
    private var titleCluster: some View {
        HStack(spacing: 6) {
            Image(systemName: "waveform.path.ecg")
                .font(.system(size: 13.5, weight: .semibold))
                .foregroundStyle(Theme.nexAgentAccent)
                .accessibilityHidden(true)
            Text("动态")
                .font(Theme.font(15, weight: .semibold))
                .foregroundStyle(Theme.nexAgentInk)
        }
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
            let rows = CliBoardRows(board, tab: tab, snoozed: snoozedWaiting, now: currentLocalMs())
            if rows.dispatches.isEmpty && rows.runs.isEmpty && rows.waiting.isEmpty && rows.later.isEmpty {
                VStack(spacing: 8) {
                    Image(systemName: tab == .open ? "waveform.path.ecg" : "clock")
                        .font(.system(size: 24))
                        .foregroundStyle(Theme.nexAgentMuted.opacity(0.7))
                    Text(tab == .open ? "当前没有动态" : "近 24 小时没有结束的任务")
                        .font(Theme.font(13.5))
                        .foregroundStyle(Theme.nexAgentMuted)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .padding(24)
            } else {
                let dispatchByRunId = board.dispatchByTeamRunId()
                ScrollView {
                    VStack(alignment: .leading, spacing: 18) {
                        if !rows.waiting.isEmpty {
                            waitingSection(rows)
                        }
                        if !rows.dispatches.isEmpty {
                            dispatchesSection(rows)
                        }
                        if !rows.runs.isEmpty {
                            runsSection(rows.runs, dispatchByRunId: dispatchByRunId)
                        }
                        if !rows.later.isEmpty {
                            deferredSection(rows.later)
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

    // MARK: - Waiting ("等你处理")

    private enum WaitingButtonTone {
        case primary
        case danger
        case neutral
        case muted
    }

    private func deferredSection(_ items: [CliBoardWaitingItem]) -> some View {
        DisclosureGroup("稍后处理 · \(items.count)") {
            ForEach(items) { item in
                HStack {
                    Text(item.text).lineLimit(2)
                    Spacer()
                    Button("放回") { restoreWaiting(item) }
                }
                .padding(.vertical, 6)
            }
        }
        .font(Theme.font(12.5))
        .foregroundStyle(Theme.nexAgentMuted)
    }

    private func waitingSection(_ rows: CliBoardRows) -> some View {
        let items = rows.waiting
        return VStack(alignment: .leading, spacing: 8) {
            sectionHeader("等你处理", count: items.count)
            VStack(spacing: 0) {
                ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
                    if let dispatch = rows.decisionDispatches[item.id] {
                        dispatchRow(dispatch, runs: rows.linkedRuns[dispatch.id] ?? [], decision: item)
                    } else {
                        waitingRow(item)
                    }
                    if index < items.count - 1 {
                        Divider().overlay(Theme.nexAgentBorder)
                    }
                }
            }
            .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.nexAgentBorder))
        }
    }

    private func waitingRow(_ item: CliBoardWaitingItem) -> some View {
        let expanded = expandedWaiting.contains(item.id)
        let detail = item.requestId.flatMap { model.permissionDetail(item.sessionKey, $0) }
        let titleText = waitingTitle(for: item)
        let relative = CliBoard.relativeTime(item.since, now: nowMs)
        let busyKey = busyWaiting[item.id]
        let isBusy = busyKey != nil
        let errorText = waitingErrors[item.id]

        return VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .top, spacing: 10) {
                Button { onOpenSession(item.sessionKey) } label: {
                    HStack(alignment: .top, spacing: 10) {
                        Circle()
                            .fill(item.kind == .error ? Theme.danger : Theme.approval)
                            .frame(width: 8, height: 8)
                            .padding(.top, 5)
                            .accessibilityLabel(item.kindLabel)
                        VStack(alignment: .leading, spacing: 3) {
                            HStack(spacing: 6) {
                                Text(titleText)
                                    .font(Theme.font(13.5, weight: .semibold))
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .lineLimit(1)
                                Text(item.kindLabel)
                                    .font(Theme.font(10.5, weight: .semibold))
                                    .foregroundStyle(item.kind == .error ? Theme.danger : Theme.approval)
                                    .padding(.horizontal, 6)
                                    .padding(.vertical, 2)
                                    .background(
                                        (item.kind == .error ? Theme.danger.opacity(0.12) : Theme.approvalSoft),
                                        in: Capsule()
                                    )
                                Spacer(minLength: 4)
                                if !relative.isEmpty {
                                    Text(relative)
                                        .font(Theme.font(11.5))
                                        .foregroundStyle(Theme.nexAgentMuted)
                                        .monospacedDigit()
                                }
                            }
                            Text(item.text)
                                .font(Theme.font(12.5))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .lineLimit(expanded ? nil : 1)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        Spacer(minLength: 4)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                #if os(macOS)
                .focusable()
                .focusEffectDisabled()
                .focused($focusedRow, equals: .waiting(item.id, item.sessionKey))
                #endif

                Button {
                    withAnimation(.easeOut(duration: 0.16)) {
                        if expanded { expandedWaiting.remove(item.id) }
                        else { expandedWaiting.insert(item.id) }
                    }
                } label: {
                    Image(systemName: expanded ? "chevron.down" : "chevron.right")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(expanded ? "收起内容" : "展开内容")
            }

            if expanded, item.isPermissionRequest, let detail {
                Text(detail).font(.caption.monospaced()).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: 6) {
                if item.isPermissionRequest && detail != nil && !expanded {
                    waitingActionButton("查看详情", tone: .neutral) { expandedWaiting.insert(item.id) }
                } else if item.isPermissionRequest && detail != nil {
                    waitingActionButton(busyKey == "allow" ? "允许中…" : "允许", tone: .primary, disabled: isBusy) {
                        answerWaiting(item, decision: .allow, busyKey: "allow")
                    }
                    waitingActionButton(busyKey == "deny" ? "拒绝中…" : "拒绝", tone: .danger, disabled: isBusy) {
                        answerWaiting(item, decision: .deny, busyKey: "deny")
                    }
                } else if item.isSingleChoiceQuestion, let question = item.question {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 6) {
                            ForEach(Array(item.options.enumerated()), id: \.offset) { _, option in
                                waitingActionButton(busyKey == option ? "提交中…" : option, tone: .neutral, disabled: isBusy) {
                                    answerWaiting(item, decision: .allow, answers: [question: option], busyKey: option)
                                }
                            }
                        }
                    }
                } else if item.kind == .error {
                    waitingActionButton("打开", tone: .neutral) {
                        onOpenSession(item.sessionKey)
                    }
                } else {
                    waitingActionButton(item.isSecretRequest || item.isPermissionRequest ? "去处理" : "去回复", tone: .neutral) {
                        onOpenSession(item.sessionKey)
                    }
                }

                waitingActionButton("稍后", tone: .muted, disabled: isBusy) {
                    snoozeWaiting(item)
                }
            }
            .padding(.leading, 18)

            if let errorText, !errorText.isEmpty {
                Text(errorText)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.danger)
                    .padding(.leading, 18)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 11)
        .modifier(SessionContextMenu(
            sessionKey: item.sessionKey,
            enabled: hasSessionMenuActions,
            onPeekSession: peekAction,
            onOpenSideSession: pinAction,
            onCancelDispatch: nil
        ))
    }

    private func waitingActionButton(
        _ title: String,
        tone: WaitingButtonTone = .neutral,
        disabled: Bool = false,
        action: @escaping () -> Void
    ) -> some View {
        let fg: Color = switch tone {
        case .primary: Theme.nexAgentAccent
        case .danger: Theme.danger
        case .neutral: Theme.nexAgentInk
        case .muted: Theme.nexAgentMuted
        }
        let bg: Color = switch tone {
        case .primary: Theme.nexAgentSoft
        case .danger: Theme.nexAgentSurface
        case .neutral: Theme.nexAgentInset
        case .muted: Color.clear
        }
        let stroke: Color = switch tone {
        case .primary: Theme.nexAgentAccent.opacity(0.45)
        case .danger: Theme.danger.opacity(0.4)
        case .neutral: Theme.nexAgentBorder
        case .muted: Color.clear
        }
        return Button(action: action) {
            Text(title)
                .font(Theme.font(11.5, weight: tone == .primary ? .semibold : .medium))
                .foregroundStyle(fg)
                .lineLimit(1)
                .padding(.horizontal, 9)
                .padding(.vertical, 4)
                .background(bg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(stroke))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .opacity(disabled ? 0.5 : 1)
    }

    private func waitingTitle(for item: CliBoardWaitingItem) -> String {
        if let title = sessionTitle(for: item.sessionKey), !title.isEmpty {
            return title
        }
        let fallback = item.sessionTitle.trimmingCharacters(in: .whitespacesAndNewlines)
        return fallback.isEmpty ? "会话" : fallback
    }

    private func snoozeWaiting(_ item: CliBoardWaitingItem) {
        let now = currentLocalMs()
        let next = CliBoardWaitingSnooze.snooze(item, in: snoozedWaiting, now: now)
        snoozedWaiting = next
        CliBoardWaitingSnooze.save(next, scope: storageScope, now: now)
    }

    private func restoreWaiting(_ item: CliBoardWaitingItem) {
        snoozedWaiting.removeValue(forKey: item.id)
        CliBoardWaitingSnooze.save(snoozedWaiting, scope: storageScope, now: currentLocalMs())
    }

    private func answerWaiting(
        _ item: CliBoardWaitingItem,
        decision: CliDecision,
        answers: [String: String]? = nil,
        busyKey: String
    ) {
        guard let requestId = item.requestId, busyWaiting[item.id] == nil else { return }
        busyWaiting[item.id] = busyKey
        waitingErrors[item.id] = nil
        Task {
            do {
                try await model.answerBoardRequest(
                    sessionKey: item.sessionKey,
                    requestId: requestId,
                    decision: decision,
                    answers: answers
                )
            } catch {
                waitingErrors[item.id] = CliAgentsModel.answerErrorText(error)
                if CoreError.wrap(error).code == "not_found" {
                    await model.refreshBoard()
                }
            }
            busyWaiting[item.id] = nil
        }
    }

    // MARK: - Dispatches ("派活")

    private func acceptDispatch(_ dispatch: CliBoardDispatch) {
        guard dispatch.status == .needsUser, acceptingDispatches.insert(dispatch.id).inserted else { return }
        dispatchError = nil
        Task {
            defer { acceptingDispatches.remove(dispatch.id) }
            do { try await model.acceptDispatch(id: dispatch.id) }
            catch { dispatchError = CliErrorText.text(for: error, fallback: "验收派活失败") }
        }
    }

    private func dispatchesSection(_ rows: CliBoardRows) -> some View {
        let dispatches = rows.dispatches
        return VStack(alignment: .leading, spacing: 8) {
            sectionHeader("派活", count: dispatches.count)
            VStack(spacing: 0) {
                ForEach(Array(dispatches.enumerated()), id: \.element.id) { index, dispatch in
                    dispatchRow(dispatch, runs: rows.linkedRuns[dispatch.id] ?? [])
                    if index < dispatches.count - 1 {
                        Divider().overlay(Theme.nexAgentBorder)
                    }
                }
            }
            .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.nexAgentBorder))
        }
    }

    private func dispatchRow(
        _ dispatch: CliBoardDispatch, runs: [CliBoardRun], decision: CliBoardWaitingItem? = nil
    ) -> some View {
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
                                .lineLimit(expanded ? nil : 2)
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
                            if dispatch.status == .needsUser, let question = dispatch.question ?? decision?.text, !question.isEmpty, question != titleText {
                                Text(question)
                                    .font(Theme.font(12.5))
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .lineLimit(expanded ? nil : 2)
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

                if !dispatch.doneWhen.isEmpty || !runs.isEmpty || decision != nil {
                    Button {
                        withAnimation(.easeOut(duration: 0.16)) {
                            if expanded { expandedDispatches.remove(dispatch.id) }
                            else { expandedDispatches.insert(dispatch.id) }
                        }
                    } label: {
                        HStack(spacing: 3) {
                            Text(runs.isEmpty && decision == nil ? "完成标准" : "详情")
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
                    if let decision {
                        dispatchButton("去回复", color: Theme.nexAgentInk) { onOpenSession(decision.sessionKey) }
                        dispatchButton("稍后", color: Theme.nexAgentMuted) { snoozeWaiting(decision) }
                    }
                    dispatchButton("算完成", color: Theme.nexAgentAccent) {
                        acceptDispatch(dispatch)
                    }
                    dispatchButton("取消这一单", color: Theme.nexAgentMuted) { confirmingCancelDispatch = dispatch }
                }
                .padding(.leading, 18)
                .disabled(acceptingDispatches.contains(dispatch.id))
            }

            if expanded {
                ForEach(runs) { run in
                    VStack(alignment: .leading, spacing: 6) {
                        let title = run.title == dispatch.title ? "协作" : run.title
                        Text([title, run.activityLabel, run.resultLine].compactMap { $0 }.joined(separator: " · "))
                            .font(Theme.font(12, weight: .medium))
                            .foregroundStyle(run.hasObstacles ? Theme.nexAgentWarn : Theme.nexAgentInk)
                        if let held = run.heldCount, held > 0 {
                            Text("\(held) 条协作消息待投递").font(.caption).foregroundStyle(Theme.approval)
                        }
                        runDetails(run)
                    }
                    .padding(.leading, 18)
                }
            } else if let run = runs.first(where: \.hasObstacles) ?? runs.first {
                let result = [run.activityLabel, run.resultLine].compactMap { $0 }.joined(separator: " · ")
                Text(runs.count == 1 ? "协作 · \(result)" : "协作 \(runs.count) · \(result)")
                    .font(Theme.font(12))
                    .foregroundStyle(run.hasObstacles ? Theme.nexAgentWarn : Theme.nexAgentMuted)
                    .padding(.leading, 18)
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
        if let title = sessionTitle(for: dispatch.sessionKey), !title.isEmpty, title != dispatch.title { parts.append(title) }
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

    @ViewBuilder private func runDetails(_ run: CliBoardRun) -> some View {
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

        if !run.isLive, let summary = run.summary, !summary.isEmpty, summary != run.title {
            Divider().overlay(Theme.nexAgentBorder)
            Text(summary)
                .font(Theme.font(12))
                .foregroundStyle(Theme.nexAgentInk)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
        }
    }

    private func runCard(_ run: CliBoardRun, drivingDispatch: CliBoardDispatch?) -> some View {
        let expanded = expandedRuns.contains(run.id)
        let rawLeadName = sessionTitle(for: run.leadKey)
        let sameLeadTitle = rawLeadName == run.shortTitle || rawLeadName?.trimmingCharacters(in: .whitespacesAndNewlines) == run.title.trimmingCharacters(in: .whitespacesAndNewlines)
        let leadName = (rawLeadName == nil || sameLeadTitle) ? "主会话" : rawLeadName!
        let relative = CliBoard.relativeTime(run.finishedAt ?? run.updatedAt, now: nowMs)
        let resultText = run.resultLine ?? ""
        let showLiveBar = run.isLive && !run.tasks.isEmpty
        let briefSummary = expanded ? nil : run.activityBrief

        return VStack(alignment: .leading, spacing: 0) {
            Button {
                withAnimation(.easeOut(duration: 0.16)) {
                    if expanded { expandedRuns.remove(run.id) }
                    else { expandedRuns.insert(run.id) }
                }
            } label: {
                VStack(alignment: .leading, spacing: 5) {
                    HStack(alignment: .top, spacing: 8) {
                        Text(expanded ? run.title : (run.shortTitle ?? run.title))
                            .font(Theme.font(13.5, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(expanded ? nil : 2)
                            .fixedSize(horizontal: false, vertical: true)
                            .multilineTextAlignment(.leading)
                        Spacer(minLength: 6)
                        HStack(spacing: 6) {
                            teamStatusPill(run.activityLabel, tone: runActivityTone(run))
                            Image(systemName: expanded ? "chevron.down" : "chevron.right")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 14)
                                .accessibilityHidden(true)
                        }
                        .padding(.top, 1)
                    }

                    if !resultText.isEmpty {
                        Text(resultText)
                            .font(Theme.font(12).monospacedDigit())
                            .foregroundStyle(run.hasObstacles ? Theme.nexAgentWarn : Theme.nexAgentMuted)
                            .lineLimit(2)
                            .fixedSize(horizontal: false, vertical: true)
                    }

                    if showLiveBar {
                        let complete = run.succeededCount
                        let total = run.tasks.count
                        ProgressView(value: Double(complete), total: Double(total))
                            .tint(run.hasObstacles ? Theme.nexAgentWarn : (complete == total ? Theme.success : Theme.nexAgentAccent))
                            .accessibilityHidden(true)
                    }

                    if let briefSummary {
                        Text(briefSummary)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(2)
                            .fixedSize(horizontal: false, vertical: true)
                    }

                    HStack(spacing: 4) {
                        LucideIcon(glyph: .network, size: 11)
                        Text(leadName == run.title ? "主会话" : leadName)
                            .lineLimit(1)
                        if let held = run.heldCount, held > 0 {
                            Text("·")
                            Text("\(held) 条协作消息待投递")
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
                        let sameTitle = driving.title.trimmingCharacters(in: .whitespacesAndNewlines) == run.title.trimmingCharacters(in: .whitespacesAndNewlines)
                        let origin = (driving.title.isEmpty || sameTitle)
                            ? "来自 \(driving.botName) 派活"
                            : "来自 \(driving.botName) 派活「\(driving.title)」"
                        Text(origin)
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
            .accessibilityValue(expanded ? "已展开" : "已收起")
            .accessibilityHint(expanded ? "收起详情" : "展开查看详情与子任务")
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

            if expanded {
                runDetails(run)

                Divider().overlay(Theme.nexAgentBorder)
                HStack(spacing: 12) {
                    Button { onOpenSession(run.leadKey) } label: {
                        Label("打开主会话", systemImage: "arrow.up.right")
                            .font(Theme.font(12, weight: .medium))
                            .foregroundStyle(Theme.nexAgentAccent)
                            .padding(.vertical, 3)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    if let peekAction {
                        Button { peekAction(run.leadKey) } label: {
                            Label("速览", systemImage: "eye")
                                .font(Theme.font(12, weight: .medium))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .padding(.vertical, 3)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                    #if os(macOS)
                    if let pinAction {
                        Button { pinAction(run.leadKey) } label: {
                            Label("在右侧打开", systemImage: "sidebar.right")
                                .font(Theme.font(12, weight: .medium))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .padding(.vertical, 3)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                    #endif
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 7)
            }
        }
        .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
    }

    @ViewBuilder
    private func taskRow(_ task: CliBoardTask, in run: CliBoardRun) -> some View {
        let rowBody = VStack(alignment: .leading, spacing: 3) {
            HStack(alignment: .top, spacing: 8) {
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
                    .padding(.top, 1)
                    .accessibilityLabel(task.status.label)
                Text(task.title)
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
                    .multilineTextAlignment(.leading)
                Spacer(minLength: 6)
                taskAssignee(task)
            }

            if task.sessionKey == nil && (task.status == .failed || task.status == .blocked) {
                Text("未关联会话")
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .padding(.leading, 24)
            }
            if let waiting = run.waitingText(for: task) {
                Text(waiting)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .lineLimit(2)
                    .padding(.leading, 24)
            } else if (task.status == .failed || task.status == .blocked), let note = task.note, !note.isEmpty {
                Text(note)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.danger)
                    .lineLimit(3)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.leading, 24)
            } else if let note = task.note, !note.isEmpty {
                Text(note)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .lineLimit(2)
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

    private func runActivityTone(_ run: CliBoardRun) -> TeamStatusTone {
        switch run.status {
        case .active:
            return run.hasObstacles ? .waiting : .running
        case .paused:
            return .paused
        case .finished:
            if run.hasObstacles { return .waiting }
            return run.allSucceeded ? .reported : .stopped
        case .cancelled:
            return .stopped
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
            if tab == .ended {
                Spacer()
                Text("近 24 小时").font(.caption).foregroundStyle(Theme.nexAgentMuted)
            }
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
