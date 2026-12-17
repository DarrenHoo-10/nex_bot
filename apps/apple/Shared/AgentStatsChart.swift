import SwiftUI
import NexClientKit

extension CliStatsMetricDouble {
    var statsPercent: Double? {
        guard let value, value.isFinite, value >= 0 else { return nil }
        return min(100, value <= 1 ? value * 100 : value)
    }

    var statsRateText: String {
        statsPercent.map { String(format: "%.1f%%", $0) } ?? "—"
    }

    static func speed(_ number: Double?) -> Double? {
        guard let number, number.isFinite, number >= 0 else { return nil }
        return number
    }

    var speedText: String {
        guard let number = Self.speed(p50) ?? Self.speed(value) ?? Self.speed(mean) else { return "—" }
        return String(format: "%.1f", number)
    }

    var speedDetails: String {
        let fields = [("均值", mean), ("中位数", p50), ("P99", p99)]
        return fields.compactMap { label, raw in
            Self.speed(raw).map { label + " " + String(format: "%.1f", $0) }
        }.joined(separator: " · ")
    }
}

/// Token totals include quiet periods as zero. Unmeasured rates stay nil.
struct AgentStatsPlot: Sendable {
    enum Kind: Sendable { case total, structure, breakdown, speed, cache, hourly }

    struct Series: Sendable {
        let label: String
        let values: [Double?]
        let slot: Int

        init(_ label: String, _ slot: Int, _ values: [Double?]) {
            self.label = label
            self.slot = slot
            self.values = values
        }
    }

    let kind: Kind
    let buckets: [String]
    let series: [Series]
    var totals: [Int] = []
    var annotations: [String] = []
    var slots: [String: Int] = [:]
    var isBar: Bool { kind == .structure || kind == .breakdown || kind == .hourly }
    var unit: String { kind == .speed ? "tok/s" : kind == .cache ? "%" : "Tokens" }

    static func usage(_ points: [CliStatsTrendPoint], structure: Bool, granularity: String? = nil) -> Self {
        let (buckets, samples) = usageTimeline(points, granularity: granularity)
        let totals = samples.map { $0?.totalTokens ?? 0 }
        if !structure {
            return Self(kind: .total, buckets: buckets, series: [Series("总 Tokens", 0, totals.map { Double($0) })])
        }
        let series = [
            Series("缓存读取", 0, samples.map { Double($0?.cacheReadTokens ?? 0) }),
            Series("缓存写入", 1, samples.map { Double($0?.cacheWriteTokens ?? 0) }),
            Series("新输入", 2, samples.map { point in
                guard let point else { return 0 }
                let input = point.inputTokens
                return Double(input >= point.cacheReadTokens ? input - point.cacheReadTokens : input)
            }),
            Series("输出", 3, samples.map { Double($0?.outputTokens ?? 0) }),
            Series("推理", 4, samples.map { Double($0?.reasoningTokens ?? 0) })
        ]
        return Self(kind: .structure, buckets: buckets, series: series, totals: totals)
    }

    // A slot for each interval keeps the chart, touch targets and detail rows aligned.
    private static func usageTimeline(_ points: [CliStatsTrendPoint], granularity: String?) -> ([String], [CliStatsTrendPoint?]) {
        guard points.count > 1 else { return (points.map(\.bucket), points.map { Optional($0) }) }
        let monthly = granularity == "month" || points.allSatisfy { $0.bucket.count == 7 }
        let hourly = granularity == "hour" || (granularity != "day" && points.contains { $0.bucket.contains(":") })
        let unit: Calendar.Component = monthly ? .month : (hourly ? .hour : .day)
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(secondsFromGMT: 8 * 3600)!
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US_POSIX")
        format.calendar = calendar
        format.timeZone = calendar.timeZone
        format.dateFormat = monthly ? "yyyy-MM" : (hourly ? "yyyy-MM-dd HH:mm" : "yyyy-MM-dd")
        var buckets: [String] = []
        var samples: [CliStatsTrendPoint?] = []
        var previous: Date?
        for point in points.sorted(by: { $0.bucket < $1.bucket }) {
            let date = format.date(from: point.bucket.replacingOccurrences(of: "T", with: " "))
            if let previous, let date,
               let distance = calendar.dateComponents([unit], from: previous, to: date).value(for: unit),
               (2...1200).contains(distance) {
                for step in 1..<distance {
                    guard let gap = calendar.date(byAdding: unit, value: step, to: previous) else { break }
                    buckets.append(format.string(from: gap))
                    samples.append(nil)
                }
            }
            buckets.append(point.bucket)
            samples.append(point)
            previous = date
        }
        return (buckets, samples)
    }

