import SwiftUI
import NexClientKit

struct SummaryModelSection: View {
    let workspace: WorkspaceStore
    var active = true
    var body: some View { TranslationModelSection(workspace: workspace, active: active, summary: true) }
}
