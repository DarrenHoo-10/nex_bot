import SwiftUI
import NexClientKit
import NexMarkdown

/// Day divider: 今天 / 昨天 / M月D日.
struct DateDivider: View {
    let date: Date
    var body: some View {
        Text(TimeFormat.dayLabel(date)).font(Theme.font(12, weight: .medium).monospacedDigit()).foregroundStyle(Theme.muted)
            .frame(maxWidth: .infinity).padding(.top, 18).padding(.bottom, 4)
    }
}

/// Full GFM Markdown for iOS chat bubbles, sharing `ChatMarkdownBlocks` with macOS.
struct ChatMarkdown: View {
    let source: String
    var fontSize: CGFloat = 15
    var pending = false
    /// Shrink to the content width (bubbles) instead of filling the column.
    var hug = false
    @ScaledMetric(relativeTo: .body) private var scale: CGFloat = 1
    private var size: CGFloat { fontSize * scale }

    /// URL scheme of a file-path chip; `ChatView` turns taps into previews.
    static let fileScheme = ChatLinks.scheme

    var body: some View {
        VStack(alignment: .leading, spacing: size * 0.6) {
            ForEach(Array(HTMLPreview.parts(source).enumerated()), id: \.offset) { _, part in
                switch part {
                case .markdown(let text): ordinary(text)
                case .preview(let html, let complete): HTMLPreviewMessage(source: html, complete: complete, pending: pending)
                }
            }
        }
    }

    @ViewBuilder private func ordinary(_ source: String) -> some View {
        let document = pending ? ChatDocument(source) : ChatDocument.cached(source)
        if let html = document.staticHTML {
            StaticHTMLMessage(fragment: html, fontSize: size, pending: pending)
        } else {
            ChatMarkdownBlocks(blocks: document.blocks, fontSize: size)
                .textSelection(.enabled)
                .frame(maxWidth: hug ? nil : .infinity, alignment: .leading)
        }
    }
}

/// One conversation message: user gradient bubble, assistant card bubble or document card, A2A markers, the tool
/// capsule and message actions. Consecutive replies of one group show the avatar and time once.
struct MessageRow: View {
    let message: AgentMessage
    let workspace: WorkspaceStore
    let botName: String
    @Binding var actionMessageID: String?
    var bot: Bot?
    /// Last message of its group: it carries the avatar and the time.
    var groupEnd = true
    var hasJobReply = false
    var askAnswer: String? = nil
    var onOpenImage: ((String, AttachmentLink, UIImage, Data?) -> Void)? = nil
    var onOpenScreen: ((Data, String) -> Void)? = nil
    var onOpenLibrary: ((String) -> Void)? = nil
    var onOpenAttachment: ((String, String) -> Void)? = nil
    var onAnswerAsk: ((String) async -> Bool)? = nil
    var onConnectAsk: ((TaskAskConnectDestination) -> Void)? = nil
    var onQuote: (_ author: String, _ text: String) -> Void = { _, _ in }
    var onOpenStep: (ToolStep) -> Void = { _ in }
    var onOpenFile: ((String) -> Void)? = nil
    var onOpenPeer: (String) -> Void = { _ in }
    var onOpenJob: (String) -> Void = { _ in }
    var onReplyJob: (Job) -> Void = { _ in }
    @State private var folded = true
    @State private var copied = false

    private var peerID: String? { message.a2aPeerID ?? message.senderBotID }
    private var peer: Bot? { peerID.flatMap { workspace.bot($0) } }
    private var peerName: String { peer?.name ?? "同伴 Agent" }
    private var author: String {
        switch message.role {
        case "user": "我"
        case "peer": peerName
        default: botName
        }
    }
    /// The Markdown text without the trailing attachment link lines, and those links.
    private var parsed: (links: [AttachmentLink], body: String) { AttachmentLink.parse(message.content) }
    private var quotable: Bool { ["user", "assistant", "peer"].contains(message.role) && message.secretCard == nil && !parsed.body.isEmpty }
    private var replied: Bool { message.a2aDirection == "replied" && message.role == "assistant" }
    private var isMarker: Bool { message.a2aDirection.map { ["sent", "returned", "received"].contains($0) } ?? false }

