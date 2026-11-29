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
    static var nexAgentInk: Color { NexAgentSkin.current.palette.ink }
    static var nexAgentMuted: Color { NexAgentSkin.current.palette.muted }
    static var nexAgentBorder: Color { NexAgentSkin.current.palette.border }
    static var nexAgentBorderStrong: Color { NexAgentSkin.current.palette.borderStrong }
    static var nexAgentAccent: Color { NexAgentSkin.current.palette.accent }
    static var nexAgentAccent2: Color { NexAgentSkin.current.palette.accent2 }
    static var nexAgentSolid: Color { NexAgentSkin.current.palette.solid }
    static var nexAgentSoft: Color { NexAgentSkin.current.palette.soft }
    static var nexAgentRing: Color { NexAgentSkin.current.palette.ring }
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
    case prism
    case studio
    case amber
    case cobalt

    static let storageKey = "nexagent.skin"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .prism: "棱镜黑曜"
        case .studio: "翡翠工作室"
        case .amber: "暖金工坊"
        case .cobalt: "深海钴蓝"
        }
    }

    var swatchHexes: (UInt32, UInt32, UInt32) {
        switch self {
        case .prism: (0x0C0D12, 0x7C6CFF, 0x34D399)
        case .studio: (0x151817, 0x267C50, 0xCDE8D8)
        case .amber: (0x110F0D, 0xE09A3A, 0xF1EBE0)
        case .cobalt: (0x0B111C, 0x4F86FF, 0x38BDF8)
        }
    }

    static var current: NexAgentSkin {
        guard let raw = UserDefaults.standard.string(forKey: storageKey), let skin = NexAgentSkin(rawValue: raw) else {
            return .prism
        }
        return skin
    }

    var palette: NexAgentPalette {
        switch self {
        case .prism: .prism
        case .studio: .studio
        case .amber: .amber
        case .cobalt: .cobalt
        }
    }
}

struct NexAgentPalette {
    let nav: Color
    let canvas: Color
    let surface: Color
    let inset: Color
    let ink: Color
    let muted: Color
    let border: Color
    let borderStrong: Color
    let accent: Color
    let accent2: Color
    let solid: Color
    let soft: Color
    let ring: Color
    let bubbleTop: Color
    let bubbleBottom: Color
    let tps: Color
    let cache: Color
    let warn: Color
    let danger: Color

    static let prism = NexAgentPalette(
        nav: Theme.dynamic(light: 0xECEFF7, dark: 0x08090D),
        canvas: Theme.dynamic(light: 0xF5F7FC, dark: 0x0D0F15),
        surface: Theme.dynamic(light: 0xFFFFFF, dark: 0x131620),
        inset: Theme.dynamic(light: 0xEEF1F9, dark: 0x191D2A),
        ink: Theme.dynamic(light: 0x141625, dark: 0xEEF0F8),
        muted: Theme.dynamic(light: 0x5A6178, dark: 0x8F96B0),
        border: Theme.dynamic(light: 0x202848, dark: 0xB2BEF5, lightAlpha: 0.10, darkAlpha: 0.12),
        borderStrong: Theme.dynamic(light: 0x202848, dark: 0xB2BEF5, lightAlpha: 0.18, darkAlpha: 0.20),
        accent: Theme.dynamic(light: 0x5B4EF0, dark: 0x8275FF),
        accent2: Theme.dynamic(light: 0x0EA5E9, dark: 0x38BDF8),
        solid: Theme.dynamic(light: 0x5B4EF0, dark: 0x6B5CFF),
        soft: Theme.dynamic(light: 0x5B4EF0, dark: 0x8275FF, lightAlpha: 0.11, darkAlpha: 0.16),
        ring: Theme.dynamic(light: 0x5B4EF0, dark: 0x8275FF, lightAlpha: 0.34, darkAlpha: 0.42),
        bubbleTop: Theme.dynamic(light: 0x6759F5, dark: 0x6C5CE7),
        bubbleBottom: Theme.dynamic(light: 0x4E42D9, dark: 0x5646CC),
        tps: Theme.dynamic(light: 0x059669, dark: 0x34D399),
        cache: Theme.dynamic(light: 0x0284C7, dark: 0x38BDF8),
        warn: Theme.dynamic(light: 0xD97706, dark: 0xFBBF24),
        danger: Theme.dynamic(light: 0xDC2626, dark: 0xFB7185)
    )

