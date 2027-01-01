import ActivityKit
import ImageIO
import SwiftUI
import WidgetKit

private typealias Status = NexActivityAttributes.ContentState

// MARK: - Palette & metrics

private enum FacePalette {
    static let brand = Color(red: 0.27, green: 0.47, blue: 1.0)       // #4579FF (NexBot blue)
    static let agent = Color(red: 0.137, green: 0.773, blue: 0.565)   // #23C590 (NexAgent green)
    static let eyeWhite = Color(red: 0.96, green: 0.98, blue: 1.0)
    static let eyeShadow = Color(red: 0.05, green: 0.12, blue: 0.38).opacity(0.46)
}

/// The Lock Screen card follows the app's own appearance setting. The Dynamic Island is always drawn on
/// black by the system, so it only ever uses `dark`.
private struct ActivityPalette {
    let background, text: Color
    let error, waiting, working, unread: Color
    /// Strength of the status glow behind the plush.
    let glow: Double

    static let dark = ActivityPalette(
        background: rgb(0x17181C), text: .white,
        error: rgb(0xFF8A7C), waiting: rgb(0xFFC42E), working: rgb(0x6E95FF), unread: rgb(0x5FE0AC), glow: 0.38
    )
    static let light = ActivityPalette(
        background: .white, text: rgb(0x15171C),
        error: rgb(0xFF9A8E), waiting: rgb(0xFFC02E), working: rgb(0x86A8FF), unread: rgb(0x63DBA8), glow: 0.62
    )

    var secondary: Color { text.opacity(0.68) }

    private static func rgb(_ hex: UInt32) -> Color {
        Color(red: Double(hex >> 16 & 0xFF) / 255, green: Double(hex >> 8 & 0xFF) / 255, blue: Double(hex & 0xFF) / 255)
    }
}

private enum ActivityMetrics {
    static let compactFace: CGFloat = 25
    static let cardFace: CGFloat = 140
    static let islandFace: CGFloat = 128
    /// Room kept free for the plush leaning in from the corner.
    static let faceInset: CGFloat = 114
    static let worker: CGFloat = 30
}

// MARK: - Bundled plush felt artwork

private struct ActivityPlush {
    let name, file: String
    let tint: Color
    let x, y, width, aspect: CGFloat
    let tilt: Double
    var eyes: String { "\(file)-eyes" }

