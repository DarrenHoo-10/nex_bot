import SwiftUI
#if os(iOS)
import UIKit
#endif

/// A narrow iPad window still uses the iPad navigation bar and composer.
@MainActor enum AgentSessionLayout {
    #if os(iOS)
    static let isPhone = UIDevice.current.userInterfaceIdiom == .phone
    static var initialBottomSafeInset: CGFloat {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        let window = scenes.first(where: { $0.activationState == .foregroundActive })?.keyWindow
            ?? scenes.compactMap(\.keyWindow).first
        return (window?.safeAreaInsets.bottom ?? 0).rounded()
    }
    #else
    static let isPhone = false
    #endif
}

#if os(iOS)
struct AgentPhoneSessionHeader: View {
    let title: String
    let status: String?
    let terminalVisible: Bool
    let terminalAvailable: Bool
    let teamLabel: String?
    let teamOpen: Bool
    let workspaceOpen: Bool
    let openSessions: () -> Void
    let selectTerminal: (Bool) -> Void
    let toggleTeam: () -> Void
    let toggleWorkspace: () -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        HStack(spacing: 2) {
            Button { dismiss() } label: {
                Image(systemName: "arrow.left")
                    .font(.system(size: 17, weight: .medium))
                    .frame(width: 44, height: 44)
            }
            .chatPress(.icon)
            .accessibilityLabel("返回")

            Button(action: openSessions) {
                Text(title)
                    .font(Theme.font(16, weight: .semibold))
                    .lineLimit(1).truncationMode(.tail)
                    .foregroundStyle(Theme.nexAgentInk)
                    .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                    .contentShape(Rectangle())
            }
            .chatPress(.button)
            .accessibilityValue(status ?? "")
            .accessibilityHint("切换同一项目的会话")
            .padding(.horizontal, 4)

            if terminalAvailable {
                HStack(spacing: 0) {
                    segment(terminal: false)
                    segment(terminal: true)
                }
                .background { Capsule().fill(Theme.trough).frame(height: 34) }
                .chatFeedback(.selection, trigger: terminalVisible)
            }
            if let teamLabel {
                Button(action: toggleTeam) {
                    LucideIcon(glyph: .network, size: 18)
                        .foregroundStyle(teamOpen ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                        .frame(width: 44, height: 44)
                }
                .chatPress(.icon)
                .accessibilityLabel(teamLabel)
                .accessibilityAddTraits(teamOpen ? .isSelected : [])
            }
            Button(action: toggleWorkspace) {
                LucideIcon(glyph: .gitBranch, size: 18)
                    .foregroundStyle(workspaceOpen ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                    .frame(width: 44, height: 44)
            }
            .chatPress(.icon)
            .accessibilityLabel("Git 工作区")
            .accessibilityAddTraits(workspaceOpen ? .isSelected : [])
        }
        .padding(.horizontal, 6).padding(.vertical, 6)
        .foregroundStyle(Theme.nexAgentMuted)
        .background(Theme.nexAgentCanvas)
        .background { SessionBackSwipe().allowsHitTesting(false) }
        .overlay(alignment: .bottom) { Divider() }
    }

    // Keep the icon track compact with a full 44-point touch target for each segment.
    private func segment(terminal: Bool) -> some View {
        let selected = terminal == terminalVisible
        return Button {
            if !selected { selectTerminal(terminal) }
        } label: {
            Image(systemName: terminal ? "terminal" : "bubble.left")
                .font(.system(size: 15, weight: .medium))
                .foregroundStyle(selected ? Theme.nexAgentInk : Theme.nexAgentMuted)
                .frame(width: 40, height: 30)
                .background(selected ? Theme.thumb : .clear, in: Capsule())
        }
        .chatPress(.icon)
        .accessibilityLabel(terminal ? "远程终端" : "对话")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// Keep UIKit's interactive edge swipe when the custom header hides the navigation bar.
/// Restore the stack's delegate when a different screen takes over, including execution details.
private struct SessionBackSwipe: UIViewControllerRepresentable {
    func makeUIViewController(context: Context) -> Host { Host() }
    func updateUIViewController(_ controller: Host, context: Context) {}
    static func dismantleUIViewController(_ controller: Host, coordinator: ()) { controller.restore() }

    final class Host: UIViewController, UIGestureRecognizerDelegate {
        private weak var gesture: UIGestureRecognizer?
        private weak var originalDelegate: (any UIGestureRecognizerDelegate)?
        private var wasEnabled = false

        override func viewDidAppear(_ animated: Bool) {
            super.viewDidAppear(animated)
            guard let nav = navigationController, nav.viewControllers.count > 1,
                  let pop = nav.interactivePopGestureRecognizer, pop.delegate !== self else { return }
            gesture = pop
            originalDelegate = pop.delegate
            wasEnabled = pop.isEnabled
            pop.delegate = self
            pop.isEnabled = true
        }

        func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
            guard let nav = navigationController else { return false }
            return nav.viewControllers.count > 1 && nav.transitionCoordinator == nil && nav.presentedViewController == nil
        }

        override func viewWillDisappear(_ animated: Bool) {
            super.viewWillDisappear(animated)
            restore()
        }

        func restore() {
            guard let gesture, gesture.delegate === self else { return }
            gesture.delegate = originalDelegate
            if gesture.state == .possible { gesture.isEnabled = wasEnabled }
            self.gesture = nil
        }
    }
}
#endif
