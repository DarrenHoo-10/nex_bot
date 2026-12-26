import SwiftUI
import NexClientKit

struct ComposerModelLabel: View {
    let workspace: WorkspaceStore
    let bot: Bot?
    @State private var hovering = false

    var body: some View {
        let choice = bot.flatMap { workspace.agentModelChoice($0.id) }
        let connection = workspace.state?.connections.first { $0.id == choice?.connectionID }
        let model = (choice?.model.isEmpty == false ? choice?.model : connection?.defaultModel) ?? workspace.state?.config?.defaultModel ?? ""
        let name = model.isEmpty ? "未连接模型" : (connection?.displayName(model) ?? model)
        let effort = ReasoningLevel.chatLevel(choice?.reasoning).label
        HStack(spacing: 4) {
            Text(name).lineLimit(1).truncationMode(.tail)
            #if os(macOS)
            if !model.isEmpty {
                Text(effort)
                    .font(Theme.font(13))
                    .foregroundStyle(Theme.muted)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                    .layoutPriority(1)
            }
            Image(systemName: "chevron.down").font(.system(size: 8.5, weight: .semibold)).foregroundStyle(Theme.muted)
            #endif
        }
        .font(Theme.font(13, weight: .medium))
        .foregroundStyle(hovering ? Theme.foreground : Theme.foreground.opacity(0.78))
        #if os(iOS)
        .frame(maxWidth: 110, alignment: .trailing).frame(height: 34)
        #else
        .padding(.horizontal, 8).frame(height: 32)
        .background(hovering ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        .onHover { hovering = $0 }
        #endif
        .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        .accessibilityLabel("选择模型")
        .accessibilityValue(model.isEmpty ? name : "\(name) · \(effort)")
    }
}

struct ChatEffortChoices: View {
    let levels: [String]
    let selection: String?
    let label: (String) -> String
    let tint: Color
    let choose: (String) -> Void
    @State private var preview: Double?
    @State private var pending: (level: String, token: UUID)?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var isDragging: Bool { preview != nil }
    private var selected: Int? { selection.flatMap { levels.firstIndex(of: $0) } }
    private var settled: Int? { pending.flatMap { levels.firstIndex(of: $0.level) } ?? selected }
    private var position: Double { min(Double(max(0, levels.count - 1)), max(0, preview ?? Double(settled ?? 0))) }
    private var active: Int? { preview == nil ? settled : Int(position.rounded()) }
    private var valueLabel: String { active.flatMap { levels.indices.contains($0) ? label(levels[$0]) : nil } ?? "默认" }