    // Match PlushTabIcon's eye placement and each eye layer's native aspect ratio.
    static let bot = ActivityPlush(name: "NexBot", file: "blue", tint: FacePalette.brand,
                                   x: 0.414, y: 0.542, width: 0.466, aspect: 134.0 / 220, tilt: -9.4)
    static let agent = ActivityPlush(name: "NexAgent", file: "green", tint: FacePalette.agent,
                                     x: 0.4553, y: 0.5027, width: 0.467, aspect: 132.0 / 220, tilt: 8.6)
}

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

    static func eyeHalf(_ side: EyeHalf, from name: String, maxPoints: CGFloat) -> CGImage? {
        let maxPixels = max(24, Int(ceil(maxPoints * 3)))
        let key = "\(name):\(side.rawValue)@\(maxPixels)"
        if let cached = cache[key] { return cached }
        guard let full = image(name, maxPoints: maxPoints) else { return nil }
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
    let plush: ActivityPlush
    var mood: Mood = .idle
    var islandUpdate: Status.IslandUpdate? = nil

    @Environment(\.isLuminanceReduced) private var isLuminanceReduced
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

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
        let eyeW = size * plush.width
        let eyeH = eyeW * plush.aspect
        Group {
            if let bodyImage = PlushActivityArtwork.image(plush.file, maxPoints: size) {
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
                    .fill(plush.tint)
                    .frame(width: size * 0.86, height: size * 0.86)
                    .saturation(p.saturation)
                    .opacity(p.opacity)
            }
        }
        .frame(width: size, height: size)
        .animation(allowMotion ? .spring(duration: 0.45, bounce: 0.34) : nil, value: mood)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(plush.name)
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
            if let eyesImage = PlushActivityArtwork.image(plush.eyes, maxPoints: eyeW) {
                let scaleX: CGFloat = mood == .waiting ? 1.05 : (mood == .working ? 0.98 : 1.0)
                let scaleY: CGFloat = mood == .waiting ? 1.12 : (mood == .working ? 0.86 : 1.0)
                let gazeX: CGFloat = mood == .working ? -0.012 : 0
                let gazeY: CGFloat = mood == .working ? 0.056 : (mood == .waiting ? -0.032 : 0)
                openEyes(eyesImage, width: eyeW, height: eyeH)
                    .scaleEffect(x: scaleX, y: scaleY)
                    .rotationEffect(.degrees(plush.tilt))
                    .position(x: size * (plush.x + gazeX), y: size * (plush.y + gazeY))
            }
        case .result:
            CurvedEyesShape(happy: true)
                .stroke(
                    FacePalette.eyeWhite,
                    style: StrokeStyle(lineWidth: max(1.4, eyeW * 0.155), lineCap: .round, lineJoin: .round)
                )
                .shadow(color: FacePalette.eyeShadow, radius: max(0.5, size * 0.025), y: max(0.4, size * 0.02))
                .frame(width: eyeW, height: eyeH)
                .rotationEffect(.degrees(plush.tilt))
                .position(x: size * plush.x, y: size * (plush.y - 0.01))
                .id(reaction)
                .transition(hop)
        case .error:
            if let leftEye = PlushActivityArtwork.eyeHalf(.left, from: plush.eyes, maxPoints: eyeW),
               let rightEye = PlushActivityArtwork.eyeHalf(.right, from: plush.eyes, maxPoints: eyeW) {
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
                .rotationEffect(.degrees(plush.tilt))
                .position(x: size * plush.x, y: size * (plush.y + 0.015))
            } else if let eyesImage = PlushActivityArtwork.image(plush.eyes, maxPoints: eyeW) {
                Image(decorative: eyesImage, scale: 3)
                    .resizable()
                    .scaledToFit()
                    .frame(width: eyeW)
                    .scaleEffect(x: 1, y: 0.66)
                    .rotationEffect(.degrees(plush.tilt))
                    .position(x: size * plush.x, y: size * (plush.y + 0.03))
            }
        case .stale:
            CurvedEyesShape(happy: false)
                .stroke(
                    Color.white.opacity(0.94),
                    style: StrokeStyle(lineWidth: max(1.25, eyeW * 0.125), lineCap: .round, lineJoin: .round)
                )
                .frame(width: eyeW, height: eyeH)
                .rotationEffect(.degrees(plush.tilt))
                .position(x: size * plush.x, y: size * (plush.y + 0.025))
        }
    }
}

// MARK: - Collaboration crew

/// One small plush per worker. A finished worker smiles.
private struct WorkerFace: View {
    struct Look { let file: String; let x, y, width: CGFloat; let tilt: Double }

    /// Same eye placement as `CompanionLook` on Android and the plush avatars on the web.
    static let looks = [
        Look(file: "green", x: 0.4553, y: 0.5027, width: 0.421, tilt: 8.6),
        Look(file: "apricot", x: 0.53, y: 0.55, width: 0.41, tilt: -5.7),
        Look(file: "iris", x: 0.46, y: 0.56, width: 0.41, tilt: 4.9),
        Look(file: "petal", x: 0.52, y: 0.62, width: 0.38, tilt: 6.6),
        Look(file: "slate", x: 0.54, y: 0.56, width: 0.41, tilt: -2),
    ]

    let look: Look
    let done: Bool
    let size: CGFloat

    var body: some View {
        let eyes = size * look.width
        ZStack {
            if let coat = PlushActivityArtwork.image(look.file, maxPoints: size) {
                Image(decorative: coat, scale: 3).resizable().scaledToFit()
            }
            Group {
                if done {
                    CurvedEyesShape(happy: true)
                        .stroke(FacePalette.eyeWhite, style: StrokeStyle(lineWidth: max(1.5, eyes * 0.16), lineCap: .round))
                        .frame(width: eyes, height: eyes * 0.6)
                } else if let open = PlushActivityArtwork.image(look.file == "green" ? "green-eyes" : "blue-eyes", maxPoints: eyes) {
                    Image(decorative: open, scale: 3).resizable().scaledToFit().frame(width: eyes)
                }
            }
            .rotationEffect(.degrees(look.tilt))
            .position(x: size * look.x, y: size * look.y)
        }
        .frame(width: size, height: size)
    }
}

