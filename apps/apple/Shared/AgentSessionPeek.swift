import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
#endif

// Agent area phase 3: read-only session peek card (iOS contextMenu preview + sheet,
// macOS anchored popover + Space shortcut + external sheet host).

/// Read-only peek card for one CLI session.
/// Prefers in-memory `model.transcripts[key]` cache; when `allowAsyncLoad` is true and no cached
/// transcript exists, performs a single one-shot HTTP read via `model.currentClient.cliItems(key:)`
/// without creating a WebSocket session subscription.
struct AgentSessionPeekView: View {
    let model: CliAgentsModel
    let bots: [Bot]
    let key: CliSessionKey
    var allowAsyncLoad: Bool = true
    var showActions: Bool = true
    var pinDisabled: Bool = false
    var onOpen: (() -> Void)? = nil
    var onPinRight: (() -> Void)? = nil
    var onClose: (() -> Void)? = nil

    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue
    @State private var fetchedItems: [CliItem]?
    @State private var loadingMessages = false
    @State private var loadError: String?

    private var session: CliSession? {
        model.displaySessions.first { $0.key == key && !model.isDeleted($0) }
    }

    private var attentionView: CliAttentionView? {
        CliLaunches.isLaunchKey(key) ? nil : model.attention?.byKey[key]
    }

    private func resolvedOwner(for view: CliAttentionView?) -> (botId: String, name: String)? {
        if let owner = view?.owner {
            return (owner.botId, owner.name)
        }
        if let dispatch = view?.dispatch {
            let name = bots.first(where: { $0.id == dispatch.botId })?.name ?? dispatch.botId
            return (dispatch.botId, name)
        }
        return nil
    }

