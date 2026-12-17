import Foundation
import SwiftUI

/// Design tokens aligned with the NexBot Bright-Blue Design System (`src/personal/theme.css`)
/// and the NexAgent Opaque Emerald-Teal Studio, shared by the Mac and iOS apps.
/// Every color follows the system light/dark appearance.
enum Theme {
    // MARK: - NexBot Bright-Blue Design System
    static let background = dynamic(light: 0xF7FAFF, dark: 0x0F1726)
    static let foreground = dynamic(light: 0x151E2E, dark: 0xEBF1FA)
    static let card = dynamic(light: 0xFFFFFF, dark: 0x172234)
    /// Fills: search field, secondary buttons, subtle pills.
    static let secondary = dynamic(light: 0xEDF2F9, dark: 0x1E2C42)
    static let muted = dynamic(light: 0x627189, dark: 0x8A9BB5)
    static let border = dynamic(light: 0x18346C, dark: 0xB0CEFF, lightAlpha: 0.08, darkAlpha: 0.10)
    static let borderStrong = dynamic(light: 0x18346C, dark: 0xB0CEFF, lightAlpha: 0.14, darkAlpha: 0.16)
    static let sidebar = dynamic(light: 0xFFFFFF, dark: 0x111927, lightAlpha: 0.74, darkAlpha: 0.80)
    /// Selected contact row and hovered menu items.
    static let sidebarAccent = dynamic(light: 0x3569E8, dark: 0x5586FF, lightAlpha: 0.08, darkAlpha: 0.14)
    /// Primary actions (发送, 批准, unread badge, CTAs): unified NexBot Bright Blue.
    static let primary = dynamic(light: 0x3569E8, dark: 0x5586FF)
    static let primaryForeground = Color.white
    /// Brand blue of the NexBot mark: links, active icons, selected tabs and focus rings.
    static let identityAccent = dynamic(light: 0x3569E8, dark: 0x5586FF)
    static let brand = dynamic(light: 0x3569E8, dark: 0x5586FF)
    static let brandInk = dynamic(light: 0x2352CA, dark: 0x8FB6FF)
    static let brandSoft = dynamic(light: 0x3569E8, dark: 0x5586FF, lightAlpha: 0.10, darkAlpha: 0.16)
    static let brandRing = dynamic(light: 0x3569E8, dark: 0x6E9CFF, lightAlpha: 0.42, darkAlpha: 0.50)
    static let chatUser = dynamic(light: 0xE8F0FE, dark: 0x1E3357)
    static let userBubbleTop = dynamic(light: 0x4B81F8, dark: 0x4678F2)
    static let userBubbleBottom = dynamic(light: 0x2D60E5, dark: 0x2B59D4)
    static let atmosphereBase = dynamic(light: 0xEDF3FC, dark: 0x0B1220)
    static let atmosphereBlue = dynamic(light: 0xC8DEFC, dark: 0x162B4F)
    static let atmosphereBlush = dynamic(light: 0xE2E9FB, dark: 0x1A2442)
    static let atmosphereLight = dynamic(light: 0xFFFFFF, dark: 0x15233A)

