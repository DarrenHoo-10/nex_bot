import ActivityKit
import CoreText
import ImageIO
import SwiftUI
import WidgetKit

private typealias Status = NexActivityAttributes.ContentState

// MARK: - Palette & metrics

private enum ActivityPalette {
    static let brand = Color(red: 0.27, green: 0.47, blue: 1.0)       // #4579FF (NexBot blue)
    static let error = Color(red: 1.0, green: 0.41, blue: 0.38)       // #FF6961
    static let waiting = Color(red: 1.0, green: 0.72, blue: 0.19)     // #FFB830
    static let working = Color(red: 0.20, green: 0.83, blue: 0.60)    // #34D399 (active run green)
    static let unread = Color(red: 0.45, green: 0.70, blue: 1.0)      // #73B3FF (unread reply blue)
    static let stale = Color.white.opacity(0.45)
    static let secondaryText = Color.white.opacity(0.74)
    static let mutedText = Color.white.opacity(0.52)
    static let eyeWhite = Color(red: 0.96, green: 0.98, blue: 1.0)
    static let eyeShadow = Color(red: 0.05, green: 0.12, blue: 0.38).opacity(0.46)
}

private enum ActivityMetrics {
    static let compactFace: CGFloat = 22
    static let minimalFace: CGFloat = 22
    static let headerFace: CGFloat = 26
    static let barWidth: CGFloat = 2.5
    static let rowTextInset: CGFloat = 10.5
    static let timerMaxWidth: CGFloat = 50
    static let rowGap: CGFloat = 7
    static let packedRowGap: CGFloat = 4
    static let minimalRingSize: CGFloat = 22
}

// MARK: - Bundled NexBot blue plush felt artwork

private final class WidgetBundleToken {}

@MainActor
private enum PlushActivityArtwork {
    enum EyeHalf: String { case left, right }
    private static var cache: [String: CGImage] = [:]
    private static var fontAvailable: [String: Bool] = [:]

    static func isSpriteFontAvailable(_ name: String) -> Bool {
        if let cached = fontAvailable[name] { return cached }
        let bundle = Bundle(for: WidgetBundleToken.self)
        if let url = bundle.url(forResource: name, withExtension: "ttf")
            ?? bundle.url(forResource: name, withExtension: "ttf", subdirectory: "Fonts") {
            // Safeguard registration in extension process alongside UIAppFonts in Info.plist.
            var error: Unmanaged<CFError>?
            _ = CTFontManagerRegisterFontsForURL(url as CFURL, .process, &error)
            error?.release()
        }
        let font = CTFontCreateWithName(name as CFString, 24, nil)
        let ok = (CTFontCopyPostScriptName(font) as String) == name
        fontAvailable[name] = ok
        return ok
    }

    static func image(_ name: String, maxPoints: CGFloat) -> CGImage? {
        // Cap decoded pixels to @3x of the presentation size so ActivityKit never rejects oversized bitmaps.
        let maxPixels = max(24, Int(ceil(maxPoints * 3)))
        let key = "\(name)@\(maxPixels)"
        if let cached = cache[key] { return cached }
        let bundle = Bundle(for: WidgetBundleToken.self)
        guard let url = bundle.url(forResource: name, withExtension: "webp")
                ?? bundle.url(forResource: name, withExtension: "webp", subdirectory: "companions/plush"),
              let source = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceThumbnailMaxPixelSize: maxPixels,
            kCGImageSourceShouldCacheImmediately: true,
        ]
        let decoded = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
            ?? CGImageSourceCreateImageAtIndex(source, 0, nil)
        if let decoded { cache[key] = decoded }
        return decoded
    }

    static func eyeHalf(_ side: EyeHalf, maxPoints: CGFloat) -> CGImage? {
        let maxPixels = max(24, Int(ceil(maxPoints * 3)))
        let key = "blue-eyes:\(side.rawValue)@\(maxPixels)"
        if let cached = cache[key] { return cached }
        guard let full = image("blue-eyes", maxPoints: maxPoints) else { return nil }
        let mid = full.width / 2
        let rect = side == .left
            ? CGRect(x: 0, y: 0, width: mid, height: full.height)
            : CGRect(x: mid, y: 0, width: full.width - mid, height: full.height)
        guard let cropped = full.cropping(to: rect) else { return nil }
        cache[key] = cropped
        return cropped
    }
}

