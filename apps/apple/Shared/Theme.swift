import SwiftUI

/// Mobile uses the Web plush palette. Keep desktop Tone colors independent.
enum Theme {
    // MARK: - Tone Core Tokens
    #if os(iOS)
    static let canvas = dynamic(light: 0xF5F2EB, dark: 0x161616)
    static let inset = dynamic(light: 0xECE8DE, dark: 0x222222)
    static let ink = dynamic(light: 0x0D0D0D, dark: 0xF2F2EF)
    static let onInk = dynamic(light: 0xFFFFFF, dark: 0x0D0D0D)
    #else
    static let canvas = dynamic(light: 0xF5F2EB, dark: 0x111110)
    static let inset = dynamic(light: 0xECE8DE, dark: 0x141413)
    static let ink = dynamic(light: 0x1A1A17, dark: 0xF0F0EC)
    static let onInk = dynamic(light: 0xFDFDFC, dark: 0x111110)
    #endif
    static let hairline = dynamic(light: 0x1A1A17, dark: 0xFFFFFF, lightAlpha: 0.14, darkAlpha: 0.12)
    #if os(iOS)
    static let done = dynamic(light: 0x0D0D0D, dark: 0x3DD68C)
    static let onDone = onInk
    static let userBubble = ink
    static let onUserBubble = onInk
    static let assistantBubble = inset
    #else
    static let done = dynamic(light: 0x1A1A17, dark: 0x3DD68C)
    static let onDone = dynamic(light: 0xFDFDFC, dark: 0x111110)
    static let userBubble = dynamic(light: 0x1A1A17, dark: 0xE9E8E3)
    static let onUserBubble = dynamic(light: 0xFDFDFC, dark: 0x111110)
    static let assistantBubble = dynamic(light: 0xECE8DE, dark: 0x232321)
    #endif
    // MARK: - NexBot Semantic Tokens (`src/personal/theme.css:77-262`)
    #if os(iOS)
    static let background = canvas
    static let foreground = ink
    static let card = dynamic(light: 0xFFFFFF, dark: 0x1C1C1C)
    static let secondary = inset
    static let muted = dynamic(light: 0x6B6B67, dark: 0x9B9B96)
    #else
    static let background = dynamic(light: 0xF5F2EB, dark: 0x111110)
    static let foreground = dynamic(light: 0x1A1A17, dark: 0xF0F0EC)
    static let card = dynamic(light: 0xFFFFFF, dark: 0x191918)
    /// Fills: secondary buttons, subtle pills.
    static let secondary = dynamic(light: 0xECE8DE, dark: 0x222220)
    static let muted = dynamic(light: 0x6B6A63, dark: 0xA19F97)
    #endif
    static let border = dynamic(light: 0x1A1A17, dark: 0xF0F0EC, lightAlpha: 0.08, darkAlpha: 0.08)
    static let borderStrong = dynamic(light: 0x1A1A17, dark: 0xF0F0EC, lightAlpha: 0.14, darkAlpha: 0.14)
    #if os(iOS)
    static let sidebar = dynamic(light: 0xF5F2EB, dark: 0x0F0F0F)
    #else
    static let sidebar = dynamic(light: 0xF5F2EB, dark: 0x111110)
    #endif
    /// Neutral selection tint (raised selection rows sit on top with `selectedRow`).
    static let sidebarAccent = dynamic(light: 0x1A1A17, dark: 0xF0F0EC, lightAlpha: 0.06, darkAlpha: 0.08)
    static let primary = ink
    static let primaryForeground = onInk
    #if os(iOS)
    static let identityAccent = ink
    static let brand = ink
    static let brandInk = ink
    static let brandSoft = dynamic(light: 0xECE8DE, dark: 0x262626)
    static let brandRing = dynamic(light: 0x0D0D0D, dark: 0xF2F2EF, lightAlpha: 0.25, darkAlpha: 0.4)
    #else
    static let identityAccent = dynamic(light: 0x3569E8, dark: 0x5586FF)
    static let brand = dynamic(light: 0x3569E8, dark: 0x5586FF)
    static let brandInk = dynamic(light: 0x2859DC, dark: 0x8FB6FF)
    static let brandSoft = dynamic(light: 0x1A1A17, dark: 0xF0F0EC, lightAlpha: 0.06, darkAlpha: 0.08)
    static let brandRing = dynamic(light: 0x3569E8, dark: 0x6E9CFF, lightAlpha: 0.40, darkAlpha: 0.50)
    #endif
    static let chatUser = userBubble
    static let userBubbleTop = userBubble
    static let userBubbleBottom = userBubble
    static let atmosphereBase = canvas
    static let atmosphereBlue = canvas
    static let atmosphereBlush = canvas
    static let atmosphereLight = canvas

