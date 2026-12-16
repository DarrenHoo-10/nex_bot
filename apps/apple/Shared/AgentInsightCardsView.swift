import SwiftUI
import NexClientKit

/// Horizontally scrolling usage insight cards in the statistics overview
/// (`docs/plans/2026-12-16-tone-ui-redesign.md` §11.9), ported from
/// `src/personal/cli-agents/InsightCards.tsx` + `insights.css`.
/// No autoplay; cards without sufficient data are omitted by `CliStatsInsights`.
struct AgentInsightCardsView: View {
    let data: CliStatsOverviewResponse
    let today: String
    let palette: NexAgentPalette
    var compact: Bool = false

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var trackWidth: CGFloat = 0
    @State private var scrolledID: String?

    private let gap: CGFloat = 12

    private var items: [CliStatsInsight] {
        CliStatsInsights.insights(from: data, today: today)
    }

    private var cardWidth: CGFloat {
        guard trackWidth > 0 else { return compact ? 224 : 232 }
        if compact || trackWidth <= 640 {
            return max(200, floor(trackWidth * 0.78))
        }
        return max(216, floor((trackWidth - gap * 2) / 3))
    }

    private var visibleCount: Int {
        guard trackWidth > 0 else { return compact ? 1 : 3 }
        return max(1, Int(floor((trackWidth + gap + 0.5) / (cardWidth + gap))))
    }

    private var overflows: Bool {
        guard !items.isEmpty else { return false }
        if trackWidth <= 0 {
            return items.count > (compact ? 1 : 3)
        }
        let total = CGFloat(items.count) * cardWidth + CGFloat(max(items.count - 1, 0)) * gap
        return total > trackWidth + 1
    }

    private var currentIndex: Int {
        guard let scrolledID, let idx = items.firstIndex(where: { $0.id == scrolledID }) else {
            return 0
        }
        return idx
    }

    private var maxStartIndex: Int {
        max(0, items.count - visibleCount)
    }

    private var atStart: Bool { currentIndex <= 0 }
    private var atEnd: Bool { currentIndex >= maxStartIndex }

    var body: some View {
        let currentItems = items
        if !currentItems.isEmpty {
            VStack(alignment: .leading, spacing: 10) {
                header(currentItems)
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(alignment: .top, spacing: gap) {
                        ForEach(currentItems) { item in
                            card(item)
                                .frame(width: cardWidth)
                                .id(item.id)
                        }
                    }
                    .scrollTargetLayout()
                }
                .scrollTargetBehavior(.viewAligned)
                .scrollPosition(id: $scrolledID, anchor: .leading)
                .background(
                    GeometryReader { proxy in
                        Color.clear.preference(key: InsightTrackWidthKey.self, value: proxy.size.width)
                    }
                )
                .onPreferenceChange(InsightTrackWidthKey.self) { width in
                    if abs(width - trackWidth) > 0.5 {
                        trackWidth = width
                    }
                }
                .onChange(of: currentItems.map(\.id)) { _, ids in
                    if let scrolledID, !ids.contains(scrolledID) {
                        self.scrolledID = ids.first
                    }
                }
            }
            .accessibilityElement(children: .contain)
            .accessibilityLabel("洞察")
        }
    }

    private func header(_ currentItems: [CliStatsInsight]) -> some View {
        HStack(spacing: 8) {
            Text("洞察")
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(palette.ink)
            Text("\(currentItems.count)")
                .font(.system(size: 11.5, weight: .medium))
                .monospacedDigit()
                .foregroundStyle(palette.muted)
                .padding(.horizontal, 7)
                .padding(.vertical, 2)
                .frame(minWidth: 20)
                .background(palette.inset, in: Capsule())
            Spacer(minLength: 0)
            if overflows {
                HStack(spacing: 2) {
                    navButton(systemImage: "chevron.left", label: "上一条", disabled: atStart) {
                        step(-1, items: currentItems)
                    }
                    navButton(systemImage: "chevron.right", label: "下一条", disabled: atEnd) {
                        step(1, items: currentItems)
                    }
                }
            }
        }
        .frame(minHeight: 28)
    }

    private func navButton(
        systemImage: String,
        label: String,
        disabled: Bool,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: systemImage)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(disabled ? palette.muted.opacity(0.45) : palette.ink)
                .frame(width: 28, height: 28)
                .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .accessibilityLabel(label)
    }

    private func step(_ delta: Int, items currentItems: [CliStatsInsight]) {
        guard !currentItems.isEmpty else { return }
        let clampedCurrent = min(currentIndex, maxStartIndex)
        let targetIndex = max(0, min(maxStartIndex, clampedCurrent + delta))
        let targetID = currentItems[targetIndex].id
        if reduceMotion {
            scrolledID = targetID
        } else {
            withAnimation(.easeOut(duration: 0.22)) {
                scrolledID = targetID
            }
        }
    }

    private func card(_ item: CliStatsInsight) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(item.title)
                .font(.system(size: 12.5, weight: .medium))
                .foregroundStyle(palette.muted)
                .lineLimit(1)
            Text(item.value)
                .font(.system(size: 19, weight: .semibold))
                .monospacedDigit()
                .foregroundStyle(palette.ink)
                .lineLimit(1)
                .truncationMode(.tail)
                .help(item.value)
            Text(item.sub)
                .font(.system(size: 12))
                .monospacedDigit()
                .foregroundStyle(palette.muted)
                .lineLimit(1)
                .truncationMode(.tail)
            Spacer(minLength: 10)
            InsightMiniChart(chart: item.chart, palette: palette)
                .accessibilityHidden(true)
        }
        .padding(.horizontal, 15)
        .padding(.top, 14)
        .padding(.bottom, 15)
        .frame(maxWidth: .infinity, minHeight: 132, alignment: .topLeading)
        .background(palette.surface, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(palette.border, lineWidth: 1)
        )
    }
}