    static let studio = NexAgentPalette(
        nav: Theme.dynamic(light: 0xF1F5F3, dark: 0x0C1311),
        canvas: Theme.dynamic(light: 0xF7FAF8, dark: 0x0F1715),
        surface: Theme.dynamic(light: 0xFFFFFF, dark: 0x121C19),
        inset: Theme.dynamic(light: 0xECF3EF, dark: 0x16221F),
        ink: Theme.dynamic(light: 0x11201B, dark: 0xE6F0EC),
        muted: Theme.dynamic(light: 0x5A7067, dark: 0x8FA39B),
        border: Theme.dynamic(light: 0x0F2A21, dark: 0xD4F0E5, lightAlpha: 0.09, darkAlpha: 0.10),
        borderStrong: Theme.dynamic(light: 0x0F2A21, dark: 0xD4F0E5, lightAlpha: 0.16, darkAlpha: 0.18),
        accent: Theme.dynamic(light: 0x0E7A5F, dark: 0x2AB58A),
        accent2: Theme.dynamic(light: 0x0D9488, dark: 0x2DD4BF),
        solid: Theme.dynamic(light: 0x0E7A5F, dark: 0x158765),
        soft: Theme.dynamic(light: 0x0E7A5F, dark: 0x2AB58A, lightAlpha: 0.10, darkAlpha: 0.16),
        ring: Theme.dynamic(light: 0x0E7A5F, dark: 0x2AB58A, lightAlpha: 0.34, darkAlpha: 0.42),
        bubbleTop: Theme.dynamic(light: 0x158C6D, dark: 0x188567),
        bubbleBottom: Theme.dynamic(light: 0x0D6F55, dark: 0x11664F),
        tps: Theme.dynamic(light: 0x15803D, dark: 0x4ADE80),
        cache: Theme.dynamic(light: 0x0369A1, dark: 0x38BDF8),
        warn: Theme.dynamic(light: 0xD97706, dark: 0xFBBF24),
        danger: Theme.dynamic(light: 0xDC2626, dark: 0xF87171)
    )

    static let amber = NexAgentPalette(
        nav: Theme.dynamic(light: 0xEFE9DE, dark: 0x0C0A08),
        canvas: Theme.dynamic(light: 0xF8F4ED, dark: 0x12100D),
        surface: Theme.dynamic(light: 0xFFFDF9, dark: 0x1A1713),
        inset: Theme.dynamic(light: 0xF2ECE0, dark: 0x221D17),
        ink: Theme.dynamic(light: 0x221C15, dark: 0xF3EDE4),
        muted: Theme.dynamic(light: 0x6C6152, dark: 0xA69A8A),
        border: Theme.dynamic(light: 0x382A18, dark: 0xF0D6B2, lightAlpha: 0.11, darkAlpha: 0.12),
        borderStrong: Theme.dynamic(light: 0x382A18, dark: 0xF0D6B2, lightAlpha: 0.18, darkAlpha: 0.20),
        accent: Theme.dynamic(light: 0xB4651C, dark: 0xE09A3A),
        accent2: Theme.dynamic(light: 0xD97706, dark: 0xF59E0B),
        solid: Theme.dynamic(light: 0xB4651C, dark: 0xC88224),
        soft: Theme.dynamic(light: 0xB4651C, dark: 0xE09A3A, lightAlpha: 0.11, darkAlpha: 0.16),
        ring: Theme.dynamic(light: 0xB4651C, dark: 0xE09A3A, lightAlpha: 0.34, darkAlpha: 0.42),
        bubbleTop: Theme.dynamic(light: 0xC47224, dark: 0xC98324),
        bubbleBottom: Theme.dynamic(light: 0xA35816, dark: 0xA66A19),
        tps: Theme.dynamic(light: 0x15803D, dark: 0x4ADE80),
        cache: Theme.dynamic(light: 0x0369A1, dark: 0x38BDF8),
        warn: Theme.dynamic(light: 0xB45309, dark: 0xFBBF24),
        danger: Theme.dynamic(light: 0xB91C1C, dark: 0xF87171)
    )

    static let cobalt = NexAgentPalette(
        nav: Theme.dynamic(light: 0xE9EFFA, dark: 0x070B14),
        canvas: Theme.dynamic(light: 0xF4F7FD, dark: 0x0C1220),
        surface: Theme.dynamic(light: 0xFFFFFF, dark: 0x121B2E),
        inset: Theme.dynamic(light: 0xEDF2FB, dark: 0x17233A),
        ink: Theme.dynamic(light: 0x121C2D, dark: 0xEAF0FB),
        muted: Theme.dynamic(light: 0x55657F, dark: 0x8B9CB8),
        border: Theme.dynamic(light: 0x18346C, dark: 0xA6C6FF, lightAlpha: 0.10, darkAlpha: 0.12),
        borderStrong: Theme.dynamic(light: 0x18346C, dark: 0xA6C6FF, lightAlpha: 0.18, darkAlpha: 0.20),
        accent: Theme.dynamic(light: 0x2563EB, dark: 0x4F86FF),
        accent2: Theme.dynamic(light: 0x0EA5E9, dark: 0x38BDF8),
        solid: Theme.dynamic(light: 0x2563EB, dark: 0x3B74F2),
        soft: Theme.dynamic(light: 0x2563EB, dark: 0x4F86FF, lightAlpha: 0.11, darkAlpha: 0.16),
        ring: Theme.dynamic(light: 0x2563EB, dark: 0x4F86FF, lightAlpha: 0.34, darkAlpha: 0.42),
        bubbleTop: Theme.dynamic(light: 0x3571F2, dark: 0x3E75EE),
        bubbleBottom: Theme.dynamic(light: 0x1E54D1, dark: 0x2C5CCB),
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
