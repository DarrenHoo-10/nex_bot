import SwiftUI
import NexClientKit

// MARK: Requests — Floating Island

/// Request card type: long content ends in an ellipsis, and the phone uses a smaller size so more of it fits.
private enum AgentRequestType {
    #if os(iOS)
    static let questionLines = 4
    static let question: CGFloat = 12.5
    static let option: CGFloat = 12
    static let optionDetail: CGFloat = 11
    #else
    static let questionLines = 6
    static let question: CGFloat = 13.5
    static let option: CGFloat = 13
    static let optionDetail: CGFloat = 12
    #endif
}

struct AgentRequestMinimizedBar: View {
    let record: CliRequestRecord
    var queueCount = 1
    let onExpand: () -> Void

    private var summaryLabel: String {
        let request = record.view
        if request.isMessageConfirmation { return request.permissionPreview }
        if request.kind == .question {
            let count = request.questions?.count ?? 0
            let prefix = count > 1 ? "Agent 提问 (\(count) 题)" : "Agent 提问"
            let title = request.questions?.first?.question ?? request.summary
            return title.isEmpty ? prefix : "\(prefix)：\(title)"
        }
        let verb = AgentToolKind.classify(request.tool).requestVerb
        return request.summary.isEmpty
            ? "待审批 · \(request.tool) \(verb)"
            : "待审批 · \(request.tool) \(verb)：\(request.summary)"
    }

    var body: some View {
        Button(action: onExpand) {
            HStack(spacing: 9) {
                Circle().fill(Theme.approval).frame(width: 8, height: 8)
                Text(summaryLabel)
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if queueCount > 1 {
                    Text("待审 1 / \(queueCount)")
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 7).padding(.vertical, 2)
                        .background(Theme.nexAgentInset, in: Capsule())
                }
                Text("去处理")
                    .font(Theme.font(11.5, weight: .semibold))
                    .foregroundStyle(Theme.primaryForeground)
                    .padding(.horizontal, 10).padding(.vertical, 4)
                    .background(Theme.nexAgentSolid, in: Capsule())
            }
            .padding(.horizontal, 12).padding(.vertical, 9)
            .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("展开待处理请求：\(summaryLabel)")
    }
}

/// Use the same literal, unabridged review in conversations and on the task board.
struct SessionMessageReview: View {
    let request: CliRequest
    var showsSummary = true

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if showsSummary { Text(verbatim: request.summary).font(.subheadline.weight(.medium)) }
            if let detail = request.detail {
                Text(verbatim: detail)
                    .font(.callout)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(12)
                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 12))
            }
            if request.permissionContent.incomplete {
                Text("消息内容不完整").font(.caption).foregroundStyle(Theme.approval)
            }
        }
        .lineLimit(nil)
        .fixedSize(horizontal: false, vertical: true)
        .textSelection(.enabled)
    }
}

private struct RequestDetailItem: Identifiable {
    let id = UUID()
    let requestID: String
    let questionIndex: Int?
    let title: String
    let text: String
    let description: String?
    let mono: Bool
    let pickLabel: String?
}

struct AgentRequestCard: View {
    let model: CliAgentsModel
    let record: CliRequestRecord
    /// Total pending requests currently queued in this session (shows `待审 1 / N` when > 1).
    var queueCount = 1
    var isModal = false
    var onDiscuss: (() -> Void)? = nil
    var onMinimize: (() -> Void)? = nil
    var onRetry: (() -> Void)? = nil
    var onDismiss: (() -> Void)? = nil
    #if os(iOS)
    var phone: WaitingActions?
    @State private var armedStep: Int?
    #endif
    @State private var selection: CliRequestStore.Selection = [:]
    @State private var other: CliRequestStore.OtherAnswers = [:]
    @State private var step = 0
    @State private var steppingBack = false
    @State private var advanceTask: Task<Void, Never>?
    @State private var busy: CliDecision?
    @State private var busyAlways = false
    @State private var error = ""
    @State private var detailItem: RequestDetailItem?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    #if os(macOS)
    @State private var keyMonitor = ToneRequestKeyMonitor()
    #endif

    private static let optionLetters = Array("ABCDEFGHIJKLMNOPQRSTUVWXYZ")
    private var request: CliRequest { record.view }

    var body: some View {
        let state = model.cardState(record)
        let open = state == .pending
        Group {
            #if os(iOS)
            if let phone {
                phoneContent(phone)
            } else {
                standardContent(state, open: open)
            }
            #else
            standardContent(state, open: open)
            #endif
        }
        .chatFeedback(.confirmation, trigger: busy != nil) { _, started in started }
        .onChange(of: request.id) { _, _ in
            cancelPendingAdvance()
            step = 0
            steppingBack = false
            selection = [:]
            other = [:]
            error = ""
            detailItem = nil
            #if os(macOS)
            installKeyMonitor()
            #endif
        }
        .onDisappear {
            cancelPendingAdvance()
            #if os(macOS)
            keyMonitor.remove()
            #endif
        }
        #if os(macOS)
        .background(ToneRequestKeyWindow(monitor: keyMonitor))
        .onAppear { installKeyMonitor() }
        #endif
        .sheet(item: $detailItem) { item in
            requestDetailSheet(item)
        }
    }

