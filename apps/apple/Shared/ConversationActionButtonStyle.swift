import SwiftUI

extension View {
    /// Tactile press feedback on macOS (0.96 scale, or opacity fade under Reduce Motion).
    func plainActionFeedback() -> some View {
        #if os(macOS)
        buttonStyle(TonePressStyle(.button)).focusEffectDisabled()
        #else
        buttonStyle(.plain)
        #endif
    }
}

struct ConversationActionButtonStyle: ButtonStyle {
    enum Tone { case light, dark, ink }
    enum Size { case regular, compact }

    let tone: Tone
    let size: Size
    @Environment(\.isEnabled) private var enabled
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    init(tone: Tone = .light, size: Size = .regular) {
        self.tone = tone
        self.size = size
    }

    func makeBody(configuration: Configuration) -> some View {
        let compact = size == .compact
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let pressed = configuration.isPressed && enabled
        let background: Color = switch tone {
        case .ink: Theme.primary
        case .light: pressed ? Theme.wash : .clear
        case .dark: pressed ? Theme.wash : .clear
        }
        let foreground: Color = switch tone {
        case .ink: Theme.primaryForeground
        case .light: Theme.foreground
        case .dark: pressed ? Theme.foreground : Theme.muted
        }
        configuration.label
            .font(Theme.font(compact ? 13 : 13.5, weight: tone == .ink ? .semibold : .medium))
            .lineLimit(1).minimumScaleFactor(0.8)
            .foregroundStyle(foreground)
            .padding(.horizontal, tone == .ink ? 14 : 12)
            .frame(minWidth: compact ? 52 : 68, minHeight: 32)
            .background(background, in: shape)
            #if os(iOS)
            .frame(minHeight: 44)
            #endif
            .contentShape(shape)
            .scaleEffect(!reduceMotion && pressed ? TonePressTarget.button.scale : 1)
            .opacity(enabled ? (reduceMotion && pressed ? 0.82 : 1) : 0.45)
            .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: pressed)
    }
}
