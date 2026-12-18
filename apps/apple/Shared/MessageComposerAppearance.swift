import SwiftUI
#if os(iOS)
import UIKit
#endif

/// Keep SwiftUI's native field, undo stack, selection and marked text. Only consult
/// the active input before interpreting a draft change as a paste or command.
@MainActor final class ComposerInput {
    #if os(iOS)
    fileprivate weak var responder: UIResponder?
    var composing: Bool {
        guard let responder, responder.isFirstResponder else { return false }
        return (responder as? any UITextInput)?.markedTextRange != nil
    }
    #else
    var composing: Bool { false }
    #endif
}

struct ChatComposerField: View {
    let prompt: String
    @Binding var text: String
    let focus: FocusState<Bool>.Binding
    let input: ComposerInput

    var body: some View {
        TextField(prompt, text: $text, axis: .vertical)
            .textFieldStyle(.plain)
            .font(Theme.font(14))
            .focused(focus)
            #if os(iOS)
            // The vertical field scrolls its own text past line six. Keep room
            // for the idle dictation overlay without forcing two lines of text.
            .lineLimit(1...6)
            .frame(minHeight: 24, alignment: .leading)
            .padding(.horizontal, 14).padding(.vertical, 10)
            .layoutPriority(1)
            .onReceive(NotificationCenter.default.publisher(for: UITextView.textDidBeginEditingNotification)) { note in
                input.responder = note.object as? UITextView
            }
            .onReceive(NotificationCenter.default.publisher(for: UITextField.textDidBeginEditingNotification)) { note in
                input.responder = note.object as? UITextField
            }
            #else
            .lineLimit(2...6)
            .frame(minHeight: 34, alignment: .topLeading)
            .padding(.horizontal, 14).padding(.top, 10).padding(.bottom, 2)
            #endif
    }
}

extension View {
    func messageComposerSurface(focused: Bool, dictation: DictationController) -> some View {
        modifier(MessageComposerSurface(focused: focused, dictation: dictation))
    }
}

private struct MessageComposerSurface: ViewModifier {
    let focused: Bool
    @ObservedObject var dictation: DictationController
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.xl, style: .continuous)
        let dark = scheme == .dark
        content
            .background(Theme.card, in: shape)
            .overlay(
                shape.strokeBorder(focused ? Theme.borderStrong : Theme.hairline, lineWidth: 0.5)
                    .allowsHitTesting(false)
            )
            .overlay(
                shape.stroke(focused ? Theme.wash : .clear, lineWidth: 3.5)
                    .allowsHitTesting(false)
            )
            .dictationComposerChrome(controller: dictation, accent: Theme.brand, cornerRadius: ToneRadius.xl)
            .shadow(color: Theme.shadowInk.opacity(dark ? 0.42 : 0.08), radius: 14, y: 6)
            .shadow(color: Theme.shadowInk.opacity(dark ? 0.28 : 0.04), radius: 1.5, y: 1)
            .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: focused)
    }
}

struct ComposerAddIcon: View {
    @State private var hovering = false

    var body: some View {
        Image(systemName: "plus")
            .font(.system(size: 16, weight: .medium))
            #if os(iOS)
            .frame(width: 44, height: 44)
            #else
            .frame(width: 32, height: 32)
            .background(hovering ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
            .onHover { hovering = $0 }
            #endif
            .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
    }
}

/// Three-state morphing send/stop button matching `src/personal/composer.css` (32pt macOS / 34pt iOS, 10pt radius):
/// disabled (quiet grey), ready (ink + upward arrow), stop (ink + rounded square).
struct ComposerSendButton: View {
    enum Mode: Equatable { case disabled, ready, stop }
    let mode: Mode
    var helpText: String? = nil
    var accessibilityLabelText: String? = nil
    var size: CGFloat? = nil
    let action: () -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.colorScheme) private var scheme

    private var dimension: CGFloat {
        if let size { return size }
        #if os(iOS)
        return 34
        #else
        return 32
        #endif
    }

    private var resolvedLabel: String {
        if let accessibilityLabelText { return accessibilityLabelText }
        return mode == .stop ? "停止" : "发送"
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let active = mode != .disabled
        Button(action: action) {
            ZStack {
                shape.fill(active ? Theme.ink : Theme.secondary)
                if active && scheme != .dark {
                    shape.strokeBorder(Color.white.opacity(0.14), lineWidth: 0.5)
                }
                Group {
                    if mode == .stop {
                        RoundedRectangle(cornerRadius: 2.5, style: .continuous)
                            .fill(Theme.onInk)
                            .frame(width: dimension * 0.31, height: dimension * 0.31)
                            .transition(reduceMotion ? .opacity : .scale(scale: 0.6).combined(with: .opacity))
                    } else {
                        Image(systemName: "arrow.up")
                            .font(.system(size: dimension * 0.44, weight: .semibold))
                            .foregroundStyle(active ? Theme.onInk : Theme.muted)
                            .transition(reduceMotion ? .opacity : .scale(scale: 0.6).combined(with: .opacity))
                    }
                }
            }
            .frame(width: dimension, height: dimension)
            .shadow(color: active ? Theme.shadowInk.opacity(scheme == .dark ? 0.32 : 0.12) : .clear, radius: 1.5, y: 1)
            .contentShape(shape)
            .chatHitTarget()
            .animation(reduceMotion ? .linear(duration: 0.12) : .timingCurve(0.22, 1.08, 0.36, 1, duration: 0.26), value: mode)
        }
        .buttonStyle(TonePressStyle(.icon))
        .disabled(mode == .disabled)
        .help(helpText ?? resolvedLabel)
        .accessibilityLabel(resolvedLabel)
    }
}

struct ComposerContextIndicator: View {
    let fraction: Double?
    let tint: Color
    let open: Bool
    @State private var hovering = false

    var body: some View {
        HStack(spacing: 4) {
            ZStack {
                if let share = fraction {
                    Circle().stroke(Theme.nexAgentBorder, lineWidth: 2.2)
                    Circle().trim(from: 0, to: min(1, max(0.04, share)))
                        .stroke(tint, style: StrokeStyle(lineWidth: 2.2, lineCap: .round))
                        .rotationEffect(.degrees(-90))
                } else {
                    Circle().stroke(Theme.nexAgentMuted, style: StrokeStyle(lineWidth: 1.4, dash: [2, 2]))
                }
            }
            .frame(width: 15, height: 15)
            if let share = fraction {
                Text("\(Int((share * 100).rounded()))%")
                    .font(Theme.font(12, weight: .semibold).monospacedDigit())
                    .foregroundStyle(Theme.nexAgentInk)
            }
        }
        .padding(.horizontal, 7)
        .frame(height: 32)
        .background(open || hovering ? Theme.wash : Color.clear, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        #if os(macOS)
        .onHover { hovering = $0 }
        #endif
        .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
    }
}
