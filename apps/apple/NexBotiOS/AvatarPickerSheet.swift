import SwiftUI
import NexClientKit

struct AvatarPickerSheet: View {
    let workspace: WorkspaceStore
    let botID: String
    @Environment(\.dismiss) private var dismiss
    @Environment(ContactPreferences.self) private var preferences
    @State private var choice = AgentAppearance.plush(.blue)
    @State private var previewState = CompanionState.idle
    @State private var saving = false
    @State private var uploading = false
    @State private var loaded = false
    @State private var error: String?
    private var busy: Bool { saving || uploading }
    private var bot: Bot? { workspace.bot(botID) }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    Text("属于 \(bot?.name ?? "") 的形象").font(.title3.weight(.semibold))
                    previewPanel
                    RoleAvatarOptions(choice: $choice, onUploadingChange: { uploading = $0 })
                    SheetError(text: error)
                }
                .padding(16).frame(maxWidth: 620).frame(maxWidth: .infinity).disabled(saving)
            }
            .background(Theme.canvas.ignoresSafeArea())
            .navigationTitle("更换头像")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("取消") { dismiss() }.disabled(busy) }
                ToolbarItem(placement: .confirmationAction) {
                    Button(saving ? "保存中…" : "应用形象") { Task { await apply() } }.disabled(busy)
                }
            }
            .onAppear {
                guard !loaded, let bot else { return }
                loaded = true; choice = workspace.appearance(of: bot)
            }
            .debugCommand { command, arg in
                guard command == "avatar", !busy else { return }
                if arg.hasPrefix("state:"), let state = CompanionState(rawValue: String(arg.dropFirst(6))) { previewState = state }
                else if arg.hasPrefix("plush:"), let avatar = PlushAvatar(rawValue: String(arg.dropFirst(6))) { choice = .plush(avatar) }
                else if arg.hasPrefix("pick:"), let n = Int(arg.dropFirst(5)), PlushAvatar.allCases.indices.contains(n) { choice = .plush(PlushAvatar.allCases[n]) }
                else if arg == "apply" { Task { await apply() } }
                else if arg == "cancel" { dismiss() }
            }
        }
        .environment(workspace)
        .presentationDetents([.large])
        .presentationCornerRadius(IOSToneRadius.xl)
        .interactiveDismissDisabled(busy)
    }

    private func apply() async {
        guard !busy else { return }
        saving = true; error = nil
        let value = choice
        defer { saving = false }
        do { try await workspace.updateAppearance(botID: botID, value); dismiss() }
        catch { self.error = message(of: error) }
    }

    private var previewPanel: some View {
        RoleAvatarPreview(choice: choice, name: bot?.name ?? "", state: $previewState, animated: preferences.motionEnabled)
    }
}
