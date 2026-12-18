import SwiftUI

/// Shared alignment for the NexBot and NexAgent directories.
enum WorkspaceDirectory {
    #if os(macOS)
    static let inset: CGFloat = 10
    static let actionHeight: CGFloat = 36
    static let navigationHeight: CGFloat = 40
    #else
    static let inset: CGFloat = 16
    static let actionHeight: CGFloat = 44
    static let navigationHeight: CGFloat = 48
    #endif
    static let gap: CGFloat = 6
    static let labelHeight: CGFloat = 32
    static let labelInset: CGFloat = 10
}

#if os(macOS)
struct MacRailExpandAction: @unchecked Sendable {
    let hasBadge: Bool
    let isAgentBadge: Bool
    let open: @MainActor () -> Void
}

private struct MacRailExpandKey: EnvironmentKey {
    static let defaultValue: MacRailExpandAction? = nil
}

extension EnvironmentValues {
    var macRailExpand: MacRailExpandAction? {
        get { self[MacRailExpandKey.self] }
        set { self[MacRailExpandKey.self] = newValue }
    }
}

struct MacRailExpandButton: View {
    let action: MacRailExpandAction
    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        Button(action: action.open) {
            ZStack(alignment: .topTrailing) {
                Image(systemName: "sidebar.left")
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(hovering ? Theme.foreground : Theme.muted)
                    .frame(width: 32, height: 32)
                if action.hasBadge {
                    Circle()
                        .fill(action.isAgentBadge ? Theme.nexAgentAccent : Theme.brand)
                        .frame(width: 6, height: 6)
                        .overlay(Circle().stroke(Theme.card, lineWidth: 1.5))
                        .offset(x: -5, y: 5)
                }
            }
            .background(hovering ? Theme.wash : .clear, in: shape)
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .help("展开左栏 (⌘B)")
        .accessibilityLabel("展开左栏")
        .accessibilityIdentifier("rail-toggle")
    }
}

private struct WorkspaceHeaderRowModifier: ViewModifier {
    let leading: CGFloat
    let trailing: CGFloat
    @Environment(\.macRailExpand) private var railExpand

    func body(content: Content) -> some View {
        HStack(spacing: 8) {
            if leading > 0, let railExpand {
                MacRailExpandButton(action: railExpand)
            }
            content
        }
        .frame(minHeight: 40)
        .padding(.leading, leading).padding(.trailing, trailing)
        .padding(.vertical, 8)
    }
}

extension View {
    /// MainView reserves the window title bar once, outside each page's header.
    func workspaceHeaderRow(leading: CGFloat = 18, trailing: CGFloat = 18) -> some View {
        modifier(WorkspaceHeaderRowModifier(leading: leading, trailing: trailing))
    }
}
#endif

/// Flat, opaque Tone surfaces behind NexBot, NexAgent, sidebars and login (no atmosphere gradients).
struct WorkspaceSurface: View {
    enum Kind { case stage, sidebar, reading, nexAgent, login }
    var kind: Kind

    var body: some View {
        Group {
            switch kind {
            case .nexAgent: Theme.nexAgentCanvas
            case .sidebar: Theme.sidebar
            case .stage, .reading, .login: Theme.canvas
            }
        }
        .ignoresSafeArea()
        .allowsHitTesting(false)
    }
}
