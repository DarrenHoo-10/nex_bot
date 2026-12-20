import SwiftUI
import NexClientKit

struct SettingsMemoryView: View {
    let workspace: WorkspaceStore
    @Environment(Navigation.self) private var nav

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            PageHeading(title: "长期记忆")
            MemorySettingsSection(workspace: workspace, onConfigure: { nav.openSettings(.model) })
                .padding(14).cardStyle()
            LibraryPreferencesSection(workspace: workspace)
                .padding(14).cardStyle()
            CoreMemorySection(workspace: workspace)
        }
    }
}
