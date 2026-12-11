import SwiftUI

extension View {
    func messageComposerSurface(focused: Bool, dictation: DictationController) -> some View {
        modifier(MessageComposerSurface(focused: focused, dictation: dictation))
    }
}

private struct MessageComposerSurface: ViewModifier {
    let focused: Bool
    @ObservedObject var dictation: DictationController

    func body(content: Content) -> some View {
        let showFocus = focused && !dictation.isActive
        let border = RoundedRectangle(cornerRadius: 18, style: .continuous)
        content
            .background(Theme.nexAgentSurface, in: border)
            .overlay(
                border.strokeBorder(showFocus ? Theme.nexAgentAccent.opacity(0.65) : Theme.nexAgentBorderStrong, lineWidth: 1)
                    .allowsHitTesting(false)
            )
            .dictationComposerChrome(controller: dictation, accent: Theme.nexAgentAccent, cornerRadius: 18)
            .shadow(color: Theme.shadowInk.opacity(showFocus ? 0.06 : 0.035), radius: showFocus ? 8 : 5, y: 2)
    }
}

struct ComposerContextIndicator: View {
    let fraction: Double?
    let tint: Color
    let open: Bool

    var body: some View {
        HStack(spacing: 4) {
            ZStack {
                if let share = fraction {
                    Circle().stroke(Theme.nexAgentBorder, lineWidth: 2.2)
                    Circle().trim(from: 0, to: max(0.04, share))
                        .stroke(tint, style: StrokeStyle(lineWidth: 2.2, lineCap: .round))
                        .rotationEffect(.degrees(-90))
                } else {
                    Circle().stroke(Theme.nexAgentMuted, style: StrokeStyle(lineWidth: 1.4, dash: [2, 2]))
                }
            }
            .frame(width: 15, height: 15)
            if let share = fraction {
                Text("\(Int((share * 100).rounded()))%")
                    .font(.system(size: 11.5, weight: .semibold).monospacedDigit())
                    .foregroundStyle(Theme.nexAgentInk)
            }
        }
        .padding(.horizontal, 6).padding(.vertical, 4)
        .background(open ? Theme.nexAgentSoft : Color.clear, in: RoundedRectangle(cornerRadius: 8))
        .contentShape(Rectangle())
    }
}