    // MARK: - NexAgent Dynamic Skins (synced with Web `nexagent.skin`)
    static var nexAgentNav: Color { NexAgentSkin.current.palette.nav }
    static var nexAgentCanvas: Color { NexAgentSkin.current.palette.canvas }
    static var nexAgentSurface: Color { NexAgentSkin.current.palette.surface }
    static var nexAgentInset: Color { NexAgentSkin.current.palette.inset }
    static var nexAgentSelected: Color { NexAgentSkin.current.palette.selected }
    static var nexAgentInk: Color { NexAgentSkin.current.palette.ink }
    static var nexAgentMuted: Color { NexAgentSkin.current.palette.muted }
    static var nexAgentBorder: Color { NexAgentSkin.current.palette.border }
    static var nexAgentBorderStrong: Color { NexAgentSkin.current.palette.borderStrong }
    static var nexAgentAccent: Color { NexAgentSkin.current.palette.accent }
    static var nexAgentAccent2: Color { NexAgentSkin.current.palette.accent2 }
    static var nexAgentSolid: Color { NexAgentSkin.current.palette.solid }
    static var nexAgentSoft: Color { NexAgentSkin.current.palette.soft }
    static var nexAgentRing: Color { NexAgentSkin.current.palette.ring }
    static var nexAgentUserBubble: Color { NexAgentSkin.current.palette.userBubble }
    static var nexAgentUserBubbleBorder: Color { NexAgentSkin.current.palette.userBubbleBorder }
    static var nexAgentBubbleTop: Color { NexAgentSkin.current.palette.bubbleTop }
    static var nexAgentBubbleBottom: Color { NexAgentSkin.current.palette.bubbleBottom }
    static var nexAgentTPS: Color { NexAgentSkin.current.palette.tps }
    static var nexAgentCache: Color { NexAgentSkin.current.palette.cache }
    static var nexAgentWarn: Color { NexAgentSkin.current.palette.warn }
    static var nexAgentDanger: Color { NexAgentSkin.current.palette.danger }

    // MARK: - Semantic Status Colors (dual light/dark)
    static let approval = dynamic(light: 0xD97706, dark: 0xFBBF24)
    static let approvalSoft = dynamic(light: 0xD97706, dark: 0xFBBF24, lightAlpha: 0.12, darkAlpha: 0.16)
    static let success = dynamic(light: 0x16A34A, dark: 0x4ADE80)
    static let successSoft = dynamic(light: 0x16A34A, dark: 0x4ADE80, lightAlpha: 0.12, darkAlpha: 0.16)
    static let danger = dynamic(light: 0xDC2626, dark: 0xF87171)
    static let offline = dynamic(light: 0x93979C, dark: 0x7A8699)

    // MARK: - Cool Sapphire Atmosphere & Glass Surfaces
    static let skyBase = dynamic(light: 0xDCE6F5, dark: 0x060B14)
    static let skyPearl = dynamic(light: 0xFFFFFF, dark: 0x15233A)
    static let skyBlue = dynamic(light: 0xC8DEFC, dark: 0x162B4F)
    static let skyBlush = dynamic(light: 0xE2E9FB, dark: 0x1A2442)
    static let skyMist = dynamic(light: 0xF4F8FE, dark: 0x0F1726)
    static let swirl = dynamic(light: 0xFFFFFF, dark: 0x76A8FF, lightAlpha: 0.72, darkAlpha: 0.07)
    static let glass = dynamic(light: 0xFFFFFF, dark: 0x111A28, lightAlpha: 0.72, darkAlpha: 0.78)
    static let glassStrong = dynamic(light: 0xFFFFFF, dark: 0x182436, lightAlpha: 0.90, darkAlpha: 0.92)
    static let glassEdge = dynamic(light: 0xFFFFFF, dark: 0xB0CEFF, lightAlpha: 0.88, darkAlpha: 0.12)
    static let wash = dynamic(light: 0x355694, dark: 0x94B8F0, lightAlpha: 0.065, darkAlpha: 0.09)
    static let shadowInk = dynamic(light: 0x142A56, dark: 0x000000)
    /// Brand accent default (`#3569e8`).
    static let defaultAccent: UInt32 = 0x3569E8

    /// Reading column width of the chat, as in the web UI.
    static let readingWidth: CGFloat = 700

    static func dynamic(light: UInt32, dark: UInt32, lightAlpha: Double = 1, darkAlpha: Double = 1) -> Color {
        #if os(macOS)
        Color(nsColor: NSColor(name: nil) { $0.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? NSColor(hex: dark, alpha: darkAlpha) : NSColor(hex: light, alpha: lightAlpha) })
        #else
        Color(uiColor: UIColor { $0.userInterfaceStyle == .dark ? UIColor(hex: dark, alpha: darkAlpha) : UIColor(hex: light, alpha: lightAlpha) })
        #endif
    }
}

/// Curated NexAgent skins persisted under `nexagent.skin`, matching `src/personal/cli-agents/skins.ts`.
enum NexAgentSkin: String, CaseIterable, Identifiable {
    case atelier
    case prism
    case studio
    case amber
    case cobalt