    #if os(iOS)
    private let stopHeight: CGFloat = 34
    #else
    private let stopHeight: CGFloat = 27
    #endif

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack {
                Text("思考强度").foregroundStyle(Theme.muted)
                Spacer()
                Text(valueLabel).fontWeight(.semibold).foregroundStyle(Theme.foreground)
            }
            .font(Theme.font(12))
            if levels.count > 1 {
                // Web's control rather than the system slider: a 6pt track with the accent fill and a round thumb
                // that snaps to a level when released. The iOS 26 slider's wide glass thumb overran the short list row.
                EffortTrack(position: position, last: levels.count - 1, tint: tint, dragging: isDragging, reduceMotion: reduceMotion,
                            onPreview: { value in
                                var tx = Transaction(animation: nil)
                                tx.disablesAnimations = true
                                withTransaction(tx) {
                                    pending = nil
                                    preview = value
                                }
                            },
                            onCommit: { commit($0) })
                    .frame(height: 38)
                    .accessibilityElement()
                    .accessibilityLabel("思考强度")
                    .accessibilityValue(valueLabel)
                    .accessibilityAdjustableAction { direction in
                        switch direction {
                        case .increment: commit((active ?? 0) + 1)
                        case .decrement: commit((active ?? 0) - 1)
                        @unknown default: break
                        }
                    }
                    #if os(macOS)
                    .focusable()
                    .focusEffectDisabled()
                    .onKeyPress(keys: [.leftArrow, .rightArrow, .upArrow, .downArrow], phases: [.down, .repeat]) { press in
                        commit((active ?? 0) + (press.key == .leftArrow || press.key == .downArrow ? -1 : 1))
                        return .handled
                    }
                    #endif
            }
            HStack(spacing: 2) {
                ForEach(Array(levels.enumerated()), id: \.element) { index, level in
                    #if os(macOS)
                    if index > 0 { Spacer(minLength: 2) }
                    #endif
                    Button { commit(index) } label: {
                        #if os(macOS)
                        Text(label(level)).font(Theme.font(11, weight: index == active ? .semibold : .regular))
                            .foregroundStyle(index == active ? tint : Theme.muted)
                            .fixedSize(horizontal: true, vertical: false)
                            .padding(.horizontal, 3)
                            .frame(minHeight: stopHeight)
                            .contentShape(Rectangle())
                        #else
                        Text(label(level)).font(Theme.font(12, weight: index == active ? .semibold : .regular))
                            .foregroundStyle(index == active ? tint : Theme.muted)
                            .fixedSize(horizontal: true, vertical: false)
                            .frame(maxWidth: .infinity, minHeight: stopHeight)
                            .contentShape(Rectangle())
                        #endif
                    }
                    .buttonStyle(.plain)
                    .accessibilityAddTraits(index == active ? .isSelected : [])
                }
            }
        }
        .accessibilityElement(children: .contain)
        .onChange(of: selection) { _, _ in pending = nil }
        .onChange(of: levels) { _, _ in
            pending = nil
            preview = nil
        }
    }

    private func commit(_ index: Int) {
        guard !levels.isEmpty else { return }
        let next = levels[min(levels.count - 1, max(0, index))]
        if next != selection {
            // Keep the thumb pinned to `next` until the parent pushes the updated `selection` across a popover boundary.
            let token = UUID()
            pending = (next, token)
            preview = nil
            choose(next)
            Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(350))
                if pending?.token == token { pending = nil }
            }
        } else {
            pending = nil
            preview = nil
        }
    }
}

/// The thinking-effort track from Web's `EffortChoices`: drag or tap anywhere, it settles on the nearest level.
private struct EffortTrack: View {
    let position: Double
    let last: Int
    let tint: Color
    let dragging: Bool
    let reduceMotion: Bool
    let onPreview: (Double) -> Void
    let onCommit: (Int) -> Void
    private let thumb: CGFloat = 22
    private var snapAnimation: Animation? { (dragging || reduceMotion) ? nil : .easeOut(duration: 0.12) }

    var body: some View {
        GeometryReader { geo in
            let usable = max(1, geo.size.width - thumb)
            let progress = last > 0 ? CGFloat(position / Double(last)) : 0
            ZStack(alignment: .leading) {
                #if os(macOS)
                Capsule().fill(Theme.nexAgentInset)
                    .frame(width: usable, height: 6)
                    .offset(x: thumb / 2)
                #else
                Capsule().fill(Theme.borderStrong)
                    .frame(width: usable, height: 6)
                    .offset(x: thumb / 2)
                #endif
                Capsule().fill(tint)
                    .frame(width: usable * progress, height: 6)
                    .offset(x: thumb / 2)
                    .animation(snapAnimation, value: progress)
                Circle().fill(Theme.card)
                    .overlay(Circle().strokeBorder(Theme.borderStrong))
                    .shadow(color: .black.opacity(0.16), radius: 2.5, y: 1.5)
                    .frame(width: thumb, height: thumb)
                    .offset(x: usable * progress)
                    .animation(snapAnimation, value: progress)
            }
            .frame(width: geo.size.width, height: geo.size.height, alignment: .leading)
            .contentShape(Rectangle())
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { onPreview(level(at: $0.location.x, usable: usable)) }
                    .onEnded { onCommit(Int(level(at: $0.location.x, usable: usable).rounded())) }
            )
        }
    }

    private func level(at x: CGFloat, usable: CGFloat) -> Double {
        let fraction = min(1, max(0, (x - thumb / 2) / usable))
        return Double(fraction) * Double(last)
    }
}

struct ContextUsageBar: View {
    let fraction: Double
    let tint: Color