    var body: some View {
        if message.todos.isEmpty {
            messageBody
        } else {
            VStack(alignment: .leading, spacing: 6) {
                messageBody
                TodoCardView(workspace: workspace, entries: message.todos).padding(.leading, 34)
            }
        }
    }

    private var messageBody: some View {
        Group {
            if message.isJobStart {
                JobMarkerView(message: message, job: message.jobID.flatMap { workspace.state?.job($0) }) { if let id = message.jobID { onOpenJob(id) } }
            } else if message.isJobReport {
                HStack(alignment: .bottom, spacing: 8) {
                    if let bot { AgentAvatar(appearance: workspace.appearance(of: bot), state: .idle, size: 26).padding(.bottom, 22) }
                    VStack(alignment: .leading, spacing: 4) {
                        JobReportCard(message: message, workspace: workspace, open: { if let id = message.jobID { onOpenJob(id) } }, reply: onReplyJob, hasReply: hasJobReply) {
                            let pictures = AttachmentLink.embeddedImages(message.content)
                            if !pictures.isEmpty {
                                AttachmentCards(links: pictures, workspace: workspace, conversation: workspace.conversation(for: message.botID), messageID: message.id, onOpenImage: onOpenImage)
                            }
                        }
                        time.padding(.horizontal, 4)
                    }
                }
                .padding(.trailing, 28).frame(maxWidth: .infinity, alignment: .leading)
            } else if isMarker {
                marker.frame(maxWidth: .infinity)
            } else if let secretCard = message.secretCard {
                HStack(alignment: .bottom, spacing: 8) {
                    if let bot { AgentAvatar(appearance: workspace.appearance(of: bot), state: .idle, size: 26).padding(.bottom, 22) }
                    VStack(alignment: .leading, spacing: 4) {
                        SecretCardPanel(card: secretCard, client: workspace.client) {
                            Task { await workspace.refresh() }
                        }
                        time.padding(.horizontal, 4)
                    }
                }
                .padding(.trailing, 28).frame(maxWidth: .infinity, alignment: .leading)
            } else if message.role == "system" {
                VStack(alignment: .leading) {
                    if !message.streamProgress.isEmpty { MoreContent { ChatMarkdown(source: message.streamProgress) } }
                    Text(message.content).font(.caption).foregroundStyle(Theme.muted).multilineTextAlignment(.center).frame(maxWidth: .infinity)
                }
            } else if message.isFromUser {
                userColumn.padding(.leading, 56).frame(maxWidth: .infinity, alignment: .trailing)
            } else if message.role == "assistant" {
                HStack(alignment: .bottom, spacing: 8) {
                    if groupEnd, let bot {
                        AgentAvatar(appearance: workspace.appearance(of: bot), state: .idle, size: 26).padding(.bottom, 22)
                    } else {
                        Color.clear.frame(width: 26, height: 1)
                    }
                    assistantColumn
                }
                .padding(.trailing, 28).frame(maxWidth: .infinity, alignment: .leading)
            } else {
                assistantColumn.padding(.horizontal, 34).frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    @ViewBuilder private var messageActions: some View {
        if actionMessageID == message.id && quotable {
            HStack(spacing: 14) {
                Button { actionMessageID = nil; onQuote(author, parsed.body) } label: {
                    Label("引用", systemImage: "arrow.turn.up.left")
                }
                Button {
                    UIPasteboard.general.string = parsed.body
                    copied = true
                    Task { try? await Task.sleep(for: .seconds(1.8)); copied = false }
                } label: {
                    Label(copied ? "已复制" : "复制", systemImage: copied ? "checkmark" : "doc.on.doc")
                        .foregroundStyle(copied ? Theme.done : Theme.muted)
                }
            }
            .font(.caption).foregroundStyle(Theme.muted).iosTonePress(.button).labelStyle(.titleAndIcon)
            .frame(minHeight: 32)
        }
    }

    // MARK: Columns

    private var userColumn: some View {
        let split = parsed
        let media = split.links.filter(\.isMedia), files = split.links.filter { !$0.isMedia }
        let conversation = workspace.conversation(for: message.botID)
        return VStack(alignment: .trailing, spacing: 6) {
            if message.jobID != nil {
                Text("回复后台任务：\(message.jobID.flatMap { workspace.state?.job($0)?.title } ?? message.jobTitle)").font(.caption).foregroundStyle(Theme.muted)
            }
            if !media.isEmpty {
                AttachmentCards(links: media, workspace: workspace, conversation: conversation, messageID: message.id, trailing: true, onOpenImage: onOpenImage)
            }
            if !split.body.isEmpty {
                ChatMarkdown(source: split.body, hug: true)
                    .environment(\.chatInk, Theme.onUserBubble).environment(\.chatOnAccent, true)
                    .foregroundStyle(Theme.onUserBubble)
                    .padding(.horizontal, 16).padding(.vertical, 9)
                    .background(Theme.userBubble, in: IOSToneBubble.user)
                    .chatActionTrigger(message.id, active: $actionMessageID)
            }
            if !files.isEmpty {
                AttachmentCards(links: files, workspace: workspace, conversation: conversation, messageID: message.id, trailing: true)
            }
            messageActions
        }
    }

    private var assistantColumn: some View {
        VStack(alignment: .leading, spacing: 4) {
            if message.role == "peer" && message.a2aDirection == nil { peerAuthor }
            if !message.streamProgress.isEmpty || !message.toolSteps.isEmpty {
                MoreContent(durationMs: workDurationMs(steps: message.toolSteps, endedAt: message.createdAt)) {
                    if !message.streamProgress.isEmpty {
                        let firstLine = message.streamProgress.split(whereSeparator: \.isNewline).first.map(String.init) ?? ""
                        NexBotThinkingSection(preview: firstLine) {
                            ChatMarkdown(source: message.streamProgress)
                        }
                    }
                    if !message.toolSteps.isEmpty {
                        NexBotToolStepsList(workspace: workspace, steps: message.toolSteps, onPreviewFile: onOpenFile)
                    }
                }
            }
            if let screenStep = message.toolSteps.last(where: \.screen) {
                AgentScreenView(
                    workspace: workspace,
                    step: screenStep,
                    live: message.toolSteps.contains { $0.status == "executing" || $0.status == "running" }
                ) { data, label in
                    onOpenScreen?(data, label)
                }
            }
            let conversation = workspace.conversation(for: message.botID)
            let pictures = AttachmentLink.embeddedImages(message.content)
            let body = AttachmentLink.stripped(message.content)
            if !pictures.isEmpty {
                AttachmentCards(links: pictures, workspace: workspace, conversation: conversation, messageID: message.id, onOpenImage: onOpenImage)
            }
            if !body.isEmpty {
                if quotable && !replied { reply(body).chatActionTrigger(message.id, active: $actionMessageID) }
                else { reply(body) }
            }
            if message.role == "assistant", let refs = message.references {
                MessageReferencesView(
                    references: refs,
                    onOpenLibrary: onOpenLibrary,
                    onOpenAttachment: onOpenAttachment
                )
            }
            if message.role == "assistant", !message.asks.isEmpty, let onAnswerAsk, let onConnectAsk {
                AskCardsView(
                    asks: message.asks,
                    answer: askAnswer,
                    busy: conversation.isSending,
                    onAnswer: onAnswerAsk,
                    onConnect: onConnectAsk
                )
            }
            if groupEnd || message.role != "assistant" || actionMessageID == message.id {
                HStack(spacing: 10) {
                    if groupEnd || message.role != "assistant" { time }
                    messageActions
                }.padding(.horizontal, 4)
            }
        }
    }

    @ViewBuilder private func reply(_ content: String) -> some View {
        let tail = groupEnd && message.role == "assistant"
        let shape = IOSToneBubble.assistant(tail: tail)
        if message.kind == "error" {
            Text(content).foregroundStyle(Theme.danger).textSelection(.enabled)
                .padding(.horizontal, 16).padding(.vertical, 10)
                .background(Theme.assistantBubble, in: shape)
        } else if replied {
            VStack(alignment: .leading, spacing: 6) {
                Text(botName).font(.caption.weight(.semibold)).foregroundStyle(Theme.muted).padding(.leading, 4)
                FoldedReply(label: "已回复给\(peerName)", folded: $folded) { ChatMarkdown(source: content) }
                    .padding(.horizontal, 14).padding(.vertical, 10)
                    .background(Theme.assistantBubble, in: shape)
            }
        } else if message.role == "assistant", ReplyLayout.of(content).document {
            DocumentCard(outline: ReplyLayout.outline(content), tail: tail) { ChatMarkdown(source: content) }
        } else {
            ChatMarkdown(source: content, hug: true)
                .padding(.horizontal, 16).padding(.vertical, 10)
                .background(Theme.assistantBubble, in: shape)
                .overlay {
                    if message.role == "peer" {
                        IOSToneBubble.assistant(tail: false).strokeBorder(Theme.hairline, lineWidth: 0.5)
                    }
                }
        }
    }

    @ViewBuilder private var time: some View {
        if let date = message.createdAt {
            Text(TimeFormat.formatShortTime(date)).font(Theme.font(12).monospacedDigit()).foregroundStyle(Theme.muted)
                .accessibilityLabel(TimeFormat.formatTime(date))
        }
    }

    /// 已发消息给 / 消息来自 with a chip that opens the peer's conversation.
    @ViewBuilder private var marker: some View {
        if let direction = message.a2aDirection, let peerID {
            HStack(spacing: 6) {
                Text(direction == "received" ? "消息来自" : "已发消息给").font(.caption).foregroundStyle(Theme.muted)
                peerChip(peerID)
            }
        }
    }

    private var peerAuthor: some View {
        HStack(spacing: 6) {
            if let peer { workspace.avatar(of: peer, size: 22) }
            Text("\(peerName) · \(message.kind == "request" ? "发来任务" : "返回结果")").font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
        }
        .padding(.leading, 4)
    }

    private func peerChip(_ id: String) -> some View {
        Button { onOpenPeer(id) } label: {
            HStack(spacing: 5) {
                if let peer { workspace.avatar(of: peer, size: 16) }
                Text(peerName).font(.caption.weight(.semibold))
            }
            .foregroundStyle(Theme.foreground)
            .padding(.horizontal, 8).padding(.vertical, 3)
            .background(Theme.wash, in: Capsule())
        }
        .iosTonePress(.button)
        .accessibilityLabel("打开\(peerName)的对话")
    }
}

/// 已回复给{peer} · 展开/收起.
struct FoldedReply<Content: View>: View {
    let label: String
    @Binding var folded: Bool
    @ViewBuilder var content: () -> Content
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button {
                withAnimation(IOSToneMotion.animation(.easeOut(duration: 0.15), reduceMotion: reduceMotion)) {
                    folded.toggle()
                }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: reduceMotion ? (folded ? "chevron.right" : "chevron.down") : "chevron.right")
                        .font(.system(size: 9, weight: .semibold))
                        .rotationEffect(reduceMotion ? .zero : .degrees(folded ? 0 : 90))
                    Text(label)
                    Text(folded ? "展开" : "收起").foregroundStyle(Theme.brandInk)
                }
                .font(.caption).foregroundStyle(Theme.muted)
            }
            .iosTonePress(.button)
            if !folded { content().transition(.opacity) }
        }
    }
}