    static func breakdown(_ data: CliStatsModelsResponse, previousSlots: [String: Int]) -> Self {
        let points = data.trendPoints
        var sums: [String: Double] = [:]
        for key in data.seriesKeys { sums[key] = 0 }
        for point in points {
            for (key, count) in point.series ?? [:] { sums[key, default: 0] += Double(count) }
        }
        let keys = data.seriesKeys.enumerated().map { ($0.element, $0.offset) }
        let order = Dictionary(keys, uniquingKeysWith: { first, _ in first })
        let ranked = sums.keys.sorted { lhs, rhs in
            if sums[lhs] != sums[rhs] { return sums[lhs, default: 0] > sums[rhs, default: 0] }
            let a = order[lhs] ?? Int.max
            let b = order[rhs] ?? Int.max
            return a == b ? lhs < rhs : a < b
        }
        guard sums.values.contains(where: { $0 > 0 }) else {
            let total = Series("总量", 0, points.map { Double($0.totalTokens) })
            return Self(kind: .breakdown, buckets: points.map(\.bucket), series: [total])
        }
        let incomplete = points.contains { point in
            let sum = point.series?.values.reduce(0.0) { $0 + Double($1) } ?? 0
            return sum < Double(point.totalTokens)
        }
        let hasOther = ranked.count > 8 || incomplete
        let visible = ranked.prefix(hasOther ? 7 : 8)
        var slots = previousSlots.filter { visible.contains($0.key) }
        for key in visible where slots[key] == nil {
            slots[key] = (0..<8).first { !slots.values.contains($0) }
        }
        var series = visible.map { key in
            Series(key, slots[key] ?? 0, points.map { Double($0.series?[key] ?? 0) })
        }
        if hasOther {
            series.append(Series("其他", 8, points.map { point in
                let shown = visible.reduce(0.0) { $0 + Double(point.series?[$1] ?? 0) }
                return max(0, Double(point.totalTokens) - shown)
            }))
        }
        return Self(kind: .breakdown, buckets: points.map(\.bucket), series: series, totals: points.map(\.totalTokens), slots: slots)
    }

    static func efficiency(_ points: [CliStatsTrendPoint], cache: Bool) -> Self {
        let buckets = points.map(\.bucket)
        if cache {
            let values = points.map { $0.cacheHitRate.statsPercent }
            return Self(kind: .cache, buckets: buckets, series: [Series("缓存命中率", 0, values)])
        }
        let samples = points.map(\.outputTps)
        let series = [
            Series("中位数", 0, samples.map { CliStatsMetricDouble.speed($0.p50) }),
            Series("均值", 1, samples.map { CliStatsMetricDouble.speed($0.mean) }),
            Series("P99", 2, samples.map { CliStatsMetricDouble.speed($0.p99) }),
            // Older responses sometimes carry only an unlabelled value.
            Series("TPS", 3, samples.map { sample in
                guard sample.mean == nil, sample.p50 == nil else { return nil }
                return CliStatsMetricDouble.speed(sample.value)
            })
        ].filter { $0.values.contains { $0 != nil } }
        return Self(kind: .speed, buckets: buckets, series: series)
    }

    static func hourly(_ data: CliStatsHourlyDistribution?) -> Self {
        let records = Dictionary((data?.buckets ?? []).map { ($0.hour, $0) }, uniquingKeysWith: { first, _ in first })
        let hours = (0..<24).map { String(format: "%02d:00", $0) }
        let values = (0..<24).map { hour in records[hour].map { Double($0.totalTokens) } }
        let details = (0..<24).map { hour -> String in
            guard let bucket = records[hour] else { return "" }
            let speed = bucket.outputTps.speedText
            return "\(bucket.requestCount) 次请求" + (speed == "—" ? "" : " · \(speed) tok/s")
        }
        return Self(kind: .hourly, buckets: hours, series: [Series("用量", 0, values)], annotations: details)
    }

    func text(_ value: Double?) -> String {
        guard let value else { return "—" }
        if kind == .speed { return String(format: "%.1f", value) }
        if kind == .cache { return String(format: "%.1f%%", value) }
        return value.formatted(.number.precision(.fractionLength(0)))
    }

    func maximum() -> Double {
        if kind == .cache { return 100 }
        if kind == .structure { return Double(max(1, totals.max() ?? 0)) }
        var peak = 1.0
        for index in buckets.indices {
            let values = series.compactMap { $0.values[index] }
            peak = max(peak, isBar ? values.reduce(0, +) : values.max() ?? 0)
        }
        return peak
    }
}