private struct CurvedEyesShape: Shape {
    /// `true` draws happy upward arches (⌒ ⌒); `false` draws sleeping closed lids (︶ ︶).
    let happy: Bool

    func path(in rect: CGRect) -> Path {
        var path = Path()
        let centers: [CGFloat] = [0.215, 0.785]
        let halfSpan = rect.width * 0.168
        let baseY = rect.height * (happy ? 0.64 : 0.44)
        let ctrlY = rect.height * (happy ? 0.12 : 0.76)
        for ratio in centers {
            let cx = rect.width * ratio
            path.move(to: CGPoint(x: cx - halfSpan, y: baseY))
            path.addQuadCurve(
                to: CGPoint(x: cx + halfSpan, y: baseY),
                control: CGPoint(x: cx, y: ctrlY)
            )
        }
        return path
    }
}

private struct PlushActivityFace: View {
    enum Mood: Equatable { case idle, working, waiting, result, error, stale }

    var size: CGFloat
    var mood: Mood = .idle

    @Environment(\.isLuminanceReduced) private var isLuminanceReduced
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    /// Exact Bot eye placement and tilt from `apps/apple/Shared/PlushTabIcon.swift`.
    private static let eyeX: CGFloat = 0.414
    private static let eyeY: CGFloat = 0.542
    private static let eyeWidth: CGFloat = 0.466
    private static let eyeAspect: CGFloat = 134.0 / 220.0
    private static let eyeTilt: Double = -9.4

    private var allowMotion: Bool { !isLuminanceReduced && !reduceMotion }

    private var spriteFontName: String? {
        switch mood {
        case .working: "NexPlushWorking"
        case .waiting: "NexPlushWaiting"
        default: nil
        }
    }

    private var bodyPose: (tilt: Double, scale: CGFloat, saturation: Double, opacity: Double) {
        switch mood {
        case .idle: (0, 1.0, 1.0, 1.0)
        case .working: (-2.5, 1.0, 1.0, 1.0)
        case .waiting: (-7.5, 1.04, 1.0, 1.0)
        case .result: (4.5, 1.04, 1.0, 1.0)
        case .error: (6.5, 0.98, 1.0, 1.0)
        case .stale: (0, 0.95, 0.22, 0.72)
        }
    }

    var body: some View {
        let p = bodyPose
        let eyeW = size * Self.eyeWidth
        let eyeH = eyeW * Self.eyeAspect
        let activeSpriteFont: String? = if allowMotion,
                                           let name = spriteFontName,
                                           PlushActivityArtwork.isSpriteFontAvailable(name) {
            name
        } else {
            nil
        }
        Group {
            if let fontName = activeSpriteFont {
                animatedSprite(fontName: fontName)
                    .id(fontName)
                    .transition(.opacity.combined(with: .scale(scale: 0.90)))
            } else if let bodyImage = PlushActivityArtwork.image("blue", maxPoints: size) {
                ZStack {
                    Image(decorative: bodyImage, scale: 3)
                        .resizable()
                        .scaledToFit()
                        .frame(width: size, height: size)
                    eyesLayer(eyeW: eyeW, eyeH: eyeH)
                }
                .frame(width: size, height: size)
                .rotationEffect(.degrees(p.tilt))
                .scaleEffect(p.scale)
                .saturation(p.saturation)
                .opacity(p.opacity)
                .transition(.opacity.combined(with: .scale(scale: 0.90)))
            } else {
                Circle()
                    .fill(ActivityPalette.brand)
                    .frame(width: size * 0.86, height: size * 0.86)
                    .scaleEffect(p.scale)
                    .saturation(p.saturation)
                    .opacity(p.opacity)
            }
        }
        .frame(width: size, height: size)
        .animation(allowMotion ? .spring(duration: 0.45, bounce: 0.34) : nil, value: mood)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("NexBot")
    }

