import ImageIO
import SwiftUI
import NexClientKit

typealias AgentAppearance = AppearanceChoice

extension AppearanceChoice {
    // Match defaultPlushIds on the web even when the picker gains new choices.
    private static let defaultPlush: [PlushAvatar] = [.blue, .green, .apricot, .iris, .petal, .slate]

    static func of(_ bot: Bot, in bots: [Bot]) -> Self {
        of(bot, firstID: Bot.firstCreatedID(in: bots))
    }

    static func of(_ bot: Bot, firstID: String?) -> Self {
        if let raw = bot.appearanceJSON,
           let value = try? JSONSerialization.jsonObject(with: Data(raw.utf8)) as? [String: Any],
           let id = value["id"] as? String, let kind = value["kind"] as? String {
            if kind == "custom", CoreClient.isValidCustomAvatarID(id) { return .custom(id) }
            if kind == "plush", let avatar = PlushAvatar(rawValue: id) { return .plush(avatar) }
            if kind == "external", AppearanceChoice.externalIDs.contains(id) { return .external(id) }
        }
        if bot.id.isEmpty || bot.id == firstID { return .plush(.blue) }
        let seed = bot.id.utf16.reduce(UInt32(0)) { $0 &* 31 &+ UInt32($1) }
        return .plush(defaultPlush[Int(seed) % defaultPlush.count])
    }
}

/// Port of `companionState`: what the avatar's face and badge show.
enum CompanionState: String, CaseIterable {
    case idle, thinking, working, approval, done, failed, paused, offline

    var previewLabel: String {
        switch self {
        case .idle: "待命"
        case .thinking: "思考"
        case .working: "执行"
        case .approval: "待确认"
        case .done: "完成"
        case .failed: "失败"
        case .paused: "暂停"
        case .offline: "离线"
        }
    }

    var label: String {
        switch self {
        case .idle: "准备好了"
        case .thinking: "正在思考"
        case .working: "正在执行"
        case .approval: "等你确认"
        case .done: "已完成"
        case .failed: "执行未完成"
        case .offline: "正在重新连接"
        case .paused: "已暂停"
        }
    }

    init(task: AgentTask?, approval: Bool = false, connected: Bool = true) {
        if !connected { self = .offline; return }
        if approval || task?.status == "awaiting_approval" || task?.status == "needs_reconciliation" { self = .approval; return }
        switch task?.status {
        case "failed": self = .failed
        case "paused", "cancelled", "rejected": self = .paused
        case "succeeded": self = .done
        case "queued": self = .thinking
        case "running": self = task?.activeTool == nil ? .thinking : .working
        case nil: self = .idle
        default: self = .working
        }
    }
}

/// Shared artwork and motion for both native clients.
struct AgentAvatar: View {
    let appearance: AgentAppearance
    var state: CompanionState = .idle
    var size: CGFloat = 36
    /// Plays the web companion keyframes for the current state (idle blink, thinking glance, working bob, one done hop).
    /// Off by default; also off when the system Reduce Motion setting is on. Callers apply their own preference.
    var animated = false
    var showsBadge = true
    @Environment(WorkspaceStore.self) private var workspace: WorkspaceStore?
    @State private var doneExpired = false
    private var displayedState: CompanionState { state == .done && doneExpired ? .idle : state }

    var body: some View {
        ZStack(alignment: .bottomTrailing) {
            switch appearance {
            case .plush(let avatar):
                PlushAvatarBody(avatar: avatar, state: displayedState, size: size, animated: animated)
            case .external(let id):
                if id == "muse" || id == "dot" {
                    Image(id == "dot" ? "external-dot" : "external-muse").resizable().scaledToFill()
                        .frame(width: size, height: size)
                        .clipShape(Circle())
                        .overlay(Circle().strokeBorder(Theme.foreground.opacity(0.10), lineWidth: 1))
                } else {
                    let shape = RoundedRectangle(cornerRadius: size * 0.25, style: .continuous)
                    Image("external-grok").resizable().scaledToFill()
                        .frame(width: size, height: size)
                        .clipShape(shape)
                        .overlay(shape.strokeBorder(Theme.foreground.opacity(0.18), lineWidth: 1))
                }
            case .custom(let id):
                CustomAvatarBody(id: id, state: displayedState, size: size, workspace: workspace, animated: animated)
            }
            if showsBadge && displayedState != .idle {
                let badgeSize = min(10, max(7, size * 0.2))
                Circle().fill(badgeColor)
                    .frame(width: badgeSize, height: badgeSize)
                    .overlay(Circle().stroke(Theme.background, lineWidth: 2))
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
        .task(id: state) {
            doneExpired = false
            if state == .done {
                do { try await Task.sleep(for: .seconds(4)); doneExpired = true }
                catch { /* View or state changed. */ }
            }
        }
    }

    private var badgeColor: Color {
        switch state {
        case .approval: Theme.approval
        case .failed: Theme.danger
        case .offline, .paused: Theme.offline
        default: Theme.success
        }
    }
}

struct CustomAvatarBody: View {
    let id: String
    let state: CompanionState
    let size: CGFloat
    let workspace: WorkspaceStore?
    var animated = false
    @Environment(\.scenePhase) private var scenePhase
    @State private var original: Data?
    @State private var image: CGImage?

    var body: some View {
        Group {
            if let image {
                ChatAnimatedImage(still: Image(decorative: image, scale: 1),
                                  data: animated && scenePhase == .active ? original : nil,
                                  contentMode: .fill, maxPixels: Int(ceil(size * 3)))
            } else {
                Circle()
                    .fill(Theme.secondary)
                    .overlay {
                        Image(systemName: "person.fill")
                            .font(.system(size: max(12, size * 0.42)))
                            .foregroundStyle(Theme.muted)
                    }
            }
        }
        .frame(width: size, height: size)
        .clipShape(Circle())
        .overlay(Circle().strokeBorder(Theme.border.opacity(0.6), lineWidth: 1))
        .saturation(state == .offline ? 0.35 : 1)
        .opacity(state == .offline ? 0.6 : state == .paused ? 0.8 : 1)
        .task(id: id) {
            image = nil
            original = nil
            guard let workspace, let data = try? await workspace.botAvatar(id: id) else { return }
            if !Task.isCancelled {
                image = Self.decodeImage(data, targetSize: size)
                original = data
            }
        }
    }

    private static func decodeImage(_ data: Data, targetSize: CGFloat) -> CGImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
        let maxPixel = Int(max(ceil(targetSize * 3), 256))
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: maxPixel,
        ]
        return CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
            ?? CGImageSourceCreateImageAtIndex(source, 0, nil)
    }
}
