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
    let accepting: Set<String>
    let open: (CliSessionKey) -> Void
    let peek: ((CliSessionKey) -> Void)?
    let snooze: (CliBoardWaitingItem) -> Void
    let restore: (CliBoardWaitingItem) -> Void
    let answer: (CliBoardWaitingItem, CliDecision, [String: String]?, String) -> Void
    let accept: (CliBoardDispatch) -> Void
    let cancel: (CliBoardDispatch) -> Void

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var showingLater = false

    var body: some View {
        let rows = CliBoardRows(board, tab: tab, snoozed: snoozed, now: Int(Date().timeIntervalSince1970 * 1000))
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                if !rows.waiting.isEmpty {
                    heading("等你处理", count: rows.waiting.count)
                    ForEach(rows.waiting) { item in
                        let dispatch = rows.decisionDispatches[item.id]
                        let linked = dispatch.flatMap { rows.linkedRuns[$0.id] } ?? []
                        waitingRow(item, dispatch: dispatch, runs: linked)
                            .padding(.bottom, 10)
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
                        Label(tab == .open ? "当前没有动态" : "近 24 小时没有结束的任务",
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
        .refreshable { await model.refreshBoard() }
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
                            if let until = snoozed[item.id]?.until {
                                let time = Date(timeIntervalSince1970: Double(until) / 1000)
                                Text("\(time, style: .time) 回到列表").font(.caption).foregroundStyle(Theme.muted)
                            }
                        }
                        Spacer()
                        Button("放回") { restore(item) }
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
        let detail = item.requestId.flatMap { model.permissionDetail(item.sessionKey, $0) }
        let tone = item.kind == .error ? Theme.danger : Theme.nexAgentWarn
        let symbol = item.kind == .error ? "exclamationmark.triangle" : item.isPermissionRequest ? "lock.shield" : "bubble.left"
        let title = [dispatch?.title, item.sessionTitle].compactMap { $0 }.first { !$0.isEmpty } ?? "会话"
        let prompt = item.question ?? dispatch?.question ?? item.text
        return PhoneTaskDisclosure { expanded in
            taskLabel(item.kindLabel, symbol, tone, time: item.since)
            Text(prompt.isEmpty ? item.text : prompt)
                .font(.body.weight(.medium)).foregroundStyle(Theme.ink)
                .lineLimit(expanded ? nil : 3)
            if title != prompt {
                Text(title).font(.subheadline).foregroundStyle(Theme.muted)
                    .lineLimit(expanded ? nil : 1)
            }
            if !expanded, let run = highlightedRun(in: runs) { RunProgress(run: run, showStatusFallback: true) }
        } details: {
            // Display the entire current request before presenting any permission controls.
            if item.isPermissionRequest, let detail {
                Text(detail)
                    .font(.callout.monospaced()).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(12).background(Theme.canvas, in: RoundedRectangle(cornerRadius: 12))
            }
            if item.isPermissionRequest && detail == nil {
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
            ForEach(runs) { linkedRun($0, parentTitle: title) }
            if let text = errors[item.id] {
                Text(text).font(.footnote).foregroundStyle(Theme.danger)
            }
            if item.isPermissionRequest, detail != nil {
                HStack(spacing: 10) {
                    action(busy[item.id] == "deny" ? "拒绝中…" : "拒绝", destructive: true) {
                        answer(item, .deny, nil, "deny")
                    }
                    action(busy[item.id] == "allow" ? "允许中…" : "允许一次", primary: true) {
                        answer(item, .allow, nil, "allow")
                    }
                }
            } else if item.isSingleChoiceQuestion, let question = item.question {
                ForEach(Array(item.options.enumerated()), id: \.offset) { _, option in
                    action(busy[item.id] == option ? "提交中…" : option) {
                        answer(item, .allow, [question: option], option)
                    }
                }
            }
            if let dispatch { dispatchActions(dispatch) }
            sessionActions(item.sessionKey, deferItem: item)
        }
        .disabled(busy[item.id] != nil || dispatch.map { accepting.contains($0.id) } == true)
        // Never reuse the expanded confirmation if the underlying permission changed.
        .id(RequestIdentity(item: item, detail: detail))
        .padding(.horizontal, 14)
        .background(Theme.inset, in: RoundedRectangle(cornerRadius: 19, style: .continuous))
        .contextMenu { sessionMenu(item.sessionKey) }
    }

    private func highlightedRun(in runs: [CliBoardRun]) -> CliBoardRun? {
        runs.first(where: \.hasObstacles) ?? runs.first
    }

    private func dispatchRow(_ dispatch: CliBoardDispatch, runs: [CliBoardRun]) -> some View {
        let key = dispatch.sessionKey
        let tone = dispatch.status == .needsUser ? Theme.nexAgentWarn : dispatch.status == .accepted ? Theme.success : Theme.muted
        let title = dispatch.title.isEmpty ? dispatch.botName : dispatch.title
        return PhoneTaskDisclosure { expanded in
            taskLabel(dispatch.status.label, "paperplane", tone, time: dispatch.updatedAt)
            Text(title)
                .font(.body.weight(.medium)).foregroundStyle(Theme.ink)
                .lineLimit(expanded ? nil : 2)
            if let question = dispatch.question, question != title, dispatch.status == .needsUser {
                Text(question).font(.subheadline).foregroundStyle(Theme.ink)
                    .lineLimit(expanded ? nil : 2)
            }
            if let failure = dispatch.checks.first(where: { $0.ok == false }) {
                Text(failure.label).font(.footnote).foregroundStyle(Theme.danger).lineLimit(2)
            }
            if !expanded, let run = highlightedRun(in: runs) {
                RunProgress(run: run, showStatusFallback: true)
            } else if !dispatch.botName.isEmpty && title != dispatch.botName {
                Text(dispatch.botName).font(.subheadline).foregroundStyle(Theme.muted).lineLimit(1)
            }
        } details: {
            dispatchDetails(dispatch)
            ForEach(runs) { linkedRun($0, parentTitle: title) }
            dispatchActions(dispatch)
            sessionActions(key)
        }
        .disabled(accepting.contains(dispatch.id))
        .contextMenu {
            sessionMenu(key)
            if dispatch.isOpen { Button("取消派活", role: .destructive) { cancel(dispatch) } }
        }
    }

    @ViewBuilder private func dispatchDetails(_ dispatch: CliBoardDispatch) -> some View {
        if dispatch.reworkCount > 0 {
            Text("已返工 \(dispatch.reworkCount) 次").foregroundStyle(Theme.muted).font(.footnote)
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
        if dispatch.isOpen {
            HStack(spacing: 10) {
                action("取消派活", destructive: true) { cancel(dispatch) }
                if dispatch.status == .needsUser {
                    action(accepting.contains(dispatch.id) ? "处理中…" : "算完成", primary: true) { accept(dispatch) }
                }
            }
        }
    }

    private func runTone(_ run: CliBoardRun) -> Color {
        if run.status == .paused || run.hasObstacles { return Theme.nexAgentWarn }
        if run.allSucceeded { return Theme.success }
        return Theme.muted
    }

    private func runRow(_ run: CliBoardRun) -> some View {
        PhoneTaskDisclosure { expanded in
            taskLabel(run.activityLabel, "person.2", runTone(run),
                      time: run.finishedAt ?? run.updatedAt)
            Text(expanded ? run.title : (run.shortTitle ?? run.title))
                .font(.body.weight(.medium))
                .foregroundStyle(Theme.ink)
                .lineLimit(expanded ? nil : 2)
            RunProgress(run: run)
            if !expanded, let brief = run.activityBrief {
                Text(brief)
                    .font(.footnote)
                    .foregroundStyle(Theme.muted)
                    .lineLimit(2)
            }
        } details: {
            steps(run)
            sessionActions(run.leadKey)
        }
        .contextMenu { sessionMenu(run.leadKey) }
    }

    @ViewBuilder private func linkedRun(_ run: CliBoardRun, parentTitle: String? = nil) -> some View {
        let sameTitle = parentTitle.map {
            $0.trimmingCharacters(in: .whitespacesAndNewlines) == run.title.trimmingCharacters(in: .whitespacesAndNewlines)
        } ?? false
        let heading = sameTitle ? "协作 · \(run.activityLabel)" : "\(run.title) · \(run.activityLabel)"
        VStack(alignment: .leading, spacing: 4) {
            Label(heading, systemImage: "person.2")
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(run.hasObstacles ? Theme.nexAgentWarn : Theme.ink)
            if let result = run.resultLine {
                Text(result)
                    .font(.footnote.monospacedDigit())
                    .foregroundStyle(run.hasObstacles ? Theme.nexAgentWarn : Theme.muted)
            }
        }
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
        if !run.isLive, let summary = run.summary, !summary.isEmpty, summary != run.title {
            Text(summary).font(.subheadline).foregroundStyle(Theme.ink)
                .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
        }
    }

    private func stepLabel(_ task: CliBoardTask, run: CliBoardRun) -> some View {
        let failed = task.status == .failed || task.status == .blocked
        let tone = failed ? Theme.danger : task.status == .succeeded ? Theme.success : Theme.muted
        let missingSession = failed && task.sessionKey == nil ? "未关联会话" : nil
        let meta = [task.status.label, task.role, task.workerName, missingSession].compactMap { $0 }.joined(separator: " · ")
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
                .foregroundStyle(primary ? Theme.onInk : destructive ? Theme.danger : Theme.ink)
                .padding(.horizontal, 10).padding(.vertical, 8)
                .frame(maxWidth: .infinity, minHeight: 46)
                .background(primary ? Theme.ink : Theme.card, in: RoundedRectangle(cornerRadius: 14))
                .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(Theme.border))
        }
        .chatPress()
    }
}

private struct PhoneTaskDisclosure<Summary: View, Details: View>: View {
    @ViewBuilder var summary: (Bool) -> Summary
    @ViewBuilder var details: () -> Details
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button {
                withAnimation(reduceMotion ? nil : .snappy(duration: 0.22)) { expanded.toggle() }
            } label: {
                HStack(alignment: .top, spacing: 10) {
                    VStack(alignment: .leading, spacing: 6) { summary(expanded) }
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
    var showStatusFallback = false

    var body: some View {
        let result = run.resultLine ?? ""
        let showBar = run.isLive && !run.tasks.isEmpty
        if !result.isEmpty || showBar {
            VStack(alignment: .leading, spacing: 6) {
                if !result.isEmpty {
                    Text(result)
                        .font(.footnote.monospacedDigit())
                        .foregroundStyle(run.hasObstacles ? Theme.nexAgentWarn : Theme.muted)
                        .lineLimit(2)
                }
                if showBar {
                    let complete = run.succeededCount
                    let total = run.tasks.count
                    ProgressView(value: Double(complete), total: Double(total))
                        .tint(run.hasObstacles ? Theme.nexAgentWarn : (complete == total ? Theme.success : Theme.ink))
                        .accessibilityHidden(true)
                }
            }
            .padding(.top, 2)
        } else if showStatusFallback {
            Text("协作 · \(run.activityLabel)")
                .font(.footnote)
                .foregroundStyle(run.hasObstacles || run.status == .paused ? Theme.nexAgentWarn : Theme.muted)
                .lineLimit(1)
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
