import SwiftUI
import NexClientKit

/// Compact-width reader. The host owns the board subscription and all mutations.
struct PhoneTaskList: View {
    let model: CliAgentsModel
    let board: CliBoard
    let tab: CliBoardTab
    let snoozed: [String: CliBoardWaitingSnooze.Entry]
    let busy: [String: String]
    let errors: [String: String]
    let open: (CliSessionKey) -> Void
    let peek: ((CliSessionKey) -> Void)?
    let snooze: (CliBoardWaitingItem) -> Void
    let restore: (CliBoardWaitingItem) -> Void
    let answer: (CliBoardWaitingItem, CliDecision, [String: String]?, String, CliRequest?) -> Void
    let cancel: (CliBoardDispatch) -> Void

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var showingLater = false
    @Environment(Navigation.self) private var nav
    @Environment(WorkspaceStore.self) private var workspace
    @AccessibilityFocusState private var focusedRow: String?
    @FocusState private var keyboardRow: String?
    @State private var decision: CliBoardDispatch?
    @State private var armedDecision: CliBoardDispatch?

    private var phone: Bool { AgentSessionLayout.isPhone }

    private var currentBoard: CliBoard {
        guard phone else { return board }
        var snapshot = board
        let ready = model.waitingReady
        let live = (nav.inbox.items + nav.inbox.later).filter { item in
            guard ready else { return true }
            let row = item.board
            switch row.kind {
            case .request: return true
            case .error: return model.attention(for: row.sessionKey)?.phase == .error
            case .decide:
                let view = model.attention(for: row.sessionKey)
                return view?.phase == .decide && view?.dispatch?.status == .needsUser && view?.dispatch?.id == row.dispatchId
            }
        }
        // Dispatches are independent of online attention. A different
        // permission can occupy the waiting row for the same session.
        let ids = Set(live.map(\.id))
        // A board snapshot can precede its socket card. Keep that row navigable
        // without authorizing a board summary or reviving a known closed request.
        let unmatched = board.waiting.filter { row in
            guard !ids.contains(row.id) else { return false }
            if model.waitingReady {
                // Ready attention entries have already been merged into live.
                if row.kind == .decide || row.kind == .error || row.id.hasPrefix("waiting:") { return false }
                guard let session = model.session(for: row.sessionKey), session.online, !model.isArchived(session),
                      model.workbenchMeta(for: row.sessionKey)?.archived != true, !model.isDeleted(session) else { return false }
            }
            guard let requestID = row.requestId else { return true }
            return !model.cards(row.sessionKey).contains { $0.id == requestID }
        }
        snapshot.waiting = live.map(\.board) + unmatched
        return snapshot
    }