/// An agent reply that is still streaming. A reply to a peer's task is folded as 正在回复给{peer}.
struct StreamingRow: View {
    let text: String
    var replyingTo: String?
    var workspace: WorkspaceStore?
    var bot: Bot?
    var showStatus = true
    @State private var folded = true

    var body: some View {
        HStack(alignment: .bottom, spacing: 8) {
            if let workspace, let bot {
                workspace.avatar(of: bot, size: 26).padding(.bottom, 22)
            } else {
                Color.clear.frame(width: 26, height: 1)
            }
            VStack(alignment: .leading, spacing: 4) {
                if let replyingTo {
                    FoldedReply(label: "正在回复给\(replyingTo)", folded: $folded) { ChatMarkdown(source: text, pending: true) }
                        .padding(.horizontal, 14).padding(.vertical, 10)
                        .background(Theme.assistantBubble, in: IOSToneBubble.assistant(tail: true))
                } else {
                    ChatMarkdown(source: text, pending: true, hug: true)
                        .padding(.horizontal, 16).padding(.vertical, 10)
                        .background(Theme.assistantBubble, in: IOSToneBubble.assistant(tail: true))
                }
                if showStatus {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text("正在回复…").font(.caption).foregroundStyle(Theme.muted)
                    }
                    .padding(.horizontal, 6)
                }
            }
        }
        .padding(.trailing, 28).frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Attentive blue companion thinking indicator (Option A) with Style 1 shimmer status text.
struct ThinkingIndicator: View {
    let name: String
    let phrase: String
    var workspace: WorkspaceStore?
    var bot: Bot?
    var body: some View {
        NexBotThinkingRow(name: name, phrase: phrase.isEmpty ? "正在处理…" : phrase)
    }
}

/// The tool-activity capsule (icons, `N 项操作`, red `· M 项失败`); tap to list the steps, tap a step to open its details in the detail 工作 tab.
struct ToolStepsRow: View {
    let steps: [ToolStep]
    var onOpen: (ToolStep) -> Void = { _ in }
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button {
                withAnimation(IOSToneMotion.animation(.easeOut(duration: 0.15), reduceMotion: reduceMotion)) {
                    expanded.toggle()
                }
            } label: {
                ToolCapsuleLabel(summary: ToolActivity.summary(steps), expanded: expanded)
            }
            .iosTonePress(.button)
            .accessibilityAddTraits(.isButton)
            if expanded {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(steps) { step in
                        Button { onOpen(step) } label: {
                            HStack(alignment: .center, spacing: 6) {
                                if isCompleted(step) {
                                    IOSToneDoneCheckmark(size: 16)
                                } else {
                                    Circle().fill(color(step)).frame(width: 6, height: 6)
                                }
                                Text(step.label)
                                if !step.summary.isEmpty {
                                    Text(step.summary).font(.system(.caption2, design: .monospaced)).lineLimit(2)
                                        .padding(.horizontal, 4).background(Theme.inset, in: RoundedRectangle(cornerRadius: IOSToneRadius.sm, style: .continuous))
                                }
                                Text(ToolLabels.statusText(step.status)).foregroundStyle(color(step))
                            }
                            .padding(.vertical, 4).contentShape(Rectangle())
                        }
                        .iosTonePress(.row)
                        .accessibilityHint("在助手详情中查看")
                    }
                }
                .font(.caption).foregroundStyle(Theme.foreground)
                .padding(.horizontal, 12).padding(.vertical, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .cardStyle(radius: IOSToneRadius.lg)
                .transition(.opacity)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func isCompleted(_ step: ToolStep) -> Bool {
        !["failed", "rejected", "running", "pending", "queued", "cancelled"].contains(step.status)
    }

    private func color(_ step: ToolStep) -> Color {
        switch step.status {
        case "failed", "rejected": Theme.danger
        case "running", "pending", "queued": Theme.approval
        case "cancelled": Theme.muted
        default: Theme.done
        }
    }
}