    /// 1 FPS autonomous head-tilt & blink loop driven by WidgetKit's native `Text(timerInterval:)`
    /// paired with our bundled Apple `sbix` color sprite font (OpenType `calt` collapses leading digits
    /// to zero width; trailing clip guarantees only the ones-place second frame is ever shown).
    private func animatedSprite(fontName: String) -> some View {
        let minuteStart = Date(timeIntervalSince1970: floor(Date().timeIntervalSince1970 / 60) * 60)
        let range = minuteStart...minuteStart.addingTimeInterval(12 * 3600)
        return Color.clear
            .frame(width: size, height: size)
            .overlay(alignment: .trailing) {
                Text(timerInterval: range, countsDown: false, showsHours: true)
                    .font(.custom(fontName, size: size))
                    .environment(\.locale, Locale(identifier: "en_US_POSIX"))
                    .environment(\.layoutDirection, .leftToRight)
                    .multilineTextAlignment(.trailing)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: true)
                    .accessibilityHidden(true)
            }
            .clipped()
    }

    @ViewBuilder
    private func eyesLayer(eyeW: CGFloat, eyeH: CGFloat) -> some View {
        switch mood {
        case .idle, .working, .waiting:
            if let eyesImage = PlushActivityArtwork.image("blue-eyes", maxPoints: eyeW) {
                let scaleX: CGFloat = mood == .waiting ? 1.05 : (mood == .working ? 0.98 : 1.0)
                let scaleY: CGFloat = mood == .waiting ? 1.12 : (mood == .working ? 0.86 : 1.0)
                let gazeX: CGFloat = mood == .working ? -0.012 : 0
                let gazeY: CGFloat = mood == .working ? 0.056 : (mood == .waiting ? -0.032 : 0)
                Image(decorative: eyesImage, scale: 3)
                    .resizable()
                    .scaledToFit()
                    .frame(width: eyeW)
                    .scaleEffect(x: scaleX, y: scaleY)
                    .rotationEffect(.degrees(Self.eyeTilt))
                    .position(x: size * (Self.eyeX + gazeX), y: size * (Self.eyeY + gazeY))
            }
        case .result:
            CurvedEyesShape(happy: true)
                .stroke(
                    ActivityPalette.eyeWhite,
                    style: StrokeStyle(lineWidth: max(1.4, eyeW * 0.155), lineCap: .round, lineJoin: .round)
                )
                .shadow(color: ActivityPalette.eyeShadow, radius: max(0.5, size * 0.025), y: max(0.4, size * 0.02))
                .frame(width: eyeW, height: eyeH)
                .rotationEffect(.degrees(Self.eyeTilt))
                .position(x: size * Self.eyeX, y: size * (Self.eyeY - 0.01))
        case .error:
            if let leftEye = PlushActivityArtwork.eyeHalf(.left, maxPoints: eyeW),
               let rightEye = PlushActivityArtwork.eyeHalf(.right, maxPoints: eyeW) {
                HStack(spacing: 0) {
                    Image(decorative: leftEye, scale: 3)
                        .resizable()
                        .scaledToFit()
                        .frame(width: eyeW / 2, height: eyeH)
                        .scaleEffect(x: 1.02, y: 0.54)
                        .rotationEffect(.degrees(12))
                        .offset(y: eyeH * 0.14)
                    Image(decorative: rightEye, scale: 3)
                        .resizable()
                        .scaledToFit()
                        .frame(width: eyeW / 2, height: eyeH)
                        .scaleEffect(x: 1.06, y: 1.08)
                        .rotationEffect(.degrees(-5))
                        .offset(y: -eyeH * 0.10)
                }
                .frame(width: eyeW, height: eyeH)
                .rotationEffect(.degrees(Self.eyeTilt))
                .position(x: size * Self.eyeX, y: size * (Self.eyeY + 0.015))
            } else if let eyesImage = PlushActivityArtwork.image("blue-eyes", maxPoints: eyeW) {
                Image(decorative: eyesImage, scale: 3)
                    .resizable()
                    .scaledToFit()
                    .frame(width: eyeW)
                    .scaleEffect(x: 1, y: 0.66)
                    .rotationEffect(.degrees(Self.eyeTilt))
                    .position(x: size * Self.eyeX, y: size * (Self.eyeY + 0.03))
            }
        case .stale:
            CurvedEyesShape(happy: false)
                .stroke(
                    Color.white.opacity(0.94),
                    style: StrokeStyle(lineWidth: max(1.25, eyeW * 0.125), lineCap: .round, lineJoin: .round)
                )
                .frame(width: eyeW, height: eyeH)
                .rotationEffect(.degrees(Self.eyeTilt))
                .position(x: size * Self.eyeX, y: size * (Self.eyeY + 0.025))
        }
    }
}