    static let storageKey = "nexagent.skin"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .atelier: "暖石极简"
        case .prism: "棱镜黑曜"
        case .studio: "翡翠工作室"
        case .amber: "暖金工坊"
        case .cobalt: "深海钴蓝"
        }
    }

    var swatchHexes: (UInt32, UInt32, UInt32) {
        switch self {
        case .atelier: (0xFAF9F5, 0x1C1917, 0xC96442)
        case .prism: (0x16171D, 0x6E62E8, 0x34D399)
        case .studio: (0x151817, 0x1E7A5C, 0xD5E8DF)
        case .amber: (0x15120E, 0xC97B28, 0xF3EDE2)
        case .cobalt: (0x101624, 0x3B71E8, 0x60A5FA)
        }
    }

    static var current: NexAgentSkin {
        NexAgentSkinCache.shared.current
    }

    var palette: NexAgentPalette {
        switch self {
        case .atelier: .atelier
        case .prism: .prism
        case .studio: .studio
        case .amber: .amber
        case .cobalt: .cobalt
        }
    }
}

/// In-memory cache of `nexagent.skin` synced via `UserDefaults.didChangeNotification` so `Theme.nexAgent*`
/// reads do not hit `UserDefaults` on every SwiftUI body evaluation.
private final class NexAgentSkinCache: @unchecked Sendable {
    static let shared = NexAgentSkinCache()
    private let lock = NSLock()
    private var cached: NexAgentSkin
    private var observer: NSObjectProtocol?

    private init() {
        cached = Self.read()
        observer = NotificationCenter.default.addObserver(
            forName: UserDefaults.didChangeNotification,
            object: UserDefaults.standard,
            queue: nil
        ) { [weak self] _ in
            self?.refresh()
        }
    }

    var current: NexAgentSkin {
        lock.lock()
        defer { lock.unlock() }
        return cached
    }

    private func refresh() {
        let next = Self.read()
        lock.lock()
        cached = next
        lock.unlock()
    }

    private static func read() -> NexAgentSkin {
        guard let raw = UserDefaults.standard.string(forKey: NexAgentSkin.storageKey),
              let skin = NexAgentSkin(rawValue: raw) else {
            return .atelier
        }
        return skin
    }
}

struct NexAgentPalette {
    let nav: Color
    let canvas: Color
    let surface: Color
    let inset: Color
    let selected: Color
    let ink: Color
    let muted: Color
    let border: Color
    let borderStrong: Color
    let accent: Color
    let accent2: Color
    let solid: Color
    let soft: Color
    let ring: Color
    let userBubble: Color
    let userBubbleBorder: Color
    let bubbleTop: Color
    let bubbleBottom: Color
    let tps: Color
    let cache: Color
    let warn: Color
    let danger: Color