/// A single plot-wide hit area keeps sparse and sub-point-width buckets selectable.
struct AgentStatsChart: View {
    let plot: AgentStatsPlot
    @State private var selection: Int?
    @State private var showTable = false
    @Environment(\.accessibilityDifferentiateWithoutColor) private var differentiate

    private var colors: [Color] {
        if plot.series.count == 1 && plot.slots.isEmpty { return [Theme.nexAgentAccent] }
        let slots = [
            Theme.dynamic(light: 0x257DE0, dark: 0x338CED), Theme.dynamic(light: 0xF47230, dark: 0xE76624),
            Theme.dynamic(light: 0x00B894, dark: 0x00A888), Theme.dynamic(light: 0xF2A600, dark: 0xD28E05),
            Theme.dynamic(light: 0xEE7FAC, dark: 0xE24D8B), Theme.dynamic(light: 0x008A17, dark: 0x0AAC23),
            Theme.dynamic(light: 0x6A4CE2, dark: 0x9887EF), Theme.dynamic(light: 0xEC4647, dark: 0xEB6263),
            Theme.dynamic(light: 0x758195, dark: 0xA7B1C0) // Unattributed and overflow usage.
        ]
        return plot.series.map { slots[$0.slot] }
    }

    var body: some View {
        if let last = plot.buckets.indices.last(where: { index in plot.series.contains { $0.values[index] != nil } }) {
            let index = selection.flatMap { plot.buckets.indices.contains($0) ? $0 : nil } ?? last
            let inks = colors
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text(plot.kind == .cache ? "缓存命中率" : plot.unit)
                    Spacer()
                    Button(showTable ? "图表" : "明细") { showTable.toggle() }
                        .buttonStyle(.plain).foregroundStyle(Theme.nexAgentAccent)
                }
                .font(.caption).foregroundStyle(Theme.nexAgentMuted)
                if showTable {
                    LazyVStack(alignment: .leading, spacing: 10) {
                        ForEach(plot.buckets.indices, id: \.self) { i in readout(i, colors: inks) }
                    }
                } else {
                    graph(index, colors: inks)
                    HStack {
                        Text(shortDate(plot.buckets[0]))
                        if plot.buckets.count > 2 {
                            Spacer()
                            Text(shortDate(plot.buckets[plot.buckets.count / 2]))
                        }
                        if plot.buckets.count > 1 {
                            Spacer()
                            Text(shortDate(plot.buckets[plot.buckets.count - 1]))
                        }
                    }
                    .font(.caption).monospacedDigit().foregroundStyle(Theme.nexAgentMuted).lineLimit(1).minimumScaleFactor(0.75)
                    readout(index, colors: inks)
                }
            }
        } else {
            let noSamples = !plot.buckets.isEmpty && (plot.kind == .speed || plot.kind == .cache)
            Text(noSamples ? "暂无采样" : "暂无数据")
                .font(.callout).foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: .infinity, minHeight: 100)
        }
    }

    private func shortDate(_ bucket: String) -> String {
        guard bucket.count >= 10 else { return bucket }
        return String(bucket.dropFirst(5).prefix(bucket.contains(":") ? 11 : 5))
    }

    private func readout(_ index: Int, colors: [Color]) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack {
                Text(plot.buckets[index]).foregroundStyle(Theme.nexAgentMuted)
                Spacer(minLength: 6)
                if plot.totals.indices.contains(index) {
                    Text(plot.totals[index].formatted() + " Tokens").fontWeight(.medium)
                } else if plot.series.count == 1 && plot.kind != .speed {
                    Text(plot.text(plot.series[0].values[index])).fontWeight(.medium)
                }
            }
            if plot.series.count > 1 || !plot.totals.isEmpty || plot.kind == .speed {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 212), spacing: 16)], spacing: 6) {
                    ForEach(plot.series.indices, id: \.self) { s in
                        let trace = plot.series[s]
                        HStack(spacing: 6) {
                            RoundedRectangle(cornerRadius: 2).fill(colors[s]).frame(width: 9, height: 9)
                            Text(trace.label).foregroundStyle(Theme.nexAgentMuted).lineLimit(2).truncationMode(.middle)
                                .help(trace.label)
                            Spacer(minLength: 0)
                            Text(plot.text(trace.values[index])).fontWeight(.semibold).fixedSize()
                        }
                        .accessibilityElement(children: .combine)
                    }
                }
            }
            if plot.annotations.indices.contains(index) { Text(plot.annotations[index]).foregroundStyle(Theme.nexAgentMuted) }
        }
        .font(.caption).monospacedDigit().foregroundStyle(Theme.nexAgentInk)
        .padding(.top, 6).overlay(alignment: .top) { Divider() }
    }

    private func graph(_ index: Int, colors: [Color]) -> some View {
        let data = plot
        let drawing = PlotDrawing(data: data, peak: data.maximum(), colors: colors, surface: Theme.nexAgentSurface,
                                  guide: Theme.nexAgentMuted.opacity(0.6), highContrast: differentiate)
        return GeometryReader { geo in
            let width = max(1, geo.size.width)
            Canvas { context, size in
                drawing.render(in: &context, size: size, index: index)
            }
            .contentShape(Rectangle())
            .onTapGesture { point in inspect(point.x, width: width) }
            .onContinuousHover { phase in
                if case .active(let point) = phase { inspect(point.x, width: width) }
            }
            .simultaneousGesture(DragGesture(minimumDistance: 10).onChanged { drag in
                if abs(drag.translation.width) > abs(drag.translation.height) { inspect(drag.location.x, width: width) }
            })
        }
        .frame(height: plot.kind == .hourly ? 112 : 152)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(plot.unit)
        .accessibilityValue(([plot.buckets[index]] + plot.series.map { $0.label + " " + plot.text($0.values[index]) }).joined(separator: "，"))
        .accessibilityAdjustableAction { direction in
            selection = max(0, min(data.buckets.count - 1, index + (direction == .increment ? 1 : -1)))
        }
    }

    private func inspect(_ x: CGFloat, width: CGFloat) {
        selection = max(0, min(plot.buckets.count - 1, Int(x / width * CGFloat(plot.buckets.count))))
    }
}

