import Foundation
import SwiftUI
import NexClientKit
#if os(iOS)
import UIKit
#endif

/// One user message anchor in the NexAgent message timeline (user messages only).
struct AgentTimelineTurn: Identifiable, Equatable, Sendable {
    let id: String
    let index: Int
    let question: String
    let ts: Int
}

/// A single transcript window. Changes to replies and scroll position leave user anchors intact.
/// This is deliberately not observable: computing a cached value never invalidates the view.
@MainActor final class AgentTimelineCache {
    private var users: [CliBlock] = []
    private var anchors: [AgentTimelineTurn] = []
    private var indices: [String: Int] = [:]

    func turns(from blocks: [CliBlock]) -> [AgentTimelineTurn] {
        resolve(from: blocks).turns
    }

    func resolve(from blocks: [CliBlock]) -> (turns: [AgentTimelineTurn], indices: [String: Int]) {
        guard blocks != users else { return (anchors, indices) }
        users = blocks
        let built = AgentTimelineBuilder.turns(from: blocks)
        var map: [String: Int] = [:]
        map.reserveCapacity(built.count)
        for (offset, turn) in built.enumerated() where map[turn.id] == nil {
            map[turn.id] = offset
        }
        anchors = built
        indices = map
        return (built, map)
    }
}

/// Extracts clean user-only message anchors (skipping interrupts and internal team cards).
enum AgentTimelineBuilder {
    private static let imageMarkdownRegex = try! NSRegularExpression(pattern: #"!\[[^\]]*\]\([^)]*\)"#)
    private static let linkMarkdownRegex = try! NSRegularExpression(pattern: #"\[([^\]]+)\]\([^)]*\)"#)
    private static let standaloneImageRegex = try! NSRegularExpression(pattern: #"(?m)^[ \t]*(?:https?://[^/\s()]+)?/api/cli-agents/images/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}(?:\?ticket=[^\s)]+)?[ \t]*$"#)
    private static let pastedWrapperRegex = try! NSRegularExpression(pattern: #"(?s)<pasted_content\b[^>]*>(.*?)</pasted_content>"#)
    private static let codeFenceRegex = try! NSRegularExpression(pattern: #"```[\w-]*\n?"#)
    private static let inlineCodeRegex = try! NSRegularExpression(pattern: #"`([^`]+)`"#)
    private static let headingRegex = try! NSRegularExpression(pattern: #"(?m)^\s{0,3}#{1,6}\s+"#)
    private static let quoteRegex = try! NSRegularExpression(pattern: #"(?m)^\s*>\s?"#)
    private static let listRegex = try! NSRegularExpression(pattern: #"(?m)^\s*[-*+]\s+"#)
    private static let boldStarRegex = try! NSRegularExpression(pattern: #"\*\*([^*]+)\*\*"#)
    private static let boldUnderRegex = try! NSRegularExpression(pattern: #"__([^_]+)__"#)
    private static let italicStarRegex = try! NSRegularExpression(pattern: #"\*([^*\n]+)\*"#)
    private static let whitespaceRegex = try! NSRegularExpression(pattern: #"\s+"#)

    private static func replace(_ regex: NSRegularExpression, in text: String, with template: String) -> String {
        regex.stringByReplacingMatches(in: text, range: NSRange(text.startIndex..., in: text), withTemplate: template)
    }

    static func turns(from blocks: [CliBlock]) -> [AgentTimelineTurn] {
        var result: [AgentTimelineTurn] = []
        for block in blocks {
            guard case .user(let item) = block else { continue }
            if isInterrupt(item.text) || CliTeamCard.parse(item.text) != nil { continue }
            let hasImageAPI = item.text.contains("/api/cli-agents/images/")
            let hasImageBang = item.text.contains("![")
            let hadImages = !item.images.isEmpty
                || hasImageAPI
                || (hasImageBang && imageMarkdownRegex.firstMatch(in: item.text, range: NSRange(item.text.startIndex..., in: item.text)) != nil)
            let unwrapped = CliTranscript.stripLeadingMemoryContext(
                item.text.contains("<pasted_content") ? replace(pastedWrapperRegex, in: item.text, with: "$1") : item.text
            )
            var withoutImages = hasImageBang ? replace(imageMarkdownRegex, in: unwrapped, with: "") : unwrapped
            if hasImageAPI { withoutImages = replace(standaloneImageRegex, in: withoutImages, with: "") }
            let summarized = CliTranscript.summarizeUserMessage(withoutImages)
            let question = cleanPreview(summarized, maxChars: 140)
            let label = question.isEmpty ? (hadImages ? "图片消息" : "消息") : question
            result.append(AgentTimelineTurn(
                id: block.id,
                index: result.count + 1,
                question: label,
                ts: item.ts
            ))
        }
        return result
    }

    private static func isInterrupt(_ raw: String) -> Bool {
        guard raw.contains("Request interrupted by user") else { return false }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed == "[Request interrupted by user]" || trimmed == "[Request interrupted by user for tool use]"
    }

    static func cleanPreview(_ raw: String, maxChars: Int) -> String {
        guard !raw.isEmpty else { return "" }
        var text = raw
        if text.contains("![") { text = replace(imageMarkdownRegex, in: text, with: "[图片]") }
        if text.contains("](") { text = replace(linkMarkdownRegex, in: text, with: "$1") }
        if text.contains("`") {
            text = replace(codeFenceRegex, in: text, with: " ")
            text = replace(inlineCodeRegex, in: text, with: "$1")
        }
        if text.contains("#") { text = replace(headingRegex, in: text, with: "") }
        if text.contains(">") { text = replace(quoteRegex, in: text, with: "") }
        if text.contains("-") || text.contains("*") || text.contains("+") {
            text = replace(listRegex, in: text, with: "")
        }
        if text.contains("*") {
            text = replace(boldStarRegex, in: text, with: "$1")
            text = replace(italicStarRegex, in: text, with: "$1")
        }
        if text.contains("__") { text = replace(boldUnderRegex, in: text, with: "$1") }
        text = replace(whitespaceRegex, in: text, with: " ").trimmingCharacters(in: .whitespacesAndNewlines)
        if text.count > maxChars {
            text = String(text.prefix(maxChars - 1)).trimmingCharacters(in: .whitespacesAndNewlines) + "…"
        }
        return text
    }
}

/// The turn at the top of the transcript. Only the timeline reads it, so scrolling past a turn redraws the rail,
/// not every message row of the transcript.
@Observable final class AgentActiveTurn {
    var id: String?
}

/// Minimalist right-edge dot timeline for both macOS (hover + click) and iOS (touch-scrub + tap).
/// Displays only user messages.
struct AgentMessageTimeline: View {
    let sessionKey: CliSessionKey
    let turns: [AgentTimelineTurn]
    var turnIndices: [String: Int] = [:]
    let activeTurn: AgentActiveTurn
    let onJump: (String) -> Void

    @State private var previewID: String?
    @State private var hoveringCard = false
    @State private var closeTask: Task<Void, Never>?

    #if os(macOS)
    private static let rowHeight: CGFloat = 17
    private static let dotSize: CGFloat = 6.5
    private static let railWidth: CGFloat = 22
    private static let cardWidth: CGFloat = 240
    #else
    private static let rowHeight: CGFloat = AgentSessionLayout.isPhone ? 14 : 16
    private static let dotSize: CGFloat = 5.5
    private static let railWidth: CGFloat = AgentSessionLayout.isPhone ? 20 : 22
    private static let cardWidth: CGFloat = 216
    #endif

    private var effectiveActiveID: String? {
        activeTurn.id ?? turns.last?.id
    }

    private func index(of id: String) -> Int? {
        if let idx = turnIndices[id], turns.indices.contains(idx), turns[idx].id == id {
            return idx
        }
        return turns.firstIndex { $0.id == id }
    }

    private var previewTurn: AgentTimelineTurn? {
        guard let previewID, let idx = index(of: previewID) else { return nil }
        return turns[idx]
    }

    private var railHeight: CGFloat {
        min(360, CGFloat(turns.count) * Self.rowHeight + 12)
    }

    var body: some View {
        if turns.count >= 2 {
            let activeID = effectiveActiveID
            #if os(iOS)
            let visibleTurns = compactedTurns(activeID: activeID)
            #endif
            HStack(alignment: .top, spacing: 8) {
                if let turn = previewTurn {
                    #if os(iOS)
                    let offset = cardOffset(for: turn, in: visibleTurns)
                    #else
                    let offset = cardOffset(for: turn)
                    #endif
                    previewCard(for: turn)
                        .offset(y: offset)
                        .transition(.opacity.combined(with: .offset(x: 4)))
                }

                #if os(iOS)
                dotRail(visibleTurns: visibleTurns, activeID: activeID)
                #else
                dotRail(activeID: activeID)
                #endif
            }
            .animation(.easeOut(duration: 0.14), value: previewID)
            .onChange(of: sessionKey) { _, _ in
                previewID = nil
                hoveringCard = false
                closeTask?.cancel()
            }
            .onDisappear {
                closeTask?.cancel()
                hoveringCard = false
            }
        }
    }

    private func selectTurn(_ id: String) {
        closeTask?.cancel()
        previewID = nil
        hoveringCard = false
        onJump(id)
    }

    #if os(macOS)
    private func dotRail(activeID: String?) -> some View {
        ScrollView(.vertical, showsIndicators: false) {
            LazyVStack(spacing: 2) {
                ForEach(turns) { turn in
                    Button {
                        selectTurn(turn.id)
                    } label: {
                        Self.dotCircle(isActive: turn.id == activeID, isPreview: turn.id == previewID, dotSize: Self.dotSize)
                            .frame(width: Self.railWidth, height: Self.rowHeight - 2)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("第 \(turn.index) 条用户消息：\(turn.question)")
                }
            }
            .contentShape(Rectangle())
            .onContinuousHover { phase in
                switch phase {
                case .active(let location):
                    guard !turns.isEmpty, location.y.isFinite else { return }
                    let raw = floor(location.y / Self.rowHeight)
                    let idx = Int(max(0, min(CGFloat(turns.count - 1), raw)))
                    let hitID = turns[idx].id
                    closeTask?.cancel()
                    if previewID != hitID { previewID = hitID }
                case .ended:
                    scheduleClose(milliseconds: 150)
                }
            }
            .padding(.vertical, 6)
        }
        .scrollBounceBehavior(.basedOnSize)
        .frame(width: Self.railWidth, height: railHeight)
    }
    #else
    private func dotRail(visibleTurns: [AgentTimelineTurn], activeID: String?) -> some View {
        let totalHeight = CGFloat(visibleTurns.count) * Self.rowHeight + 12
        return VStack(spacing: 2) {
            ForEach(visibleTurns) { turn in
                dotGlyph(turn, activeID: activeID)
                    .frame(width: Self.railWidth, height: Self.rowHeight - 2)
            }
        }
        .padding(.vertical, 6)
        .frame(width: Self.railWidth, height: totalHeight)
        .contentShape(Rectangle())
        .gesture(
            DragGesture(minimumDistance: 0)
                .onChanged { value in
                    closeTask?.cancel()
                    let y = value.location.y - 6
                    let idx = max(0, min(visibleTurns.count - 1, Int(y / Self.rowHeight)))
                    let hit = visibleTurns[idx]
                    if previewID != hit.id {
                        previewID = hit.id
                        UIImpactFeedbackGenerator(style: .light).impactOccurred()
                    }
                }
                .onEnded { _ in
                    if let targetID = previewID {
                        onJump(targetID)
                        scheduleClose(milliseconds: 450)
                    }
                }
        )
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("消息时间线，共 \(turns.count) 条用户消息")
    }
    #endif

    #if os(iOS)
    /// Keeps the mobile touch-scrub rail comfortably within ~22 dots without scrolling conflicts.
    private func compactedTurns(activeID: String?) -> [AgentTimelineTurn] {
        guard turns.count > 22 else { return turns }
        let step = Double(turns.count - 1) / 21.0
        let activeIdx = activeID.flatMap(index(of:))
        var picked: [AgentTimelineTurn] = []
        picked.reserveCapacity(23)
        var insertedActive = activeIdx == nil
        var lastIdx = -1
        for i in 0..<22 {
            let idx = Int((Double(i) * step).rounded())
            if !insertedActive, let activeIdx, activeIdx <= idx {
                if activeIdx < idx && activeIdx != lastIdx {
                    picked.append(turns[activeIdx])
                    lastIdx = activeIdx
                }
                insertedActive = true
            }
            if idx != lastIdx {
                picked.append(turns[idx])
                lastIdx = idx
            }
        }
        if !insertedActive, let activeIdx, activeIdx != lastIdx {
            picked.append(turns[activeIdx])
        }
        return picked
    }
    #endif

    #if os(iOS)
    private func dotGlyph(_ turn: AgentTimelineTurn, activeID: String?) -> some View {
        Self.dotCircle(isActive: turn.id == activeID, isPreview: turn.id == previewID, dotSize: Self.dotSize)
    }
    #endif

    fileprivate static func dotCircle(isActive: Bool, isPreview: Bool, dotSize: CGFloat) -> some View {
        let diameter: CGFloat = isPreview ? dotSize * 1.32 : (isActive ? dotSize * 1.18 : dotSize)
        let color: Color = if isPreview {
            Theme.nexAgentInk
        } else if isActive {
            Theme.nexAgentInk.opacity(0.76)
        } else {
            Theme.nexAgentMuted.opacity(0.32)
        }

        return Circle()
            .fill(color)
            .frame(width: diameter, height: diameter)
    }

    private func previewCard(for turn: AgentTimelineTurn) -> some View {
        Button {
            selectTurn(turn.id)
        } label: {
            Text(turn.question)
                .font(Theme.font(12.5, weight: .medium))
                .foregroundStyle(Theme.nexAgentInk)
                .lineSpacing(2.5)
                .lineLimit(2)
                .multilineTextAlignment(.leading)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 12)
                .padding(.vertical, 9)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .frame(width: Self.cardWidth, alignment: .leading)
        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Theme.nexAgentBorderStrong, lineWidth: 1)
        )
        .shadow(color: .black.opacity(0.11), radius: 12, y: 4)
        #if os(macOS)
        .onHover { inside in
            hoveringCard = inside
            if inside {
                closeTask?.cancel()
            } else {
                scheduleClose(milliseconds: 150)
            }
        }
        #endif
    }

    #if os(macOS)
    private func cardOffset(for turn: AgentTimelineTurn) -> CGFloat {
        let idx = max(0, turn.index - 1)
        let raw = CGFloat(idx) * Self.rowHeight
        return min(max(0, raw - 14), max(0, railHeight - 48))
    }
    #else
    private func cardOffset(for turn: AgentTimelineTurn, in visible: [AgentTimelineTurn]) -> CGFloat {
        let idx = visible.firstIndex(where: { $0.id == turn.id }) ?? 0
        let maxHeight = CGFloat(visible.count) * Self.rowHeight + 12
        let raw = CGFloat(idx) * Self.rowHeight
        return min(max(0, raw - 14), max(0, maxHeight - 48))
    }
    #endif

    private func scheduleClose(milliseconds: Int) {
        closeTask?.cancel()
        closeTask = Task {
            try? await Task.sleep(for: .milliseconds(milliseconds))
            guard !Task.isCancelled, !hoveringCard else { return }
            previewID = nil
        }
    }
}