    static let atelier = NexAgentPalette(
        nav: Theme.dynamic(light: 0xF3F1EC, dark: 0x141413),
        canvas: Theme.dynamic(light: 0xFAF9F5, dark: 0x1B1B19),
        surface: Theme.dynamic(light: 0xFFFFFF, dark: 0x232320),
        inset: Theme.dynamic(light: 0xF0EDE6, dark: 0x2A2926),
        selected: Theme.dynamic(light: 0xE9E6DE, dark: 0x2B2A27),
        ink: Theme.dynamic(light: 0x1C1917, dark: 0xECEBE6),
        muted: Theme.dynamic(light: 0x6E6A63, dark: 0x9C988F),
        border: Theme.dynamic(light: 0x1C1917, dark: 0xFAF9F5, lightAlpha: 0.08, darkAlpha: 0.085),
        borderStrong: Theme.dynamic(light: 0x1C1917, dark: 0xFAF9F5, lightAlpha: 0.14, darkAlpha: 0.15),
        accent: Theme.dynamic(light: 0xC96442, dark: 0xDA7756),
        accent2: Theme.dynamic(light: 0xD97757, dark: 0xE5936B),
        solid: Theme.dynamic(light: 0x1C1917, dark: 0xC96442),
        soft: Theme.dynamic(light: 0xC96442, dark: 0xDA7756, lightAlpha: 0.10, darkAlpha: 0.14),
        ring: Theme.dynamic(light: 0xC96442, dark: 0xDA7756, lightAlpha: 0.24, darkAlpha: 0.30),
        userBubble: Theme.dynamic(light: 0xEFECE4, dark: 0x2B2A27),
        userBubbleBorder: Theme.dynamic(light: 0x1C1917, dark: 0xFAF9F5, lightAlpha: 0.065, darkAlpha: 0.075),
        bubbleTop: Theme.dynamic(light: 0x3B3530, dark: 0x3A3733),
        bubbleBottom: Theme.dynamic(light: 0x1C1917, dark: 0x282623),
        tps: Theme.dynamic(light: 0x15803D, dark: 0x4ADE80),
        cache: Theme.dynamic(light: 0x0369A1, dark: 0x38BDF8),
        warn: Theme.dynamic(light: 0xB45309, dark: 0xFBBF24),
        danger: Theme.dynamic(light: 0xC4322B, dark: 0xF87171)
    )

    static let prism = NexAgentPalette(
        nav: Theme.dynamic(light: 0xF1F2F7, dark: 0x111218),
        canvas: Theme.dynamic(light: 0xF8F9FC, dark: 0x161820),
        surface: Theme.dynamic(light: 0xFFFFFF, dark: 0x1D202B),
        inset: Theme.dynamic(light: 0xEEF0F6, dark: 0x232735),
        selected: Theme.dynamic(light: 0xE7EAF3, dark: 0x252938),
        ink: Theme.dynamic(light: 0x161822, dark: 0xECEEF5),
        muted: Theme.dynamic(light: 0x60667B, dark: 0x939AB0),
        border: Theme.dynamic(light: 0x181E34, dark: 0xD2DAF8, lightAlpha: 0.08, darkAlpha: 0.09),
        borderStrong: Theme.dynamic(light: 0x181E34, dark: 0xD2DAF8, lightAlpha: 0.14, darkAlpha: 0.16),
        accent: Theme.dynamic(light: 0x5B4EF0, dark: 0x8C7FFF),
        accent2: Theme.dynamic(light: 0x0EA5E9, dark: 0x38BDF8),
        solid: Theme.dynamic(light: 0x5346E5, dark: 0x6C5CE7),
        soft: Theme.dynamic(light: 0x5B4EF0, dark: 0x8C7FFF, lightAlpha: 0.10, darkAlpha: 0.14),
        ring: Theme.dynamic(light: 0x5B4EF0, dark: 0x8C7FFF, lightAlpha: 0.24, darkAlpha: 0.30),
        userBubble: Theme.dynamic(light: 0xECEEF6, dark: 0x242838),
        userBubbleBorder: Theme.dynamic(light: 0x181E34, dark: 0xD2DAF8, lightAlpha: 0.065, darkAlpha: 0.08),
        bubbleTop: Theme.dynamic(light: 0x6759F5, dark: 0x6C5CE7),
        bubbleBottom: Theme.dynamic(light: 0x4E42D9, dark: 0x5646CC),
        tps: Theme.dynamic(light: 0x059669, dark: 0x34D399),
        cache: Theme.dynamic(light: 0x0284C7, dark: 0x38BDF8),
        warn: Theme.dynamic(light: 0xD97706, dark: 0xFBBF24),
        danger: Theme.dynamic(light: 0xDC2626, dark: 0xFB7185)
    )