    // MARK: - NexAgent Fixed Tone Tokens (`--na-*` in `src/personal/theme.css:2650-2768`)
    #if os(iOS)
    static let nexAgentNav = sidebar
    static let nexAgentCanvas = canvas
    static let nexAgentSurface = card
    static let nexAgentInset = inset
    static let nexAgentSelected = dynamic(light: 0xE6E1D5, dark: 0x262626)
    static let nexAgentInk = ink
    static let nexAgentMuted = muted
    static let nexAgentBorder = border
    static let nexAgentBorderStrong = borderStrong
    static let nexAgentAccent = ink
    static let nexAgentAccent2 = dynamic(light: 0x5586FF, dark: 0x8FB6FF)
    static let nexAgentSolid = ink
    static let nexAgentSoft = brandSoft
    static let nexAgentRing = brandRing
    static let nexAgentUserBubble = brandSoft
    static let nexAgentUserBubbleBorder = Color.clear
    static let nexAgentBubbleTop = brandSoft
    static let nexAgentBubbleBottom = brandSoft
    #else
    static let nexAgentNav = dynamic(light: 0xF5F2EB, dark: 0x111110)
    static let nexAgentCanvas = dynamic(light: 0xF5F2EB, dark: 0x111110)
    static let nexAgentSurface = dynamic(light: 0xFFFFFF, dark: 0x1E1E1C)
    static let nexAgentInset = dynamic(light: 0xECE8DE, dark: 0x222220)
    static let nexAgentSelected = dynamic(light: 0xE6E1D5, dark: 0x2A2A27)
    static let nexAgentInk = dynamic(light: 0x1A1A17, dark: 0xF0F0EC)
    static let nexAgentMuted = dynamic(light: 0x6B6A63, dark: 0xA19F97)
    static let nexAgentBorder = dynamic(light: 0x1A1A17, dark: 0xF0F0EC, lightAlpha: 0.08, darkAlpha: 0.08)
    static let nexAgentBorderStrong = dynamic(light: 0x1A1A17, dark: 0xF0F0EC, lightAlpha: 0.14, darkAlpha: 0.14)
    static let nexAgentAccent = dynamic(light: 0x3569E8, dark: 0x5586FF)
    static let nexAgentAccent2 = dynamic(light: 0x5586FF, dark: 0x8FB6FF)
    static let nexAgentSolid = dynamic(light: 0x1A1A17, dark: 0xF0F0EC)
    static let nexAgentSoft = dynamic(light: 0x3569E8, dark: 0x5586FF, lightAlpha: 0.10, darkAlpha: 0.16)
    static let nexAgentRing = dynamic(light: 0x3569E8, dark: 0x5586FF, lightAlpha: 0.40, darkAlpha: 0.50)
    static let nexAgentUserBubble = dynamic(light: 0xECE8DE, dark: 0x232321)
    static let nexAgentUserBubbleBorder = Color.clear
    static let nexAgentBubbleTop = dynamic(light: 0x1A1A17, dark: 0x2A2A27)
    static let nexAgentBubbleBottom = dynamic(light: 0x1A1A17, dark: 0x2A2A27)
    #endif
    static let nexAgentTPS = dynamic(light: 0x17785E, dark: 0x4CC38A)
    static let nexAgentCache = dynamic(light: 0x2859DC, dark: 0x8FB6FF)
    static let nexAgentWarn = dynamic(light: 0x9A6A0A, dark: 0xFFC53D)
    static let nexAgentDanger = dynamic(light: 0xCE2D32, dark: 0xE5484D)

    // MARK: - Semantic Status Colors (dual light/dark)
    static let approval = dynamic(light: 0xB77D0C, dark: 0xFFC53D)
    static let approvalSoft = dynamic(light: 0xB77D0C, dark: 0xFFC53D, lightAlpha: 0.12, darkAlpha: 0.16)
    static let success = dynamic(light: 0x1A7E64, dark: 0x3DD68C)
    static let successSoft = dynamic(light: 0x1A7E64, dark: 0x3DD68C, lightAlpha: 0.12, darkAlpha: 0.16)
    static let deviceOnline = dynamic(light: 0x22C55E, dark: 0x4ADE80)
    static let danger = dynamic(light: 0xCE2D32, dark: 0xE5484D)
    static let offline = dynamic(light: 0x929088, dark: 0x6B6A63)
    /// Unread result indicator dot in Agent area (`--brand`).
    #if os(iOS)
    static let attentionDone = ink
    #else
    static let attentionDone = dynamic(light: 0x3569E8, dark: 0x5586FF)
    #endif

    // MARK: - Flat Stage & Overlay Glass Surfaces
    static let skyBase = canvas
    static let skyPearl = canvas
    static let skyBlue = canvas
    static let skyBlush = canvas
    static let skyMist = canvas
    static let swirl = Color.clear
    /// Translucent overlay surfaces (menus, popovers, toasts); sidebars and content panes stay opaque.
    static let glass = dynamic(light: 0xFFFFFF, dark: 0x1E1E1C, lightAlpha: 0.88, darkAlpha: 0.88)
    static let glassStrong = dynamic(light: 0xFFFFFF, dark: 0x1E1E1C, lightAlpha: 0.94, darkAlpha: 0.94)
    static let glassEdge = hairline
    static let wash = dynamic(light: 0x1A1A17, dark: 0xF0F0EC, lightAlpha: 0.045, darkAlpha: 0.05)
    static let shadowInk = dynamic(light: 0x1A1A17, dark: 0x000000)
    /// Recessed trough fill for segmented controls and search fields (`--trough`).
    static let trough = dynamic(light: 0x1A1A17, dark: 0x000000, lightAlpha: 0.035, darkAlpha: 0.22)
    /// Raised segmented thumb (`#ffffff` light / `#2a2a27` dark).
    static let thumb = dynamic(light: 0xFFFFFF, dark: 0x2A2A27)
    /// Raised selected sidebar row (`#ffffff` light / `#222220` dark).
    static let selectedRow = dynamic(light: 0xFFFFFF, dark: 0x222220)
    /// Hover highlight inside the warm-sand sidebar (`--lens`).
    static let hoverLens = dynamic(light: 0xFFFFFF, dark: 0xFFFFFF, lightAlpha: 0.62, darkAlpha: 0.05)
    /// Subtle hairline border on the light-mode sidebar hover lens (`motion.css:194`).
    static let hoverLensEdge = dynamic(light: 0x1A1A17, dark: 0xFFFFFF, lightAlpha: 0.06, darkAlpha: 0)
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

/// NexBot uses the light and dark app artwork. NexAgent keeps its green mark.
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
