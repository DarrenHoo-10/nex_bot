import ActivityKit
import ImageIO
import SwiftUI
import WidgetKit

private typealias Status = NexActivityAttributes.ContentState

// MARK: - Palette & metrics

private enum FacePalette {
    static let brand = Color(red: 0.27, green: 0.47, blue: 1.0)       // #4579FF (NexBot blue)
    static let eyeWhite = Color(red: 0.96, green: 0.98, blue: 1.0)
    static let eyeShadow = Color(red: 0.05, green: 0.12, blue: 0.38).opacity(0.46)
}

/// Lock Screen colors follow the app's own appearance setting. The Dynamic Island is always drawn
/// on black by the system, so it only ever uses `dark`.
private struct ActivityPalette {
    let background, text, secondary, hairline: Color
    let error, waiting, working, unread: Color

    static let dark = ActivityPalette(
        background: rgb(0x191918), text: rgb(0xF0F0EC), secondary: rgb(0xA8A69E), hairline: .white.opacity(0.12),
        error: rgb(0xFF7A70), waiting: rgb(0xFFB830), working: rgb(0x34D399), unread: rgb(0x8FB6FF)
    )
    // Status colors are deepened so 12 pt text keeps at least 4.5:1 on white.
    static let light = ActivityPalette(
        background: .white, text: rgb(0x1A1A17), secondary: rgb(0x6B6A63), hairline: .black.opacity(0.10),
        error: rgb(0xC4372F), waiting: rgb(0x9A5600), working: rgb(0x0B7A55), unread: rgb(0x2859DC)
    )

    private static func rgb(_ hex: UInt32) -> Color {
        Color(red: Double(hex >> 16 & 0xFF) / 255, green: Double(hex >> 8 & 0xFF) / 255, blue: Double(hex & 0xFF) / 255)
    }
}

private enum ActivityMetrics {
    static let compactFace: CGFloat = 22
    static let islandFace: CGFloat = 30
    static let cardFace: CGFloat = 36
    static let cardGap: CGFloat = 12
    static let timerMaxWidth: CGFloat = 58
}

// MARK: - Bundled NexBot blue plush felt artwork

private final class WidgetBundleToken {}

@MainActor
private enum PlushActivityArtwork {
    enum EyeHalf: String { case left, right }
    private static var cache: [String: CGImage] = [:]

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
    var islandUpdate: Status.IslandUpdate? = nil

    @Environment(\.isLuminanceReduced) private var isLuminanceReduced
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    /// Exact Bot eye placement and tilt from `apps/apple/Shared/PlushTabIcon.swift`.
    private static let eyeX: CGFloat = 0.414
    private static let eyeY: CGFloat = 0.542
    private static let eyeWidth: CGFloat = 0.466
    private static let eyeAspect: CGFloat = 134.0 / 220.0
    private static let eyeTilt: Double = -9.4

    private var allowMotion: Bool { !isLuminanceReduced && !reduceMotion }

    private var reaction: Status.IslandUpdate? {
        allowMotion && mood != .stale ? islandUpdate : nil
    }

    // WidgetKit animates snapshot changes. Remove the old layer immediately to avoid double eyes.
    private func arrival(_ effect: AnyTransition, _ animation: Animation) -> AnyTransition {
        guard reaction != nil else { return .identity }
        return .asymmetric(insertion: effect.animation(animation), removal: .identity)
    }

    private var hop: AnyTransition {
        // The overshoot lifts the coat about 6% of its height before it settles.
        arrival(.offset(y: size * 0.045).combined(with: .scale(scale: 0.98)),
                .timingCurve(0.22, 0.3, 0.43, 4.55, duration: 0.56))
    }

    private var bodyPose: (tilt: Double, saturation: Double, opacity: Double) {
        switch mood {
        case .idle: (0, 1.0, 1.0)
        case .working: (-2.5, 1.0, 1.0)
        case .waiting: (-7.5, 1.0, 1.0)
        case .result: (4.0, 1.0, 1.0)
        case .error: (6.5, 1.0, 1.0)
        case .stale: (0, 0.22, 0.72)
        }
    }