    static let studio = NexAgentPalette(
        nav: Theme.dynamic(light: 0xF1F4F2, dark: 0x111614),
        canvas: Theme.dynamic(light: 0xF8FAF9, dark: 0x161D1A),
        surface: Theme.dynamic(light: 0xFFFFFF, dark: 0x1D2622),
        inset: Theme.dynamic(light: 0xEDF2EF, dark: 0x232E29),
        selected: Theme.dynamic(light: 0xE5EDE9, dark: 0x25312C),
        ink: Theme.dynamic(light: 0x14211C, dark: 0xE8F0EC),
        muted: Theme.dynamic(light: 0x5C6E66, dark: 0x8EA39A),
        border: Theme.dynamic(light: 0x122820, dark: 0xC8E8DA, lightAlpha: 0.08, darkAlpha: 0.09),
        borderStrong: Theme.dynamic(light: 0x122820, dark: 0xC8E8DA, lightAlpha: 0.14, darkAlpha: 0.16),
        accent: Theme.dynamic(light: 0x0E7A5F, dark: 0x2AB58A),
        accent2: Theme.dynamic(light: 0x0D9488, dark: 0x2DD4BF),
        solid: Theme.dynamic(light: 0x0E7A5F, dark: 0x158765),
        soft: Theme.dynamic(light: 0x0E7A5F, dark: 0x2AB58A, lightAlpha: 0.10, darkAlpha: 0.14),
        ring: Theme.dynamic(light: 0x0E7A5F, dark: 0x2AB58A, lightAlpha: 0.24, darkAlpha: 0.30),
        userBubble: Theme.dynamic(light: 0xEAF1ED, dark: 0x24302B),
        userBubbleBorder: Theme.dynamic(light: 0x122820, dark: 0xC8E8DA, lightAlpha: 0.065, darkAlpha: 0.08),
        bubbleTop: Theme.dynamic(light: 0x158C6D, dark: 0x188567),
        bubbleBottom: Theme.dynamic(light: 0x0D6F55, dark: 0x11664F),
        tps: Theme.dynamic(light: 0x15803D, dark: 0x4ADE80),
        cache: Theme.dynamic(light: 0x0369A1, dark: 0x38BDF8),
        warn: Theme.dynamic(light: 0xD97706, dark: 0xFBBF24),
        danger: Theme.dynamic(light: 0xDC2626, dark: 0xF87171)
    )

    static let amber = NexAgentPalette(
        nav: Theme.dynamic(light: 0xF1ECE2, dark: 0x13100D),
        canvas: Theme.dynamic(light: 0xFAF6EF, dark: 0x1A1612),
        surface: Theme.dynamic(light: 0xFFFDF9, dark: 0x221D17),
        inset: Theme.dynamic(light: 0xF2ECE0, dark: 0x2A241D),
        selected: Theme.dynamic(light: 0xEBE4D6, dark: 0x2D261E),
        ink: Theme.dynamic(light: 0x221B14, dark: 0xF3EDE4),
        muted: Theme.dynamic(light: 0x6D6152, dark: 0xA69988),
        border: Theme.dynamic(light: 0x382A18, dark: 0xF0D6B2, lightAlpha: 0.085, darkAlpha: 0.09),
        borderStrong: Theme.dynamic(light: 0x382A18, dark: 0xF0D6B2, lightAlpha: 0.15, darkAlpha: 0.16),
        accent: Theme.dynamic(light: 0xB45D14, dark: 0xE59D3C),
        accent2: Theme.dynamic(light: 0xD97706, dark: 0xF59E0B),
        solid: Theme.dynamic(light: 0xB45D14, dark: 0xC2781C),
        soft: Theme.dynamic(light: 0xB45D14, dark: 0xE59D3C, lightAlpha: 0.10, darkAlpha: 0.14),
        ring: Theme.dynamic(light: 0xB45D14, dark: 0xE59D3C, lightAlpha: 0.24, darkAlpha: 0.30),
        userBubble: Theme.dynamic(light: 0xEFE8DA, dark: 0x2B251E),
        userBubbleBorder: Theme.dynamic(light: 0x382A18, dark: 0xF0D6B2, lightAlpha: 0.07, darkAlpha: 0.08),
        bubbleTop: Theme.dynamic(light: 0xC96F1D, dark: 0xCC8122),
        bubbleBottom: Theme.dynamic(light: 0x9F500F, dark: 0xA36214),
        tps: Theme.dynamic(light: 0x15803D, dark: 0x4ADE80),
        cache: Theme.dynamic(light: 0x0369A1, dark: 0x38BDF8),
        warn: Theme.dynamic(light: 0xB45309, dark: 0xFBBF24),
        danger: Theme.dynamic(light: 0xB91C1C, dark: 0xF87171)
    )