private struct PlotDrawing: Sendable {
    let data: AgentStatsPlot
    let peak: Double
    let colors: [Color]
    let surface: Color
    let guide: Color
    let highContrast: Bool

    func render(in context: inout GraphicsContext, size: CGSize, index: Int) {
        let step = size.width / CGFloat(data.buckets.count)
        let baseline = size.height - 5
        let height = max(1, size.height - 10)
        let x = (CGFloat(index) + 0.5) * step
        let marker = CGRect(x: x - 0.5, y: 0, width: 1, height: baseline)
        context.fill(Path(marker), with: .color(guide))
        if data.isBar {
            let width = min(32, step - min(2, step * 0.18))
            for i in data.buckets.indices {
                let sum = data.series.reduce(0.0) { $0 + ($1.values[i] ?? 0) }
                guard sum > 0 else { continue }
                let total = data.kind == .structure ? Double(data.totals[i]) : sum
                let barHeight = height * CGFloat(total / peak)
                var y = baseline
                for s in data.series.indices {
                    guard let value = data.series[s].values[i], value > 0 else { continue }
                    let h = barHeight * CGFloat(value / sum)
                    let gap = y == baseline ? 0 : min(2, h * 0.15)
                    y -= h
                    let rect = CGRect(x: (CGFloat(i) + 0.5) * step - width / 2, y: y, width: width, height: h - gap)
                    context.fill(Path(rect), with: .color(colors[s]))
                    if highContrast && !s.isMultiple(of: 2) && h > 3 {
                        var lines = Path()
                        for row in stride(from: rect.minY + 1, to: rect.maxY, by: 4) {
                            lines.move(to: CGPoint(x: rect.minX, y: row))
                            lines.addLine(to: CGPoint(x: rect.maxX, y: row))
                        }
                        context.stroke(lines, with: .color(surface), lineWidth: 1)
                    }
                }
            }
            let indicator = CGRect(x: x - 3, y: baseline, width: 6, height: 4)
            context.fill(Path(indicator), with: .color(guide))
        } else {
            for s in data.series.indices {
                let values = data.series[s].values
                var stroke = Path()
                var dots = Path()
                var connected = false
                for i in values.indices {
                    guard let value = values[i] else { connected = false; continue }
                    let point = CGPoint(x: (CGFloat(i) + 0.5) * step, y: baseline - height * CGFloat(value / peak))
                    if connected { stroke.addLine(to: point) } else { stroke.move(to: point) }
                    let isolated = !connected && (i + 1 == values.count || values[i + 1] == nil)
                    if i == index || isolated {
                        dots.addEllipse(in: CGRect(x: point.x - 4, y: point.y - 4, width: 8, height: 8))
                    }
                    connected = true
                }
                let dashes: [[CGFloat]] = [[], [6, 3], [2, 3], [8, 2, 2, 2]]
                context.stroke(stroke, with: .color(colors[s]), style: StrokeStyle(lineWidth: 2, dash: dashes[s]))
                context.stroke(dots, with: .color(surface), lineWidth: 3)
                context.fill(dots, with: .color(colors[s]))
            }
        }
    }
}