    var body: some View {
        let p = bodyPose
        let eyeW = size * Self.eyeWidth
        let eyeH = eyeW * Self.eyeAspect
        Group {
            if let bodyImage = PlushActivityArtwork.image("blue", maxPoints: size) {
                ZStack {
                    Image(decorative: bodyImage, scale: 3)
                        .resizable()
                        .scaledToFit()
                        .frame(width: size, height: size)
                        .id(reaction)
                        .transition(hop)
                    eyesLayer(eyeW: eyeW, eyeH: eyeH)
                }
                .frame(width: size, height: size)
                .rotationEffect(.degrees(p.tilt))
                .saturation(p.saturation)
                .opacity(p.opacity)
            } else {
                Circle()
                    .fill(FacePalette.brand)
                    .frame(width: size * 0.86, height: size * 0.86)
                    .saturation(p.saturation)
                    .opacity(p.opacity)
            }
        }
        .frame(width: size, height: size)
        .animation(allowMotion ? .spring(duration: 0.45, bounce: 0.34) : nil, value: mood)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("NexBot")
    }

    @ViewBuilder
    private func openEyes(_ image: CGImage, width: CGFloat, height: CGFloat) -> some View {
        let eyes = Image(decorative: image, scale: 3).resizable().scaledToFit().frame(width: width)
        if let reaction {
            // Match the launch glance: eyes lead the hop, blink on the way left, then settle.
            eyes.id(reaction)
                .transition(arrival(
                    .offset(x: width * 0.115, y: -height * 0.14),
                    .timingCurve(0.30, -4, 0.64, 4.9, duration: 1.32)
                ))
                .frame(width: size, height: size)
                .mask {
                    // At minimum scale (0.075), the mask still spans both eyes.
                    Rectangle()
                        .frame(width: width * 16, height: height * 1.8)
                        .id(reaction)
                        .transition(arrival(
                            .scale(scale: 0.75),
                            .timingCurve(0.3, -3.75, 0.7, -3.75, duration: 0.26).delay(0.60)
                        ))
                }
        } else {
            eyes
        }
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
                openEyes(eyesImage, width: eyeW, height: eyeH)
                    .scaleEffect(x: scaleX, y: scaleY)
                    .rotationEffect(.degrees(Self.eyeTilt))
                    .position(x: size * (Self.eyeX + gazeX), y: size * (Self.eyeY + gazeY))
            }
        case .result:
            CurvedEyesShape(happy: true)
                .stroke(
                    FacePalette.eyeWhite,
                    style: StrokeStyle(lineWidth: max(1.4, eyeW * 0.155), lineCap: .round, lineJoin: .round)
                )
                .shadow(color: FacePalette.eyeShadow, radius: max(0.5, size * 0.025), y: max(0.4, size * 0.02))
                .frame(width: eyeW, height: eyeH)
                .rotationEffect(.degrees(Self.eyeTilt))
                .position(x: size * Self.eyeX, y: size * (Self.eyeY - 0.01))
                .id(reaction)
                .transition(hop)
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

/// What one session or job needs from the user, in the order Core ranks them.
private enum Stage {
    case error, needsYou, decide, asked, working, unread

    init(_ phase: String) {
        switch phase {
        case "error": self = .error
        case "needs_you": self = .needsYou
        case "decide": self = .decide
        case "asked": self = .asked
        case "working": self = .working
        default: self = .unread
        }
    }

    /// An unread result is not necessarily a success, so it is never called "done".
    var label: String {
        switch self {
        case .error: "出错"
        case .needsYou: "等你处理"
        case .decide: "等你决定"
        case .asked: "等你回答"
        case .working: "进行中"
        case .unread: "有新回复"
        }
    }