    var body: some View {
        GeometryReader { geo in
            ZStack(alignment: .leading) {
                Capsule().fill(Theme.progressTrack)
                Capsule().fill(tint)
                    .frame(width: geo.size.width * CGFloat(min(1, max(0, fraction))))
            }
        }
        .frame(height: 6)
        .accessibilityHidden(true)
    }
}

struct ContextUsageSummary: View {
    static let panelWidth: CGFloat = 320
    let fraction: Double?
    let detail: String
    let tint: Color

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            if let fraction {
                Text("\(Int((fraction * 100).rounded()))%")
                    .font(Theme.font(23, weight: .semibold).monospacedDigit())
                    .foregroundStyle(Theme.ink)
                    .fixedSize()
            }
            Text(detail)
                .font(Theme.font(13).monospacedDigit())
                .foregroundStyle(Theme.muted)
                .minimumScaleFactor(0.85)
        }
        if let fraction {
            ContextUsageBar(fraction: fraction, tint: tint)
        }
    }
}

struct ComposerContextControl: View {
    let workspace: WorkspaceStore
    let conversation: ConversationStore
    let bot: Bot?
    @State private var details = false
    @State private var snapshot: ChatContextUsage?
    @State private var snapshotScope: Scope?

    private struct Scope: Hashable {
        let botID: String
        let connectionID: String?
        let model: String?
    }
    private struct Refresh: Hashable {
        let scope: Scope
        let messageID: String?
        let taskStatus: String?
        let version: Int?
        let connected: Bool
        let details: Bool
    }
    private var scope: Scope {
        let choice = workspace.state?.modelChoice(forBot: bot)
        return Scope(botID: conversation.botID, connectionID: workspace.state?.connection(forBot: bot)?.id, model: choice?.model)
    }
    private var refresh: Refresh {
        Refresh(scope: scope, messageID: conversation.messages.last?.id, taskStatus: conversation.activeTask?.status,
                version: workspace.state?.connection(forBot: bot)?.version, connected: workspace.connection == .connected, details: details)
    }
    private var current: ChatContextUsage? { refresh.connected && snapshotScope == scope ? snapshot : nil }
    private var fraction: Double? {
        guard let used = current?.usedTokens, let capacity = current?.contextWindow, capacity > 0 else { return nil }
        return min(1, max(0, Double(used) / Double(capacity)))
    }
    private var tint: Color { (fraction ?? 0) >= 0.85 ? Theme.danger : (fraction ?? 0) >= 0.6 ? Theme.approval : Theme.brand }

    var body: some View {
        Button { details.toggle() } label: {
            ComposerContextIndicator(fraction: fraction, tint: tint, open: details)
                .frame(minWidth: 34, minHeight: 34).contentShape(Rectangle())
        }
        .chatPress(.icon)
        .accessibilityLabel("上下文窗口")
        .accessibilityValue("\(current?.usedTokens?.formatted() ?? "—") / \(current?.contextWindow?.formatted() ?? "—") tokens")
        .popover(isPresented: $details, arrowEdge: .bottom) {
            VStack(alignment: .leading, spacing: 8) {
                Text("已使用 / 上下文窗口")
                    .font(Theme.font(13, weight: .medium))
                    .foregroundStyle(Theme.ink)
                ContextUsageSummary(
                    fraction: fraction,
                    detail: "\(current?.usedTokens?.formatted() ?? "—") / \(current?.contextWindow?.formatted() ?? "—") tokens",
                    tint: tint
                )
            }
            .padding(16)
            .frame(idealWidth: ContextUsageSummary.panelWidth, maxWidth: ContextUsageSummary.panelWidth, alignment: .leading)
            .background(Theme.popover)
            #if os(iOS)
            .presentationCompactAdaptation(.popover)
            #endif
        }
        .task(id: refresh) {
            let initial = refresh
            guard initial.connected, bot != nil else { return }
            let result = try? await workspace.client.chatContextUsage(botID: initial.scope.botID)
            guard !Task.isCancelled, initial.scope == scope, let result else { return }
            snapshotScope = initial.scope
            snapshot = result
        }
    }
}