    @ViewBuilder private func standardContent(_ state: CliCardState, open: Bool) -> some View {
        Group {
            if (request.kind == .secretFill || request.kind == .secretReveal), let card = request.secret {
                SecretCardPanel(card: card, client: model.currentClient, compact: true)
            } else if state == .expired, let onRetry {
                lapsedCard(onRetry: onRetry, onDismiss: onDismiss)
            } else if !open {
                resolvedPill(state)
            } else if request.kind == .question {
                questionIsland
            } else if request.isMessageConfirmation {
                messageConfirmation
            } else {
                permissionIsland
            }
        }
    }

    private func requestDetailSheet(_ item: RequestDetailItem) -> some View {
        let questions = request.questions ?? []
        let multiQ = questions.count > 1
        let targetIndex: Int? = {
            guard item.requestID == request.id, let idx = item.questionIndex, questions.indices.contains(idx) else { return nil }
            return idx
        }()
        let entry = targetIndex.map { questions[$0] }
        let validPickLabel: String? = {
            guard let pickLabel = item.pickLabel, let entry,
                  entry.options.contains(where: { $0.label == pickLabel }) else { return nil }
            return pickLabel
        }()
        return VStack(spacing: 0) {
            HStack(spacing: 10) {
                Text(item.title)
                    .font(Theme.font(14.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                Spacer(minLength: 0)
                Button { detailItem = nil } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .frame(width: 28, height: 28).hitSlop()
                        .background(Theme.nexAgentInset, in: Circle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("关闭")
            }
            .padding(.horizontal, 16).padding(.vertical, 12)
            Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)

            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    if item.mono {
                        Text(item.text)
                            .font(.system(size: 12.5, design: .monospaced))
                            .foregroundStyle(Theme.nexAgentInk)
                            .textSelection(.enabled)
                            .padding(12)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    } else {
                        Text(item.text)
                            .font(Theme.font(14.5))
                            .foregroundStyle(Theme.nexAgentInk)
                            .textSelection(.enabled)
                        if let desc = item.description, !desc.isEmpty {
                            Text(desc)
                                .font(Theme.font(13))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .textSelection(.enabled)
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(16)
            }

            if let pickLabel = validPickLabel, let targetIndex, let entry {
                Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)
                HStack {
                    Spacer()
                    islandButton("选择此项", role: .primary, disabled: busy != nil) {
                        guard busy == nil, item.requestID == request.id else { return }
                        detailItem = nil
                        selectOption(label: pickLabel, at: targetIndex, question: entry, multiQ: multiQ, total: questions.count)
                    }
                    .disabled(busy != nil)
                }
                .padding(.horizontal, 16).padding(.vertical, 12)
            }
        }
        .background(Theme.nexAgentSurface)
        #if os(iOS)
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.hidden)
        #else
        .frame(minWidth: 380, idealWidth: 460, minHeight: 220, idealHeight: 340)
        #endif
    }

    private func lapsedCard(onRetry: @escaping () -> Void, onDismiss: (() -> Void)?) -> some View {
        let isQuestion = request.kind == .question
        let title: String = {
            if request.isMessageConfirmation { return CliRequest.messageConfirmationTitle }
            if isQuestion {
                let joined = request.questions?.map(\.question).filter { !$0.isEmpty }.joined(separator: " / ") ?? ""
                if !joined.isEmpty { return joined }
                return request.summary.isEmpty ? "Agent 的提问" : request.summary
            }
            return "\(request.tool) · \(AgentToolKind.classify(request.tool).requestVerb)"
        }()
        let shape = RoundedRectangle(cornerRadius: 14, style: .continuous)
        return VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                Image(systemName: "clock")
                    .font(.system(size: 12, weight: .medium))
                Text("已过期 · Agent 没等到你的回复")
                    .font(Theme.font(12, weight: .medium))
                Spacer(minLength: 0)
            }
            .foregroundStyle(Theme.approval)
            .padding(.horizontal, 14)
            .padding(.vertical, 7)
            .background(Theme.approvalSoft)

            VStack(alignment: .leading, spacing: 4) {
                Text(title)
                    .font(Theme.font(13.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                if !isQuestion && !request.summary.isEmpty {
                    Text(request.summary)
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .lineLimit(1)
                }
            }
            .padding(.horizontal, 14)
            .padding(.top, 10)
            .padding(.bottom, 4)

            HStack(spacing: 6) {
                Spacer(minLength: 0)
                if let onDismiss {
                    Button("忽略", action: onDismiss)
                        .font(Theme.font(12.5, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 12)
                        .frame(height: 30)
                        .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                        .buttonStyle(.plain)
                }
                Button(action: onRetry) {
                    HStack(spacing: 5) {
                        Image(systemName: "arrow.counterclockwise")
                            .font(.system(size: 11.5, weight: .semibold))
                        Text("让它重试")
                            .font(Theme.font(12.5, weight: .medium))
                    }
                    .foregroundStyle(Theme.primaryForeground)
                    .padding(.horizontal, 12)
                    .frame(height: 30)
                    .background(Theme.nexAgentSolid, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                    .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                }
                .buttonStyle(TonePressStyle(.button))
            }
            .padding(.horizontal, 10)
            .padding(.top, 6)
            .padding(.bottom, 10)
        }
        .frame(maxWidth: 560, alignment: .leading)
        .clipShape(shape)
        .cardSurface(shape, fill: Theme.nexAgentSurface)
        .accessibilityLabel(isQuestion ? "已过期的提问" : "\(request.isMessageConfirmation ? title : request.tool) 的权限请求已过期")
    }

    private func resolvedPill(_ state: CliCardState) -> some View {
        let isOK = state == .allowed || state == .always || state == .answered || state == .delivered
        let label = request.kind == .question
            ? (request.questions?.map(\.question).joined(separator: " / ") ?? (request.summary.isEmpty ? "提问" : request.summary))
            : (request.isMessageConfirmation ? request.permissionPreview : request.tool)
        return HStack(spacing: 8) {
            ZStack {
                Circle().fill(isOK ? Theme.brandSoft : Theme.nexAgentInset)
                if isOK {
                    Image(systemName: "checkmark")
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(Theme.done)
                } else if state == .denied {
                    Image(systemName: "xmark")
                        .font(.system(size: 9, weight: .semibold))
                        .foregroundStyle(Theme.danger)
                } else {
                    Circle().fill(Theme.nexAgentMuted).frame(width: 5, height: 5)
                }
            }
            .frame(width: 18, height: 18)
            Text(label).font(Theme.font(12.5, weight: .medium)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
            Text("· \(state.text)").font(Theme.font(12.5)).foregroundStyle(Theme.nexAgentMuted)
        }
        .padding(.leading, 6).padding(.trailing, 14).padding(.vertical, 5)
        .raisedSurface(Capsule(), fill: Theme.nexAgentSurface)
    }

    @ViewBuilder
    private var queueBadge: some View {
        if queueCount > 1 {
            Text("待审 1 / \(queueCount)")
                .font(.system(size: 11, weight: .semibold, design: .monospaced))
                .foregroundStyle(Theme.nexAgentMuted)
                .padding(.horizontal, 7).padding(.vertical, 2)
                .background(Theme.nexAgentInset, in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.nexAgentBorder))
        }
    }

    @ViewBuilder private var messageConfirmation: some View {
        let review = SessionMessageReview(request: request)
        let actions = HStack(spacing: 6) {
            Text("仅本条消息").font(.caption).foregroundStyle(Theme.nexAgentMuted)
            Spacer(minLength: 0)
            islandButton("拒绝", role: .deny) { submit(.deny) }
            if request.permissionContent.canAllow(inConversation: true) {
                islandButton("同意发送", role: .primary) { submit(.allow) }
            }
        }
        .disabled(busy != nil)
        if isModal {
            modalFrame(badge: "权限审批", title: CliRequest.messageConfirmationTitle,
                       body: { review }, footer: { actions })
        } else {
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Text(CliRequest.messageConfirmationTitle).font(.headline)
                    queueBadge
                }
                review
                actions
            }
            .padding(.horizontal, 16).padding(.vertical, 14)
            .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
        }
    }

    private var permissionIsland: some View {
        let diffs = CliToolEdits.permissionDiffs(tool: request.tool, detail: request.detail)
        let summary = request.tool == "permissions" ? (request.detail ?? request.summary) : request.summary
        let showSummaryDetail = summary.count > 64
        let bodyContent = VStack(alignment: .leading, spacing: 10) {
            if !isModal {
                HStack(spacing: 4) {
                    Text(request.tool).font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.nexAgentAccent)
                    Text("· \(AgentToolKind.classify(request.tool).requestVerb)").font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted)
                    queueBadge
                }
            }
            if let diffs, !diffs.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(Array(diffs.enumerated()), id: \.offset) { _, file in
                        DiffBlockView(file: file)
                    }
                }
            } else if !summary.isEmpty {
                HStack(alignment: .center, spacing: 8) {
                    Text(summary)
                        .font(.system(size: 12.5, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(3)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 12).padding(.vertical, 10)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                    if showSummaryDetail {
                        Button("详情") {
                            detailItem = RequestDetailItem(
                                requestID: request.id,
                                questionIndex: nil,
                                title: "\(request.tool) 完整内容",
                                text: summary,
                                description: nil,
                                mono: true,
                                pickLabel: nil
                            )
                        }
                        .font(Theme.font(12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 11).padding(.vertical, 10)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                        .buttonStyle(.plain)
                        .disabled(busy != nil)
                    }
                }
            }
            if let reason = request.reviewReason {
                Text("转人工：\(reason)").font(.caption).foregroundStyle(Theme.nexAgentMuted)
            }
            if !error.isEmpty { Text(error).font(.caption).foregroundStyle(Theme.danger) }
        }

        let actionBar = OutlineFlow(spacing: 4, trailing: true) {
            islandButton("先聊两句", role: .deny, spinning: busy == .discuss) { submit(.discuss) }
            islandButton("拒绝", role: .deny, keyHint: "Esc", spinning: busy == .deny) { submit(.deny) }
            if request.offersAlways {
                islandButton("总是", role: .secondary, spinning: busyAlways) { submit(.allow, always: true) }
                    .help("本会话总是允许")
                    .accessibilityLabel("本会话总是允许")
            }
            islandButton("允许", role: .primary, keyHint: "↩", spinning: busy == .allow && !busyAlways) { submit(.allow) }
        }
        .disabled(busy != nil)

        return Group {
            if isModal {
                modalFrame(
                    badge: "权限审批",
                    title: "\(request.tool) · \(AgentToolKind.classify(request.tool).requestVerb)",
                    body: { bodyContent },
                    footer: {
                        HStack {
                            Text("授权前不会执行").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                                .fixedSize()
                            actionBar
                        }
                    }
                )
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    bodyContent
                    actionBar
                }
                .padding(.horizontal, 16).padding(.vertical, 14)
                .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
            }
        }
    }

    private func modalFrame<BodyContent: View, FooterContent: View>(
        badge: String?,
        title: String,
        @ViewBuilder body: () -> BodyContent,
        @ViewBuilder footer: () -> FooterContent
    ) -> some View {
        #if os(iOS)
        let shape = UnevenRoundedRectangle(topLeadingRadius: ToneRadius.xl, bottomLeadingRadius: 0, bottomTrailingRadius: 0, topTrailingRadius: ToneRadius.xl, style: .continuous)
        #else
        let shape = RoundedRectangle(cornerRadius: ToneRadius.xl, style: .continuous)
        #endif
        return VStack(spacing: 0) {
            #if os(iOS)
            Capsule()
                .fill(Theme.nexAgentBorderStrong)
                .frame(width: 36, height: 4)
                .padding(.top, 8)
            #endif
            HStack(spacing: 8) {
                if let badge, !badge.isEmpty {
                    Text(badge)
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 7).padding(.vertical, 2)
                        .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                Text(title)
                    .font(Theme.font(13.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                queueBadge
                Spacer(minLength: 4)
                if let onMinimize {
                    Button("收起", action: onMinimize)
                        .font(Theme.font(12, weight: .medium))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                        .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 16).padding(.vertical, 11)
            Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)

            ScrollView {
                body()
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 16).padding(.vertical, 14)
            }
            #if os(iOS)
            .frame(maxHeight: 420)
            #endif

            Rectangle().fill(Theme.nexAgentBorder).frame(height: 1)
            footer()
                .padding(.horizontal, 16).padding(.vertical, 11)
        }
        .cardSurface(shape, fill: Theme.nexAgentSurface)
        .shadow(color: Theme.shadowInk.opacity(0.14), radius: 22, y: 8)
    }

    private var questionIsland: some View {
        let questions = request.questions ?? []
        let multiQ = questions.count > 1
        let currentStep = min(step, max(0, questions.count - 1))
        let isFirst = currentStep == 0
        let isLast = currentStep >= questions.count - 1
        let entry = questions.indices.contains(currentStep) ? questions[currentStep] : nil
        let currentAnswered = entry.map { CliRequestStore.questionAnswered($0, index: currentStep, selection: selection, other: other) } ?? false
        let canAdvance = currentAnswered || (entry?.optional ?? false)
        let complete = CliRequestStore.answersComplete(questions, selection, other: other)
        let slideTransition: AnyTransition = reduceMotion
            ? .opacity
            : .asymmetric(
                insertion: .move(edge: steppingBack ? .top : .bottom).combined(with: .opacity),
                removal: .move(edge: steppingBack ? .bottom : .top).combined(with: .opacity)
            )
        let bodyContent = VStack(alignment: .leading, spacing: 12) {
            if let entry {
                questionSection(
                    currentStep,
                    entry,
                    multiQ: multiQ,
                    total: questions.count,
                    isLast: isLast,
                    canAdvance: canAdvance,
                    complete: complete
                )
                .id("q-\(request.id)-\(currentStep)")
                .transition(slideTransition)
            } else if !request.summary.isEmpty {
                Text(request.summary).font(.system(size: 12.5, design: .monospaced)).foregroundStyle(Theme.nexAgentInk)
            }
            if !error.isEmpty { Text(error).font(.caption).foregroundStyle(Theme.danger) }
        }
        .clipped()
        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: currentStep)
        let footerBar = HStack {
            if multiQ && !isFirst {
                islandButton("上一题", role: .deny) { goToStep(currentStep - 1, total: questions.count) }
                    .disabled(busy != nil)
            }
            OutlineFlow(spacing: 4, trailing: true) {
                islandButton("先聊两句", role: .deny, spinning: busy == .discuss) { submit(.discuss) }
                islandButton("跳过", role: .deny, spinning: busy == .skip) { submit(.skip) }
                    .help("跳过，按你的判断继续")
                // Esc does not answer a question for the user, so this button carries no key hint.
                islandButton("拒绝", role: .deny, spinning: busy == .deny) { submit(.deny) }
                if multiQ && !isLast {
                    islandButton((entry?.optional == true && !currentAnswered) ? "跳过本题" : "下一题", role: .primary, disabled: !canAdvance, keyHint: "↩") {
                        goToStep(currentStep + 1, total: questions.count)
                    }
                    .disabled(!canAdvance)
                } else {
                    islandButton("提交", role: .primary, disabled: !complete, keyHint: "↩", spinning: busy == .allow) { submit(.allow) }
                        .disabled(!complete)
                }
            }
            .disabled(busy != nil)
        }
        return Group {
            if isModal {
                modalFrame(
                    badge: multiQ ? "\(currentStep + 1) / \(questions.count)" : entry?.header,
                    title: "Agent 提问",
                    body: { bodyContent },
                    footer: { footerBar }
                )
            } else {
                VStack(alignment: .leading, spacing: 12) {
                    bodyContent
                    footerBar
                }
                .padding(16)
                .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), fill: Theme.nexAgentSurface)
            }
        }
    }

    private func questionSection(
        _ index: Int,
        _ question: CliQuestion,
        multiQ: Bool,
        total: Int,
        isLast: Bool,
        canAdvance: Bool,
        complete: Bool
    ) -> some View {
        let chosen = selection[index] ?? []
        let otherOn = chosen.contains(CliRequestStore.otherChoice)
        let allowOther = request.tool != "TerminalPrompt" && question.allowOther
        let onTextSubmit = {
            guard busy == nil else { return }
            if multiQ && !isLast {
                if canAdvance { goToStep(index + 1, total: total) }
            } else if complete {
                submit(.allow)
            }
        }
        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                if !isModal && multiQ {
                    Text("\(index + 1) / \(total)")
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 6).padding(.vertical, 2)
                        .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                if (!isModal || multiQ), let header = question.header, !header.isEmpty {
                    Text(header)
                        .font(Theme.font(11, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 8).padding(.vertical, 2)
                        .background(Theme.nexAgentSoft, in: Capsule())
                }
                Text(question.question)
                    .font(Theme.font(AgentRequestType.question, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(isModal ? nil : AgentRequestType.questionLines)
                    .truncationMode(.tail)
                Spacer(minLength: 4)
                if question.optional { Text("可选").font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                if question.multiSelect { Text("可多选").font(.caption2).foregroundStyle(Theme.nexAgentMuted) }
                if !isModal { queueBadge }
            }

            if question.options.isEmpty {
                TextField(question.optional ? "输入回复（可选）…" : "输入回复…", text: otherBinding(index))
                    .textFieldStyle(.plain)
                    .font(Theme.font(13))
                    .padding(.horizontal, 10).padding(.vertical, 8)
                    .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                    .disabled(busy != nil)
                    .onSubmit(onTextSubmit)
            } else {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(Array(question.options.enumerated()), id: \.element.label) { optIndex, option in
                        let on = chosen.contains(option.label)
                        let letter = optIndex < Self.optionLetters.count ? String(Self.optionLetters[optIndex]) : "\(optIndex + 1)"
                        let needsDetail = option.label.count > 26 || (option.description?.count ?? 0) > 26
                        HStack(alignment: .center, spacing: 8) {
                            Button {
                                selectOption(label: option.label, at: index, question: question, multiQ: multiQ, total: total)
                            } label: {
                                HStack(alignment: .center, spacing: 10) {
                                    optionBadge(selected: on, multi: question.multiSelect, marker: letter)
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(option.label)
                                            .font(Theme.font(AgentRequestType.option, weight: .medium))
                                            .foregroundStyle(Theme.nexAgentInk)
                                            .lineLimit(2)
                                        if let description = option.description, !description.isEmpty {
                                            Text(description)
                                                .font(Theme.font(AgentRequestType.optionDetail))
                                                .foregroundStyle(Theme.nexAgentMuted)
                                                .lineLimit(2)
                                        }
                                    }
                                    Spacer(minLength: 0)
                                }
                                .padding(.horizontal, 12).padding(.vertical, 9)
                                .background(on ? Theme.nexAgentSoft : Color.clear, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(on ? Theme.nexAgentAccent : Theme.nexAgentBorder))
                                .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: on)
                                .contentShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                            }
                            #if os(iOS)
                            .chatPress(.row)
                            #else
                            .buttonStyle(TonePressStyle(.row))
                            #endif
                            .disabled(busy != nil)
                            .toneGlideItem(id: option.label, suppressed: busy != nil || on)

                            if needsDetail {
                                Button("详情") {
                                    cancelPendingAdvance()
                                    detailItem = RequestDetailItem(
                                        requestID: request.id,
                                        questionIndex: index,
                                        title: "选项 \(letter) 完整内容",
                                        text: option.label,
                                        description: option.description,
                                        mono: false,
                                        pickLabel: option.label
                                    )
                                }
                                .font(Theme.font(12, weight: .medium))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .padding(.horizontal, 11).padding(.vertical, 10)
                                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                                #if os(iOS)
                                .chatPress(.row)
                                #else
                                .buttonStyle(TonePressStyle(.row))
                                #endif
                                .disabled(busy != nil)
                                .accessibilityLabel("查看选项 \(letter) 详情")
                            }
                        }
                    }

                    if allowOther {
                        VStack(alignment: .leading, spacing: 8) {
                            Button {
                                cancelPendingAdvance()
                                withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
                                    selection = CliRequestStore.toggle(selection, index: index, label: CliRequestStore.otherChoice, multi: question.multiSelect)
                                }
                            } label: {
                                HStack(spacing: 10) {
                                    optionBadge(selected: otherOn, multi: question.multiSelect, marker: "…")
                                    Text(question.multiSelect ? "其他补充" : "其他（自定义输入）")
                                        .font(Theme.font(13, weight: .medium))
                                        .foregroundStyle(Theme.nexAgentInk)
                                    Spacer(minLength: 0)
                                }
                                .contentShape(Rectangle())
                            }
                            #if os(iOS)
                            .chatPress(.row)
                            #else
                            .buttonStyle(TonePressStyle(.row))
                            #endif
                            .disabled(busy != nil)

                            if otherOn {
                                TextField(question.multiSelect ? "输入补充内容…" : "输入自定义回复…", text: otherBinding(index))
                                    .textFieldStyle(.plain)
                                    .font(Theme.font(13))
                                    .padding(.horizontal, 10).padding(.vertical, 7)
                                    .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                                    .padding(.leading, question.multiSelect ? 27 : 34)
                                    .disabled(busy != nil)
                                    .onSubmit(onTextSubmit)
                            }
                        }
                        .padding(.horizontal, 12).padding(.vertical, 9)
                        .background(otherOn ? Theme.nexAgentSoft : Color.clear, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(otherOn ? Theme.nexAgentAccent : Theme.nexAgentBorder))
                        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: otherOn)
                        .toneGlideItem(id: "__other__", suppressed: busy != nil || otherOn)
                    }
                }
                .toneGlideContainer(fill: Theme.wash, cornerRadius: 14)
            }
        }
    }

    private func otherBinding(_ index: Int) -> Binding<String> {
        Binding(get: { other[index] ?? "" }, set: { other[index] = $0 })
    }

    @ViewBuilder
    private func optionBadge(selected: Bool, multi: Bool, marker: String) -> some View {
        if multi {
            ZStack {
                RoundedRectangle(cornerRadius: 5, style: .continuous)
                    .fill(selected ? Theme.nexAgentSolid : Color.clear)
                    .overlay(RoundedRectangle(cornerRadius: 5, style: .continuous).strokeBorder(selected ? Theme.nexAgentSolid : Theme.nexAgentBorderStrong, lineWidth: 1.5))
                if selected {
                    Image(systemName: "checkmark").font(.system(size: 10, weight: .semibold)).foregroundStyle(Theme.primaryForeground)
                        .transition(reduceMotion ? .opacity : .scale(scale: 0.5).combined(with: .opacity))
                }
            }
            .frame(width: 17, height: 17)
            .animation(ToneAnimation.tactile(reduceMotion: reduceMotion), value: selected)
        } else {
            ZStack {
                Circle().fill(selected ? Theme.nexAgentSolid : Theme.nexAgentInset)
                Text(selected ? "✓" : marker)
                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
                    .foregroundStyle(selected ? Theme.primaryForeground : Theme.nexAgentMuted)
            }
            .frame(width: 24, height: 24)
            .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: selected)
        }
    }

    private enum IslandRole { case deny, secondary, primary }

    private func islandButton(
        _ title: String,
        role: IslandRole,
        disabled: Bool = false,
        keyHint: String? = nil,
        spinning: Bool = false,
        action: @escaping () -> Void
    ) -> some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        return Button(action: action) {
            HStack(spacing: 5) {
                Text(title)
                    .font(Theme.font(13, weight: role == .primary ? .semibold : .medium))
                #if os(macOS)
                if let keyHint {
                    Text(keyHint)
                        .font(Theme.font(11.5))
                        .opacity(0.55)
                }
                #endif
            }
            .foregroundStyle(role == .primary ? Theme.primaryForeground : role == .deny ? Theme.nexAgentMuted : Theme.nexAgentInk)
            .opacity(spinning ? 0 : 1)
            .overlay {
                if spinning {
                    ProgressView().controlSize(.small).scaleEffect(0.72)
                }
            }
            .padding(.horizontal, role == .primary ? 12 : 8)
            .frame(height: 32)
            .background(role == .primary ? Theme.primary : Color.clear, in: shape)
            .contentShape(shape)
            .chatHitTarget()
        }
        .buttonStyle(TonePressStyle(.button))
        .opacity(disabled ? 0.42 : 1)
    }

    #if os(macOS)
    private func installKeyMonitor() {
        keyMonitor.install { code in handleKey(code) }
    }

    /// The monitor has already checked the window, the focus and that this card is the only one listening there.
    private func handleKey(_ code: UInt16) -> Bool {
        guard model.cardState(record) == .pending,
              !request.isMessageConfirmation,
              request.kind != .secretFill,
              request.kind != .secretReveal,
              detailItem == nil,
              busy == nil else {
            return false
        }
        let isReturn = code == 36 || code == 76
        if code == 53 {
            // Esc declines a permission; it never answers a question for the user (Web minimizes instead).
            guard request.kind != .question else { return false }
            submit(.deny)
            return true
        }
        guard isReturn else { return false }
        if request.kind == .question {
            let questions = request.questions ?? []
            let multiQ = questions.count > 1
            let currentStep = min(step, max(0, questions.count - 1))
            let isLast = currentStep >= questions.count - 1
            let entry = questions.indices.contains(currentStep) ? questions[currentStep] : nil
            let currentAnswered = entry.map { CliRequestStore.questionAnswered($0, index: currentStep, selection: selection, other: other) } ?? false
            let canAdvance = currentAnswered || (entry?.optional ?? false)
            if multiQ && !isLast {
                guard canAdvance else { return false }
                goToStep(currentStep + 1, total: questions.count)
                return true
            }
            guard CliRequestStore.answersComplete(questions, selection, other: other) else { return false }
            submit(.allow)
            return true
        }
        submit(.allow)
        return true
    }
    #endif

    private func cancelPendingAdvance() {
        advanceTask?.cancel()
        advanceTask = nil
    }

    private func goToStep(_ next: Int, total: Int) {
        cancelPendingAdvance()
        let clamped = max(0, min(total - 1, next))
        guard clamped != step else { return }
        steppingBack = clamped < step
        withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
            step = clamped
        }
    }

    private func selectOption(label: String, at index: Int, question: CliQuestion, multiQ: Bool, total: Int) {
        guard busy == nil else { return }
        withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
            selection = CliRequestStore.toggle(selection, index: index, label: label, multi: question.multiSelect)
        }
        if !question.multiSelect {
            if other[index]?.isEmpty == false { other[index] = "" }
            if multiQ && index < total - 1 {
                scheduleAutoAdvance(from: index, total: total)
            }
        }
    }

    private func scheduleAutoAdvance(from index: Int, total: Int) {
        cancelPendingAdvance()
        let target = min(total - 1, index + 1)
        guard target > index else { return }
        advanceTask = Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(360))
            guard !Task.isCancelled,
                  model.cardState(record) == .pending,
                  step == index,
                  busy == nil,
                  detailItem == nil else { return }
            steppingBack = false
            withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
                step = target
            }
        }
    }

    private func submit(_ decision: CliDecision, always: Bool = false) {
        guard busy == nil else { return }
        cancelPendingAdvance()
        #if os(iOS)
        if let phone {
            guard model.waitingReady, model.requests.pending(request.key, now: PhoneWaitingInbox.now).contains(where: { $0.view == request }),
                  request.expiresAt > PhoneWaitingInbox.now,
                  request.kind != .permission || decision != .allow ||
                    request.permissionContent.canAllow(inConversation: phone.inConversation, always: always) else { return }
        }
        #endif
        error = ""
        let targetRequest = request
        let targetSelection = selection
        let targetOther = other
        Task {
            _ = try? await model.answer(targetRequest, decision: decision, selection: targetSelection, other: targetOther, always: always)
        }
        if decision == .discuss {
            onDiscuss?()
        } else {
            #if os(iOS)
            phone?.answered()
            #endif
        }
    }
}

