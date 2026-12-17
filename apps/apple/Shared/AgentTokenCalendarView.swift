import SwiftUI
import NexClientKit

struct AgentTokenCalendarView: View, Equatable {
    let days: [CliStatsCalendarDay]
    let streak: Int
    let longestStreak: Int
    let activeDays: Int?
    let compact: Bool
    let controlledSelectedDate: String?
    let onSelectDate: ((String) -> Void)?
    private let selectable: Bool

    init(
        days: [CliStatsCalendarDay],
        streak: Int = 0,
        longestStreak: Int = 0,
        activeDays: Int? = nil,
        compact: Bool = false,
        controlledSelectedDate: String? = nil,
        onSelectDate: ((String) -> Void)? = nil
    ) {
        self.days = days
        self.streak = streak
        self.longestStreak = longestStreak
        self.activeDays = activeDays
        self.compact = compact
        self.controlledSelectedDate = controlledSelectedDate
        self.onSelectDate = onSelectDate
        self.selectable = onSelectDate != nil
    }

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.days == rhs.days
            && lhs.streak == rhs.streak
            && lhs.longestStreak == rhs.longestStreak
            && lhs.activeDays == rhs.activeDays
            && lhs.compact == rhs.compact
            && lhs.controlledSelectedDate == rhs.controlledSelectedDate
            && lhs.selectable == rhs.selectable
    }

    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue
    @Environment(\.colorScheme) private var colorScheme
    @State private var chosenMonth: String?
    @State private var selectedDate: String?
    @State private var hoveredDate: String?

    private struct HeatmapTone {
        let fill: AnyShapeStyle
        let text: Color
        let border: Color
    }

    private var skin: NexAgentSkin {
        NexAgentSkin(rawValue: nexAgentSkinRaw) ?? .atelier
    }

    private var palette: NexAgentPalette {
        skin.palette
    }

    private var sortedDays: [CliStatsCalendarDay] {
        days.filter { $0.date.count == 10 }.sorted { $0.date < $1.date }
    }

    private static let shanghaiTZ = TimeZone(identifier: "Asia/Shanghai") ?? .current
    private static let shanghaiCalendar: Calendar = {
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = shanghaiTZ
        return cal
    }()
    private static let weekdayNames = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"]

    private var todayString: String {
        let c = Self.shanghaiCalendar.dateComponents([.year, .month, .day], from: Date())
        return String(format: "%04d-%02d-%02d", c.year ?? 0, c.month ?? 0, c.day ?? 0)
    }

    private var currentMonth: String {
        let first = sortedDays.first?.date.prefix(7).description
        let latest = sortedDays.last?.date.prefix(7).description ?? String(todayString.prefix(7))
        if let chosen = chosenMonth, let first, chosen >= first, chosen <= latest {
            return chosen
        }
        return latest
    }

    private func shiftMonth(_ month: String, by delta: Int) -> String {
        let parts = month.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 2 else { return month }
        let cal = Self.shanghaiCalendar
        var comps = DateComponents()
        comps.year = parts[0]
        comps.month = parts[1] + delta
        comps.day = 1
        guard let date = cal.date(from: comps) else { return month }
        let out = cal.dateComponents([.year, .month], from: date)
        return String(format: "%04d-%02d", out.year ?? parts[0], out.month ?? parts[1])
    }

    private func monthMeta(_ month: String) -> (year: Int, monthNum: Int, leading: Int, count: Int) {
        let parts = month.split(separator: "-").compactMap { Int($0) }
        let y = parts.count == 2 ? parts[0] : 2026
        let m = parts.count == 2 ? parts[1] : 1
        let cal = Self.shanghaiCalendar
        var comps = DateComponents()
        comps.year = y; comps.month = m; comps.day = 1
        guard let start = cal.date(from: comps),
              let range = cal.range(of: .day, in: .month, for: start) else {
            return (y, m, 0, 30)
        }
        let weekday = cal.component(.weekday, from: start)
        let leading = (weekday + 5) % 7
        return (y, m, leading, range.count)
    }

    private func parseYmd(_ date: String) -> (year: Int, month: Int, day: Int, weekday: String)? {
        let parts = date.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3 else { return nil }
        let cal = Self.shanghaiCalendar
        var comps = DateComponents()
        comps.year = parts[0]; comps.month = parts[1]; comps.day = parts[2]
        guard let d = cal.date(from: comps) else { return nil }
        let wdIndex = (cal.component(.weekday, from: d) - 1 + 7) % 7
        return (parts[0], parts[1], parts[2], Self.weekdayNames[wdIndex])
    }

    private func formatFullDate(_ date: String, today: String) -> String {
        guard let parts = parseYmd(date) else { return date }
        let base = "\(parts.year)年\(parts.month)月\(parts.day)日 \(parts.weekday)"
        return date == today ? "\(base) · 今天" : base
    }

    private func formatShortDate(_ date: String?, today: String) -> String {
        guard let date else { return "暂无记录" }
        if date == today { return "今天" }
        guard let parts = parseYmd(date) else { return date }
        return "\(parts.month)月\(parts.day)日 \(parts.weekday)"
    }

    private func formatCompact(_ n: Int) -> String {
        guard n > 0 else { return "" }
        let d = Double(n)
        if d >= 1e9 { return String(format: d >= 1e10 ? "%.1fB" : "%.2fB", d / 1e9).replacingOccurrences(of: ".00B", with: "B").replacingOccurrences(of: ".0B", with: "B") }
        if d >= 1e6 { return "\(Int((d / 1e6).rounded()))M" }
        if d >= 1e3 { return "\(Int((d / 1e3).rounded()))K" }
        return "\(n)"
    }

    private func computedLevel(for rec: CliStatsCalendarDay?, positives: [Int]) -> Int {
        guard let rec, rec.totalTokens > 0, !positives.isEmpty else { return 0 }
        let n = positives.count
        let minVal = positives[0]
        let maxVal = positives[n - 1]
        if maxVal <= minVal {
            return max(1, min(4, rec.level > 0 ? rec.level : 2))
        }
        if n < 4 {
            let ratio = Double(rec.totalTokens) / Double(maxVal)
            if ratio >= 0.8 { return 4 }
            if ratio >= 0.5 { return 3 }
            if ratio >= 0.25 { return 2 }
            return 1
        }
        let q1 = positives[Int(Double(n - 1) * 0.25)]
        let q2 = positives[Int(Double(n - 1) * 0.55)]
        let q3 = positives[Int(Double(n - 1) * 0.82)]
        if rec.totalTokens > q3 { return 4 }
        if rec.totalTokens > q2 { return 3 }
        if rec.totalTokens > q1 { return 2 }
        return 1
    }

    private func tone(for level: Int) -> HeatmapTone {
        let dark = colorScheme == .dark
        switch skin {
        case .atelier:
            if dark {
                return switch level {
                case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xDA7756).opacity(0.15)), text: Color(hex: 0xF0BCA9), border: Color(hex: 0xDA7756).opacity(0.18))
                case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xDA7756).opacity(0.28)), text: Color(hex: 0xF7D5C8), border: Color(hex: 0xDA7756).opacity(0.26))
                case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xDA7756).opacity(0.48)), text: Color(hex: 0xFFF5F1), border: Color(hex: 0xE89B81).opacity(0.32))
                case 4...: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xC96442)), text: .white, border: Color(hex: 0xF2B8A3).opacity(0.36))
                default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xECEBE5).opacity(0.05)), text: palette.muted, border: Color(hex: 0xECEBE5).opacity(0.06))
                }
            }
            return switch level {
            case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF6E6DF)), text: Color(hex: 0x8F4127), border: Color(hex: 0xC96442).opacity(0.12))
            case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xECC8BA)), text: Color(hex: 0x7A341D), border: Color(hex: 0xC96442).opacity(0.18))
            case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xDF9C83)), text: Color(hex: 0x5C2412), border: Color(hex: 0xC96442).opacity(0.24))
            case 4...: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xC96442)), text: .white, border: Color(hex: 0xA85033).opacity(0.28))
            default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF3F1EC)), text: palette.muted, border: Color(hex: 0x1C1917).opacity(0.05))
            }
        case .prism:
            if dark {
                return switch level {
                case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x7C6FFF).opacity(0.15)), text: Color(hex: 0xC4BFFF), border: Color(hex: 0x8C7FFF).opacity(0.16))
                case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x7C6FFF).opacity(0.29)), text: Color(hex: 0xDCD9FF), border: Color(hex: 0x8C7FFF).opacity(0.25))
                case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x7364F5).opacity(0.49)), text: Color(hex: 0xF4F3FF), border: Color(hex: 0xB2AAFF).opacity(0.30))
                case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x7464F5), Color(hex: 0x5649EB)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0xD4D0FF).opacity(0.36))
                default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xB2BEF5).opacity(0.07)), text: palette.muted, border: Color(hex: 0xB2BEF5).opacity(0.06))
                }
            }
            return switch level {
            case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xECEEFF)), text: Color(hex: 0x4338CA), border: Color(hex: 0x5B4EF0).opacity(0.10))
            case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xD4D8FF)), text: Color(hex: 0x31289C), border: Color(hex: 0x5B4EF0).opacity(0.15))
            case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xA4ABFB)), text: Color(hex: 0x1E1869), border: Color(hex: 0x5B4EF0).opacity(0.20))
            case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x5649EB), Color(hex: 0x4338CA)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0x4338CA).opacity(0.26))
            default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF3F4FA)), text: palette.muted, border: Color(hex: 0x202848).opacity(0.045))
            }
        case .studio:
            if dark {
                return switch level {
                case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x2AB58A).opacity(0.14)), text: Color(hex: 0x86E4C4), border: Color(hex: 0x2AB58A).opacity(0.16))
                case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x2AB58A).opacity(0.28)), text: Color(hex: 0xBCF3DF), border: Color(hex: 0x2AB58A).opacity(0.25))
                case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x1D9E78).opacity(0.48)), text: Color(hex: 0xECFDF5), border: Color(hex: 0x6EE7B7).opacity(0.30))
                case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x219D76), Color(hex: 0x107659)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0xA7F3D0).opacity(0.36))
                default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xD4F0E5).opacity(0.06)), text: palette.muted, border: Color(hex: 0xD4F0E5).opacity(0.06))
                }
            }
            return switch level {
            case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xE4F4EC)), text: Color(hex: 0x0D624B), border: Color(hex: 0x0E7A5F).opacity(0.10))
            case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xBCE5D4)), text: Color(hex: 0x084C3A), border: Color(hex: 0x0E7A5F).opacity(0.15))
            case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x76C8AA)), text: Color(hex: 0x063529), border: Color(hex: 0x0E7A5F).opacity(0.20))
            case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x0F7E60), Color(hex: 0x0A5F49)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0x0A5F49).opacity(0.26))
            default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF1F6F3)), text: palette.muted, border: Color(hex: 0x0F2A21).opacity(0.045))
            }
        case .amber:
            if dark {
                return switch level {
                case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xE59D3C).opacity(0.14)), text: Color(hex: 0xF6CB82), border: Color(hex: 0xE59D3C).opacity(0.16))
                case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xE59D3C).opacity(0.28)), text: Color(hex: 0xFCE2B4), border: Color(hex: 0xE59D3C).opacity(0.25))
                case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xD48727).opacity(0.48)), text: Color(hex: 0xFFFBEB), border: Color(hex: 0xF6C97D).opacity(0.30))
                case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0xCF8120), Color(hex: 0xA85E10)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0xFDE68A).opacity(0.36))
                default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF0D6B2).opacity(0.07)), text: palette.muted, border: Color(hex: 0xF0D6B2).opacity(0.06))
                }
            }
            return switch level {
            case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xFBF0DC)), text: Color(hex: 0x8C440B), border: Color(hex: 0xB45D14).opacity(0.11))
            case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF5D5A4)), text: Color(hex: 0x6E3306), border: Color(hex: 0xB45D14).opacity(0.16))
            case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xE6AE5C)), text: Color(hex: 0x471F03), border: Color(hex: 0xB45D14).opacity(0.22))
            case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0xBC6215), Color(hex: 0x96490B)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0x96490B).opacity(0.28))
            default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF5EFE4)), text: palette.muted, border: Color(hex: 0x382A18).opacity(0.05))
            }
        case .cobalt:
            if dark {
                return switch level {
                case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x3B82F6).opacity(0.15)), text: Color(hex: 0x93C5FD), border: Color(hex: 0x60A5FA).opacity(0.16))
                case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x3B82F6).opacity(0.29)), text: Color(hex: 0xCDE2FE), border: Color(hex: 0x60A5FA).opacity(0.24))
                case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x3B82F6).opacity(0.48)), text: Color(hex: 0xF0F6FF), border: Color(hex: 0x93C5FD).opacity(0.30))
                case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x417AF5), Color(hex: 0x2563EB)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0xBFDBFE).opacity(0.36))
                default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x94AFE0).opacity(0.07)), text: palette.muted, border: Color(hex: 0x94AFE0).opacity(0.06))
                }
            }
            return switch level {
            case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xE8F1FF)), text: Color(hex: 0x2956B8), border: Color(hex: 0x2563EB).opacity(0.10))
            case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xC7DDFE)), text: Color(hex: 0x19419E), border: Color(hex: 0x2563EB).opacity(0.14))
            case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x8CB7FD)), text: Color(hex: 0x0F2D75), border: Color(hex: 0x2563EB).opacity(0.18))
            case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x2E68EE), Color(hex: 0x1D4ED8)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0x1D4ED8).opacity(0.25))
            default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF3F6FB)), text: palette.muted, border: Color(hex: 0x0F172A).opacity(0.04))
            }
        }
    }

    @ViewBuilder
    private func tooltipPill(date: String, record: CliStatsCalendarDay?, today: String, align: HorizontalAlignment) -> some View {
        let fullDate = formatFullDate(date, today: today)
        let usageText: String = {
            guard let record else { return "暂无记录" }
            return record.totalTokens > 0 ? "\(record.totalTokens.formatted()) Token" : "0 Token"
        }()
        let dark = colorScheme == .dark
        VStack(alignment: align, spacing: 1) {
            Text(fullDate)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(Color(hex: 0xF8FAFC))
            Text(usageText)
                .font(compact ? .system(size: 10.5, weight: .medium, design: .monospaced) : .caption)
                .monospacedDigit()
                .foregroundStyle(Color(hex: 0xE2E8F0).opacity(0.82))
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .fill(dark ? Color(hex: 0x181E30).opacity(0.96) : Color(hex: 0x0F172A).opacity(0.94))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .strokeBorder(Color.white.opacity(dark ? 0.14 : 0.08), lineWidth: 1)
        )
        .shadow(color: Color.black.opacity(dark ? 0.45 : 0.22), radius: 10, y: 4)
        .fixedSize()
    }

    @ViewBuilder
    private func dayCell(
        date: String,
        colIdx: Int,
        rec: CliStatsCalendarDay?,
        positives: [Int],
        activeSelected: String?,
        today: String,
        palette p: NexAgentPalette
    ) -> some View {
        let level = computedLevel(for: rec, positives: positives)
        let cellTone = tone(for: level)
        let tokens = rec?.totalTokens ?? 0
        let label = formatCompact(tokens)
        let isSel = activeSelected == date
        let isHovered = hoveredDate == date
        let isToday = date == today
        let tipAlign: Alignment = colIdx == 0 ? .topLeading : (colIdx == 6 ? .topTrailing : .top)
        let textAlign: HorizontalAlignment = colIdx == 0 ? .leading : (colIdx == 6 ? .trailing : .center)
        let shape = RoundedRectangle(cornerRadius: compact ? 8 : 9, style: .continuous)
        let usageSummary = rec != nil ? (label.isEmpty ? "0 Token" : "\(label) Token") : "暂无记录"
        let fullDate = formatFullDate(date, today: today)

        Button {
            guard rec != nil else { return }
            if let onSelectDate {
                onSelectDate(date)
                return
            }
            selectedDate = selectedDate == date ? nil : date
        } label: {
            VStack(spacing: 2) {
                if !compact {
                    Text(verbatim: String(Int(date.suffix(2)) ?? 0))
                        .font(.system(size: 11, weight: isToday ? .bold : .regular)).monospacedDigit()
                }
                if !label.isEmpty || (!compact && rec != nil) {
                    Text(label.isEmpty ? "0" : label)
                        .font(.system(size: compact ? 10.5 : 11, weight: .semibold, design: compact ? .monospaced : .default))
                        .monospacedDigit()
                        .lineLimit(1)
                        .minimumScaleFactor(0.75)
                        .padding(.horizontal, 2)
                }
            }
            .foregroundStyle(cellTone.text)
            .frame(maxWidth: .infinity)
            .frame(height: compact ? 32 : 38)
            .background(cellTone.fill, in: shape)
            .overlay(
                shape.strokeBorder(
                    isSel || (isHovered && rec != nil) ? p.accent : cellTone.border,
                    lineWidth: isSel ? 1.5 : 1
                )
            )
            .overlay(alignment: .topTrailing) {
                if isToday {
                    Circle()
                        .fill(level == 4 ? Color.white.opacity(0.92) : p.accent.opacity(0.85))
                        .frame(width: 4.5, height: 4.5)
                        .padding(4)
                }
            }
            .opacity(rec == nil ? 0.44 : 1)
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(fullDate) · \(usageSummary)")
        .onHover { hovering in
            if hovering {
                hoveredDate = date
            } else if hoveredDate == date {
                hoveredDate = nil
            }
        }
        .overlay(alignment: tipAlign) {
            if isHovered {
                tooltipPill(date: date, record: rec, today: today, align: textAlign)
                    .offset(y: -(compact ? 46 : 48))
                    .allowsHitTesting(false)
            }
        }
        .zIndex(isHovered ? 20 : 0)
    }

    var body: some View {
        let p = palette
        let dark = colorScheme == .dark
        let today = todayString
        let month = currentMonth
        let meta = monthMeta(month)
        let byDate = Dictionary(sortedDays.map { ($0.date, $0) }, uniquingKeysWith: { _, b in b })
        let positives = sortedDays.map(\.totalTokens).filter { $0 > 0 }.sorted()
        let monthRecords = sortedDays.filter { $0.date.hasPrefix(month) }
        let litDays = monthRecords.filter { $0.totalTokens > 0 }.count
        let monthTotal = monthRecords.reduce(0) { $0 + $1.totalTokens }
        let latestMonth = sortedDays.last?.date.prefix(7).description ?? String(today.prefix(7))
        let firstMonth = sortedDays.first?.date.prefix(7).description ?? month
        let canPrev = month > firstMonth
        let canNext = month < latestMonth
        let effectiveSelected = controlledSelectedDate ?? selectedDate
        let activeSelected = (effectiveSelected != nil && effectiveSelected!.hasPrefix(month) && byDate[effectiveSelected!] != nil) ? effectiveSelected : nil
        let summaryDate = activeSelected ?? (monthRecords.last(where: { $0.totalTokens > 0 })?.date ?? monthRecords.last?.date)
        let selectedTokens = summaryDate.flatMap { byDate[$0]?.totalTokens } ?? 0
        let weekdays = ["一", "二", "三", "四", "五", "六", "日"]
        let cols = Array(repeating: GridItem(.flexible(), spacing: 6), count: 7)

        VStack(alignment: .leading, spacing: compact ? 9 : 10) {
            HStack {
                HStack(spacing: 6) {
                    Image(systemName: "calendar")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(p.accent)
                    Text("Token 活跃热力图")
                        .font(compact ? .system(size: 13.5, weight: .semibold) : .subheadline.weight(.semibold))
                        .foregroundStyle(p.ink)
                    if compact && streak > 0 {
                        HStack(spacing: 4) {
                            Image(systemName: "flame.fill").font(.system(size: 10))
                            Text(verbatim: "连续 \(streak) 天").font(.system(size: 11, weight: .semibold)).monospacedDigit()
                        }
                        .foregroundStyle(dark ? Color(hex: 0xFCD34D) : Color(hex: 0xB45309))
                        .padding(.horizontal, 8).padding(.vertical, 3)
                        .background(Color(hex: 0xF59E0B).opacity(dark ? 0.16 : 0.11), in: Capsule())
                        .overlay(Capsule().strokeBorder(Color(hex: 0xD97706).opacity(dark ? 0.28 : 0.20), lineWidth: 1))
                        .padding(.leading, 2)
                    }
                }
                Spacer()
            }
            if !compact {
                let activity = [
                    streak > 0 ? "连续 \(streak) 天" : nil,
                    longestStreak > 0 ? "最长连续 \(longestStreak) 天" : nil,
                    activeDays.map { "活跃 \($0) 天" }
                ].compactMap { $0 }.joined(separator: " · ")
                if !activity.isEmpty {
                    Text(activity).font(.caption).monospacedDigit().foregroundStyle(p.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            HStack {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    // verbatim: a localized Int would group the year as "2,026"
                    Text(verbatim: "\(meta.year) 年 \(meta.monthNum) 月")
                        .font(.system(size: 14, weight: .bold))
                        .foregroundStyle(p.ink)
                    Text("已点亮 \(litDays) 天")
                        .font(.system(size: 11.5))
                        .foregroundStyle(p.muted)
                }
                Spacer()
                HStack(spacing: 4) {
                    Button { chosenMonth = shiftMonth(month, by: -1); selectedDate = nil; hoveredDate = nil } label: {
                        Image(systemName: "chevron.left").font(.system(size: 11, weight: .semibold))
                            .frame(width: 24, height: 24)
                            .background(p.inset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    }
                    .buttonStyle(.plain).foregroundStyle(canPrev ? p.ink : p.muted.opacity(0.4))
                    .disabled(!canPrev)

                    Button { chosenMonth = shiftMonth(month, by: 1); selectedDate = nil; hoveredDate = nil } label: {
                        Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold))
                            .frame(width: 24, height: 24)
                            .background(p.inset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    }
                    .buttonStyle(.plain).foregroundStyle(canNext ? p.ink : p.muted.opacity(0.4))
                    .disabled(!canNext)
                }
            }

            LazyVGrid(columns: cols, spacing: 6) {
                ForEach(weekdays, id: \.self) { w in
                    Text(w).font(.system(size: 11, weight: .medium)).foregroundStyle(p.muted)
                }
            }

            LazyVGrid(columns: cols, spacing: 6) {
                ForEach(0..<meta.leading, id: \.self) { _ in Color.clear.frame(height: compact ? 32 : 38) }
                ForEach(1...meta.count, id: \.self) { dayNum in
                    let date = String(format: "%@-%02d", month, dayNum)
                    let colIdx = (meta.leading + dayNum - 1) % 7
                    dayCell(
                        date: date,
                        colIdx: colIdx,
                        rec: byDate[date],
                        positives: positives,
                        activeSelected: activeSelected,
                        today: today,
                        palette: p
                    )
                }
            }

            HStack {
                HStack(spacing: 4) {
                    Text("少").font(.system(size: 10.5)).foregroundStyle(p.muted)
                    ForEach(0..<5, id: \.self) { lv in
                        let t = tone(for: lv)
                        RoundedRectangle(cornerRadius: 3, style: .continuous)
                            .fill(t.fill)
                            .overlay(RoundedRectangle(cornerRadius: 3, style: .continuous).strokeBorder(t.border, lineWidth: 0.75))
                            .frame(width: 11, height: 11)
                    }
                    Text("多").font(.system(size: 10.5)).foregroundStyle(p.muted)
                }
                Spacer()
                HStack(spacing: 5) {
                    Text(formatShortDate(summaryDate, today: today))
                        .foregroundStyle(p.muted)
                    Text(selectedTokens > 0 ? "\(formatCompact(selectedTokens)) Token" : "0 Token")
                        .fontWeight(.semibold).foregroundStyle(p.ink)
                    Text("· 本月 \(monthTotal > 0 ? formatCompact(monthTotal) : "—")")
                        .foregroundStyle(p.muted)
                }
                .font(.system(size: 11).monospacedDigit())
            }
            .padding(.top, 5)
            .overlay(alignment: .top) { Rectangle().fill(p.border).frame(height: 1) }
        }
        .padding(compact ? 14 : 16)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(p.border))
        .onChange(of: controlledSelectedDate, initial: true) { _, next in
            if let next, next.count == 10 {
                chosenMonth = String(next.prefix(7))
            }
        }
    }
}