    var symbol: String {
        switch self {
        case .error: "exclamationmark.triangle.fill"
        case .needsYou, .decide: "hand.raised.fill"
        case .asked: "questionmark.bubble.fill"
        case .working: "arrow.triangle.2.circlepath"
        case .unread: "text.bubble.fill"
        }
    }

    func color(_ palette: ActivityPalette) -> Color {
        switch self {
        case .error: palette.error
        case .needsYou, .decide, .asked: palette.waiting
        case .working: palette.working
        case .unread: palette.unread
        }
    }
}

private extension Status {
    var visibleItems: [NexActivityAttributes.Item] {
        Array((items ?? []).prefix(2))
    }

    /// The one stage the compact island and the plush face speak for.
    var stage: Stage? {
        if waiting > 0 {
            let top = Stage(phase)
            return switch top { case .working, .unread: .needsYou; default: top }
        }
        if working > 0 { return .working }
        return unread > 0 ? .unread : nil
    }

    /// How many items share `stage`'s bucket.
    var stageCount: Int {
        if waiting > 0 { return waiting }
        return working > 0 ? working : unread
    }

    var hiddenCount: Int {
        max(0, waiting + working + unread - visibleItems.count)
    }

    var stageAccessibilityText: String {
        guard let stage else { return "暂无任务" }
        return stageCount > 1 ? "\(stage.label) \(stageCount) 项" : stage.label
    }

    func mood(stale: Bool) -> PlushActivityFace.Mood {
        if stale { return .stale }
        return switch stage {
        case .error: .error
        case .needsYou, .decide, .asked: .waiting
        case .working: .working
        case .unread: .result
        case nil: .idle
        }
    }

    private static func activityURL(scope: String, kind: String, target: String) -> URL? {
        guard !target.isEmpty else { return nil }
        var url = URLComponents()
        url.scheme = "nexbot-activity"
        url.host = "open"
        url.queryItems = [
            .init(name: "scope", value: scope),
            .init(name: "kind", value: kind),
            .init(name: kind == "bot" ? "botId" : "key", value: target),
        ]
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
    var stage: Stage { Stage(phase) }

    /// Core only sends a working preview for collaboration progress, for example 「3 个工人，2 个已完成」.
    var progress: String? {
        phase == "working" && !preview.isEmpty ? preview : nil
    }

    /// The sentence under the title. It says what to do next and never repeats the status.
    var detail: String? {
        guard phase != "working" else { return nil }
        // Core prefixes failures with 「出错：」 for plain notifications, which have no status line.
        let text = phase == "error" && preview.hasPrefix("出错：") ? String(preview.dropFirst(3)) : preview
        return text.isEmpty ? nil : text
    }
}

// MARK: - Shared pieces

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

private struct StageLabel: View {
    let stage: Stage
    let palette: ActivityPalette
    var size: CGFloat = 13

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: stage.symbol)
                .font(.system(size: size - 2, weight: .semibold))
            Text(stage.label)
                .font(.system(size: size, weight: .semibold))
        }
        .foregroundStyle(stage.color(palette))
        .lineLimit(1)
        .fixedSize()
        .accessibilityElement(children: .combine)
    }
}

private struct ElapsedTime: View {
    let since: Int
    let palette: ActivityPalette
    var size: CGFloat = 13

    var body: some View {
        if since > 0 {
            let start = min(Date(timeIntervalSince1970: Double(since) / 1000), Date())
            Text(timerInterval: start...Date.distantFuture, countsDown: false, showsHours: true)
                .font(.system(size: size, weight: .medium, design: .rounded))
                .monospacedDigit()
                .foregroundStyle(palette.secondary)
                .multilineTextAlignment(.trailing)
                .lineLimit(1)
                .frame(maxWidth: ActivityMetrics.timerMaxWidth, alignment: .trailing)
        }
    }
}

private struct ItemTitle: View {
    let item: NexActivityAttributes.Item
    let palette: ActivityPalette

    var body: some View {
        Text(verbatim: item.title)
            .font(.system(size: 15, weight: .semibold))
            .foregroundStyle(palette.text)
            .lineLimit(1)
            .privacySensitive()
    }
}

