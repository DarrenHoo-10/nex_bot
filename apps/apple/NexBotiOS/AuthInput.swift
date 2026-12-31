import SwiftUI
import UIKit

/// Keep the same first responder while sending or revealing a password. Reject
/// edits before UIKit displays them, and repair IME / AutoFill edits that bypass
/// shouldChangeCharactersIn on the actual text field as well as the binding.
struct AuthInput: UIViewRepresentable {
    let prompt: String
    let label: String
    @Binding var text: String
    @Binding var focused: Bool
    let frozen: Bool
    let type: UITextContentType
    var keyboard: UIKeyboardType = .default
    var secure = false
    var returnKey: UIReturnKeyType = .go
    let submit: () -> Void

    /// Commit the active UIKit text field before a SwiftUI button reads its binding.
    /// This keeps a marked IME composition from being submitted one keystroke behind.
    @MainActor static func commitFirstResponder() {
        guard
            let scene = UIApplication.shared.connectedScenes
                .compactMap({ $0 as? UIWindowScene })
                .first(where: { $0.activationState == .foregroundActive }),
            let window = scene.windows.first(where: \.isKeyWindow),
            let input = firstResponder(in: window) as? UITextField
        else { return }
        input.unmarkText()
        input.sendActions(for: .editingChanged)
    }

    @MainActor private static func firstResponder(in view: UIView) -> UIView? {
        if view.isFirstResponder { return view }
        for child in view.subviews {
            if let responder = firstResponder(in: child) { return responder }
        }
        return nil
    }

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeUIView(context: Context) -> UITextField {
        let input = UITextField()
        input.delegate = context.coordinator
        input.addTarget(context.coordinator, action: #selector(Coordinator.changed), for: .editingChanged)
        input.font = .preferredFont(forTextStyle: .body)
        input.adjustsFontForContentSizeCategory = true
        input.autocorrectionType = .no
        input.autocapitalizationType = .none
        input.spellCheckingType = .no
        input.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        input.setContentHuggingPriority(.defaultLow, for: .horizontal)
        return input
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: UITextField, context: Context) -> CGSize? {
        guard let width = proposal.width, width.isFinite else { return nil }
        return CGSize(width: width, height: max(44, uiView.intrinsicContentSize.height))
    }

    func updateUIView(_ input: UITextField, context: Context) {
        let coordinator = context.coordinator
        coordinator.field = self
        input.placeholder = prompt
        input.accessibilityLabel = label
        if input.textContentType != type { input.textContentType = type }
        if input.keyboardType != keyboard { input.keyboardType = keyboard }
        if input.returnKeyType != returnKey { input.returnKeyType = returnKey }
        if input.isSecureTextEntry != secure {
            let selection = input.selectedTextRange
            input.isSecureTextEntry = secure
            input.text = text
            input.selectedTextRange = selection
        }
        // Even while frozen, leave an active IME composition alone. Once it is
        // committed, changed(_:) restores the frozen binding value as needed.
        if input.markedTextRange == nil, input.text != text { input.text = text }
        if focused != input.isFirstResponder {
            DispatchQueue.main.async { [weak input, weak coordinator] in
                guard let input, input.window != nil, let field = coordinator?.field else { return }
                if field.focused {
                    input.becomeFirstResponder()
                } else if input.isFirstResponder {
                    input.resignFirstResponder()
                }
            }
        }
    }

    @MainActor final class Coordinator: NSObject, UITextFieldDelegate {
        var field: AuthInput
        private var selectedSuggestion = false

        init(_ field: AuthInput) { self.field = field }

        func textFieldShouldBeginEditing(_ input: UITextField) -> Bool { !field.frozen }

        func textFieldDidBeginEditing(_ input: UITextField) {
            field.focused = true
            if field.type == .nickname, !selectedSuggestion, !field.text.isEmpty {
                selectedSuggestion = true
                input.selectAll(nil)
            }
        }

        func textFieldDidEndEditing(_ input: UITextField) {
            if field.focused { field.focused = false }
        }

        func textField(_ input: UITextField, shouldChangeCharactersIn range: NSRange, replacementString: String) -> Bool {
            !field.frozen
        }

        @objc func changed(_ input: UITextField) {
            // Keep the IME's marked composition in UIKit until it is committed.
            // The binding must never overwrite the visible composition while it is marked.
            guard input.markedTextRange == nil else { return }
            if !field.frozen { field.text = input.text ?? "" }
            if input.text != field.text { input.text = field.text }
        }

        func textFieldShouldReturn(_ input: UITextField) -> Bool {
            guard !field.frozen else { return false }
            input.unmarkText()
            field.text = input.text ?? ""
            field.submit()
            return false
        }
    }
}

extension Binding {
    func authFocus<Field: Equatable & Sendable>(_ id: Field) -> Binding<Bool> where Value == Field? {
        Binding<Bool>(get: { wrappedValue == id }, set: { active in
            if active { wrappedValue = id }
            else if wrappedValue == id { wrappedValue = nil }
        })
    }
}

private struct AuthShake: GeometryEffect {
    var animatableData: CGFloat

    func effectValue(size: CGSize) -> ProjectionTransform {
        let x = -7 * sin(4 * .pi * animatableData) * (1 - animatableData)
        return ProjectionTransform(CGAffineTransform(translationX: x, y: 0))
    }
}

extension View {
    func authShake(_ shake: Bool) -> some View {
        modifier(AuthShake(animatableData: shake ? 1 : 0))
            .animation(shake ? .linear(duration: 0.34) : nil, value: shake)
    }
}
