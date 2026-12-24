import SwiftUI

/// Shared macOS and iOS palette, aligned with src/personal/plush.css.
enum Theme {
    // MARK: - Surfaces and text
    static let canvas = dynamic(light: 0xFFFFFF, dark: 0x161618)
    static let background = canvas
    static let sidebar = dynamic(light: 0xF5F6F8, dark: 0x111113)
    static let card = dynamic(light: 0xFFFFFF, dark: 0x1C1C1F)
    static let popover = dynamic(light: 0xFFFFFF, dark: 0x212124)
    static let inset = dynamic(light: 0xF2F3F5, dark: 0x222226)
    static let waitingInset = dynamic(light: 0xF2F3F5, dark: 0x26262B)
    static let secondary = inset
    static let sidebarAccent = dynamic(light: 0xE9EBEF, dark: 0x26262A)
    static let selectedRow = dynamic(light: 0xFFFFFF, dark: 0x222226)
    static let ink = dynamic(light: 0x131417, dark: 0xEDEDF0)
    static let foreground = ink
    static let onInk = dynamic(light: 0xFFFFFF, dark: 0x131417)
    static let muted = dynamic(light: 0x656A74, dark: 0x9A9CA4)
    static let border = dynamic(light: 0x000000, dark: 0xFFFFFF, lightAlpha: 0.08, darkAlpha: 0.08)
    static let borderStrong = dynamic(light: 0x000000, dark: 0xFFFFFF, lightAlpha: 0.13, darkAlpha: 0.14)
    static let hairline = border
    static let progressTrack = dynamic(light: 0x000000, dark: 0xFFFFFF, lightAlpha: 0.08, darkAlpha: 0.10)

    // MARK: - Brand and messages
    static let brand = dynamic(light: 0x3569E8, dark: 0x5B8CFF)
    static let identityAccent = brand
    static let brandInk = dynamic(light: 0x2A5BD7, dark: 0x8FB0FF)
    static let brandSoft = dynamic(light: 0xEDF2FE, dark: 0x1F2A45)
    static let brandRing = dynamic(light: 0x3569E8, dark: 0x5B8CFF, lightAlpha: 0.35, darkAlpha: 0.45)
    static let primary = dynamic(light: 0x3569E8, dark: 0x3A6CF0)
    static let primaryHover = dynamic(light: 0x2A5BD7, dark: 0x4A7CF5)
    static let primaryForeground = Color.white
    static let userBubble = brandSoft
    static let onUserBubble = ink
    static let assistantBubble = inset
    static let chatUser = userBubble
    static let userBubbleTop = userBubble
    static let userBubbleBottom = userBubble

    // MARK: - Status
    static let approval = dynamic(light: 0xA96A00, dark: 0xF2B54A)
    static let success = dynamic(light: 0x12805C, dark: 0x3CCF91)
    static let onSuccess = onInk
    static let danger = dynamic(light: 0xD1293D, dark: 0xFF6B78)
    static let onDanger = onInk
    static let approvalSoft = inset
    static let successSoft = inset
    static let deviceOnline = success
    static let offline = muted
    static let done = brand
    static let onDone = primaryForeground
    static let attentionDone = brand

    // MARK: - NexAgent
    static let nexAgentNav = sidebar
    static let nexAgentCanvas = canvas
    static let nexAgentSurface = card
    static let nexAgentInset = inset
    static let nexAgentSelected = dynamic(light: 0xEBEDF1, dark: 0x26262A)
    static let nexAgentInk = ink
    static let nexAgentMuted = muted
    static let nexAgentBorder = border
    static let nexAgentBorderStrong = borderStrong
    static let nexAgentAccent = brand
    static let nexAgentSolid = primary
    static let nexAgentSoft = brandSoft
    static let nexAgentRing = brandRing
    static let nexAgentUserBubble = userBubble
    static let nexAgentUserBubbleBorder = Color.clear
    static let nexAgentBubbleTop = userBubble
    static let nexAgentBubbleBottom = userBubble
    static let nexAgentTPS = success
    static let nexAgentCache = brandInk
    static let nexAgentWarn = approval
    static let nexAgentDanger = danger

    // MARK: - Stage and overlays
    static let atmosphereBase = canvas
    static let atmosphereBlue = canvas
    static let atmosphereBlush = canvas
    static let atmosphereLight = canvas
    static let skyBase = canvas
    static let skyPearl = canvas
    static let skyBlue = canvas
    static let skyBlush = canvas
    static let skyMist = canvas
    static let swirl = Color.clear
    static let glass = popover
    static let glassStrong = popover
    static let glassEdge = hairline
    static let wash = ink.opacity(0.04)
    static let shadowInk = dynamic(light: 0x131417, dark: 0x000000)
    static let trough = dynamic(light: 0xEEF0F3, dark: 0x26262A)
    static let thumb = dynamic(light: 0xFFFFFF, dark: 0x26262A)
    static let hoverLens = wash
    static let hoverLensEdge = Color.clear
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

extension View {
    func primaryProminentButton() -> some View {
        buttonStyle(.borderedProminent)
            .tint(Theme.primary)
            .foregroundStyle(Theme.primaryForeground)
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

/// NexBot is the blue plush and NexAgent the green one, both without a tile.
struct BrandMark: View {
    var size: CGFloat = 28
    var agent: Bool = false
    var body: some View {
        Group {
            if agent {
                PlushAvatarBody(avatar: .green, state: .idle, size: size, animated: false)
            } else {
                Image("NexBotMark")
                    .resizable()
                    .scaledToFit()
                    .frame(width: size, height: size)
            }
        }
        .accessibilityHidden(true)
    }
}