private struct ItemDetail: View {
    let text: String
    let palette: ActivityPalette
    let lines: Int

    var body: some View {
        Text(verbatim: text)
            .font(.system(size: 13.5))
            .foregroundStyle(palette.text.opacity(0.86))
            .lineLimit(lines)
            .multilineTextAlignment(.leading)
            .frame(maxWidth: .infinity, alignment: .leading)
            .privacySensitive()
    }
}

/// Everything after the first item stays on one quiet line.
private struct NextItemRow: View {
    let item: NexActivityAttributes.Item
    let hidden: Int
    let palette: ActivityPalette

    var body: some View {
        HStack(spacing: 8) {
            Text(verbatim: item.title)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(palette.secondary)
                .lineLimit(1)
                .privacySensitive()
            Spacer(minLength: 4)
            StageLabel(stage: item.stage, palette: palette, size: 12)
            if hidden > 0 {
                Text("+\(hidden)")
                    .font(.system(size: 12, weight: .medium, design: .rounded))
                    .monospacedDigit()
                    .foregroundStyle(palette.secondary)
                    .fixedSize()
                    .accessibilityLabel("还有 \(hidden) 项")
            }
        }
        .padding(.top, 8)
        .overlay(alignment: .top) {
            Rectangle().fill(palette.hairline).frame(height: 0.5)
        }
    }
}

private struct Linked<Content: View>: View {
    let url: URL?
    @ViewBuilder var content: Content

    var body: some View {
        if let url {
            Link(destination: url) { content }
        } else {
            content
        }
    }
}

// MARK: - Lock Screen

private struct NexLockScreenView: View {
    let state: Status
    let scope: String
    let stale: Bool

    @Environment(\.colorScheme) private var systemScheme
    @Environment(\.isLuminanceReduced) private var isLuminanceReduced

    private var scheme: ColorScheme {
        // A white card would glow on the Always-On display.
        if isLuminanceReduced { return .dark }
        return switch state.theme {
        case "light": .light
        case "dark": .dark
        default: systemScheme
        }
    }

    var body: some View {
        let palette: ActivityPalette = scheme == .dark ? .dark : .light
        let items = state.visibleItems
        HStack(alignment: .top, spacing: ActivityMetrics.cardGap) {
            PlushActivityFace(size: ActivityMetrics.cardFace, mood: state.mood(stale: stale))
            VStack(alignment: .leading, spacing: 8) {
                if stale {
                    summary("NexBot", detail: "等待同步…", palette: palette)
                } else if let first = items.first {
                    Linked(url: state.link(scope: scope, item: first)) {
                        VStack(alignment: .leading, spacing: 6) {
                            lead(first, palette: palette)
                            if let detail = first.detail {
                                ItemDetail(text: detail, palette: palette, lines: items.count > 1 ? 1 : 2)
                            }
                        }
                    }
                    if items.count > 1 {
                        Linked(url: state.link(scope: scope, item: items[1])) {
                            NextItemRow(item: items[1], hidden: state.hiddenCount, palette: palette)
                        }
                    }
                } else {
                    summary("NexBot", detail: state.stageAccessibilityText, palette: palette)
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 14)
        .dynamicTypeSize(...DynamicTypeSize.large)
        .environment(\.colorScheme, scheme)
        .activityBackgroundTint(palette.background)
        .activitySystemActionForegroundColor(palette.unread)
        .widgetURL(stale ? nil : state.cardLink(scope: scope))
    }

    private func lead(_ item: NexActivityAttributes.Item, palette: ActivityPalette) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            ItemTitle(item: item, palette: palette)
            HStack(spacing: 6) {
                StageLabel(stage: item.stage, palette: palette)
                if let progress = item.progress {
                    Text(verbatim: progress)
                        .font(.system(size: 13))
                        .foregroundStyle(palette.secondary)
                        .lineLimit(1)
                }
                Spacer(minLength: 4)
                if item.stage == .working {
                    ElapsedTime(since: item.since, palette: palette)
                }
            }
        }
    }