// MARK: - State projections

private struct Metric: Identifiable, Hashable {
    enum Kind: Hashable {
        case error          // Definite error-only count (all waiting items are known errors)
        case mixedPending   // Combined waiting count containing at least one error plus other requests
        case waiting        // Pending questions / approvals without errors
        case working        // Running sessions or background jobs
        case unread         // Unread replies or reports (not necessarily succeeded)
    }

    let kind: Kind
    let count: Int
    var id: Kind { kind }

    var symbol: String {
        switch kind {
        case .error: "exclamationmark.circle.fill"
        case .mixedPending, .waiting: "exclamationmark.bubble.fill"
        case .working: "arrow.2.circlepath"
        case .unread: "circle.fill"
        }
    }

    var isDot: Bool { kind == .unread }

    var color: Color {
        switch kind {
        case .error: ActivityPalette.error
        case .mixedPending, .waiting: ActivityPalette.waiting
        case .working: ActivityPalette.working
        case .unread: ActivityPalette.unread
        }
    }

    var digits: String { count > 99 ? "99+" : String(count) }

    var labeledText: String {
        switch kind {
        case .error: "出错 \(digits)"
        case .mixedPending: "待处理 \(digits)"
        case .waiting: "待确认 \(digits)"
        case .working: "进行中 \(digits)"
        case .unread: "未读 \(digits)"
        }
    }

    var accessibilityText: String {
        switch kind {
        case .error: "出错 \(count) 项"
        case .mixedPending: "待处理 \(count) 项，含异常"
        case .waiting: "待确认 \(count) 项"
        case .working: "进行中 \(count) 项"
        case .unread: "未读回复 \(count) 项"
        }
    }
}

private extension Status {
    var visibleItems: [NexActivityAttributes.Item] {
        Array((items ?? []).prefix(2))
    }

    /// True only when we know for certain every item counted in `waiting` is an error
    /// (single error, or two visible items both in `error` when `waiting == 2`).
    var isDefiniteErrorOnly: Bool {
        guard waiting > 0, phase == "error" else { return false }
        if waiting == 1 { return true }
        return waiting == 2 && visibleItems.count == 2 && visibleItems.allSatisfy { $0.phase == "error" }
    }

    var metrics: [Metric] {
        var out: [Metric] = []
        if waiting > 0 {
            let kind: Metric.Kind = isDefiniteErrorOnly ? .error : (phase == "error" ? .mixedPending : .waiting)
            out.append(.init(kind: kind, count: waiting))
        }
        if working > 0 { out.append(.init(kind: .working, count: working)) }
        if unread > 0 { out.append(.init(kind: .unread, count: unread)) }
        return out
    }