#if os(iOS)
private extension AgentRequestCard {
    func phoneContent(_ actions: WaitingActions) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            if request.kind == .question, let questions = request.questions, questions.indices.contains(step) {
                phoneQuestion(questions, actions)
                    .disabled(armedStep != step)
                    .task(id: step) {
                        armedStep = nil
                        try? await Task.sleep(for: .milliseconds(500))
                        if !Task.isCancelled { armedStep = step }
                    }
            } else if request.kind == .permission {
                let content = actions.permission ?? request.permissionContent
                WaitingHeading(title: request.permissionHeading(content: content))
                if request.isMessageConfirmation {
                    WaitingScroll(limit: actions.limit) { SessionMessageReview(request: request) }
                    if content.canAllow(inConversation: actions.inConversation) {
                        WaitingDecisionButtons(deny: { submit(.deny) }, allow: { submit(.allow) }, primaryTitle: "同意发送")
                    } else {
                        WaitingActionButton(title: "拒绝", destructive: true) { submit(.deny) }.padding(.top, 14)
                    }
                } else {
                    PhonePermissionView(content: content, reason: request.reviewReason, limit: actions.limit,
                                        inConversation: actions.inConversation, deny: { submit(.deny) },
                                        allow: { submit(.allow) }, open: actions.open)
                }
                WaitingLinks {
                    Button("稍后", action: actions.later)
                    if !actions.inConversation && !content.incomplete {
                        Button("打开会话", action: actions.open)
                    }
                    if !request.isMessageConfirmation { Button("先聊两句") { submit(.discuss) } }
                    if request.offersAlways && content.canAllow(inConversation: actions.inConversation, always: true) {
                        Button("本会话都允许") { submit(.allow, always: true) }
                    }
                }
            } else {
                WaitingHeading(title: WaitingItem(request).line)
                WaitingLinks {
                    if actions.inConversation { Button("稍后", action: actions.later) }
                    else { Button("打开会话", action: actions.open) }
                }
            }
            if !error.isEmpty { Text(error).font(Theme.font(13)).foregroundStyle(Theme.danger) }
        }
    }

    func phoneQuestion(_ questions: [CliQuestion], _ actions: WaitingActions) -> some View {
        let entry = questions[step]
        let index = step
        let multi = questions.count > 1
        let custom = selection[index]?.contains(CliRequestStore.otherChoice) == true
        let canAdvance = CliRequestStore.questionAnswered(entry, index: index, selection: selection, other: other)
        let complete = CliRequestStore.answersComplete(questions, selection, other: other)
        let terminal = request.tool == "TerminalPrompt"
        let direct = !terminal && !multi && !entry.multiSelect
        let confirm = {
            guard armedStep == index, busy == nil else { return }
            if index < questions.count - 1 {
                if canAdvance || entry.optional { goToStep(index + 1, total: questions.count) }
            } else if complete { submit(.allow) }
        }
        return VStack(alignment: .leading, spacing: 0) {
            WaitingQuestionLabel(header: entry.header, optional: entry.optional)
            WaitingQuestionHeading(question: entry.question, trust: terminal && entry.header == "目录信任",
                                   prefix: multi ? "\(index + 1)/\(questions.count)  " : "", multiSelect: entry.multiSelect)
            VStack(spacing: 8) {
                ForEach(Array(entry.options.enumerated()), id: \.offset) { _, option in
                    HStack {
                        WaitingOption(label: option.label, description: option.description,
                                      selected: selection[index]?.contains(option.label) == true) {
                            if direct {
                                selection = [index: [option.label]]
                                other = [:]
                                submit(.allow)
                            } else {
                                selectOption(label: option.label, at: index, question: entry, multiQ: multi, total: questions.count)
                            }
                        }
                        if option.label.count > 26 || (option.description?.count ?? 0) > 26 {
                            Button("详情") {
                                cancelPendingAdvance()
                                detailItem = .init(requestID: request.id, questionIndex: index, title: "选项详情",
                                                   text: option.label, description: option.description, mono: false, pickLabel: option.label)
                            }.font(Theme.font(13)).frame(minWidth: 44, minHeight: 44)
                        }
                    }
                }
                if custom || entry.options.isEmpty {
                    TextField("输入回复…", text: otherBinding(index), axis: .vertical)
                        .font(Theme.font(15)).lineLimit(1...5)
                        .onKeyPress(.return, phases: .down) { press in
                            guard press.modifiers.isEmpty else { return .ignored }
                            confirm()
                            return .handled
                        }
                        .padding(14).background(Theme.inset, in: RoundedRectangle(cornerRadius: 14))
                }
            }
            if index < questions.count - 1 {
                WaitingActionButton(title: entry.optional && !canAdvance ? "跳过本题" : "下一题",
                                    enabled: canAdvance || entry.optional, action: confirm)
                    .keyboardShortcut(.defaultAction)
                    .padding(.top, 14)
            } else if !direct || custom || entry.options.isEmpty || complete {
                WaitingActionButton(title: terminal ? "确认" : "提交", enabled: complete, action: confirm)
                    .keyboardShortcut(.defaultAction)
                    .padding(.top, 14)
            }
            WaitingLinks {
                if request.tool != "TerminalPrompt" && entry.allowOther && !entry.options.isEmpty {
                    Button("自己写") {
                        cancelPendingAdvance()
                        selection = CliRequestStore.toggle(selection, index: index, label: CliRequestStore.otherChoice, multi: entry.multiSelect)
                    }
                }
                if index > 0 { Button("上一题") { goToStep(index - 1, total: questions.count) } }
                Button("稍后", action: actions.later)
                if !actions.inConversation { Button("打开会话", action: actions.open) }
                Menu("更多") {
                    Button("先聊两句") { submit(.discuss) }
                    Button("跳过") { submit(.skip) }
                    Button("拒绝") { submit(.deny) }
                }
            }
        }
    }
}
#endif