    var body: some View {
        let _ = nexAgentSkinRaw
        VStack(alignment: .leading, spacing: 0) {
            if let session {
                if showActions {
                    ScrollView {
                        bodyContent(for: session)
                            .padding(14)
                    }
                    .scrollBounceBehavior(.basedOnSize)
                } else {
                    bodyContent(for: session)
                        .padding(14)
                }

                if showActions && (onOpen != nil || onPinRight != nil) {
                    Divider().overlay(Theme.nexAgentBorder)
                    actionBar(for: session)
                }
            } else {
                VStack(spacing: 8) {
                    Text("会话不存在")
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.nexAgentMuted)
                }
                .frame(maxWidth: .infinity, minHeight: 96)
                .padding(16)
            }
        }
        .background(Theme.nexAgentSurface)
        .task(id: "\(key)|\(allowAsyncLoad)") {
            fetchedItems = nil
            loadError = nil
            loadingMessages = false
            guard allowAsyncLoad, !CliLaunches.isLaunchKey(key) else { return }
            if let cached = model.transcripts[key], cached.loaded || !cached.items.isEmpty {
                return
            }
            loadingMessages = true
            defer { loadingMessages = false }
            do {
                let page = try await model.currentClient.cliItems(key: key)
                guard !Task.isCancelled else { return }
                fetchedItems = page.items
            } catch is CancellationError {
                return
            } catch {
                guard !Task.isCancelled else { return }
                loadError = CliErrorText.text(for: error, fallback: "读取最近消息失败")
            }
        }
    }

    @ViewBuilder
    private func bodyContent(for session: CliSession) -> some View {
        let view = attentionView
        let asked = model.pendingCounts[key] ?? 0
        let binding = model.teamIndex.workerBySession[key]
        let baseTone = CliSessions.tone(session)
        let workerState = binding?.worker.status
        let waiting = asked > 0 || baseTone == .waiting || workerState == .waiting
        let failedWorker = binding != nil && workerState == .failed
        let effectiveTone: CliTone = waiting ? .waiting
            : (baseTone == .running || (binding != nil && workerState == .starting && session.online)) ? .running
            : baseTone
        let owner = resolvedOwner(for: view)
        let pendingRecords = model.requests.pending(key, now: model.now)
        let activeRun = model.teamIndex.activeRunByLead[key].flatMap { $0.status.isLive ? $0 : nil }
        let teamCounts: (working: Int, waiting: Int)? = activeRun.map { _ in
            let byKey = Dictionary(model.displaySessions.map { ($0.key, $0) }, uniquingKeysWith: { a, _ in a })
            return model.teamIndex.activeWorkingWorkers(for: key, sessionsByKey: byKey, pending: model.pendingCounts)
        }

        let cachedTranscript = model.transcripts[key]
        let hasCachedTranscript = cachedTranscript.map { $0.loaded || !$0.items.isEmpty } ?? false
        let messageItems: [CliItem]? = hasCachedTranscript ? cachedTranscript?.items : fetchedItems
        let echoText = model.echoes[key]?.text
        let hasMessageData = messageItems != nil || (echoText?.isEmpty == false)
        let extracted = hasMessageData
            ? CliSessionPeekExtract.messages(
                from: messageItems ?? [],
                active: session.state == .running || session.state == .waiting,
                echoUserText: echoText
            )
            : nil

        VStack(alignment: .leading, spacing: 10) {
            // Header: engine icon + title + status + responsible Bot
            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .top, spacing: 8) {
                    AgentEngineIcon(engine: session.engine, tone: effectiveTone, size: 22, failed: failedWorker)
                        .padding(.top, 1)
                    Text(model.displayTitle(for: session))
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 0)
                }

                HStack(spacing: 8) {
                    statusBadge(session: session, view: view, asked: asked, effectiveTone: effectiveTone, failedWorker: failedWorker)
                        .fixedSize()
                    if let owner {
                        HStack(spacing: 5) {
                            AgentOwnerAvatar(botId: owner.botId, name: owner.name, bots: bots)
                            Text("\(owner.name) 负责")
                                .font(.system(size: 11.5))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .lineLimit(1)
                        }
                    }
                    Spacer(minLength: 0)
                }
            }

            if let view, view.phase == .error,
               let err = view.error?.trimmingCharacters(in: .whitespacesAndNewlines),
               !err.isEmpty {
                HStack(alignment: .top, spacing: 6) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.danger)
                        .padding(.top, 2)
                    Text(err)
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.danger)
                        .lineLimit(3)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(.horizontal, 10).padding(.vertical, 7)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.danger.opacity(0.10), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }

            // Dispatch details (title, rework n/2, needs_user question)
            if let dispatch = view?.dispatch {
                dispatchBlock(dispatch: dispatch, phase: view?.phase)
            }

            // Active team lead progress: 「n 个工作中 · m 个等待」
            if let activeRun, let counts = teamCounts {
                let isPaused = activeRun.status == .paused
                let highlight = counts.waiting > 0 || isPaused
                HStack(spacing: 6) {
                    Image(systemName: "network")
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(highlight ? Theme.approval : Theme.nexAgentAccent)
                    Text("\(counts.working) 个工作中 · \(counts.waiting) 个等待")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentInk)
                        .monospacedDigit()
                    if isPaused {
                        Text("已暂停")
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(Theme.approval)
                    }
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 10).padding(.vertical, 7)
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }

            // Pending requests summary
            if !pendingRecords.isEmpty {
                pendingRequestsBlock(records: pendingRecords)
            } else if session.online, session.state == .waiting,
                      let waitingFor = session.waitingFor?.trimmingCharacters(in: .whitespacesAndNewlines),
                      !waitingFor.isEmpty {
                pendingFallbackBlock(text: waitingFor)
            }

            // Latest user message (single line) & latest assistant reply (up to 12 lines)
            if let extracted {
                if !extracted.isEmpty {
                    messagesBlock(extracted)
                } else if allowAsyncLoad && !loadingMessages && loadError == nil {
                    Text("暂无对话记录")
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.nexAgentMuted)
                }
            } else if allowAsyncLoad {
                if loadingMessages {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text("正在读取最近消息…")
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.nexAgentMuted)
                    }
                    .padding(.vertical, 4)
                } else if let loadError {
                    Text(loadError)
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.danger)
                        .lineLimit(1)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder
    private func statusBadge(
        session: CliSession,
        view: CliAttentionView?,
        asked: Int,
        effectiveTone: CliTone,
        failedWorker: Bool
    ) -> some View {
        if let view, view.phase != .idle {
            switch CliAttention.badge(for: view, asked: asked) {
            case .tag:
                AgentAttentionBadgeView(view: view, asked: asked)
            case .doneDot:
                HStack(spacing: 5) {
                    AgentResultDot()
                    Text("新结果")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(Theme.attentionDone)
                }
                .padding(.horizontal, 8).padding(.vertical, 2)
                .background(Theme.attentionDone.opacity(0.14), in: Capsule())
            case nil:
                CliChip(text: CliSessions.statusLabel(session), tone: effectiveTone)
            }
        } else if asked > 0 {
            CliChip(text: asked > 1 ? "等你处理 \(asked)" : "等你处理", tone: .waiting)
        } else if failedWorker {
            CliChip(text: "失败", tone: .stopped, customColor: Theme.danger)
        } else {
            CliChip(text: CliSessions.statusLabel(session), tone: effectiveTone)
        }
    }

    private func dispatchBlock(dispatch: CliAttentionDispatch, phase: CliAttentionPhase?) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Image(systemName: "paperplane")
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.nexAgentMuted)
                Text(dispatch.title.isEmpty ? "派活中" : dispatch.title)
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(2)
                Spacer(minLength: 4)
                if dispatch.reworkCount > 0 {
                    Text("返工 \(dispatch.reworkCount)/2")
                        .font(.system(size: 10.5, weight: .medium))
                        .monospacedDigit()
                        .foregroundStyle(Theme.nexAgentInk)
                        .padding(.horizontal, 6).padding(.vertical, 2)
                        .background(Theme.nexAgentSurface, in: Capsule())
                }
            }
            if (dispatch.status == .needsUser || phase == .decide),
               let question = dispatch.question?.trimmingCharacters(in: .whitespacesAndNewlines),
               !question.isEmpty {
                Text(question)
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(4)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 8).padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.nexAgentBorder))
    }

    private func pendingRequestsBlock(records: [CliRequestRecord]) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 5) {
                Image(systemName: "exclamationmark.circle.fill")
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.approval)
                Text(records.count > 1 ? "待处理请求（\(records.count)）" : "待处理请求")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(Theme.approval)
            }
            ForEach(Array(records.prefix(3))) { record in
                Text(CliNotify.requestBody(record.view))
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if records.count > 3 {
                Text("另有 \(records.count - 3) 项待处理")
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.nexAgentMuted)
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.approval.opacity(0.28)))
    }

    private func pendingFallbackBlock(text: String) -> some View {
        HStack(alignment: .top, spacing: 6) {
            Image(systemName: "exclamationmark.circle.fill")
                .font(.system(size: 11))
                .foregroundStyle(Theme.approval)
                .padding(.top, 2)
            Text(text)
                .font(.system(size: 12))
                .foregroundStyle(Theme.nexAgentInk)
                .lineLimit(2)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.horizontal, 10).padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.approval.opacity(0.28)))
    }

    private func messagesBlock(_ messages: CliPeekMessages) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            if let lastUser = messages.lastUser, !lastUser.isEmpty {
                HStack(spacing: 6) {
                    Text("你")
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 5).padding(.vertical, 1.5)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 4, style: .continuous))
                    Text(lastUser)
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(1)
                        .truncationMode(.tail)
                    Spacer(minLength: 0)
                }
            }

            if let lastReply = messages.lastReply, !lastReply.isEmpty {
                Text(lastReply)
                    .font(.system(size: 12.5))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(12)
                    .multilineTextAlignment(.leading)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(10)
                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            }
        }
    }

    private func actionBar(for session: CliSession) -> some View {
        HStack(spacing: 8) {
            Spacer(minLength: 0)
            #if os(macOS)
            if let onPinRight, !CliLaunches.isLaunchKey(session.key) {
                Button {
                    onPinRight()
                    onClose?()
                } label: {
                    Label("在右侧打开", systemImage: "pin")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentInk)
                        .padding(.horizontal, 11).padding(.vertical, 6)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(pinDisabled)
                .opacity(pinDisabled ? 0.45 : 1)
                .help(pinDisabled ? "该会话已在主区打开" : "固定到右侧并排查看")
            }
            #endif
            if let onOpen {
                Button {
                    onOpen()
                    onClose?()
                } label: {
                    Text("打开")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 14).padding(.vertical, 6)
                        .background(Theme.nexAgentSolid, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 14).padding(.vertical, 10)
        .background(Theme.nexAgentSurface)
    }
}

/// Compact read-only preview for iOS `contextMenu(menuItems:preview:)`: uses only cached data,
/// never waits for network fetches, and hides the recent reply section if not yet cached.
struct AgentSessionPeekPreview: View {
    let model: CliAgentsModel
    let bots: [Bot]
    let key: CliSessionKey

    var body: some View {
        AgentSessionPeekView(
            model: model,
            bots: bots,
            key: key,
            allowAsyncLoad: false,
            showActions: false
        )
        .frame(width: 320, alignment: .leading)
        .fixedSize(horizontal: false, vertical: true)
    }
}

/// Sheet wrapper for session peek (iOS 「速览」 menu item and cross-view peek requests).
struct AgentSessionPeekSheet: View {
    let model: CliAgentsModel
    let bots: [Bot]
    let key: CliSessionKey
    var pinDisabled: Bool = false
    let onOpen: () -> Void
    var onPinRight: (() -> Void)? = nil

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        #if os(macOS)
        VStack(spacing: 0) {
            HStack {
                Text("速览")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                Spacer()
                Button { dismiss() } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .keyboardShortcut(.cancelAction)
                .help("关闭")
                .accessibilityLabel("关闭")
            }
            .padding(.horizontal, 14).padding(.vertical, 10)
            .background(Theme.nexAgentSurface)
            Divider().overlay(Theme.nexAgentBorder)

            AgentSessionPeekView(
                model: model,
                bots: bots,
                key: key,
                allowAsyncLoad: true,
                showActions: true,
                pinDisabled: pinDisabled,
                onOpen: onOpen,
                onPinRight: onPinRight,
                onClose: { dismiss() }
            )
        }
        .frame(minWidth: 380, idealWidth: 420, maxWidth: 460, minHeight: 240, maxHeight: 540)
        .background(Theme.nexAgentSurface)
        #else
        NavigationStack {
            AgentSessionPeekView(
                model: model,
                bots: bots,
                key: key,
                allowAsyncLoad: true,
                showActions: true,
                onOpen: onOpen,
                onPinRight: nil,
                onClose: { dismiss() }
            )
            .navigationTitle("速览")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium, .large])
        #endif
    }
}