    var totalCount: Int { waiting + working + unread }

    var hiddenCount: Int {
        max(0, totalCount - visibleItems.count)
    }

    var isPacked: Bool {
        hiddenCount > 0 && visibleItems.filter(\.hasSubtitle).count >= 2
    }

    func mood(stale: Bool) -> PlushActivityFace.Mood {
        if stale { return .stale }
        if isDefiniteErrorOnly { return .error }
        if waiting > 0 { return .waiting }
        if working > 0 { return .working }
        if unread > 0 { return .result }
        return .idle
    }

    var accentColor: Color {
        if isDefiniteErrorOnly { return ActivityPalette.error }
        if waiting > 0 { return ActivityPalette.waiting }
        if working > 0 { return ActivityPalette.working }
        if unread > 0 { return ActivityPalette.unread }
        return Color.white.opacity(0.32)
    }

    private static func activityURL(scope: String, kind: String, target: String) -> URL? {
        guard !target.isEmpty else { return nil }
        var url = URLComponents()
        url.scheme = "nexbot-activity"
        url.host = "open"
        if kind == "bot" {
            url.queryItems = [
                .init(name: "scope", value: scope),
                .init(name: "kind", value: "bot"),
                .init(name: "botId", value: target),
            ]
        } else {
            url.queryItems = [
                .init(name: "scope", value: scope),
                .init(name: "kind", value: "cli"),
                .init(name: "key", value: target),
            ]
        }
        return url.url
    }

    func link(scope: String, item: NexActivityAttributes.Item) -> URL? {
        if item.source == "bot", let botId = item.botId, !botId.isEmpty {
            return Self.activityURL(scope: scope, kind: "bot", target: botId)
        }
        return Self.activityURL(scope: scope, kind: "cli", target: item.key)
    }

    func cardLink(scope: String) -> URL? {
        if let first = visibleItems.first {
            return link(scope: scope, item: first)
        }
        if source == "bot", let botId, !botId.isEmpty {
            return Self.activityURL(scope: scope, kind: "bot", target: botId)
        }
        return Self.activityURL(scope: scope, kind: "cli", target: key)
    }
}

private extension NexActivityAttributes.Item {
    var accentColor: Color {
        switch phase {
        case "error": ActivityPalette.error
        case "needs_you", "asked", "decide": ActivityPalette.waiting
        case "working": ActivityPalette.working
        default: ActivityPalette.unread
        }
    }

    var subtitle: String {
        if phase == "working" { return "" }
        if !preview.isEmpty { return preview }
        switch phase {
        case "error": return ""
        case "needs_you": return "需要你确认一下"
        case "decide": return "需要你拍板决定"
        case "asked": return "有个问题等你确认"
        case "done": return "查看最新回复"
        default: return ""
        }
    }

    var hasSubtitle: Bool { !subtitle.isEmpty }
}

// MARK: - Compact & minimal views

/// Reads `isDynamicIslandLimitedInWidth` when building with the iOS 27+ SDK; always `false` on earlier SDKs.
private struct IslandWidth<Content: View>: View {
    @ViewBuilder var content: (Bool) -> Content

    var body: some View {
        #if compiler(>=6.4)
        if #available(iOS 27.0, *) {
            Reader(content: content)
        } else {
            content(false)
        }
        #else
        content(false)
        #endif
    }

    #if compiler(>=6.4)
    @available(iOS 27.0, *)
    private struct Reader: View {
        @Environment(\.isDynamicIslandLimitedInWidth) private var limited
        var content: (Bool) -> Content
        var body: some View { content(limited) }
    }
    #endif
}

private struct MetricIcon: View {
    let metric: Metric
    let size: CGFloat
    var dotScale: CGFloat = 0.65

