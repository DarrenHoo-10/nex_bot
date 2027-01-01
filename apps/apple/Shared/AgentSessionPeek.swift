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

    @State private var fetchedItems: [CliItem]?
    @State private var loadingMessages = false
    @State private var loadError: String?

    private var session: CliSession? {
        model.displaySessions.first { $0.key == key && !model.isDeleted($0) }
    }

    private var attentionView: CliAttentionView? {
        CliLaunches.isLaunchKey(key) ? nil : model.attention?.byKey[key]
    }

    private func noteFont(_ size: CGFloat, weight: Font.Weight = .regular) -> Font {
        #if os(iOS)
        return (size < 12 ? Font.caption : .subheadline).weight(weight)
        #else
        return Theme.font(size, weight: weight)
        #endif
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let session {
                if showActions {
                    #if os(iOS)
                    // Only the latest exchange is shown. Keep the reader's offset when a
                    // cached stream grows, or when they expand a message in place.
                    ScrollView {
                        bodyContent(for: session)
                            .padding(.horizontal, 18)
                            .padding(.vertical, 12)
                    }
                    .scrollBounceBehavior(.basedOnSize)
                    .id(key)
                    #else
                    ScrollViewReader { proxy in
                        ScrollView {
                            VStack(alignment: .leading, spacing: 0) {
                                bodyContent(for: session)
                                    .padding(14)
                                Color.clear.frame(height: 1).id("peek-bottom")
                            }
                        }
                        .defaultScrollAnchor(.bottom)
                        .scrollBounceBehavior(.basedOnSize)
                        .task(id: "\(key)|\(fetchedItems?.count ?? -1)|\(model.transcripts[key]?.items.count ?? -1)") {
                            await Task.yield()
                            proxy.scrollTo("peek-bottom", anchor: .bottom)
                        }
                    }
                    #endif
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
                        .font(noteFont(13))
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
        #if os(macOS)
        let extracted = hasMessageData
            ? CliSessionPeekExtract.messages(
                from: messageItems ?? [],
                active: session.state == .running || session.state == .waiting,
                echoUserText: echoText
            )
            : nil
        #endif

        VStack(alignment: .leading, spacing: 10) {
            // Header: engine icon + title + status
            #if os(iOS)
            HStack(alignment: .top, spacing: 10) {
                AgentEngineIcon(engine: session.engine, tone: effectiveTone, size: 32, showStatusDot: false)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 5) {
                    Text(model.displayTitle(for: session))
                        .font(.headline)
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(showActions ? 3 : 2)
                        .fixedSize(horizontal: false, vertical: true)
                        .accessibilityAddTraits(.isHeader)
                    HStack(spacing: 8) {
                        statusBadge(session: session, view: view, asked: asked, effectiveTone: effectiveTone, failedWorker: failedWorker)
                            .layoutPriority(1)
                        Text(CliSessions.projectLabel(session))
                            .font(.footnote)
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                }
            }
            #else
            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .top, spacing: 8) {
                    AgentEngineIcon(engine: session.engine, tone: effectiveTone, size: 22, failed: failedWorker)
                        .padding(.top, 1)
                    Text(model.displayTitle(for: session))
                        .font(Theme.font(14, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 0)
                }

                HStack(spacing: 8) {
                    statusBadge(session: session, view: view, asked: asked, effectiveTone: effectiveTone, failedWorker: failedWorker)
                        .fixedSize()
                    Spacer(minLength: 0)
                }
            }
            #endif

            if let view, view.phase == .error || view.phase == .failed,
               let err = view.error?.trimmingCharacters(in: .whitespacesAndNewlines),
               !err.isEmpty {
                HStack(alignment: .top, spacing: 6) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.danger)
                        .padding(.top, 2)
                    Text(err)
                        .font(noteFont(12))
                        .foregroundStyle(Theme.danger)
                        .lineLimit(3)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(.horizontal, 10).padding(.vertical, 7)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.danger.opacity(0.10), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }

            // Dispatch details (dispatching Bot, title, follow-up count, needs_user question)
            if let dispatch = view?.dispatch {
                dispatchBlock(dispatch: dispatch, phase: view?.phase)
            }

            // Active team lead progress: 「n 个工作中 · m 个等待」
            if let activeRun, let counts = teamCounts {
                let isPaused = activeRun.status == .paused
                let highlight = counts.waiting > 0 || isPaused
                HStack(spacing: 6) {
                    LucideIcon(glyph: .network, size: 12.5)
                        .foregroundStyle(highlight ? Theme.approval : Theme.nexAgentAccent)
                    Text("\(counts.working) 个工作中 · \(counts.waiting) 个等待")
                        .font(noteFont(12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentInk)
                        .monospacedDigit()
                    if isPaused {
                        Text("已暂停")
                            .font(noteFont(10.5, weight: .medium))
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

            #if os(iOS)
            if hasMessageData {
                AgentPeekExchange(
                    items: messageItems ?? [], echo: echoText, engine: session.engine,
                    active: session.state == .running || session.state == .waiting,
                    compact: !showActions, showEmpty: allowAsyncLoad && !loadingMessages && loadError == nil
                )
                .equatable()
            } else if allowAsyncLoad {
                if loadingMessages {
                    ProgressView("正在读取最近消息…").controlSize(.small)
                        .font(.subheadline).foregroundStyle(Theme.nexAgentMuted)
                        .frame(maxWidth: .infinity).padding(.vertical, 20)
                } else if let loadError {
                    Text(loadError).font(.subheadline).foregroundStyle(Theme.danger)
                }
            }
            #else
            if let extracted {
                if !extracted.isEmpty {
                    messagesBlock(extracted)
                } else if allowAsyncLoad && !loadingMessages && loadError == nil {
                    Text("暂无对话记录")
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.nexAgentMuted)
                }
            } else if allowAsyncLoad {
                if loadingMessages {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text("正在读取最近消息…")
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.nexAgentMuted)
                    }
                    .padding(.vertical, 4)
                } else if let loadError {
                    Text(loadError)
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.danger)
                        .lineLimit(1)
                }
            }
            #endif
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
        #if os(iOS)
        let badge = view.flatMap { CliAttention.badge(for: $0, asked: asked) }
        let label: (String, Color) = switch badge {
        case .tag(let text, .danger): (text, Theme.danger)
        case .tag(let text, .success): (text, Theme.success)
        case .tag(let text, .muted): (text, Theme.nexAgentMuted)
        case .tag(let text, .warn), .tag(let text, .done): (text, Theme.nexAgentWarn)
        case .tag(let text, _): (text, Theme.nexAgentInk)
        case .doneDot: ("新结果", Theme.success)
        case nil where asked > 0: (asked > 1 ? "等你处理 \(asked)" : "等你处理", Theme.nexAgentWarn)
        case nil where failedWorker: ("失败", Theme.danger)
        case nil: (CliSessions.statusLabel(session), effectiveTone == .waiting ? Theme.nexAgentWarn : effectiveTone.color)
        }
        Text(label.0)
            .font(.footnote.weight(.semibold))
            .foregroundStyle(label.1)
            .fixedSize(horizontal: false, vertical: true)
        #else
        if let view, view.phase != .idle {
            switch CliAttention.badge(for: view, asked: asked) {
            case .tag:
                AgentAttentionBadgeView(view: view, asked: asked)
            case .doneDot:
                HStack(spacing: 5) {
                    AgentResultDot()
                    Text("新结果")
                        .font(Theme.font(11, weight: .medium))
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
        #endif
    }

    private func dispatchBlock(dispatch: CliAttentionDispatch, phase: CliAttentionPhase?) -> some View {
        let botName = bots.first(where: { $0.id == dispatch.botId })?.name ?? dispatch.botId
        return VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                AgentSmallBotAvatar(botId: dispatch.botId, name: botName, bots: bots)
                Text(botName)
                    .font(noteFont(12.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .lineLimit(1)
                    #if os(macOS)
                    .fixedSize()
                    #endif
                Text(dispatch.title.isEmpty ? "派活中" : dispatch.title)
                    .font(noteFont(12.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(2)
                Spacer(minLength: 4)
                if dispatch.reworkCount > 0 {
                    Text("续派 \(dispatch.reworkCount) 次")
                        .font(noteFont(10.5, weight: .medium))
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
                    .font(noteFont(12))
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
        #if os(macOS)
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.nexAgentBorder))
        #endif
    }

    private func pendingRequestsBlock(records: [CliRequestRecord]) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 5) {
                Image(systemName: "exclamationmark.circle.fill")
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.approval)
                Text(records.count > 1 ? "待处理请求（\(records.count)）" : "待处理请求")
                    .font(noteFont(11.5, weight: .semibold))
                    .foregroundStyle(Theme.approval)
            }
            let limit = showActions ? 3 : 1
            ForEach(Array(records.prefix(limit))) { record in
                Text(CliNotify.requestBody(record.view))
                    .font(noteFont(12))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if records.count > limit {
                Text("另有 \(records.count - limit) 项待处理")
                    .font(noteFont(11))
                    .foregroundStyle(Theme.nexAgentMuted)
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        #if os(macOS)
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.approval.opacity(0.28)))
        #endif
    }

    private func pendingFallbackBlock(text: String) -> some View {
        HStack(alignment: .top, spacing: 6) {
            Image(systemName: "exclamationmark.circle.fill")
                .font(.system(size: 11))
                .foregroundStyle(Theme.approval)
                .padding(.top, 2)
            Text(text)
                .font(noteFont(12))
                .foregroundStyle(Theme.nexAgentInk)
                .lineLimit(2)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.horizontal, 10).padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        #if os(macOS)
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.approval.opacity(0.28)))
        #endif
    }

    #if os(macOS)
    private func messagesBlock(_ messages: CliPeekMessages) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            if let lastUser = messages.lastUser, !lastUser.isEmpty {
                HStack(spacing: 6) {
                    Text("你")
                        .font(Theme.font(10.5, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 5).padding(.vertical, 1.5)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 4, style: .continuous))
                    Text(lastUser)
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(1)
                        .truncationMode(.tail)
                    Spacer(minLength: 0)
                }
            }

            if let lastReply = messages.lastReply, !lastReply.isEmpty {
                Text(lastReply)
                    .font(Theme.font(12.5))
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

    #endif

    private func actionBar(for session: CliSession) -> some View {
        HStack(spacing: 8) {
            #if os(macOS)
            Spacer(minLength: 0)
            if let onPinRight, !CliLaunches.isLaunchKey(session.key) {
                Button {
                    onPinRight()
                    onClose?()
                } label: {
                    Label("在右侧打开", systemImage: "pin")
                        .font(Theme.font(12, weight: .medium))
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
                    #if os(iOS)
                    Text("打开会话")
                        .font(.headline)
                        .foregroundStyle(Theme.primaryForeground)
                        .frame(maxWidth: .infinity, minHeight: 48)
                        .background(Theme.nexAgentSolid, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .contentShape(Rectangle())
                    #else
                    Text("打开")
                        .font(Theme.font(12.5, weight: .semibold))
                        .foregroundStyle(Theme.primaryForeground)
                        .padding(.horizontal, 14).padding(.vertical, 6)
                        .background(Theme.nexAgentSolid, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .contentShape(Rectangle())
                    #endif
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 14).padding(.vertical, 10)
        .background(Theme.nexAgentSurface)
    }
}

#if os(iOS)
/// Project the same visible turns as the conversation, without flattening the prompt
/// to a one-line title. Isolate projection from clock and attention badge updates.
private struct AgentPeekExchange: View, Equatable {
    let items: [CliItem]
    let echo: String?
    let engine: CliEngine
    let active: Bool
    let compact: Bool
    let showEmpty: Bool

    private struct Message: Identifiable {
        let id: String
        let author: String
        let text: String
        let lines: Int
    }

    private var messages: [Message] {
        var prompt: Message?
        var reply: Message?
        for turn in CliTranscript.conversation(items, active: active).reversed() {
            if reply == nil {
                let answer = turn.conclusion?.text
                let visible = answer?.contains(where: { !$0.isWhitespace }) == true ? answer : turn.preview
                if let visible {
                    // The newest question may still be waiting for its first response.
                    let card = CliTeamCard.parse(visible)
                    let speaker = card?.actorLabel ?? engine.label
                    let author = prompt == nil ? speaker : "\(speaker) · 上轮回复"
                    reply = Message(id: "reply:" + turn.id, author: author,
                                    text: card.map(readableCard) ?? visible, lines: compact ? 5 : 10)
                }
            }
            if prompt == nil {
                for item in turn.items.reversed() where item.kind == .user {
                    let card = CliTeamCard.parse(item.text)
                    let text = card.map(readableCard) ?? CliTranscript.summarizeUserMessage(item.text)
                    let hasText = text.contains { !$0.isWhitespace }
                    guard hasText || !item.images.isEmpty else { continue }
                    let author = card?.actorLabel ?? (card == nil ? "你" : "协作消息")
                    prompt = Message(id: "user:" + item.id, author: author, text: hasText ? text : "[图片]", lines: compact ? 2 : 4)
                    break
                }
            }
            if prompt != nil && reply != nil { break }
        }
        if prompt == nil, let echo {
            let text = CliTranscript.summarizeUserMessage(echo)
            if text.contains(where: { !$0.isWhitespace }) {
                prompt = Message(id: "echo", author: "你", text: text, lines: compact ? 2 : 4)
            }
        }
        return [prompt, reply].compactMap { $0 }
    }

    private func readableCard(_ card: CliTeamCard) -> String {
        let body = card.body ?? card.brief ?? card.goal ?? card.subtitle
        return [card.heading, body].compactMap { $0 }.joined(separator: "\n")
    }

    var body: some View {
        let recent = messages
        if recent.isEmpty {
            if showEmpty {
                Text("暂无对话记录")
                    .font(.subheadline).foregroundStyle(Theme.nexAgentMuted)
                    .padding(.vertical, 12)
            }
        } else {
            ForEach(recent) { message in
                VStack(alignment: .leading, spacing: compact ? 7 : 0) {
                    Divider().overlay(Theme.nexAgentBorder)
                    AgentReadingBlock(title: message.author, text: message.text, lines: message.lines, compact: compact)
                }
            }
        }
    }
}
#endif

/// Compact read-only preview for iOS directory-mode and subtask `contextMenu(menuItems:preview:)`: uses only cached data,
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
    #if os(iOS)
    @State private var detent: PresentationDetent = .large
    #endif

    var body: some View {
        #if os(macOS)
        VStack(spacing: 0) {
            HStack {
                Text("速览")
                    .font(Theme.font(14, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                Spacer()
                Button { dismiss() } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle()).hitSlop()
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
        .presentationDetents([.medium, .large], selection: $detent)
        .presentationDragIndicator(.visible)
        .presentationContentInteraction(.scrolls)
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
    var onF2: @MainActor () -> Bool = { false }
    private var token: Any?

    func install() {
        guard token == nil else { return }
        token = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard !event.isARepeat else { return event }
            let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            let code = event.keyCode
            let isSpaceOrEsc = (code == 49 || code == 53) && flags.isEmpty
            // macOS sets `.function` on hardware function keys (F1–F12).
            let isF2 = code == 120 && flags.subtracting([.function, .capsLock]).isEmpty
            guard isSpaceOrEsc || isF2 else { return event }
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
                if code == 120 {
                    return self.onF2()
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
    let onF2: @MainActor () -> Bool
    @State private var box = AgentListKeyMonitorBox()

    func body(content: Content) -> some View {
        let _ = {
            box.active = active
            box.allowInPopover = allowInPopover
            box.onSpace = onSpace
            box.onEscape = onEscape
            box.onF2 = onF2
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
                box.onF2 = onF2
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
    /// Installs a local key monitor for Space (peek focused row), Escape (dismiss peek or active filter),
    /// and optionally F2 (rename focused row), active only while a row in the owning list/board holds focus (or its popover is open).
    func agentListKeyboard(
        active: Bool,
        allowInPopover: Bool = false,
        onSpace: @escaping @MainActor () -> Bool,
        onEscape: @escaping @MainActor () -> Bool,
        onF2: (@MainActor () -> Bool)? = nil
    ) -> some View {
        modifier(AgentListKeyboardModifier(active: active, allowInPopover: allowInPopover, onSpace: onSpace, onEscape: onEscape, onF2: onF2 ?? { false }))
    }
}
#endif
