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
            .focused(focus)
            #if os(iOS)
            .font(Theme.font(14))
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
            .font(Theme.font(14.5))
            .lineLimit(1...6)
            .frame(minHeight: 24, alignment: .topLeading)
            .padding(.horizontal, 17).padding(.top, 14).padding(.bottom, 10)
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

    func body(content: Content) -> some View {
        #if os(iOS)
        let radius = ToneRadius.xl
        #else
        let radius: CGFloat = 18
        #endif
        let shape = RoundedRectangle(cornerRadius: radius, style: .continuous)
        let dark = scheme == .dark
        content
            .background(Theme.card, in: shape)
            .overlay(
                shape.strokeBorder(Theme.borderStrong, lineWidth: dark ? 0.75 : 1)
                    .allowsHitTesting(false)
            )
            .dictationComposerChrome(controller: dictation, accent: Theme.brand, cornerRadius: radius)
            .shadow(color: Theme.shadowInk.opacity(dark ? 0.44 : 0.06), radius: dark ? 14 : 10, y: dark ? 6 : 4)
            .shadow(color: Theme.shadowInk.opacity(dark ? 0.30 : 0.04), radius: 1.5, y: 1)
    }
}

struct ComposerAddIcon: View {
    @State private var hovering = false

    var body: some View {
        Image(systemName: "plus")
            #if os(iOS)
            .font(.system(size: 16, weight: .medium))
            .frame(width: 44, height: 44)
            #else
            .font(.system(size: 15, weight: .medium))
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
                shape.fill(active ? Theme.ink : Theme.ink.opacity(scheme == .dark ? 0.09 : 0.06))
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
                            .font(.system(size: dimension * 0.42, weight: .semibold))
                            .foregroundStyle(active ? Theme.onInk : Theme.muted.opacity(0.68))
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
                    Circle().stroke(Theme.nexAgentMuted.opacity(0.62), style: StrokeStyle(lineWidth: 1.35, dash: [2, 2.2]))
                }
            }
            .frame(width: 15, height: 15)
            if let share = fraction {
                Text("\(Int((share * 100).rounded()))%")
                    #if os(macOS)
                    .font(Theme.font(11.5, weight: .medium).monospacedDigit())
                    #else
                    .font(Theme.font(12, weight: .semibold).monospacedDigit())
                    #endif
                    .foregroundStyle(Theme.nexAgentInk)
            }
        }
        .padding(.horizontal, fraction == nil ? 0 : 8)
        .frame(minWidth: 32, height: 32)
        .background(open ? Theme.nexAgentSoft : (hovering ? Theme.wash : .clear), in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        #if os(macOS)
        .onHover { hovering = $0 }
        #endif
        .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
    }
}

#if os(macOS)
struct ComposerModelTriggerLabel: View {
    let title: String
    var effort: String? = nil
    var interactive = true
    var open = false
    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let highlighted = interactive && (open || hovering)
        HStack(spacing: 5) {
            Text(title)
                .font(Theme.font(13, weight: .medium))
                .foregroundStyle(Theme.nexAgentInk.opacity(interactive ? (highlighted ? 1 : 0.86) : 0.45))
                .lineLimit(1)
                .truncationMode(.tail)
            if let effort, !effort.isEmpty {
                Text(effort)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.nexAgentMuted.opacity(interactive ? 0.9 : 0.45))
                    .fixedSize()
            }
            if interactive {
                Image(systemName: "chevron.down")
                    .font(.system(size: 8.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentMuted.opacity(highlighted ? 0.95 : 0.72))
                    .fixedSize()
            }
        }
        .padding(.horizontal, 8)
        .frame(height: 32)
        .background(highlighted ? (open ? Theme.nexAgentSoft : Theme.wash) : .clear, in: shape)
        .contentShape(shape)
        .onHover { hovering = $0 }
    }
}
#endif