    var body: some View {
        Image(systemName: metric.symbol)
            .font(.system(size: metric.isDot ? size * dotScale : size, weight: .bold))
            .foregroundStyle(metric.color)
    }
}

private struct CompactChip: View {
    let metric: Metric
    var showSymbol: Bool

    var body: some View {
        HStack(spacing: 3) {
            if showSymbol {
                MetricIcon(metric: metric, size: 12)
            }
            Text(metric.digits)
                .font(.system(size: 14, weight: .bold, design: .rounded))
                .monospacedDigit()
                .foregroundStyle(metric.color)
                .lineLimit(1)
                .fixedSize()
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(metric.accessibilityText)
    }
}

private struct MinimalBadge: View {
    let state: Status
    let stale: Bool
    let limited: Bool

    var body: some View {
        if stale || state.metrics.isEmpty {
            PlushActivityFace(size: ActivityMetrics.minimalFace, mood: state.mood(stale: stale))
        } else {
            let metric = state.metrics[0]
            Group {
                if metric.count > 99 {
                    Text("99+")
                        .font(.system(size: 11, weight: .bold, design: .rounded))
                        .monospacedDigit()
                        .foregroundStyle(metric.color)
                        .lineLimit(1)
                        .fixedSize()
                } else if metric.count >= 10 {
                    Text(metric.digits)
                        .font(.system(size: 11, weight: .bold, design: .rounded))
                        .monospacedDigit()
                        .foregroundStyle(metric.color)
                        .lineLimit(1)
                        .fixedSize()
                        .frame(width: ActivityMetrics.minimalRingSize, height: ActivityMetrics.minimalRingSize)
                        .overlay(Circle().strokeBorder(metric.color, lineWidth: 1.5))
                } else {
                    HStack(spacing: 2) {
                        MetricIcon(metric: metric, size: limited ? 9.5 : 10)
                        Text(metric.digits)
                            .font(.system(size: 12, weight: .bold, design: .rounded))
                            .monospacedDigit()
                            .foregroundStyle(metric.color)
                            .lineLimit(1)
                            .fixedSize()
                    }
                }
            }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(metric.accessibilityText)
        }
    }
}

// MARK: - Header counts & rows

private struct HeaderChip: View {
    let metric: Metric
    var labeled: Bool
    var iconSize: CGFloat = 11.5
    var textSize: CGFloat = 13.5

    var body: some View {
        HStack(spacing: labeled ? 4 : 3) {
            MetricIcon(metric: metric, size: iconSize)
            Text(labeled ? metric.labeledText : metric.digits)
                .font(.system(size: textSize, weight: .semibold, design: labeled ? .default : .rounded))
                .monospacedDigit()
                .foregroundStyle(.white)
                .lineLimit(1)
        }
        .fixedSize()
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(metric.accessibilityText)
    }
}

/// Expanded Dynamic Island trailing counts degrade gracefully inside the ~115–125 pt corner beside the camera.
private struct ExpandedHeaderCounts: View {
    let metrics: [Metric]

    var body: some View {
        ViewThatFits(in: .horizontal) {
            row(metrics, spacing: 8, icon: 11.5, text: 13.5)
            row(metrics, spacing: 5, icon: 10, text: 12)
            row(Array(metrics.prefix(2)), spacing: 5, icon: 10, text: 12)
        }
    }

    private func row(_ items: [Metric], spacing: CGFloat, icon: CGFloat, text: CGFloat) -> some View {
        HStack(spacing: spacing) {
            ForEach(items) { metric in
                HeaderChip(metric: metric, labeled: false, iconSize: icon, textSize: text)
            }
        }
    }
}

private struct LockHeaderCounts: View {
    let state: Status

    var body: some View {
        if state.metrics.isEmpty {
            Text("暂无活跃任务")
                .font(.system(size: 13.5, weight: .medium))
                .foregroundStyle(ActivityPalette.secondaryText)
                .lineLimit(1)
        } else {
            ViewThatFits(in: .horizontal) {
                row(labeled: true)
                row(labeled: false)
            }
            .layoutPriority(1)
        }
    }

