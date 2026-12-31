import SwiftUI
import NexClientKit

// Multi-agent collaboration ("协作") views: Lead overview panel, Worker back-to-lead banner,
// structured collaboration cards in transcripts, and Settings › 协作 preferences.
// Mirrors `TeamPanel.tsx`, `SessionPane.tsx` (worker banner), `TeamMessageCard.tsx`, and `TeamSettings.tsx`.

// MARK: - Lead Team Panel

struct AgentTeamPanel: View {
    let runs: [CliTeamRunView]
    let selectedKey: CliSessionKey
    let onOpenSession: (CliSessionKey) -> Void
    let onPause: (String) async throws -> Void
    let onResume: (String) async throws -> Void
    let onCancel: (String) async throws -> Void
    let onStopWorker: (String, String) async throws -> Void
    let onRetryWorker: (String, String) async throws -> Void
    let permissionRequest: (CliSessionKey, String) -> CliRequest?
    #if os(iOS)
    @Environment(Navigation.self) private var nav: Navigation?
    #endif
    let onAnswer: (CliSessionKey, String, CliDecision) async throws -> Void
    var onPeekSession: ((CliSessionKey) -> Void)? = nil
    var onOpenSideSession: ((CliSessionKey) -> Void)? = nil
    var deviceName: ((String) -> String?)? = nil
    /// When rendered as a top-right floating card (matching Android/Web `.na-workspace-layer`), hug content height until constrained.
    var embedded = false
    // Callers may pass actions; otherwise the Agent area injects them (AgentPinnedSessions.swift).
    @Environment(\.agentPeekSession) private var envPeek
    @Environment(\.agentPinSession) private var envPin
    private var peekAction: ((CliSessionKey) -> Void)? { onPeekSession ?? envPeek.map { action in { key in action(key) } } }
    private var pinAction: ((CliSessionKey) -> Void)? { onOpenSideSession ?? envPin.map { action in { key in action(key) } } }

    @State private var busyKey: String?
    @State private var confirmCancel = false
    @State private var historyExpanded = false
    @State private var expandedHistoryRuns: Set<String> = []
    @State private var error = ""

    private var activeRun: CliTeamRunView? { runs.first { $0.status.isLive } }
    private func panelWorkers(of run: CliTeamRunView) -> [CliTeamWorkerView] {
        run.workers.filter { $0.isVisible || $0.status == .failed }
    }
    private var activeWorkers: [CliTeamWorkerView] { activeRun.map(panelWorkers) ?? [] }
    private var historyRuns: [(run: CliTeamRunView, workers: [CliTeamWorkerView])] {
        runs
            .filter { $0.id != activeRun?.id }
            .map { ($0, panelWorkers(of: $0)) }
            .filter { !$0.1.isEmpty }
    }
    private var hasWorkerMenuActions: Bool {
        if peekAction != nil { return true }
        #if os(macOS)
        if pinAction != nil { return true }
        #endif
        return false
    }
    private func failureReason(for worker: CliTeamWorkerView) -> String? {
        guard worker.status == .failed else { return nil }
        if let summary = worker.summary?.trimmingCharacters(in: .whitespacesAndNewlines), !summary.isEmpty {
            return summary
        }
        return worker.sessionKey == nil ? "启动失败" : "已失败"
    }

    var body: some View {
        Group {
            if embedded {
                ViewThatFits(in: .vertical) {
                    panelBody
                        .fixedSize(horizontal: false, vertical: true)
                    ScrollView {
                        panelBody
                    }
                }
            } else {
                ScrollView {
                    panelBody
                }
            }
        }
        .background(Theme.nexAgentSurface)
    }

