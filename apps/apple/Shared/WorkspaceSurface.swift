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
extension View {
    /// MainView reserves the window title bar once, outside each page's header.
    func workspaceHeaderRow(leading: CGFloat = 18, trailing: CGFloat = 18) -> some View {
        frame(minHeight: 40)
            .padding(.leading, leading).padding(.trailing, trailing)
            .padding(.vertical, 8)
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