    private func row(labeled: Bool) -> some View {
        HStack(spacing: labeled ? 11 : 9) {
            ForEach(state.metrics) { metric in
                HeaderChip(metric: metric, labeled: labeled, iconSize: 11.5, textSize: 13.5)
            }
        }
    }
}

private struct SessionRow: View {
    let item: NexActivityAttributes.Item
    let previewLines: Int
    let packed: Bool
    let showErrorBadge: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: packed ? 1 : 2) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(verbatim: item.title)
                    .font(.system(size: packed ? 13.5 : 14, weight: .semibold))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                    .privacySensitive()
                Spacer(minLength: 4)
                if item.phase == "working", item.since > 0 {
                    let start = min(Date(timeIntervalSince1970: Double(item.since) / 1000), Date())
                    Text(timerInterval: start...Date.distantFuture, countsDown: false, showsHours: true)
                        .font(.system(size: 12, weight: .medium, design: .rounded))
                        .monospacedDigit()
                        .foregroundStyle(ActivityPalette.working)
                        .multilineTextAlignment(.trailing)
                        .lineLimit(1)
                        .frame(maxWidth: ActivityMetrics.timerMaxWidth, alignment: .trailing)
                } else if item.phase == "working" {
                    Text("进行中")
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(ActivityPalette.working)
                        .fixedSize()
                } else if item.phase == "error", showErrorBadge {
                    Text("出错")
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(ActivityPalette.error)
                        .fixedSize()
                }
            }
            if !item.subtitle.isEmpty {
                Text(verbatim: item.subtitle)
                    .font(.system(size: packed ? 12 : 12.5))
                    .foregroundStyle(ActivityPalette.secondaryText)
                    .lineLimit(previewLines)
                    .multilineTextAlignment(.leading)
                    .privacySensitive()
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.leading, ActivityMetrics.rowTextInset)
        .overlay(alignment: .leading) {
            Capsule()
                .fill(item.accentColor)
                .frame(width: ActivityMetrics.barWidth)
                .padding(.vertical, 2)
        }
    }
}

private struct SessionList: View {
    let state: Status
    let scope: String
    let inIsland: Bool

    var body: some View {
        let items = state.visibleItems
        let packed = state.isPacked
        let previewLines = items.count == 1 ? 2 : 1
        // On Lock Screen, packed cards move +N to the header trailing slot to stay well under the ~160 pt height cap.
        let showBottomOverflow = state.hiddenCount > 0 && (inIsland || !packed)
        VStack(alignment: .leading, spacing: packed ? ActivityMetrics.packedRowGap : ActivityMetrics.rowGap) {
            ForEach(items, id: \.key) { item in
                let showErrorBadge = inIsland || !state.isDefiniteErrorOnly || item.preview.isEmpty
                if let url = state.link(scope: scope, item: item) {
                    Link(destination: url) {
                        SessionRow(item: item, previewLines: previewLines, packed: packed, showErrorBadge: showErrorBadge)
                    }
                } else {
                    SessionRow(item: item, previewLines: previewLines, packed: packed, showErrorBadge: showErrorBadge)
                }
            }
            if showBottomOverflow {
                Text("还有 \(state.hiddenCount) 项")
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(ActivityPalette.mutedText)
                    .padding(.leading, ActivityMetrics.rowTextInset)
            }
        }
        .padding(.horizontal, inIsland ? 6 : 0)
        .padding(.top, inIsland ? (packed ? 0 : 3) : 0)
    }
}

// MARK: - Lock screen banner

private struct NexLockScreenView: View {
    let state: Status
    let scope: String
    let stale: Bool