    private var panelBody: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let run = activeRun {
                activeSection(run)
            } else {
                HStack(spacing: 6) {
                    Text("历史协作").font(Theme.font(14, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                    Spacer()
                    Text("共 \(historyRuns.count) 次").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                }
            }

            if !historyRuns.isEmpty {
                if activeRun != nil {
                    VStack(alignment: .leading, spacing: 8) {
                        Button { withAnimation(.easeOut(duration: 0.16)) { historyExpanded.toggle() } } label: {
                            HStack(spacing: 6) {
                                Text("历史协作").font(Theme.font(12.5, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                                Text("\(historyRuns.count) 次").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                                Spacer()
                                Image(systemName: historyExpanded ? "chevron.down" : "chevron.right")
                                    .font(.system(size: 10, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                            }
                            .padding(.vertical, 4).contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        if historyExpanded {
                            historyList
                        }
                    }
                    .padding(.top, 4)
                } else {
                    historyList
                }
            }
        }
        .padding(14)
    }

    @ViewBuilder
    private func activeSection(_ run: CliTeamRunView) -> some View {
        HStack(spacing: 8) {
            Text(run.title).font(Theme.font(14, weight: .semibold)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
            Spacer(minLength: 4)
            teamStatusPill(run.status.label, tone: run.status == .paused ? .paused : .running)
        }

        if let limitHit = run.limitHit, !limitHit.isEmpty {
            alertRow(limitHit)
        }
        if let held = run.heldCount, held > 0 {
            alertRow("\(held) 条协作消息待投递")
        }
        if !error.isEmpty {
            Text(error).font(.caption).foregroundStyle(Theme.danger)
        }

        VStack(spacing: 6) {
            ForEach(activeWorkers) { worker in
                workerRow(worker, run: run, allowStop: true)
                if let request = worker.pendingRequest, let key = worker.sessionKey {
                    pendingRow(request, key: key)
                }
            }
        }

        Divider().overlay(Theme.nexAgentBorder)

        HStack(spacing: 8) {
            if confirmCancel {
                Text("结束当前协作？").font(.caption.weight(.medium)).foregroundStyle(Theme.nexAgentInk)
                Spacer()
                Button("取消") { confirmCancel = false }
                    .buttonStyle(.bordered).controlSize(.small).disabled(busyKey != nil)
                Button(busyKey == "cancel:\(run.id)" ? "结束中…" : "确认结束") {
                    runAction("cancel:\(run.id)") { try await onCancel(run.id) }
                }
                .buttonStyle(.borderedProminent).tint(Theme.danger).foregroundStyle(Theme.onDanger)
                .controlSize(.small).disabled(busyKey != nil)
            } else {
                if run.status == .paused {
                    Button {
                        runAction("resume:\(run.id)") { try await onResume(run.id) }
                    } label: {
                        Label(busyKey == "resume:\(run.id)" ? "恢复中…" : "恢复协作", systemImage: "play.fill")
                            .font(Theme.font(12, weight: .medium))
                    }
                    .buttonStyle(.bordered).controlSize(.small).disabled(busyKey != nil)
                } else {
                    Button {
                        runAction("pause:\(run.id)") { try await onPause(run.id) }
                    } label: {
                        Label(busyKey == "pause:\(run.id)" ? "暂停中…" : "暂停协作", systemImage: "pause.fill")
                            .font(Theme.font(12, weight: .medium))
                    }
                    .buttonStyle(.bordered).controlSize(.small).disabled(busyKey != nil)
                }
                Spacer()
                Button(role: .destructive) { confirmCancel = true } label: {
                    Label("结束协作", systemImage: "xmark.circle").font(Theme.font(12, weight: .medium))
                }
                .buttonStyle(.bordered).tint(Theme.danger).controlSize(.small).disabled(busyKey != nil)
            }
        }
    }

    private var historyList: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(historyRuns, id: \.run.id) { entry in
                let run = entry.run
                let expanded = expandedHistoryRuns.contains(run.id)
                VStack(alignment: .leading, spacing: 6) {
                    Button {
                        withAnimation(.easeOut(duration: 0.16)) {
                            if expanded { expandedHistoryRuns.remove(run.id) }
                            else { expandedHistoryRuns.insert(run.id) }
                        }
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: expanded ? "chevron.down" : "chevron.right")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 12)
                            Text(run.title)
                                .font(Theme.font(12.5, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentInk)
                                .lineLimit(1)
                            Spacer(minLength: 4)
                            Text("\(entry.workers.count) 人")
                                .font(Theme.font(11))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .monospacedDigit()
                            teamStatusPill(run.status.label, tone: run.status == .finished ? .reported : .stopped)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    if expanded {
                        if let summary = run.summary, !summary.isEmpty {
                            let brief = CliTeamBriefing.buildReportBrief(
                                brief: nil,
                                body: summary,
                                findings: [],
                                isReview: false,
                                outcome: run.status == .cancelled ? "failed" : "succeeded"
                            ).brief
                            if !brief.isEmpty {
                                Text(brief)
                                    .font(.caption)
                                    .foregroundStyle(Theme.nexAgentMuted)
                                    .lineLimit(2)
                            }
                        }
                        VStack(spacing: 5) {
                            ForEach(entry.workers) { worker in
                                workerRow(worker, run: run, allowStop: false)
                            }
                        }
                    }
                }
                .padding(10)
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
            }
        }
    }

    private func pendingRow(_ request: CliTeamPendingRequest, key: CliSessionKey) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(request.trust == true ? "等你确认目录信任" : (request.summary.isEmpty ? request.tool : request.summary))
                    .lineLimit(1)
                Spacer()
                Button("去处理") {
                    #if os(iOS)
                    if AgentSessionLayout.isPhone, request.kind == .permission, let nav {
                        nav.inbox.showPermission(key: key, id: request.id, nav: nav, fallback: onOpenSession)
                        return
                    }
                    #endif
                    onOpenSession(key)
                }
            }
            if !AgentSessionLayout.isPhone, request.kind == .permission, let source = permissionRequest(key, request.id) {
                DisclosureGroup("查看详情") {
                    Text(verbatim: [source.summary, source.detail].compactMap { $0 }.joined(separator: "\n")).font(.caption.monospaced()).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                    HStack {
                        if source.permissionContent.canAllow(inConversation: false) {
                            Button("允许") { runAction("answer:\(request.id)") { try await onAnswer(key, request.id, .allow) } }
                        } else {
                            Text("未收到完整内容").font(.caption).foregroundStyle(Theme.approval)
                        }
                        Button("拒绝") { runAction("answer:\(request.id)") { try await onAnswer(key, request.id, .deny) } }
                    }
                }.id(request.id)
            }
        }
        .buttonStyle(.bordered).controlSize(.small).disabled(busyKey != nil)
    }

    private func workerRow(_ worker: CliTeamWorkerView, run: CliTeamRunView, allowStop: Bool) -> some View {
        let runId = run.id
        let tone = workerTone(worker.status)
        let active = worker.sessionKey == selectedKey
        let completed = worker.status == .reported && (worker.gate == nil || worker.gate?.phase == "accepted")
        let canStop = allowStop && (worker.status.isLive || completed)
        let stopping = busyKey == "stop:\(runId):\(worker.name)"
        let permLabel = CliPermissions.label(engine: worker.engine, mode: worker.permissions)
        let remoteDevice = run.remoteDeviceName(for: worker, deviceName: { deviceName?($0) })
        let ctxPct: String? = worker.context.flatMap { c in
            guard let w = c.window, w > 0 else { return nil }
            return "\(min(100, Int((Double(c.used) / Double(w) * 100).rounded())))%"
        }
        return HStack(spacing: 8) {
            Button {
                if let key = worker.sessionKey { onOpenSession(key) }
            } label: {
                HStack(spacing: 9) {
                    AgentEngineIcon(engine: worker.engine, tone: cliTone(for: worker.status), size: 22)
                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 6) {
                            Text(worker.title).font(Theme.font(12.5, weight: .semibold)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                            Spacer(minLength: 4)
                            teamStatusPill(worker.statusLabel, tone: tone)
                        }
                        HStack(spacing: 4) {
                            if let role = worker.role, !role.isEmpty {
                                Text(role)
                                Text("·")
                            }
                            Text(permLabel).foregroundStyle(worker.permissions == .readonly ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                            Text("·")
                            Text(worker.name).font(.system(size: 12, design: .monospaced))
                            if let remoteDevice {
                                Text("·")
                                Text(remoteDevice).lineLimit(1)
                            }
                            if let findings = worker.findingsCount, findings > 0, worker.gate == nil {
                                Text("·")
                                Text("\(findings) 个问题")
                            }
                            if let ctxPct {
                                Text("·")
                                Text(ctxPct).monospacedDigit()
                            }
                        }
                        .font(Theme.font(11))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .lineLimit(1)
                        if let stats = worker.stats?.summary, !stats.isEmpty {
                            Text(stats)
                                .font(Theme.font(11))
                                .foregroundStyle(Theme.nexAgentMuted)
                        }
                        if let issues = worker.gate?.openIssues, !issues.isEmpty { CliReviewIssueList(issues: issues, size: 12) }
                        if let reason = failureReason(for: worker) {
                            Text(reason)
                                .font(Theme.font(11.5))
                                .foregroundStyle(Theme.danger)
                                .lineLimit(2)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(worker.sessionKey == nil)

            if let sessionKey = worker.sessionKey, hasWorkerMenuActions {
                Menu {
                    workerMenuItems(for: sessionKey)
                } label: {
                    Image(systemName: "ellipsis")
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle())
                }
                #if os(macOS)
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                #endif
                .accessibilityLabel("工人操作")
            }

            if canStop {
                Button {
                    runAction("stop:\(runId):\(worker.name)") { try await onStopWorker(runId, worker.name) }
                } label: {
                    Image(systemName: "stop.fill")
                        .font(.system(size: 10))
                        .foregroundStyle(Theme.danger)
                        .frame(width: 24, height: 24).hitSlop()
                        .background(Theme.danger.opacity(0.1), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                .buttonStyle(.plain)
                .disabled(busyKey != nil)
                .help(stopping ? "停止中…" : "停止工人")
                .accessibilityLabel("停止 \(worker.title)")
            } else if worker.status == .failed, activeRun?.id == runId, activeRun?.status == .active {
                Button("重试") {
                    runAction("retry:\(worker.id)") { try await onRetryWorker(runId, worker.name) }
                }
                .buttonStyle(.bordered).controlSize(.small).disabled(busyKey != nil)
            } else if worker.sessionKey != nil {
                Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted.opacity(0.6))
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 8)
        .background(active ? Theme.nexAgentSoft : Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(active ? Theme.nexAgentAccent.opacity(0.35) : Theme.nexAgentBorder)
        )
        .modifier(WorkerRowContextMenu(
            sessionKey: worker.sessionKey,
            enabled: hasWorkerMenuActions,
            onPeekSession: peekAction,
            onOpenSideSession: pinAction
        ))
    }

    @ViewBuilder
    private func workerMenuItems(for sessionKey: CliSessionKey) -> some View {
        if let peekAction {
            Button { peekAction(sessionKey) } label: {
                Label("速览", systemImage: "eye")
            }
        }
        #if os(macOS)
        if let pinAction {
            Button { pinAction(sessionKey) } label: {
                Label("在右侧打开", systemImage: "sidebar.right")
            }
        }
        #endif
    }

    private func alertRow(_ text: String) -> some View {
        HStack(spacing: 6) {
            Image(systemName: "exclamationmark.triangle.fill").font(.system(size: 12)).foregroundStyle(Theme.approval)
            Text(text).font(.caption).foregroundStyle(Theme.nexAgentInk)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 10).padding(.vertical, 7)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    private func runAction(_ key: String, _ work: @escaping @MainActor () async throws -> Void) {
        busyKey = key; error = ""
        Task {
            do {
                try await work()
                confirmCancel = false
            } catch {
                self.error = CliErrorText.text(for: error, fallback: "操作失败")
            }
            busyKey = nil
        }
    }
}

/// Directory-only disclosure. A reused session belongs to a different task
/// now, so show the saved deliveries without linking to its live transcript.
struct AgentSessionHistoryRun: View {
    let run: CliTeamRunView
    let searching: Bool
    let deviceName: (String) -> String?
    @State private var expanded = false

    var body: some View {
        let open = searching || expanded
        let workers = run.workers.filter { !$0.unused }
        let detail = "\(workers.count) 人 · \(run.status.label)"
        VStack(alignment: .leading, spacing: 6) {
            Button { expanded.toggle() } label: {
                HStack(spacing: 6) {
                    Image(systemName: open ? "chevron.down" : "chevron.right")
                        .font(.system(size: 10, weight: .semibold))
                    Text(run.title).font(Theme.font(12.5, weight: .semibold)).lineLimit(2)
                    Spacer(minLength: 4)
                    Text(detail).font(.caption).monospacedDigit().fixedSize()
                }
                .multilineTextAlignment(.leading)
                .foregroundStyle(Theme.nexAgentMuted)
                #if os(iOS)
                .frame(minHeight: 44)
                #else
                .padding(.vertical, 4)
                #endif
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(searching)
            .accessibilityLabel("\(run.title)，\(detail)")
            .accessibilityValue(open ? "已展开" : "已折叠")

            if open {
                if let summary = run.summary, !summary.isEmpty {
                    Text(summary).font(.caption).foregroundStyle(Theme.nexAgentInk)
                        .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                }
                ForEach(workers) { worker in
                    report(worker)
                }
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    private func report(_ worker: CliTeamWorkerView) -> some View {
        let remote = run.remoteDeviceName(for: worker, deviceName: deviceName)
        let findings = worker.findingsCount.flatMap { $0 > 0 ? "\($0) 个问题" : nil }
        let permission = CliPermissions.label(engine: worker.engine, mode: worker.permissions)
        let info = [worker.name, worker.role, permission, remote, findings].compactMap { $0 }.joined(separator: " · ")
        let issues = worker.gate?.issues ?? []
        let accepted = worker.status != .failed && worker.gate?.phase == "accepted"
        let label = accepted ? (worker.gate?.state?.label ?? worker.status.label) : worker.status.label
        return VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 6) {
                AgentEngineIcon(engine: worker.engine, tone: .idle, size: 18, showStatusDot: false)
                VStack(alignment: .leading, spacing: 2) {
                    Text(worker.title).font(Theme.font(12.5, weight: .medium)).foregroundStyle(Theme.nexAgentInk).lineLimit(2)
                    Text(info).font(.caption).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                }
                Spacer(minLength: 4)
                teamStatusPill(label, tone: accepted ? .reported : workerTone(worker.status))
            }
            if let summary = worker.summary, !summary.isEmpty {
                Text(summary).font(.caption).foregroundStyle(Theme.nexAgentInk)
                    .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            }
            if !issues.isEmpty { CliReviewIssueList(issues: issues, size: 12) }
        }
        .padding(.vertical, 4)
    }
}

private struct WorkerRowContextMenu: ViewModifier {
    let sessionKey: CliSessionKey?
    let enabled: Bool
    let onPeekSession: ((CliSessionKey) -> Void)?
    let onOpenSideSession: ((CliSessionKey) -> Void)?

    @ViewBuilder
    func body(content: Content) -> some View {
        if enabled, let sessionKey {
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
            }
        } else {
            content
        }
    }
}

#if os(iOS)
/// Keep the old session covered during the sheet's dismissal animation.
struct AgentTeamSwitchState {
    var showing = false
    private(set) var destination: CliSessionKey?
    var coversDetail: Bool { showing || destination != nil }

    mutating func choose(_ key: CliSessionKey) {
        destination = key
        showing = false
    }
}

/// A single run has one lead and a flat roster. Keep the server's order
/// stable while status updates arrive, including for agents of the same engine.
struct AgentTeamSwitcher: View {
    let model: CliAgentsModel
    let run: CliTeamRunView
    let selectedKey: CliSessionKey
    let onSelect: (CliSessionKey) -> Void
    @Binding var picker: AgentTeamSwitchState

    @Environment(\.dynamicTypeSize) private var typeSize

    private struct Peer: Identifiable {
        let worker: CliTeamWorkerView
        let key: CliSessionKey?
        let status: CliTeamWorkerStatus
        var id: String { worker.id }
    }

    private var roster: [Peer] {
        let visible = run.visibleWorkers
        guard visible.count > 1 else { return [] }
        let keys = Set(visible.compactMap(\.sessionKey))
        let sessions = model.sessions.reduce(into: [CliSessionKey: CliSession]()) { result, session in
            if keys.contains(session.key) { result[session.key] = session }
        }
        let pending = model.pendingCounts
        return visible.compactMap { worker in
            let session = worker.sessionKey.flatMap { sessions[$0] }
            if let session, model.isDeleted(session) || model.isArchived(session) { return nil }
            let waiting = worker.sessionKey.map { (pending[$0] ?? 0) > 0 } == true
            var status = worker.status
            if waiting || (session?.online == true && session?.state == .waiting) {
                status = .waiting
            } else if status != .waiting && session?.online == true && session?.state == .running {
                status = .running
            }
            return Peer(worker: worker, key: session?.key, status: status)
        }
    }

    private func summary(_ peers: [Peer]) -> String {
        let waiting = peers.filter { $0.status == .waiting }.count
        let working = peers.filter { $0.status.isWorking }.count
        let done = peers.filter { $0.status == .reported }.count
        return [
            waiting > 0 ? "\(waiting) 待处理" : nil,
            run.status == .paused ? "已暂停" : working > 0 ? "\(working) 工作中" : nil,
            done > 0 ? "\(done) 已汇报" : nil
        ].compactMap { $0 }.joined(separator: " · ")
    }

    var body: some View {
        let peers = roster
        let lead = selectedKey == run.leadKey
        if peers.count > 1 || picker.coversDetail {
            Button { picker.showing = true } label: {
                if lead {
                    HStack(spacing: 12) {
                        HStack(spacing: -6) {
                            ForEach(peers.prefix(3)) { peer in
                                AgentEngineIcon(engine: peer.worker.engine, tone: .idle, size: 24, showStatusDot: false)
                                    .background(Circle().fill(Theme.nexAgentInset).padding(-2))
                            }
                        }
                        VStack(alignment: .leading, spacing: 2) {
                            Text("\(peers.count) 个 Agent").font(.subheadline.weight(.semibold))
                            Text(summary(peers)).font(.caption)
                                .foregroundStyle(peers.contains { $0.status == .waiting } ? Theme.nexAgentWarn : Theme.muted)
                        }
                        .multilineTextAlignment(.leading)
                        Spacer(minLength: 0)
                        Image(systemName: "chevron.down").font(.footnote.weight(.medium)).foregroundStyle(Theme.muted)
                    }
                    .padding(.horizontal, 16).padding(.vertical, 7)
                    .frame(minHeight: 44).background(Theme.nexAgentInset)
                    .contentShape(Rectangle())
                } else {
                    HStack(spacing: 3) {
                        Image(systemName: "person.2").font(.body)
                        Image(systemName: "chevron.down").font(.caption2.bold())
                    }
                    .frame(minWidth: 48, minHeight: 48)
                    .contentShape(Rectangle())
                }
            }
            .foregroundStyle(Theme.ink)
            .chatPress(.row)
            .accessibilityLabel(lead ? "查看协作，\(peers.count) 个 Agent" : "切换协作 Agent")
            .accessibilityValue(summary(peers))
            .onDisappear { picker = AgentTeamSwitchState() }
            .sheet(isPresented: $picker.showing, onDismiss: {
                defer { picker = AgentTeamSwitchState() }
                if let destination = picker.destination, peers.contains(where: { $0.key == destination }) { onSelect(destination) }
            }) {
                NavigationStack {
                    ScrollView {
                        VStack(spacing: 0) {
                            ForEach(peers) { peer in
                                row(peer)
                            }
                        }
                        .padding(.horizontal, 12)
                    }
                    .background(Theme.nexAgentCanvas)
                    .navigationTitle("协作 Agent")
                    .navigationBarTitleDisplayMode(.inline)
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button("关闭", systemImage: "xmark") { picker.showing = false }
                                .accessibilityLabel("关闭协作列表")
                        }
                    }
                }
                .presentationDetents(typeSize >= .xxLarge || peers.count > 4 ? [.large] : [.medium, .large])
                .presentationDragIndicator(.visible)
            }
        }
    }

    private func row(_ peer: Peer) -> some View {
        let worker = peer.worker
        let selected = peer.key == selectedKey
        let remoteDevice = run.remoteDeviceName(for: worker, deviceName: { model.deviceDisplayName(for: $0) })
        let info = [worker.name, worker.role, remoteDevice].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
        let layout = typeSize >= .xxLarge ? AnyLayout(VStackLayout(alignment: .leading, spacing: 6))
                                          : AnyLayout(HStackLayout(spacing: 8))
        return Button {
            if let key = peer.key { picker.choose(key) }
        } label: {
            HStack(spacing: 12) {
                AgentEngineIcon(engine: worker.engine, tone: cliTone(for: peer.status), size: 30, showStatusDot: false)
                layout {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(worker.title).font(.subheadline.weight(.medium)).foregroundStyle(Theme.ink)
                            .lineLimit(typeSize.isAccessibilitySize ? nil : 2)
                        Text(info).font(.footnote).foregroundStyle(Theme.muted)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    teamStatusPill(peer.status.label, tone: workerTone(peer.status)).fixedSize()
                }
                Image(systemName: selected ? "checkmark" : "chevron.right")
                    .font(.caption.weight(.semibold)).foregroundStyle(selected ? Theme.ink : Theme.muted)
                    .frame(width: 14).opacity(peer.key == nil ? 0 : 1)
            }
            .multilineTextAlignment(.leading)
            .padding(12).frame(minHeight: 56)
            .background(selected ? Theme.nexAgentSelected : Color.clear, in: RoundedRectangle(cornerRadius: 14))
            .contentShape(Rectangle())
        }
        .chatPress(.row)
        .accessibilityLabel("\(selected ? "当前" : "切换到")，\(worker.title)，\(worker.name)，\(peer.status.label)")
        .accessibilityAddTraits(selected ? .isSelected : [])
        .disabled(peer.key == nil || selected)
    }
}
#endif

// MARK: - Worker Back-to-Lead Banner

struct AgentTeamWorkerBanner: View {
    let binding: CliTeamWorkerBinding
    let leadTitle: String
    let session: CliSession
    let pendingCount: Int
    let onOpenLead: (CliSessionKey) -> Void

    private var statusTone: TeamStatusTone {
        if pendingCount > 0 || session.state == .waiting || binding.worker.status == .waiting { return .waiting }
        if session.online && (session.state == .running || binding.worker.status == .starting) { return .running }
        if binding.worker.status == .failed { return .failed }
        if binding.worker.status == .reported { return .reported }
        return .stopped
    }

    private var statusLabel: String {
        switch statusTone {
        case .waiting: "等你处理"
        case .running: "工作中"
        default: binding.worker.status.label
        }
    }

    #if os(iOS)
    @Environment(\.dynamicTypeSize) private var typeSize

    private var phoneBanner: some View {
        let title = leadTitle.isEmpty ? binding.run.title : leadTitle
        let permission = CliPermissions.label(engine: binding.worker.engine, mode: binding.worker.permissions)
        let detail = [binding.worker.name, binding.worker.role, permission].compactMap { $0 }
            .filter { !$0.isEmpty }.joined(separator: " · ")
        let layout = typeSize >= .xxLarge
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 5))
            : AnyLayout(HStackLayout(spacing: 10))
        return Button { onOpenLead(binding.run.leadKey) } label: {
            layout {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Image(systemName: "arrow.turn.up.left").font(.footnote.weight(.medium))
                        .foregroundStyle(Theme.muted)
                    VStack(alignment: .leading, spacing: 3) {
                        Text("来自 \(title)").font(.subheadline.weight(.medium)).foregroundStyle(Theme.ink)
                            .lineLimit(typeSize.isAccessibilitySize ? 3 : 2)
                        Text(detail).font(.caption).foregroundStyle(Theme.muted)
                            .lineLimit(typeSize.isAccessibilitySize ? nil : 2)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                teamStatusPill(statusLabel, tone: statusTone).fixedSize()
            }
            .multilineTextAlignment(.leading)
            .padding(.horizontal, 16).padding(.vertical, 8)
            .frame(minHeight: 44)
            .background(Theme.nexAgentInset)
            .contentShape(Rectangle())
        }
        .chatPress(.row)
        .accessibilityLabel("打开主会话，\(title)")
        .accessibilityValue("\(detail)，\(statusLabel)")
    }
    #endif

    var body: some View {
        #if os(iOS)
        phoneBanner
        #else
        HStack(spacing: 8) {
            Button { onOpenLead(binding.run.leadKey) } label: {
                HStack(spacing: 5) {
                    LucideIcon(glyph: .network, size: 12.5).foregroundStyle(Theme.nexAgentAccent)
                    Text("协作 · 来自").font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted)
                    Text(leadTitle.isEmpty ? binding.run.title : leadTitle)
                        .font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help("返回主会话")

            Spacer(minLength: 6)

            HStack(spacing: 5) {
                if let role = binding.worker.role, !role.isEmpty {
                    Text(role).font(Theme.font(11.5)).foregroundStyle(Theme.nexAgentMuted)
                    Text("·").font(Theme.font(11)).foregroundStyle(Theme.nexAgentMuted)
                }
                Text(CliPermissions.label(engine: binding.worker.engine, mode: binding.worker.permissions))
                    .font(Theme.font(11.5))
                    .foregroundStyle(binding.worker.permissions == .readonly ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                Text("·").font(Theme.font(11)).foregroundStyle(Theme.nexAgentMuted)
                Text(binding.worker.name).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                teamStatusPill(statusLabel, tone: statusTone)
            }
        }
        .padding(.horizontal, 16).padding(.vertical, 7)
        .background(Theme.nexAgentInset)
        .overlay(alignment: .bottom) { Rectangle().fill(Theme.nexAgentBorder).frame(height: 1) }
        #endif
    }
}

// MARK: - Collaboration Transcript Card

struct AgentTeamMessageCard: View {
    let card: CliTeamCard
    var liveStatus: CliTeamWorkerStatus? = nil
    var onSelectSession: ((CliSessionKey) -> Void)? = nil
    @State private var hoveringView = false
    @State private var expanded = false

    private static let maxBriefFiles = 4

    private var isDispatch: Bool { card.kind == .task || card.kind == .followup }
    private var headerEngine: CliEngine? {
        isDispatch ? (card.targetEngine ?? card.actorEngine) : (card.actorEngine ?? card.targetEngine)
    }
    private var isReportLike: Bool { card.kind == .report || card.kind == .review || card.kind == .escalation }
    private var isSummaryCard: Bool { isDispatch || isReportLike }
    private var isBlocked: Bool {
        card.kind == .escalation || card.outcome == "blocked" || (card.blocker?.isEmpty == false && card.outcome != "succeeded")
    }

    private var symbol: String {
        if card.outcome == "failed" { return "xmark.circle.fill" }
        if isBlocked { return "exclamationmark.triangle.fill" }
        switch card.kind {
        case .task: return "paperplane.fill"
        case .report, .done: return "checkmark.circle.fill"
        case .review: return "checklist"
        case .followup: return "wrench.and.screwdriver.fill"
        case .question: return "questionmark.circle.fill"
        case .answer: return "arrowshape.turn.up.left.fill"
        case .nudge: return "bell.fill"
        case .escalation: return "exclamationmark.triangle.fill"
        }
    }

    private func normalizeComparable(_ text: String) -> String { AgentTeamTextCompare.normalize(text) }

    private func markedText(_ text: String, dot: Color, ink: Color = Theme.muted) -> some View {
        HStack(spacing: 5) {
            Circle().fill(dot).frame(width: 6, height: 6)
            Text(text).font(Theme.font(12).monospacedDigit()).foregroundStyle(ink)
        }
        .fixedSize()
    }

    private func statusLabel(_ label: String, tone: TeamStatusTone) -> some View {
        let color: Color = switch tone {
        case .waiting, .paused: Theme.approval
        case .failed: Theme.danger
        case .reported: Theme.success
        case .running, .stopped: Theme.muted
        }
        return markedText(label, dot: color, ink: tone == .reported ? Theme.muted : color)
    }

    private func severityLabel(_ text: String, severity: String) -> some View {
        let color: Color = switch severity.lowercased() {
        case "p0", "p1", "critical", "high": Theme.danger
        case "p2", "medium": Theme.approval
        case "clean": Theme.success
        default: Theme.muted
        }
        return markedText(text, dot: color)
    }

    private var metadata: String {
        var parts: [String] = []
        if isDispatch, let assignee = card.assignee, !assignee.isEmpty {
            parts.append("指派 \(assignee)")
        } else if isReportLike, let worker = card.workerName, !worker.isEmpty {
            parts.append("工人 \(worker)")
        }
        if !parts.isEmpty, let role = card.role, !role.isEmpty {
            parts.append(role)
        }
        if isReportLike, let task = card.taskTitle, !task.isEmpty {
            parts.append("任务 \(task)")
        }
        return parts.joined(separator: " · ")
    }

    // The synthetic worker row has a live status, a session and an assignee.
    // Keep transcript messages with their original metadata and disclosure.
    private var phoneAssignment: Bool {
        #if os(iOS)
        liveStatus != nil && card.kind == .task && card.assignee?.isEmpty == false
        #else
        false
        #endif
    }

    #if os(iOS)
    @ViewBuilder private func assignmentHeader(_ status: (label: String, tone: TeamStatusTone)?) -> some View {
        let title = card.taskTitle ?? card.subtitle ?? card.heading
        let info = [card.heading, card.role].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
        let row = HStack(spacing: 10) {
            if let engine = headerEngine {
                AgentEngineIcon(engine: engine, tone: .idle, size: 16, showStatusDot: false)
            }
            VStack(alignment: .leading, spacing: 4) {
                Text(title).font(Theme.font(14, weight: .semibold)).foregroundStyle(Theme.ink)
                    .lineLimit(3).fixedSize(horizontal: false, vertical: true)
                Text(info).font(.caption).foregroundStyle(Theme.muted).lineLimit(2)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if let status { statusLabel(status.label, tone: status.tone) }
            if card.jumpKey != nil && onSelectSession != nil {
                Image(systemName: "chevron.right").font(.caption.bold()).foregroundStyle(Theme.muted)
            }
        }
        .multilineTextAlignment(.leading)
        .padding(.horizontal, 12).padding(.vertical, AgentSessionLayout.isPhone ? 11 : 10)
        .frame(minHeight: AgentSessionLayout.isPhone ? 56 : 48).contentShape(Rectangle())

        if let key = card.jumpKey, let onSelectSession {
            Button { onSelectSession(key) } label: { row }
                .chatPress(.row)
                .accessibilityLabel("打开子会话，\(title)")
                .accessibilityValue([info, status?.label].compactMap { $0 }.joined(separator: "，"))
        } else {
            row
        }
    }
    #endif

    var body: some View {
        let status: (label: String, tone: TeamStatusTone)? = if card.outcome == "failed" {
            ("失败", .failed)
        } else if isBlocked {
            ("已阻塞", .failed)
        } else if card.outcome == "succeeded" {
            ("已完成", .reported)
        } else if let liveStatus {
            (liveStatus.label, workerTone(liveStatus))
        } else {
            nil
        }

        let normGoal = card.goal.map(normalizeComparable) ?? ""
        let normBrief = card.brief.map(normalizeComparable) ?? ""
        let normBlocker = card.blocker.map(normalizeComparable) ?? ""

        let showDispatchBrief: String? = if isDispatch {
            if let b = card.brief, !b.isEmpty, normBrief != normGoal { b }
            else if card.goal?.isEmpty != false { card.body }
            else { nil }
        } else { nil }

        let showReportBrief: String? = if isReportLike {
            if let b = card.brief, !b.isEmpty, normBrief != normBlocker { b }
            else if card.blocker?.isEmpty != false { card.body }
            else { nil }
        } else { nil }

        let showGenericBody: String? = !isSummaryCard ? (card.brief ?? card.body) : nil

        let renderedFallbackBody = (card.body?.isEmpty == false) && (
            (isDispatch && card.brief?.isEmpty != false && card.goal?.isEmpty != false)
            || (isReportLike && card.brief?.isEmpty != false && card.blocker?.isEmpty != false)
        )

        let findingCounts = card.findingCounts
        let totalFindings = findingCounts.reduce(0) { $0 + $1.count }
        let showReviewStrip = card.kind == .review && (!findingCounts.isEmpty || card.outcome != "failed")
        let showBlockerInfo = (card.blocker?.isEmpty == false) || (card.needsHelp?.isEmpty == false)

        let visibleSummaryText = normalizeComparable(
            [card.goal, showDispatchBrief, showReportBrief, card.blocker, card.needsHelp]
                .compactMap { $0 }
                .joined(separator: " ")
        )
        let normBody = card.body.map(normalizeComparable) ?? ""
        let hasExtraBody = isSummaryCard
            && (card.body?.isEmpty == false)
            && !renderedFallbackBody
            && !normBody.isEmpty
            && (visibleSummaryText.isEmpty || !visibleSummaryText.contains(normBody))
        let visibleFiles = expanded ? card.files : Array(card.files.prefix(Self.maxBriefFiles))
        let hiddenFiles = max(0, card.files.count - visibleFiles.count)
        let hasExtraFiles = card.files.count > Self.maxBriefFiles
        let hasFindingsDetails = !card.findings.isEmpty
        let canExpand = isSummaryCard && (hasExtraBody || hasExtraFiles || hasFindingsDetails)

        let cardShape = RoundedRectangle(cornerRadius: 12, style: .continuous)
        let meta = phoneAssignment ? "" : metadata
        let hasContent = !meta.isEmpty
            || (isDispatch && ((card.goal?.isEmpty == false) || (showDispatchBrief?.isEmpty == false)))
            || showReviewStrip
            || (showReportBrief?.isEmpty == false)
            || showBlockerInfo
            || (showGenericBody?.isEmpty == false)
            || !visibleFiles.isEmpty
            || canExpand

        VStack(alignment: .leading, spacing: 0) {
            if phoneAssignment {
                #if os(iOS)
                assignmentHeader(status)
                #endif
            } else {
                HStack(spacing: 6) {
                    if let engine = headerEngine {
                        AgentEngineIcon(engine: engine, tone: .idle, size: 16, showStatusDot: false)
                    } else {
                        Image(systemName: symbol).font(.system(size: 12.5)).foregroundStyle(Theme.muted).frame(width: 16, height: 16)
                    }
                    Text(card.kind.badge)
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.muted)
                        .fixedSize()
                    HStack(spacing: 4) {
                        Text(card.heading).font(Theme.font(14, weight: .semibold)).foregroundStyle(Theme.ink)
                            .lineLimit(1).layoutPriority(1)
                        if let sub = card.subtitle, !sub.isEmpty {
                            Text("· \(sub)").font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                        }
                    }
                    Spacer(minLength: 0)
                    if let status {
                        statusLabel(status.label, tone: status.tone)
                    }
                    if let jumpKey = card.jumpKey, let onSelectSession {
                        Button { onSelectSession(jumpKey) } label: {
                            HStack(spacing: 2) {
                                Text("查看").font(Theme.font(11.5, weight: .medium))
                                Image(systemName: "chevron.right").font(.system(size: 10, weight: .semibold))
                            }
                            .foregroundStyle(hoveringView ? Theme.ink : Theme.muted)
                            .padding(.horizontal, 5).frame(height: 24)
                            .background(hoveringView ? Theme.inset : .clear, in: RoundedRectangle(cornerRadius: 8))
                            .fixedSize()
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .onHover { hoveringView = $0 }
                    }
                }
                .padding(.horizontal, 12).padding(.vertical, 9)
            }

            if hasContent {
                VStack(alignment: .leading, spacing: 9) {
                    if !meta.isEmpty {
                        Text(meta)
                            .font(Theme.font(12.5))
                            .foregroundStyle(Theme.muted)
                            .accessibilityLabel(isDispatch ? "派发对象" : "汇报信息")
                            .accessibilityValue(meta)
                    }

                    if isDispatch && ((card.goal?.isEmpty == false) || (showDispatchBrief?.isEmpty == false)) {
                        VStack(alignment: .leading, spacing: 6) {
                            if let goal = card.goal, !goal.isEmpty {
                                HStack(alignment: .firstTextBaseline, spacing: 8) {
                                    Text("目标")
                                        .font(Theme.font(11.5, weight: .semibold))
                                        .foregroundStyle(Theme.nexAgentMuted)
                                        .frame(width: 30, alignment: .leading)
                                    Text(goal)
                                        .font(Theme.font(13.5, weight: .semibold))
                                        .foregroundStyle(Theme.nexAgentInk)
                                        .textSelection(.enabled)
                                }
                            }
                            if let briefText = showDispatchBrief, !briefText.isEmpty {
                                if card.goal?.isEmpty == false {
                                    HStack(alignment: .top, spacing: 8) {
                                        Text("内容")
                                            .font(Theme.font(11.5, weight: .semibold))
                                            .foregroundStyle(Theme.nexAgentMuted)
                                            .frame(width: 30, alignment: .leading)
                                            .padding(.top, 2)
                                        MarkdownText(source: briefText, fontSize: 13.5)
                                    }
                                } else {
                                    MarkdownText(source: briefText, fontSize: 13.5)
                                }
                            }
                        }
                    }

                    if showReviewStrip {
                        OutlineFlow(spacing: 6) {
                            if !findingCounts.isEmpty {
                                Text("发现 \(totalFindings) 个问题")
                                    .font(Theme.font(12.5, weight: .semibold).monospacedDigit())
                                    .foregroundStyle(Theme.nexAgentInk)
                                    .frame(height: 22)
                                ForEach(findingCounts) { entry in
                                    let isP = entry.label.range(of: #"^P\d$"#, options: [.regularExpression, .caseInsensitive]) != nil
                                    let text = isP ? "\(entry.count) 个 \(entry.label)" : "\(entry.count) 个\(entry.label)优先级"
                                    severityLabel(text, severity: entry.severity)
                                }
                            } else {
                                severityLabel("未发现问题", severity: "clean")
                            }
                        }
                        .accessibilityLabel("审查问题简报")
                    }

                    if let reportBrief = showReportBrief, !reportBrief.isEmpty {
                        MarkdownText(source: reportBrief, fontSize: 13.5)
                    }

                    if showBlockerInfo {
                        VStack(alignment: .leading, spacing: 6) {
                            if let blocker = card.blocker, !blocker.isEmpty {
                                HStack(alignment: .top, spacing: 6) {
                                    markedText("阻塞原因", dot: Theme.danger, ink: Theme.danger)
                                    Text(blocker)
                                        .font(Theme.font(13))
                                        .foregroundStyle(Theme.nexAgentInk)
                                        .textSelection(.enabled)
                                }
                            }
                            if let needsHelp = card.needsHelp, !needsHelp.isEmpty {
                                HStack(alignment: .top, spacing: 6) {
                                    markedText("需要协助", dot: Theme.approval, ink: Theme.approval)
                                    Text(needsHelp)
                                        .font(Theme.font(13))
                                        .foregroundStyle(Theme.nexAgentInk)
                                        .textSelection(.enabled)
                                }
                            }
                        }
                        .accessibilityLabel("阻塞与协助信息")
                    }

                    if let text = showGenericBody, !text.isEmpty {
                        MarkdownText(source: text, fontSize: 13.5)
                    }

                    if !visibleFiles.isEmpty {
                        OutlineFlow(spacing: 6) {
                            ForEach(visibleFiles, id: \.self) { file in
                                HStack(spacing: 4) {
                                    Image(systemName: "doc.text").font(.system(size: 10.5))
                                    Text(file).font(.system(size: 12, design: .monospaced)).lineLimit(1)
                                }
                                .foregroundStyle(Theme.nexAgentMuted)
                                .padding(.horizontal, 8).padding(.vertical, 3)
                                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                            }
                            if hiddenFiles > 0 {
                                Text("+\(hiddenFiles) 个文件")
                                    .font(.system(size: 11.5, design: .monospaced))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                    .padding(.horizontal, 8).padding(.vertical, 3)
                                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                            }
                        }
                    }

                    if expanded {
                        VStack(alignment: .leading, spacing: 8) {
                            Divider().overlay(Theme.nexAgentBorder)
                            if !card.findings.isEmpty {
                                VStack(alignment: .leading, spacing: 6) {
                                    ForEach(card.findings) { finding in
                                        HStack(alignment: .top, spacing: 8) {
                                            severityLabel(finding.severityLabel, severity: finding.severity)
                                            VStack(alignment: .leading, spacing: 2) {
                                                Text(finding.line.map { "\(finding.file):\($0)" } ?? finding.file)
                                                    .font(.system(size: 11.5, design: .monospaced))
                                                    .foregroundStyle(Theme.nexAgentMuted)
                                                Text(finding.issue)
                                                    .font(Theme.font(13))
                                                    .foregroundStyle(Theme.nexAgentInk)
                                                    .textSelection(.enabled)
                                            }
                                        }
                                    }
                                }
                            }
                            if hasExtraBody, let fullBody = card.body, !fullBody.isEmpty {
                                MarkdownText(source: fullBody, fontSize: 13)
                            }
                        }
                    }

                    if canExpand {
                        HStack {
                            Button {
                                withAnimation(.easeOut(duration: 0.16)) { expanded.toggle() }
                            } label: {
                                HStack(spacing: 4) {
                                    Image(systemName: expanded ? "chevron.up" : "chevron.down")
                                        .font(.system(size: 10.5, weight: .semibold))
                                    Text(expanded ? "收起详情" : "查看详情")
                                        .font(Theme.font(12, weight: .medium))
                                }
                                .foregroundStyle(Theme.muted)
                            }
                            .buttonStyle(.plain)
                            Spacer(minLength: 0)
                        }
                    }
                }
                .padding(.horizontal, 12)
                .padding(.bottom, 12)
            }
        }
        .background(Theme.card)
        .clipShape(cardShape)
        .overlay(cardShape.strokeBorder(Theme.border, lineWidth: 1))
    }
}

// MARK: - Settings › 协作

struct AgentTeamSettingsView: View {
    let workspace: WorkspaceStore
    var active = true
    var onSessionsChanged: (@MainActor @Sendable () async -> Void)? = nil
    @Environment(\.locale) private var locale
    @State private var settings = CliTeamSettings.defaults
    @State private var scriptDraft = ""
    @State private var loaded = false
    @State private var saving = false
    @State private var savingScript = false
    @State private var saved = false
    @State private var scriptSaved = false
    @State private var error = ""
    @State private var scriptError = ""
    @State private var workerHistoryOpen = false

    private let workerCounts = Array(1...CliTeamSettings.maxWorkerLimit)
    private let supportedEngines: [CliEngine] = [.claude, .codex, .agy, .pi]
    private let scriptPlaceholder = """
    用自然语言描述协作规则，主会话开启协作时注入提示词，例如：
    - 主会话只负责规划、派发与审查闭环，不直接改业务代码
    - 实现用 Claude，独立审查用 Codex（high 推理强度）
    - 前后端改动分别在独立 worktree 并行
    """

    private var normalizedScriptDraft: String {
        CliTeamSettings.normalizeScript(scriptDraft).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var scriptDirty: Bool {
        normalizedScriptDraft != settings.script
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            #if os(macOS)
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("协作").font(Theme.font(20, weight: .semibold))
                    Spacer()
                    if saved {
                        Label("已保存", systemImage: "checkmark").font(.caption.weight(.medium)).foregroundStyle(Theme.success)
                    } else if !loaded {
                        Text("加载中…").font(.caption).foregroundStyle(Theme.muted)
                    }
                }
                Divider().overlay(Theme.border).padding(.top, 10)
            }
            #else
            HStack {
                Text("派活方式").font(.subheadline.weight(.semibold))
                Spacer()
                if saved {
                    Label("已保存", systemImage: "checkmark").font(.caption.weight(.medium)).foregroundStyle(Theme.success)
                } else if !loaded {
                    Text("加载中…").font(.caption).foregroundStyle(Theme.muted)
                }
            }
            #endif

            // Section 1: Dispatch mode + max workers + allowNexInAsk
            VStack(alignment: .leading, spacing: 14) {
                #if os(macOS)
                Text("派活方式").font(Theme.font(13.5, weight: .semibold))
                #endif

                VStack(spacing: 8) {
                    ForEach(CliTeamDispatchMode.allCases, id: \.self) { mode in
                        let on = settings.dispatchMode == mode
                        Button {
                            update(CliTeamSettingsPatch(dispatchMode: mode))
                        } label: {
                            HStack(spacing: 10) {
                                Image(systemName: on ? "largecircle.fill.circle" : "circle")
                                    .font(.system(size: 15))
                                    .foregroundStyle(on ? Theme.brand : Theme.muted)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(mode.label).font(Theme.font(13, weight: .semibold)).foregroundStyle(Theme.foreground)
                                    Text(mode.hint).font(.caption).foregroundStyle(Theme.muted)
                                }
                                Spacer(minLength: 0)
                            }
                            .padding(.horizontal, 12).padding(.vertical, 10)
                            .background(on ? Theme.brandSoft : Theme.secondary.opacity(0.45), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(on ? Theme.brand : Theme.border))
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .disabled(saving)
                    }
                }

                Divider().overlay(Theme.border)

                HStack {
                    Text("单个主会话工人上限").font(Theme.font(13, weight: .medium))
                    Spacer()
                    Picker("单个主会话工人上限", selection: Binding(
                        get: { settings.maxWorkers },
                        set: { update(CliTeamSettingsPatch(maxWorkers: $0)) }
                    )) {
                        ForEach(workerCounts, id: \.self) { n in
                            Text("\(n) 个工人").tag(n)
                        }
                    }
                    .labelsHidden()
                    .disabled(saving)
                }

                Divider().overlay(Theme.border)

                Toggle(isOn: Binding(
                    get: { settings.allowNexInAsk },
                    set: { update(CliTeamSettingsPatch(allowNexInAsk: $0)) }
                )) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("询问模式下默认放行 nex 命令").font(Theme.font(13, weight: .medium))
                        Text("仅放行单条 nex 命令，不含管道、重定向或拼接语句。").font(.caption).foregroundStyle(Theme.muted)
                    }
                }
                .tint(Theme.brand)
                .disabled(saving)

                Divider().overlay(Theme.border)

                HStack {
                    Text("网络").font(Theme.font(13, weight: .medium))
                    Spacer()
                    Picker("网络", selection: Binding(
                        get: { settings.networkProxy },
                        set: { update(CliTeamSettingsPatch(networkProxy: $0)) }
                    )) {
                        ForEach(CliNetworkProxyMode.allCases, id: \.self) { mode in
                            Text(mode.label).tag(mode)
                        }
                    }
                    .labelsHidden()
                    .disabled(saving)
                }

                Divider().overlay(Theme.border)

                Button {
                    workerHistoryOpen = true
                } label: {
                    HStack(spacing: 8) {
                        Text(CliWorkerHistoryLabels.forLocale(locale).entry)
                            .font(Theme.font(13, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                        Spacer()
                        Image(systemName: "chevron.right")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(Theme.muted)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
            .padding(16)
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border))

            // Section 2: Collaboration Script
            VStack(alignment: .leading, spacing: 12) {
                HStack(spacing: 8) {
                    Text("协作脚本").font(Theme.font(13.5, weight: .semibold))
                    Spacer()
                    if scriptSaved {
                        Label("已保存", systemImage: "checkmark").font(.caption.weight(.medium)).foregroundStyle(Theme.success)
                    }
                    if !scriptDraft.isEmpty {
                        Text("\(scriptDraft.count) / \(CliTeamSettings.maxScriptChars)")
                            .font(.caption2)
                            .foregroundStyle(Theme.muted)
                            .monospacedDigit()
                    }
                }

                ZStack(alignment: .topLeading) {
                    if scriptDraft.isEmpty {
                        Text(scriptPlaceholder)
                            .font(Theme.font(13))
                            .foregroundStyle(Theme.muted.opacity(0.65))
                            .padding(.horizontal, 12)
                            .padding(.vertical, 10)
                            .allowsHitTesting(false)
                    }
                    TextEditor(text: Binding(
                        get: { scriptDraft },
                        set: { next in
                            let clamped = next.count > CliTeamSettings.maxScriptChars
                                ? String(next.prefix(CliTeamSettings.maxScriptChars))
                                : next
                            if clamped != scriptDraft {
                                scriptDraft = clamped
                                scriptSaved = false
                            }
                        }
                    ))
                    .font(Theme.font(13))
                    .scrollContentBackground(.hidden)
                    .autocorrectionDisabled()
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    #endif
                    .padding(.horizontal, 8)
                    .padding(.vertical, 6)
                    .frame(minHeight: 132, maxHeight: 260)
                    .disabled(saving)
                    .accessibilityLabel("协作脚本")
                }
                .background(Theme.secondary.opacity(0.45), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border))

                if !scriptError.isEmpty {
                    Text(scriptError).font(.caption).foregroundStyle(Theme.danger)
                }

                HStack(spacing: 10) {
                    Button {
                        update(CliTeamSettingsPatch(script: normalizedScriptDraft))
                    } label: {
                        Text(savingScript ? "保存中…" : "保存脚本")
                            .font(Theme.font(12.5, weight: .semibold))
                            .foregroundStyle(Theme.primaryForeground)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 7)
                            .background(Theme.primary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            .opacity(saving || !scriptDirty ? 0.5 : 1)
                    }
                    .buttonStyle(.plain)
                    .disabled(saving || !scriptDirty)

                    if scriptDirty {
                        Button {
                            scriptDraft = settings.script
                            scriptSaved = false
                            scriptError = ""
                        } label: {
                            Text("撤销修改")
                                .font(Theme.font(12.5, weight: .medium))
                                .foregroundStyle(Theme.foreground)
                                .padding(.horizontal, 12)
                                .padding(.vertical, 7)
                                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                        .buttonStyle(.plain)
                        .disabled(saving)
                    }
                }
            }
            .padding(16)
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border))

            // Section 3: Available Agents
            VStack(alignment: .leading, spacing: 12) {
                Text("可用 Agent").font(Theme.font(13.5, weight: .semibold))
                VStack(spacing: 0) {
                    ForEach(Array(supportedEngines.enumerated()), id: \.element) { idx, engine in
                        let installed = settings.installedEngines.contains(engine)
                        let enabled = settings.enabledEngines.contains(engine)
                        HStack(spacing: 10) {
                            AgentEngineIcon(engine: engine, tone: installed ? .idle : .offline, size: 22)
                            Text(agentName(engine)).font(Theme.font(13, weight: .semibold))
                            Text(installed ? "已安装" : "未检测到")
                                .font(.caption2.weight(.medium))
                                .foregroundStyle(installed ? Theme.success : Theme.muted)
                                .padding(.horizontal, 7).padding(.vertical, 2)
                                .background(installed ? Theme.successSoft : Theme.wash, in: Capsule())
                            Spacer()
                            Toggle("", isOn: Binding(
                                get: { enabled },
                                set: { next in
                                    var list = settings.enabledEngines
                                    if next { if !list.contains(engine) { list.append(engine) } }
                                    else { list.removeAll { $0 == engine } }
                                    update(CliTeamSettingsPatch(enabledEngines: list))
                                }
                            ))
                            .labelsHidden()
                            .tint(Theme.brand)
                            .disabled(saving || !installed)
                        }
                        .padding(.vertical, 10)
                        if idx < supportedEngines.count - 1 { Divider().overlay(Theme.border) }
                    }
                }
            }
            .padding(16)
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border))

            // Section 3: Safety Limits
            VStack(alignment: .leading, spacing: 10) {
                Text("安全上限").font(Theme.font(13.5, weight: .semibold))
                factRow("派活层级", "单层（工人不能再派活，可使用自身子代理）")
                Divider().overlay(Theme.border)
                factRow("协作消息上限", "每小时 \(settings.limits.mailPerHour) 条")
                Divider().overlay(Theme.border)
                factRow("空闲自动暂停", "\(settings.limits.idlePauseHours) 小时")
                Divider().overlay(Theme.border)
                factRow("启动失败熔断", "同一任务连续失败 \(settings.limits.circuitBreakerFailures) 次")
            }
            .padding(16)
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border))

            if !error.isEmpty {
                Text(error).font(.caption).foregroundStyle(Theme.danger)
            }
        }
        .task(id: active) {
            guard active else { return }
            await load()
        }
        .sheet(isPresented: $workerHistoryOpen) {
            AgentWorkerHistorySheet(
                client: workspace.client,
                onSessionsChanged: onSessionsChanged
            )
        }
    }

    private func factRow(_ title: String, _ value: String) -> some View {
        HStack(alignment: .firstTextBaseline) {
            Text(title).font(Theme.font(12.5)).foregroundStyle(Theme.muted)
            Spacer(minLength: 12)
            Text(value).font(Theme.font(12.5)).foregroundStyle(Theme.foreground).multilineTextAlignment(.trailing)
        }
    }

    private func load() async {
        do {
            let next = try await workspace.client.cliTeamSettings()
            settings = next
            scriptDraft = next.script
            error = ""
            scriptError = ""
        } catch {
            // Older Cores without /api/cli-agents/team-settings keep defaults silently.
        }
        loaded = true
    }

    private func update(_ patch: CliTeamSettingsPatch) {
        let isScript = patch.script != nil
        let previous = settings
        if let m = patch.dispatchMode { settings.dispatchMode = m }
        if let w = patch.maxWorkers { settings.maxWorkers = w }
        if let a = patch.allowNexInAsk { settings.allowNexInAsk = a }
        if let n = patch.networkProxy { settings.networkProxy = n }
        if let e = patch.enabledEngines { settings.enabledEngines = e }
        if let s = patch.script { settings.script = s }
        saving = true
        if isScript {
            savingScript = true
            scriptSaved = false
            scriptError = ""
        } else {
            saved = false
            error = ""
        }
        Task {
            defer {
                saving = false
                if isScript { savingScript = false }
            }
            do {
                let next = try await workspace.client.cliSaveTeamSettings(patch)
                settings = next
                if isScript {
                    scriptDraft = next.script
                    scriptSaved = true
                } else {
                    saved = true
                }
            } catch {
                settings = previous
                let message = CliErrorText.text(for: error, fallback: "保存失败")
                if isScript { scriptError = message }
                else { self.error = message }
            }
        }
    }
}

// MARK: - Helpers

enum TeamStatusTone { case running, waiting, reported, paused, failed, stopped }

private func workerTone(_ status: CliTeamWorkerStatus) -> TeamStatusTone {
    switch status {
    case .starting, .running: .running
    case .waiting: .waiting
    case .reported: .reported
    case .failed: .failed
    case .stopped: .stopped
    }
}

private func cliTone(for status: CliTeamWorkerStatus) -> CliTone {
    switch status {
    case .starting, .running: .running
    case .waiting: .waiting
    case .reported: .idle
    case .stopped, .failed: .stopped
    }
}

func teamStatusPill(_ label: String, tone: TeamStatusTone) -> some View {
    let fg: Color = switch tone {
    case .running, .reported: Theme.nexAgentAccent
    case .waiting, .paused: Theme.approval
    case .failed: Theme.danger
    case .stopped: Theme.nexAgentMuted
    }
    return Text(label)
        .font(Theme.font(10.5, weight: .semibold))
        .foregroundStyle(fg)
        .padding(.horizontal, 7).padding(.vertical, 2)
        .background(fg.opacity(0.14), in: Capsule())
}

/// Card bodies compare their texts several times per render; compile the patterns once.
private enum AgentTeamTextCompare {
    private static let steps: [(NSRegularExpression, String)] = [
        (try! NSRegularExpression(pattern: #"(^|\n)\s*#{1,6}\s+"#), "$1"),
        (try! NSRegularExpression(pattern: #"(^|\n)\s*(?:[-*•]|\d+[.)、])\s+"#), "$1"),
        (try! NSRegularExpression(pattern: #"\*\*([^*]+)\*\*"#), "$1"),
        (try! NSRegularExpression(pattern: #"__([^_]+)__"#), "$1"),
        (try! NSRegularExpression(pattern: #"`([^`]+)`"#), "$1"),
        (try! NSRegularExpression(pattern: #"\s+"#), " "),
    ]

    static func normalize(_ text: String) -> String {
        var value = text
        for (regex, template) in steps {
            value = regex.stringByReplacingMatches(in: value, range: NSRange(value.startIndex..., in: value), withTemplate: template)
        }
        return value.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }
}
