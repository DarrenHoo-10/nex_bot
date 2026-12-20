import SwiftUI

// Disposable, account-free host for the production message renderer.
@main
struct RenderFixtureApp: App {
    var body: some Scene { WindowGroup { Text("Render fixture") } }
}

#if os(iOS)
/// Minimal stub so `Shared/AgentFileViewer.swift` compiles in `RenderiOS` without pulling in `AttachmentSupport.swift`.
struct OfficePreview: View {
    let url: URL
    var body: some View { EmptyView() }
}
#endif