    static let cobalt = NexAgentPalette(
        nav: Theme.dynamic(light: 0xEFF3F9, dark: 0x0F141E),
        canvas: Theme.dynamic(light: 0xF7F9FD, dark: 0x141B27),
        surface: Theme.dynamic(light: 0xFFFFFF, dark: 0x1B2434),
        inset: Theme.dynamic(light: 0xECF1F8, dark: 0x222D40),
        selected: Theme.dynamic(light: 0xE4EBF6, dark: 0x243045),
        ink: Theme.dynamic(light: 0x131C2B, dark: 0xEAF0FA),
        muted: Theme.dynamic(light: 0x58667D, dark: 0x8C9DB7),
        border: Theme.dynamic(light: 0x18346C, dark: 0xBAD2FF, lightAlpha: 0.08, darkAlpha: 0.09),
        borderStrong: Theme.dynamic(light: 0x18346C, dark: 0xBAD2FF, lightAlpha: 0.14, darkAlpha: 0.16),
        accent: Theme.dynamic(light: 0x2563EB, dark: 0x568CFF),
        accent2: Theme.dynamic(light: 0x0EA5E9, dark: 0x38BDF8),
        solid: Theme.dynamic(light: 0x2563EB, dark: 0x3169E6),
        soft: Theme.dynamic(light: 0x2563EB, dark: 0x568CFF, lightAlpha: 0.10, darkAlpha: 0.14),
        ring: Theme.dynamic(light: 0x2563EB, dark: 0x568CFF, lightAlpha: 0.24, darkAlpha: 0.30),
        userBubble: Theme.dynamic(light: 0xE9EFF8, dark: 0x222D40),
        userBubbleBorder: Theme.dynamic(light: 0x18346C, dark: 0xBAD2FF, lightAlpha: 0.065, darkAlpha: 0.08),
        bubbleTop: Theme.dynamic(light: 0x3571F2, dark: 0x3A73F0),
        bubbleBottom: Theme.dynamic(light: 0x1D4ED8, dark: 0x2555C7),
        tps: Theme.dynamic(light: 0x059669, dark: 0x34D399),
        cache: Theme.dynamic(light: 0x0284C7, dark: 0x38BDF8),
        warn: Theme.dynamic(light: 0xD97706, dark: 0xFBBF24),
        danger: Theme.dynamic(light: 0xDC2626, dark: 0xFB7185)
    )
}

extension Color {
    init(hex: UInt32) {
        self.init(red: Double(hex >> 16 & 0xFF) / 255, green: Double(hex >> 8 & 0xFF) / 255, blue: Double(hex & 0xFF) / 255)
    }
}

#if os(macOS)
extension NSColor {
    convenience init(hex: UInt32, alpha: Double = 1) {
        self.init(srgbRed: CGFloat(hex >> 16 & 0xFF) / 255, green: CGFloat(hex >> 8 & 0xFF) / 255, blue: CGFloat(hex & 0xFF) / 255, alpha: CGFloat(alpha))
    }
}
#else
extension UIColor {
    convenience init(hex: UInt32, alpha: Double = 1) {
        self.init(red: CGFloat(hex >> 16 & 0xFF) / 255, green: CGFloat(hex >> 8 & 0xFF) / 255, blue: CGFloat(hex & 0xFF) / 255, alpha: CGFloat(alpha))
    }
}
#endif

/// The blue NexBot companion mark (`nexbot-mark.svg`) or matching green NexAgent companion mark (`nexagent-mark.svg`).
struct BrandMark: View {
    var size: CGFloat = 28
    var agent: Bool = false
    var body: some View {
        Image(agent ? "NexAgentMark" : "NexBotMark")
            .resizable()
            .scaledToFit()
            .frame(width: size, height: size)
            .accessibilityHidden(true)
    }
}