    var body: some View {
        let packed = state.isPacked
        VStack(alignment: .leading, spacing: packed ? 7 : 9) {
            HStack(spacing: 9) {
                PlushActivityFace(size: ActivityMetrics.headerFace, mood: state.mood(stale: stale))
                if stale {
                    Label("等待同步…", systemImage: "wifi.exclamationmark")
                        .font(.system(size: 13.5, weight: .medium))
                        .foregroundStyle(ActivityPalette.mutedText)
                        .lineLimit(1)
                } else {
                    LockHeaderCounts(state: state)
                }
                Spacer(minLength: 4)
                if !stale, packed, state.hiddenCount > 0 {
                    Text("+\(state.hiddenCount)")
                        .font(.system(size: 12, weight: .semibold, design: .rounded))
                        .monospacedDigit()
                        .foregroundStyle(ActivityPalette.mutedText)
                        .fixedSize()
                        .layoutPriority(2)
                        .accessibilityLabel("还有 \(state.hiddenCount) 项")
                }
            }
            if !stale, !state.visibleItems.isEmpty {
                SessionList(state: state, scope: scope, inIsland: false)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, packed ? 11 : 12)
        .dynamicTypeSize(...DynamicTypeSize.large)
        .foregroundStyle(.white)
        .environment(\.colorScheme, .dark)
        .activityBackgroundTint(.black)
        .activitySystemActionForegroundColor(ActivityPalette.brand)
        .widgetURL(stale ? nil : state.cardLink(scope: scope))
    }
}

// MARK: - Widget entry

@main
struct NexActivityWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: NexActivityAttributes.self) { context in
            NexLockScreenView(state: context.state, scope: context.attributes.scope, stale: context.isStale)
        } dynamicIsland: { context in
            let state = context.state
            let stale = context.isStale
            let metrics = state.metrics
            return DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    PlushActivityFace(size: ActivityMetrics.headerFace, mood: state.mood(stale: stale))
                        .padding(.leading, 4)
                }
                DynamicIslandExpandedRegion(.trailing, priority: 1) {
                    Group {
                        if stale {
                            Label("等待同步", systemImage: "wifi.exclamationmark")
                                .font(.system(size: 12.5, weight: .medium))
                                .foregroundStyle(ActivityPalette.mutedText)
                                .lineLimit(1)
                        } else if metrics.isEmpty {
                            Text("暂无活跃任务")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(ActivityPalette.secondaryText)
                                .lineLimit(1)
                        } else {
                            ExpandedHeaderCounts(metrics: metrics)
                        }
                    }
                    .padding(.trailing, 4)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    if !stale, !state.visibleItems.isEmpty {
                        SessionList(state: state, scope: context.attributes.scope, inIsland: true)
                    }
                }
            } compactLeading: {
                IslandWidth { limited in
                    if limited {
                        MinimalBadge(state: state, stale: stale, limited: true)
                    } else {
                        PlushActivityFace(size: ActivityMetrics.compactFace, mood: state.mood(stale: stale))
                            .padding(.leading, 2)
                    }
                }
            } compactTrailing: {
                IslandWidth { limited in
                    if !limited {
                        Group {
                            if stale {
                                Image(systemName: "wifi.exclamationmark")
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(ActivityPalette.stale)
                            } else if let first = metrics.first {
                                ViewThatFits(in: .horizontal) {
                                    CompactChip(metric: first, showSymbol: true)
                                    CompactChip(metric: first, showSymbol: false)
                                }
                            } else {
                                Image(systemName: "ellipsis")
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(ActivityPalette.stale)
                            }
                        }
                        .padding(.trailing, 2)
                    }
                }
            } minimal: {
                IslandWidth { limited in
                    MinimalBadge(state: state, stale: stale, limited: limited)
                }
            }
            .widgetURL(stale ? nil : state.cardLink(scope: context.attributes.scope))
            .keylineTint(stale ? Color.white.opacity(0.28) : state.accentColor)
        }
    }
}