private struct InsightTrackWidthKey: PreferenceKey {
    static let defaultValue: CGFloat = 0
    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) {
        value = nextValue()
    }
}

private struct InsightMiniChart: View {
    let chart: CliStatsInsightChart
    let palette: NexAgentPalette

    private let height: CGFloat = 36

    var body: some View {
        Group {
            switch chart {
            case .line(let values):
                lineChart(values)
            case .bars(let values, let mark):
                barsChart(values, mark: mark)
            case .share(let parts):
                shareChart(parts)
            case .dots(let values):
                dotsChart(values)
            }
        }
        .frame(maxWidth: .infinity, minHeight: height, maxHeight: height, alignment: .bottomLeading)
    }

    private func lineChart(_ values: [Double]) -> some View {
        Canvas { context, size in
            guard !values.isEmpty, size.width > 8, size.height > 8 else { return }
            let maxVal = max(values.max() ?? 1, 1)
            let lastIndex = max(values.count - 1, 1)
            let leftPad: CGFloat = 2
            let rightPad: CGFloat = 6
            let plotWidth = max(1, size.width - leftPad - rightPad)

            let points: [CGPoint] = values.enumerated().map { idx, value in
                let x = leftPad + (CGFloat(idx) / CGFloat(lastIndex)) * plotWidth
                let normY = (30.0 - (max(0, value) / maxVal) * 26.0) / 32.0
                let y = max(3, min(size.height - 2, CGFloat(normY) * size.height))
                return CGPoint(x: x, y: y)
            }

            if let first = points.first, let last = points.last {
                var area = Path()
                area.move(to: CGPoint(x: first.x, y: size.height))
                for pt in points {
                    area.addLine(to: pt)
                }
                area.addLine(to: CGPoint(x: last.x, y: size.height))
                area.closeSubpath()
                context.fill(area, with: .color(palette.ink.opacity(0.07)))

                var stroke = Path()
                stroke.move(to: first)
                for pt in points.dropFirst() {
                    stroke.addLine(to: pt)
                }
                context.stroke(
                    stroke,
                    with: .color(palette.ink),
                    style: StrokeStyle(lineWidth: 1.5, lineCap: .round, lineJoin: .round)
                )

                let ringRect = CGRect(x: last.x - 5.5, y: last.y - 5.5, width: 11, height: 11)
                context.fill(Path(ellipseIn: ringRect), with: .color(palette.surface))
                let dotRect = CGRect(x: last.x - 3.5, y: last.y - 3.5, width: 7, height: 7)
                context.fill(Path(ellipseIn: dotRect), with: .color(palette.ink))
            }
        }
    }

    private func barsChart(_ values: [Double], mark: Int) -> some View {
        let maxVal = max(values.max() ?? 1, 1)
        return HStack(alignment: .bottom, spacing: 2) {
            ForEach(Array(values.enumerated()), id: \.offset) { index, value in
                let ratio = max(value > 0 ? 0.08 : 0.04, max(0, value) / maxVal)
                let barHeight = max(2, CGFloat(ratio) * height)
                RoundedRectangle(cornerRadius: 2, style: .continuous)
                    .fill(index == mark ? palette.ink : palette.ink.opacity(0.16))
                    .frame(minWidth: 2, maxWidth: 12, minHeight: barHeight, maxHeight: barHeight)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: height, alignment: .bottomLeading)
    }

    private func shareChart(_ parts: [Double]) -> some View {
        let weights = parts.map { max($0, 1.5) }
        let total = max(weights.reduce(0, +), 1)
        return GeometryReader { geo in
            let segGap: CGFloat = 2
            let usable = max(0, geo.size.width - segGap * CGFloat(max(weights.count - 1, 0)))
            HStack(spacing: segGap) {
                ForEach(Array(weights.enumerated()), id: \.offset) { index, weight in
                    let width = usable * CGFloat(weight / total)
                    RoundedRectangle(cornerRadius: 2, style: .continuous)
                        .fill(shareColor(at: index))
                        .frame(width: max(2, width), height: 8)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomLeading)
        }
        .frame(height: 8)
    }

    private func shareColor(at index: Int) -> Color {
        switch index {
        case 0: palette.ink
        case 1: palette.ink.opacity(0.45)
        case 2: palette.ink.opacity(0.26)
        default: palette.ink.opacity(0.14)
        }
    }

    private func dotsChart(_ values: [Bool]) -> some View {
        HStack(spacing: 4) {
            ForEach(Array(values.enumerated()), id: \.offset) { _, on in
                Circle()
                    .fill(on ? Theme.success : palette.inset)
                    .overlay {
                        if !on {
                            Circle().strokeBorder(palette.border, lineWidth: 1)
                        }
                    }
                    .aspectRatio(1, contentMode: .fit)
                    .frame(maxWidth: 10, maxHeight: 10)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: height, alignment: .bottomLeading)
    }
}