    var body: some View {
        let rows = CliBoardRows(currentBoard, tab: tab, snoozed: phone ? nav.inbox.snoozed : snoozed, now: Int(Date().timeIntervalSince1970 * 1000))
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                if !rows.waiting.isEmpty {
                    heading("等你处理", count: rows.waiting.count)
                    ForEach(rows.waiting) { item in
                        let dispatch = rows.decisionDispatches[item.id]
                        let linked = dispatch.flatMap { rows.linkedRuns[$0.id] } ?? []
                        if phone {
                            compactRow(item, dispatch: dispatch)
                        } else {
                            waitingRow(item, dispatch: dispatch, runs: linked)
                                .padding(.bottom, 10)
                        }
                    }
                }
                if !rows.dispatches.isEmpty {
                    heading("派活", count: rows.dispatches.count)
                    ForEach(rows.dispatches) { dispatch in
                        dispatchRow(dispatch, runs: rows.linkedRuns[dispatch.id] ?? [])
                        Divider().overlay(Theme.border)
                    }
                }
                if !rows.runs.isEmpty {
                    heading("协作", count: rows.runs.count)
                    ForEach(rows.runs) { run in
                        runRow(run)
                        Divider().overlay(Theme.border)
                    }
                }
                if !rows.later.isEmpty {
                    deferredSection(rows.later)
                } else if rows.waiting.isEmpty && rows.dispatches.isEmpty && rows.runs.isEmpty {
                    ContentUnavailableView {
                        Label(tab == .open ? "暂无进行中的任务" : "近 24 小时没有结束的任务",
                              systemImage: tab == .open ? "checkmark.circle" : "clock")
                    } description: {
                        Text(tab == .open ? "需要你审批、回答的问题和协作进度会出现在这里。" : "这里保留最近一天的派活结果和协作记录。")
                    }
                    .padding(.top, 64)
                }
            }
            .padding(.horizontal, 18)
            .padding(.bottom, 32)
        }
        .id(tab)
        .scrollBounceBehavior(.always)
        .refreshable {
            if phone && model.connected && !model.waitingReady { await model.refresh() }
            await model.refreshBoard()
        }
        .onChange(of: nav.inbox.current == nil) { _, closed in
            if closed, let id = nav.inbox.focus, rows.waiting.contains(where: { $0.id == id }) {
                focusedRow = id
                keyboardRow = id
            }
        }
        .sheet(item: $decision) { dispatch in
            if model.waitingReady, let live = rows.waiting.first(where: { $0.dispatchId == dispatch.id }),
               let current = rows.decisionDispatches[live.id] {
                ScrollView {
                    VStack(alignment: .leading, spacing: 12) {
                        let waiting = nav.inbox.items.first { $0.id == live.id }
                        if let source = waiting?.dispatchSource(workspace) {
                            HStack(spacing: 10) {
                                workspace.avatar(of: source.bot, size: 34, animated: false)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(source.bot.name).font(.subheadline.weight(.semibold))
                                    if !source.title.isEmpty && current.question != nil {
                                        Text(source.title).font(.footnote).foregroundStyle(Theme.muted)
                                    }
                                }.lineLimit(1)
                            }
                        }
                        WaitingHeading(title: current.question ?? current.title)
                        dispatchDetails(current)
                        ForEach(rows.linkedRuns[current.id] ?? []) { linkedRun($0) }
                        dispatchActions(current)
                            .disabled(armedDecision != current)
                            .task(id: current) {
                                armedDecision = nil
                                try? await Task.sleep(for: .milliseconds(500))
                                if !Task.isCancelled { armedDecision = current }
                            }
                        WaitingLinks {
                            if let value = waiting, model.waitingReady {
                                Button("稍后") {
                                    guard nav.inbox.items.contains(value) else { return }
                                    nav.inbox.deferItem(value)
                                    decision = nil
                                }
                            }
                            if let waiting, waiting.dispatchSource(workspace) != nil {
                                Button("打开对话") {
                                    decision = nil
                                    if !nav.openWaitingDispatch(waiting) { open(live.sessionKey) }
                                }
                            } else {
                                Button("打开会话") { decision = nil; open(live.sessionKey) }
                            }
                        }
                    }.padding(18)
                }
                .presentationDetents([.medium, .large])
            }
        }
        .onChange(of: model.waitingReady) { _, ready in if !ready { decision = nil } }
        .onChange(of: rows.waiting) { _, items in
            if let decision, !items.contains(where: { $0.dispatchId == decision.id }) { self.decision = nil }
        }
    }

    private func compactRow(_ row: CliBoardWaitingItem, dispatch: CliBoardDispatch?) -> some View {
        let live = nav.inbox.items.first { $0.id == row.id }
        let name = live?.name(model, workspace) ?? row.sessionTitle
        return Button {
            if let live, live.board.decision != nil, model.waitingReady {
                nav.inbox.show(live, nav: nav, fromBoard: open)
            } else if let dispatch, live != nil, model.waitingReady { armedDecision = nil; decision = dispatch }
            else if let live, model.waitingReady || live.approval != nil { nav.inbox.show(live, nav: nav, fromBoard: open) }
            else { open(row.sessionKey) }
        } label: {
            PhoneWaitingRow(name: name, time: CliBoard.relativeTime(row.since, now: PhoneWaitingInbox.now),
                            line: live?.line ?? row.text, failed: row.kind == .error)
        }
        .chatPress(.row)
        .focused($keyboardRow, equals: row.id)
        .accessibilityFocused($focusedRow, equals: row.id)
        .contextMenu {
            if live?.approval == nil { sessionMenu(row.sessionKey) }
            if let live, live.approval != nil || model.waitingReady {
                Button("稍后") { if nav.inbox.items.contains(live) { nav.inbox.deferItem(live) } }
            }
        }
    }

    private func heading(_ title: String, count: Int) -> some View {
        HStack(spacing: 7) {
            Text(title).font(.headline).foregroundStyle(Theme.ink)
            Text("\(count)").font(.subheadline.monospacedDigit()).foregroundStyle(Theme.muted)
            Spacer()
            if tab == .ended { Text("近 24 小时").font(.caption).foregroundStyle(Theme.muted) }
        }
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isHeader)
        .padding(.top, 20).padding(.bottom, 10)
    }

    private func deferredSection(_ items: [CliBoardWaitingItem]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Button {
                withAnimation(reduceMotion ? nil : .snappy(duration: 0.2)) { showingLater.toggle() }
            } label: {
                HStack {
                    Label("稍后处理 · \(items.count)", systemImage: "clock")
                    Spacer()
                    Image(systemName: "chevron.down").rotationEffect(.degrees(showingLater ? 180 : 0))
                }
                .font(.subheadline.weight(.medium))
                .foregroundStyle(Theme.muted)
                .frame(minHeight: 44).contentShape(Rectangle())
            }
            .chatPress(.row)
            .accessibilityValue(showingLater ? "已展开" : "已收起")
            if showingLater {
                ForEach(items) { item in
                    HStack(spacing: 12) {
                        VStack(alignment: .leading, spacing: 4) {
                            Text(item.text).font(.subheadline).foregroundStyle(Theme.ink).lineLimit(2)
                            if let until = (phone ? nav.inbox.snoozed : snoozed)[item.id]?.until {
                                let time = Date(timeIntervalSince1970: Double(until) / 1000)
                                Text("\(time, style: .time) 回到列表").font(.caption).foregroundStyle(Theme.muted)
                            }
                        }
                        Spacer()
                        Button("放回") { if phone { nav.inbox.restore(item.id) } else { restore(item) } }
                            .font(.subheadline.weight(.medium)).foregroundStyle(Theme.ink).chatPress()
                    }
                }
            }
        }
        .padding(.top, 14)
    }

    private struct RequestIdentity: Hashable {
        let item: CliBoardWaitingItem
        let detail: String?
    }

    private func waitingRow(_ item: CliBoardWaitingItem, dispatch: CliBoardDispatch?, runs: [CliBoardRun]) -> some View {
        let permission = item.requestId.flatMap { model.permissionRequest(item.sessionKey, $0) }
        let message = permission?.isMessageConfirmation == true
        let detail = permission?.permissionDetail
        let tone = item.kind == .error ? Theme.danger : Theme.nexAgentWarn
        let symbol = item.kind == .error ? "exclamationmark.triangle" : item.isPermissionRequest ? "lock.shield" : "bubble.left"
        let title = [dispatch?.title, item.sessionTitle].compactMap { $0 }.first { !$0.isEmpty } ?? "会话"
        let prompt = message ? (permission?.summary ?? item.text) : (item.question ?? dispatch?.question ?? item.text)
        return PhoneTaskDisclosure {
            taskLabel(message ? CliRequest.messageConfirmationTitle : item.kindLabel, symbol, tone, time: item.since)
            Text(verbatim: prompt.isEmpty ? item.text : prompt)
                .font(.body.weight(.medium)).foregroundStyle(Theme.ink)
            Text(title).font(.subheadline).foregroundStyle(Theme.muted)
            if let run = highlightedRun(in: runs) { RunProgress(run: run) }
        } details: {
            // Display the entire current request before presenting any permission controls.
            if message, let permission {
                SessionMessageReview(request: permission, showsSummary: false)
            } else if item.isPermissionRequest, let detail {
                Text(detail)
                    .font(.callout.monospaced()).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(12).background(Theme.canvas, in: RoundedRectangle(cornerRadius: 12))
            }
            if item.isPermissionRequest && detail == nil && !message {
                Text("打开会话查看完整请求后再审批。").font(.subheadline).foregroundStyle(Theme.muted)
            } else if item.isSecretRequest {
                Text("请在会话里处理密钥请求。").font(.subheadline).foregroundStyle(Theme.muted)
            }
            if let dispatch {
                let source = [dispatch.botName, item.sessionTitle].filter { !$0.isEmpty && $0 != title }
                if !source.isEmpty {
                    Text(source.joined(separator: " · ")).font(.footnote).foregroundStyle(Theme.muted)
                }
                dispatchDetails(dispatch)
            }
            ForEach(runs) { linkedRun($0) }
            if let text = errors[item.id] {
                Text(text).font(.footnote).foregroundStyle(Theme.danger)
            }
            if item.isPermissionRequest, message || detail != nil {
                HStack(spacing: 10) {
                    action(busy[item.id] == "deny" ? "拒绝中…" : "拒绝", destructive: true) {
                        answer(item, .deny, nil, "deny", permission)
                    }
                    if !message || permission?.permissionContent.canAllow(inConversation: false) == true {
                        action(busy[item.id] == "allow" ? "允许中…" : (message ? "同意发送" : "允许一次"), primary: true) {
                            answer(item, .allow, nil, "allow", permission)
                        }
                    }
                }
            } else if item.isSingleChoiceQuestion, let question = item.question {
                ForEach(Array(item.options.enumerated()), id: \.offset) { _, option in
                    action(busy[item.id] == option ? "提交中…" : option) {
                        answer(item, .allow, [question: option], option, nil)
                    }
                }
            }
            if let question = item.decision {
                CollaborationDecision(question: question, workspace: workspace, answered: { Task { await model.refreshBoard() } })
                    .id(question.key)
            } else if let dispatch { dispatchActions(dispatch) }
            sessionActions(item.sessionKey, deferItem: item)
        }
        .disabled(busy[item.id] != nil)
        // Never reuse the expanded confirmation if the underlying permission changed.
        .id(RequestIdentity(item: item, detail: detail))
        .padding(.horizontal, 14)
        .background(Theme.inset, in: RoundedRectangle(cornerRadius: 19, style: .continuous))
        .contextMenu { sessionMenu(item.sessionKey) }
    }

    private func highlightedRun(in runs: [CliBoardRun]) -> CliBoardRun? {
        runs.first { run in run.tasks.contains { $0.status == .failed || $0.status == .blocked } } ?? runs.first
    }

    private func dispatchRow(_ dispatch: CliBoardDispatch, runs: [CliBoardRun]) -> some View {
        let key = dispatch.sessionKey
        let tone = switch dispatch.status {
        case .needsUser: Theme.nexAgentWarn
        case .completed, .accepted, .reviewing: Theme.success
        case .failed: Theme.danger
        case .running, .cancelled: Theme.muted
        }
        let title = dispatch.title.isEmpty ? dispatch.botName : dispatch.title
        return PhoneTaskDisclosure {
            taskLabel(dispatch.status.label, "paperplane", tone, time: dispatch.updatedAt)
            Text(title).font(.body.weight(.medium)).foregroundStyle(Theme.ink)
            if let question = dispatch.question, dispatch.status == .needsUser {
                Text(question).font(.subheadline).foregroundStyle(Theme.ink)
            }
            if let failure = dispatch.checks.first(where: { $0.ok == false }) {
                Text(failure.label).font(.footnote).foregroundStyle(Theme.danger).lineLimit(2)
            }
            if let run = highlightedRun(in: runs) {
                RunProgress(run: run)
            } else if !dispatch.botName.isEmpty && title != dispatch.botName {
                Text(dispatch.botName).font(.subheadline).foregroundStyle(Theme.muted)
            }
        } details: {
            dispatchDetails(dispatch)
            ForEach(runs) { linkedRun($0) }
            dispatchActions(dispatch)
            sessionActions(key)
        }
        .contextMenu {
            sessionMenu(key)
            if dispatch.isOpen { Button("取消派活", role: .destructive) { cancel(dispatch) } }
        }
    }

    @ViewBuilder private func dispatchDetails(_ dispatch: CliBoardDispatch) -> some View {
        if dispatch.reworkCount > 0 {
            Text("续派 \(dispatch.reworkCount) 次").foregroundStyle(Theme.muted).font(.footnote)
        }
        if !dispatch.doneWhen.isEmpty || !dispatch.checks.isEmpty {
            Text("完成标准").font(.subheadline.weight(.semibold))
            ForEach(Array(dispatch.doneWhen.enumerated()), id: \.offset) { _, criterion in
                if !dispatch.checks.contains(where: { $0.item == criterion }) {
                    Text("·  " + criterion).font(.subheadline).textSelection(.enabled)
                }
            }
            ForEach(Array(dispatch.checks.enumerated()), id: \.offset) { _, check in
                Text(check.label).font(.subheadline).textSelection(.enabled)
                    .foregroundStyle(check.ok == false ? Theme.danger : Theme.ink)
            }
        }
    }

    @ViewBuilder private func dispatchActions(_ dispatch: CliBoardDispatch) -> some View {
        if dispatch.isOpen && (!phone || model.waitingReady) {
            action("取消派活", destructive: true) { cancel(dispatch) }
        }
    }

    private func runRow(_ run: CliBoardRun) -> some View {
        PhoneTaskDisclosure {
            taskLabel(run.status.label, "person.2", run.status == .paused ? Theme.nexAgentWarn : Theme.muted,
                      time: run.finishedAt ?? run.updatedAt)
            Text(run.title).font(.body.weight(.medium)).foregroundStyle(Theme.ink)
            RunProgress(run: run)
        } details: {
            steps(run)
            sessionActions(run.leadKey)
        }
        .contextMenu { sessionMenu(run.leadKey) }
    }

    @ViewBuilder private func linkedRun(_ run: CliBoardRun) -> some View {
        Label(run.title + " · " + run.status.label, systemImage: "person.2").font(.subheadline.weight(.semibold))
        steps(run)
    }

    @ViewBuilder private func steps(_ run: CliBoardRun) -> some View {
        if let held = run.heldCount, held > 0 {
            Text("\(held) 条协作消息待投递").font(.footnote).foregroundStyle(Theme.nexAgentWarn)
        }
        if !run.tasks.isEmpty {
            Label("子任务 · \(run.tasks.count)", systemImage: "list.bullet.indent")
                .font(.footnote.weight(.semibold)).foregroundStyle(Theme.muted)
        }
        ForEach(run.tasks) { task in
            if let key = task.sessionKey {
                Button { open(key) } label: { stepLabel(task, run: run) }
                    .chatPress(.row)
                    .accessibilityHint("进入执行会话")
                    .contextMenu { sessionMenu(key) }
            } else {
                stepLabel(task, run: run)
            }
        }
        if !run.isLive, let summary = run.summary, !summary.isEmpty {
            Text(summary).font(.subheadline).foregroundStyle(Theme.ink)
                .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
        }
    }

    private func stepLabel(_ task: CliBoardTask, run: CliBoardRun) -> some View {
        let failed = task.status == .failed || task.status == .blocked
        let tone = failed ? Theme.danger : task.status == .succeeded ? Theme.success : Theme.muted
        let meta = [task.status.label, task.role, task.workerName].compactMap { $0 }.joined(separator: " · ")
        return HStack(alignment: .top, spacing: 9) {
            Image(systemName: task.status.symbol)
                .foregroundStyle(tone).frame(width: 18).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 4) {
                Text(task.title).font(.subheadline.weight(.medium)).foregroundStyle(Theme.ink)
                Text(meta).font(.footnote).foregroundStyle(tone)
                if let note = run.waitingText(for: task) ?? task.note, !note.isEmpty {
                    Text(note).font(.footnote).foregroundStyle(failed ? Theme.danger : Theme.muted)
                }
            }
            Spacer(minLength: 0)
            if task.sessionKey != nil {
                Image(systemName: "chevron.right").font(.caption).foregroundStyle(Theme.muted)
            }
        }
        .multilineTextAlignment(.leading)
        .fixedSize(horizontal: false, vertical: true)
        .padding(.leading, 19).padding(.trailing, 8).padding(.vertical, 6)
        .frame(maxWidth: .infinity, minHeight: 48, alignment: .leading)
        .background(Theme.ink.opacity(0.026), in: RoundedRectangle(cornerRadius: 11))
        .overlay(alignment: .leading) {
            RoundedRectangle(cornerRadius: 1).fill(tone.opacity(failed ? 0.85 : 0.35))
                .frame(width: 2).padding(.leading, 6).padding(.vertical, 8)
        }
        .contentShape(Rectangle())
    }

    private func taskLabel(_ status: String, _ symbol: String, _ tint: Color, time: Int) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Label(status, systemImage: symbol).font(.footnote.weight(.semibold)).foregroundStyle(tint)
            Text(CliBoard.relativeTime(time, now: board.at > 0 ? board.at : model.now))
                .font(.footnote.monospacedDigit()).foregroundStyle(Theme.muted)
        }
    }

    @ViewBuilder private func sessionMenu(_ key: CliSessionKey) -> some View {
        if let peek { Button { peek(key) } label: { Label("速览", systemImage: "eye") } }
        Button { open(key) } label: { Label("打开会话", systemImage: "arrow.up.right") }
    }

    private func sessionActions(_ key: CliSessionKey, deferItem: CliBoardWaitingItem? = nil) -> some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 14) {
                shortcuts(key, item: deferItem)
            }.fixedSize(horizontal: true, vertical: false)
            VStack(alignment: .leading, spacing: 4) {
                shortcuts(key, item: deferItem)
            }
        }
        .font(.subheadline.weight(.medium)).foregroundStyle(Theme.ink)
    }

    @ViewBuilder private func shortcuts(_ key: CliSessionKey, item: CliBoardWaitingItem?) -> some View {
        if let peek {
            Button { peek(key) } label: { Label("速览", systemImage: "eye") }.chatPress(.row)
        }
        Button { open(key) } label: { Label("打开会话", systemImage: "arrow.up.right") }.chatPress(.row)
        if let item {
            Button { snooze(item) } label: { Text("稍后 1 小时").foregroundStyle(Theme.muted) }
                .chatPress(.row)
        }
    }

    private func action(_ title: String, primary: Bool = false, destructive: Bool = false,
                        perform: @escaping () -> Void) -> some View {
        Button(action: perform) {
            Text(title).font(.subheadline.weight(.semibold))
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
                .foregroundStyle(primary ? Theme.primaryForeground : destructive ? Theme.danger : Theme.ink)
                .padding(.horizontal, 10).padding(.vertical, 8)
                .frame(maxWidth: .infinity, minHeight: 46)
                .background(primary ? Theme.primary : Theme.card, in: RoundedRectangle(cornerRadius: 14))
                .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(Theme.border))
        }
        .chatPress()
    }
}