private struct Crew: View {
    let team: NexActivityAttributes.Item.Team

    var body: some View {
        // Core allows at most five workers in one collaboration.
        let shown = min(team.total, WorkerFace.looks.count)
        HStack(spacing: 5) {
            ForEach(0..<shown, id: \.self) { index in
                WorkerFace(look: WorkerFace.looks[index], done: index < team.done, size: ActivityMetrics.worker)
            }
        }
        .accessibilityHidden(true)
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
    var headline: String {
        switch self {
        case .error: "出错了"
        case .needsYou: "等你处理"
        case .decide: "等你定"
        case .asked: "等你回答"
        case .working: "正在进行"
        case .unread: "有结果了"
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

    var mood: PlushActivityFace.Mood {
        switch self {
        case .error: .error
        case .needsYou, .decide, .asked: .waiting
        case .working: .working
        case .unread: .result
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
    var first: NexActivityAttributes.Item? { items?.first }
    var plush: ActivityPlush { (first?.source ?? source) == "agent" ? .agent : .bot }

    /// The one stage the island and the plush face speak for.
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

    var otherCount: Int { max(0, waiting + working + unread - 1) }

    var accessibilityText: String {
        guard let stage else { return "暂无任务" }
        return stageCount > 1 ? "\(stage.headline)，\(stageCount) 项" : stage.headline
    }

    func mood(stale: Bool) -> PlushActivityFace.Mood {
        stale ? .stale : stage?.mood ?? .idle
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

    func link(scope: String) -> URL? {
        let isBot = (first?.source ?? source) == "bot"
        if isBot, let botId = first?.botId ?? botId, !botId.isEmpty {
            return Self.activityURL(scope: scope, kind: "bot", target: botId)
        }
        return Self.activityURL(scope: scope, kind: "cli", target: first?.key ?? key)
    }
}

private extension NexActivityAttributes.Item {
    var stage: Stage { Stage(phase) }

    var headline: String {
        if stage == .needsYou, let request {
            switch request.kind {
            case "permission": return "等你批准"
            case "question": return "等你回答"
            case "secret": return "等你填密钥"
            default: break
            }
        }
        guard stage == .working, let team, team.total > 0 else { return stage.headline }
        let left = team.total - team.done
        if team.done <= 0 { return "\(team.total) 个工人在干活" }
        return left > 0 ? "干完 \(team.done) 个，还剩 \(left) 个" : "工人都干完了"
    }

    /// The sentence under the headline. It says what happened and never repeats the status.
    var detail: String? {
        guard stage != .working else { return nil }
        // Core prefixes failures with 「出错：」 for plain notifications, which have no headline.
        let text = stage == .error && preview.hasPrefix("出错：") ? String(preview.dropFirst(3)) : preview
        return text.isEmpty ? nil : text
    }

    /// A request that can be settled with a plain yes or no, right on the card.
    var decision: Request? {
        guard stage == .needsYou, let request, request.quick == true, detail != nil else { return nil }
        return request
    }

    /// Core marks a command so it reads as one. Everything else is a sentence.
    var isCommand: Bool { stage == .needsYou && request?.command == true }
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

private struct ElapsedTime: View {
    let since: Int
    let size: CGFloat
    let maxWidth: CGFloat
    var alignment: TextAlignment = .leading

    var body: some View {
        if since > 0 {
            let start = min(Date(timeIntervalSince1970: Double(since) / 1000), Date())
            Text(timerInterval: start...Date.distantFuture, countsDown: false, showsHours: true)
                .font(.system(size: size, weight: .medium, design: .rounded))
                .monospacedDigit()
                .multilineTextAlignment(alignment)
                .lineLimit(1)
                .frame(maxWidth: maxWidth, alignment: alignment == .leading ? .leading : .trailing)
        }
    }
}

/// Session name, one large headline, then either the crew or a sentence.
private struct Story: View {
    let item: NexActivityAttributes.Item
    let others: Int
    let palette: ActivityPalette
    /// The island has no glow, so the headline carries the status color there.
    let tinted: Bool

    /// The expanded island is about 40 points shorter than the Lock Screen card once the camera is taken off.
    /// With buttons on it, the headline moves up beside the session name.
    private var inline: Bool { tinted && item.decision != nil }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                if inline {
                    Text(item.headline)
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(item.stage.color(palette))
                        .fixedSize()
                }
                Text(verbatim: item.title)
                    .font(.system(size: 13.5, weight: .medium))
                    .lineLimit(1)
                    .privacySensitive()
                if item.stage == .working {
                    ElapsedTime(since: item.since, size: 13.5, maxWidth: 58)
                        .layoutPriority(1)
                }
                if others > 0 {
                    Text("+\(others)")
                        .font(.system(size: 13.5, weight: .medium, design: .rounded))
                        .fixedSize()
                        .accessibilityLabel("另有 \(others) 项")
                }
            }
            .foregroundStyle(palette.secondary)
            if !inline {
                Text(item.headline)
                    .font(.system(size: 24, weight: .semibold))
                    .foregroundStyle(tinted && item.stage != .working ? item.stage.color(palette) : palette.text)
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
                    .padding(.top, 2)
            }
            if item.stage == .working, let team = item.team, team.total > 0 {
                Crew(team: team)
                    .padding(.top, 9)
            } else if let detail = item.detail {
                Text(verbatim: detail)
                    .font(item.isCommand ? .system(size: 13, design: .monospaced) : .system(size: 14))
                    .foregroundStyle(palette.text.opacity(0.84))
                    .lineLimit(2)
                    .multilineTextAlignment(.leading)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.top, 4)
                    .privacySensitive()
            }
            if let decision = item.decision {
                DecisionButtons(key: item.key, request: decision.id, palette: palette)
                    .padding(.top, 10)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

private struct DecisionButtons: View {
    let key, request: String
    let palette: ActivityPalette

    var body: some View {
        HStack(spacing: 8) {
            Button(intent: AllowRequestIntent(key: key, request: request)) { label("批准", palette.background) }
                .background(palette.text, in: Capsule())
            Button(intent: DenyRequestIntent(key: key, request: request)) { label("拒绝", palette.text) }
                .background(palette.text.opacity(0.13), in: Capsule())
        }
        .buttonStyle(.plain)
    }

    private func label(_ text: String, _ color: Color) -> some View {
        Text(text)
            .font(.system(size: 15, weight: .semibold))
            .foregroundStyle(color)
            .frame(maxWidth: 104, minHeight: 34)
            .contentShape(Capsule())
    }
}

private struct Notice: View {
    let name: String
    let title: String
    let palette: ActivityPalette

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(name)
                .font(.system(size: 13.5, weight: .medium))
                .foregroundStyle(palette.secondary)
            Text(title)
                .font(.system(size: 24, weight: .semibold))
                .foregroundStyle(palette.text)
                .lineLimit(1)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

// MARK: - Lock Screen

private struct NexLockScreenView: View {
    let state: Status
    let scope: String
    let stale: Bool

    @Environment(\.colorScheme) private var systemScheme
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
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
        let mood = state.mood(stale: stale)
        Group {
            if stale {
                Notice(name: state.plush.name, title: "等待同步", palette: palette)
            } else if let first = state.first {
                Story(item: first, others: state.otherCount, palette: palette, tinted: false)
            } else {
                Notice(name: state.plush.name, title: state.accessibilityText, palette: palette)
            }
        }
        .padding(.leading, 18)
        .padding(.trailing, ActivityMetrics.faceInset + 18)
        // The card is at most 160 points tall.
        .padding(.vertical, !stale && state.first?.decision != nil ? 14 : 18)
        .frame(minHeight: 112)
        .background(alignment: .bottomTrailing) {
            PlushActivityFace(size: ActivityMetrics.cardFace, plush: state.plush, mood: mood)
                // The working face looks down, so it sits a little higher to keep the eyes in view.
                .offset(x: 12, y: mood == .working ? 24 : 35)
        }
        .background {
            if !stale, !isLuminanceReduced, let stage = state.stage {
                let glow = stage.color(palette)
                RadialGradient(colors: [glow.opacity(palette.glow), glow.opacity(palette.glow / 4), .clear],
                               center: UnitPoint(x: 0.86, y: 0.95), startRadius: 0, endRadius: 300)
            }
        }
        .clipped()
        .dynamicTypeSize(...DynamicTypeSize.large)
        .environment(\.colorScheme, scheme)
        // iOS blurs the wallpaper behind a translucent tint. Enough tint stays for the text to read on any wallpaper.
        .activityBackgroundTint(isLuminanceReduced || reduceTransparency ? palette.background : palette.background.opacity(0.6))
        .activitySystemActionForegroundColor(palette.text)
        .widgetURL(stale ? nil : state.link(scope: scope))
    }
}

// MARK: - Dynamic Island

/// Symbols and digits only. The collapsed island is too narrow for words.
private struct IslandStage: View {
    let state: Status
    let stale: Bool

    var body: some View {
        Group {
            if stale {
                symbol("wifi.exclamationmark")
                    .foregroundStyle(ActivityPalette.dark.secondary)
            } else if let stage = state.stage {
                Group {
                    if stage == .working, state.stageCount == 1, let first = state.first {
                        if let team = first.team, team.total > 0 {
                            digits("\(min(team.done, team.total))/\(team.total)")
                        } else {
                            ElapsedTime(since: first.since, size: 14, maxWidth: 46, alignment: .trailing)
                                .minimumScaleFactor(12.0 / 14)
                        }
                    } else {
                        HStack(spacing: 3) {
                            symbol(stage.symbol)
                            if state.stageCount > 1 { digits(state.stageCount > 99 ? "99+" : String(state.stageCount)) }
                        }
                    }
                }
                .foregroundStyle(stage.color(.dark))
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(stale ? "等待同步" : state.accessibilityText)
    }

    private func symbol(_ name: String) -> some View {
        Image(systemName: name).font(.system(size: 15, weight: .semibold))
    }

    private func digits(_ text: String) -> some View {
        Text(text)
            .font(.system(size: 15, weight: .semibold, design: .rounded))
            .monospacedDigit()
            .lineLimit(1)
            .fixedSize()
    }
}

private struct IslandExpanded: View {
    let state: Status
    let stale: Bool

    var body: some View {
        let mood = state.mood(stale: stale)
        Group {
            if stale {
                Notice(name: state.plush.name, title: "等待同步", palette: .dark)
            } else if let first = state.first {
                Story(item: first, others: state.otherCount, palette: .dark, tinted: true)
            } else {
                Notice(name: state.plush.name, title: state.accessibilityText, palette: .dark)
            }
        }
        .padding(.leading, 26)
        .padding(.trailing, ActivityMetrics.faceInset + 18)
        .padding(.top, 2)
        .padding(.bottom, !stale && state.first?.decision != nil ? 14 : 20)
        .frame(minHeight: 96)
        .background(alignment: .bottomTrailing) {
            PlushActivityFace(size: ActivityMetrics.islandFace, plush: state.plush, mood: mood, islandUpdate: state.islandUpdate)
                .offset(x: 4, y: mood == .working ? 20 : 28)
        }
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
                DynamicIslandExpandedRegion(.bottom) {
                    IslandExpanded(state: state, stale: stale)
                }
            } compactLeading: {
                IslandWidth { limited in
                    if limited {
                        IslandStage(state: state, stale: stale)
                    } else {
                        PlushActivityFace(size: ActivityMetrics.compactFace, plush: state.plush, mood: state.mood(stale: stale),
                                          islandUpdate: state.islandUpdate)
                    }
                }
            } compactTrailing: {
                IslandWidth { limited in
                    if !limited {
                        IslandStage(state: state, stale: stale)
                    }
                }
            } minimal: {
                if stale || state.stage == nil || state.stage == .working {
                    PlushActivityFace(size: ActivityMetrics.compactFace, plush: state.plush, mood: state.mood(stale: stale))
                } else {
                    IslandStage(state: state, stale: false)
                }
            }
            // The plush leans in from the island's own edge.
            .contentMargins(.all, 0, for: .expanded)
            .widgetURL(stale ? nil : state.link(scope: context.attributes.scope))
            .keylineTint(stale ? Color.white.opacity(0.28) : state.stage?.color(.dark) ?? Color.white.opacity(0.32))
        }
    }
}