    private func summary(_ title: String, detail: String, palette: ActivityPalette) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(palette.text)
            Text(detail)
                .font(.system(size: 13))
                .foregroundStyle(palette.secondary)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

// MARK: - Dynamic Island

/// Icon first, with a number only when there is more than one.
private struct IslandStage: View {
    let state: Status
    let stale: Bool

    var body: some View {
        if stale {
            Image(systemName: "wifi.exclamationmark")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(ActivityPalette.dark.secondary)
                .accessibilityLabel("等待同步")
        } else if let stage = state.stage {
            HStack(spacing: 3) {
                Image(systemName: stage.symbol)
                    .font(.system(size: 12, weight: .bold))
                if state.stageCount > 1 {
                    Text(state.stageCount > 99 ? "99+" : String(state.stageCount))
                        .font(.system(size: 14, weight: .bold, design: .rounded))
                        .monospacedDigit()
                        .lineLimit(1)
                        .fixedSize()
                }
            }
            .foregroundStyle(stage.color(.dark))
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(state.stageAccessibilityText)
        }
    }
}

private struct IslandDetails: View {
    let state: Status
    let scope: String

    var body: some View {
        let items = state.visibleItems
        VStack(alignment: .leading, spacing: 8) {
            if let first = items.first {
                Linked(url: state.link(scope: scope, item: first)) {
                    VStack(alignment: .leading, spacing: 4) {
                        ItemTitle(item: first, palette: .dark)
                        if let line = first.detail ?? first.progress {
                            ItemDetail(text: line, palette: .dark, lines: items.count > 1 ? 1 : 2)
                        }
                    }
                }
            }
            if items.count > 1 {
                Linked(url: state.link(scope: scope, item: items[1])) {
                    NextItemRow(item: items[1], hidden: state.hiddenCount, palette: .dark)
                }
            }
        }
        .padding(.horizontal, 6)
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
            return DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    PlushActivityFace(size: ActivityMetrics.islandFace, mood: state.mood(stale: stale),
                                      islandUpdate: state.islandUpdate)
                        .padding(.leading, 4)
                }
                DynamicIslandExpandedRegion(.trailing, priority: 1) {
                    Group {
                        if stale {
                            Text("等待同步")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(ActivityPalette.dark.secondary)
                        } else if let first = state.visibleItems.first {
                            VStack(alignment: .trailing, spacing: 1) {
                                StageLabel(stage: first.stage, palette: .dark)
                                if first.stage == .working {
                                    ElapsedTime(since: first.since, palette: .dark, size: 12)
                                }
                            }
                        } else {
                            IslandStage(state: state, stale: false)
                        }
                    }
                    .frame(minHeight: ActivityMetrics.islandFace)
                    .padding(.trailing, 4)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    if !stale { IslandDetails(state: state, scope: context.attributes.scope) }
                }
            } compactLeading: {
                IslandWidth { limited in
                    if limited {
                        IslandStage(state: state, stale: stale)
                    } else {
                        PlushActivityFace(size: ActivityMetrics.compactFace, mood: state.mood(stale: stale),
                                          islandUpdate: state.islandUpdate)
                            .padding(.leading, 2)
                    }
                }
            } compactTrailing: {
                IslandWidth { limited in
                    if !limited {
                        IslandStage(state: state, stale: stale)
                            .padding(.trailing, 2)
                    }
                }
            } minimal: {
                if stale || state.stage == nil {
                    PlushActivityFace(size: ActivityMetrics.compactFace, mood: state.mood(stale: stale))
                } else {
                    IslandStage(state: state, stale: false)
                }
            }
            .widgetURL(stale ? nil : state.cardLink(scope: context.attributes.scope))
            .keylineTint(stale ? Color.white.opacity(0.28) : state.stage?.color(.dark) ?? Color.white.opacity(0.32))
        }
    }
}