private struct PhoneTaskDisclosure<Summary: View, Details: View>: View {
    @ViewBuilder var summary: () -> Summary
    @ViewBuilder var details: () -> Details
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button {
                withAnimation(reduceMotion ? nil : .snappy(duration: 0.22)) { expanded.toggle() }
            } label: {
                HStack(alignment: .top, spacing: 10) {
                    VStack(alignment: .leading, spacing: 6) { summary() }
                        .lineLimit(expanded ? nil : 3)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .multilineTextAlignment(.leading)
                    Image(systemName: "chevron.down")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Theme.muted)
                        .rotationEffect(.degrees(expanded ? -180 : 0))
                        .frame(height: 18)
                }
                .padding(.vertical, 14)
                .frame(minHeight: 48)
                .contentShape(Rectangle())
            }
            .chatPress(.row)
            .accessibilityValue(expanded ? "已展开" : "已收起")
            .accessibilityHint(expanded ? "收起详情" : "展开详情和操作")
            .chatFeedback(.selection, trigger: expanded)

            if expanded {
                VStack(alignment: .leading, spacing: 10) { details() }
                    .foregroundStyle(Theme.ink)
                    .padding(.bottom, 10)
                    .transition(.opacity)
            }
        }
    }
}

private struct RunProgress: View {
    let run: CliBoardRun