/// Identifiable box for `.sheet(item:)` keyed by `CliSessionKey`.
struct AgentPeekTarget: Identifiable, Hashable {
    let key: CliSessionKey
    var id: CliSessionKey { key }
}

#if os(macOS)
private struct AgentHostWindowProbe: NSViewRepresentable {
    let onResolve: @MainActor (NSWindow?) -> Void

    func makeNSView(context: Context) -> ProbeView {
        let view = ProbeView()
        view.onResolve = onResolve
        return view
    }

    func updateNSView(_ nsView: ProbeView, context: Context) {
        nsView.onResolve = onResolve
        onResolve(nsView.window)
    }

    final class ProbeView: NSView {
        var onResolve: (@MainActor (NSWindow?) -> Void)?
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            let win = window
            let cb = onResolve
            Task { @MainActor in cb?(win) }
        }
    }
}

@MainActor
private final class AgentListKeyMonitorBox {
    var active = false
    var allowInPopover = false
    weak var hostWindow: NSWindow?
    var onSpace: @MainActor () -> Bool = { false }
    var onEscape: @MainActor () -> Bool = { false }
    private var token: Any?

    func install() {
        guard token == nil else { return }
        token = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard !event.isARepeat else { return event }
            let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            guard flags.isEmpty else { return event }
            let code = event.keyCode
            guard code == 49 || code == 53 else { return event }
            let handled = MainActor.assumeIsolated { () -> Bool in
                guard let self, self.active else { return false }
                guard let window = event.window,
                      window === NSApp.keyWindow,
                      window.attachedSheet == nil else { return false }
                if let host = self.hostWindow {
                    let inHost = window === host
                    let inPopover = self.allowInPopover && window.parent === host
                    guard inHost || inPopover else { return false }
                }
                if let responder = window.firstResponder {
                    if responder is NSText || responder is NSTextInputClient || responder is NSControl {
                        return false
                    }
                }
                if code == 49 {
                    return self.onSpace()
                }
                return self.onEscape()
            }
            return handled ? nil : event
        }
    }

    func uninstall() {
        if let token { NSEvent.removeMonitor(token) }
        token = nil
    }
}