    var body: some View {
        if !run.tasks.isEmpty {
            let complete = run.succeededCount
            let total = run.tasks.count
            let focus = run.focusTask
            let failed = focus?.status == .failed || focus?.status == .blocked
            VStack(alignment: .leading, spacing: 7) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    if let focus {
                        Text("\(focus.status.label) · \(focus.title)").lineLimit(2)
                            .foregroundStyle(failed ? Theme.danger : Theme.muted)
                    } else {
                        Text(complete == total ? "全部完成" : "已结束").foregroundStyle(Theme.muted)
                    }
                    Spacer(minLength: 0)
                    Text("子任务 \(complete)/\(total)").monospacedDigit().foregroundStyle(Theme.ink)
                        .fixedSize().accessibilityLabel("已完成 \(complete) 项，共 \(total) 项")
                }
                .font(.footnote)
                ProgressView(value: Double(complete), total: Double(total))
                    .tint(Theme.brand)
                    .accessibilityHidden(true)
            }
            .padding(.top, 2)
        }
    }
}

private extension CliBoardTaskStatus {
    var symbol: String {
        switch self {
        case .waiting: "clock"
        case .ready: "circle"
        case .running: "circle.dotted"
        case .succeeded: "checkmark.circle.fill"
        case .failed: "xmark.circle.fill"
        case .blocked: "nosign"
        case .cancelled: "minus.circle"
        }
    }
}