private struct AgentListKeyboardModifier: ViewModifier {
    let active: Bool
    let allowInPopover: Bool
    let onSpace: @MainActor () -> Bool
    let onEscape: @MainActor () -> Bool
    @State private var box = AgentListKeyMonitorBox()

    func body(content: Content) -> some View {
        let _ = {
            box.active = active
            box.allowInPopover = allowInPopover
            box.onSpace = onSpace
            box.onEscape = onEscape
        }()
        content
            .background {
                AgentHostWindowProbe { window in
                    box.hostWindow = window
                }
                .frame(width: 0, height: 0)
                .allowsHitTesting(false)
            }
            .onAppear {
                box.active = active
                box.allowInPopover = allowInPopover
                box.onSpace = onSpace
                box.onEscape = onEscape
                box.install()
            }
            .onChange(of: active) { _, next in
                box.active = next
            }
            .onChange(of: allowInPopover) { _, next in
                box.allowInPopover = next
            }
            .onDisappear {
                box.active = false
                box.allowInPopover = false
                box.uninstall()
            }
    }
}

extension View {
    /// Installs a local key monitor for Space (peek focused row) and Escape (dismiss peek or active filter),
    /// active only while a row in the owning list/board holds focus (or its popover is open).
    func agentListKeyboard(
        active: Bool,
        allowInPopover: Bool = false,
        onSpace: @escaping @MainActor () -> Bool,
        onEscape: @escaping @MainActor () -> Bool
    ) -> some View {
        modifier(AgentListKeyboardModifier(active: active, allowInPopover: allowInPopover, onSpace: onSpace, onEscape: onEscape))
    }
}
#endif
