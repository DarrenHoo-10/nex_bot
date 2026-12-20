import SwiftUI
import NexClientKit

/// Knowledge library preferences in Settings → 长期记忆 (ported from `src/personal/LibraryPreferences.tsx`):
/// the library has no settings or appearance toggle of its own and follows the app's appearance.
/// Reading font size and width live in `@AppStorage`; background chapter composing is a Core option.
struct LibraryPreferencesSection: View {
    let workspace: WorkspaceStore
    var active = true

    @AppStorage("nexbot.library.font") private var font = 16
    @AppStorage("nexbot.library.wide") private var wide = false
    @State private var shelfState: ShelfState = .loading
    @State private var saving = false
    @State private var error = ""
    @State private var generation = 0

    private enum ShelfState: Equatable {
        case loading
        case unavailable
        case loaded(enabled: Bool, composeEnabled: Bool)
    }

    private var scope: String {
        "\(active)|\(workspace.connection == .connected)|\(workspace.state?.sync.coreId ?? "")|\(workspace.state?.sync.bootId ?? "")|\(workspace.state?.sync.privacyEpoch ?? 0)"
    }

    private var fontSelection: Binding<Int> {
        Binding(
            get: { [15, 16, 18].contains(font) ? font : 16 },
            set: { font = $0 }
        )
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("知识库").font(.subheadline.weight(.semibold))
            HStack(spacing: 12) {
                Text("正文字号").font(.subheadline)
                Spacer(minLength: 12)
                Picker("正文字号", selection: fontSelection) {
                    Text("小").tag(15)
                    Text("标准").tag(16)
                    Text("大").tag(18)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .frame(maxWidth: 180)
            }
            Divider()
            HStack(spacing: 12) {
                Text("正文宽度").font(.subheadline)
                Spacer(minLength: 12)
                Picker("正文宽度", selection: $wide) {
                    Text("标准").tag(false)
                    Text("宽版").tag(true)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .frame(maxWidth: 140)
            }
            if shelfState != .unavailable {
                Divider()
                let loaded: (enabled: Bool, composeEnabled: Bool)? = {
                    if case .loaded(let enabled, let composeEnabled) = shelfState {
                        return (enabled, composeEnabled)
                    }
                    return nil
                }()
                Toggle(isOn: Binding(
                    get: { loaded?.composeEnabled ?? false },
                    set: { saveComposition($0) }
                )) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("后台整理章节").font(.subheadline.weight(.semibold))
                        Text("会额外调用记忆模型。").font(.caption).foregroundStyle(Theme.muted)
                    }
                }
                .toggleStyle(.switch)
                .tint(Theme.brand)
                .disabled(loaded == nil || saving || (loaded?.enabled == false && loaded?.composeEnabled == false))
            }
            if !error.isEmpty {
                Text(error).font(.caption).foregroundStyle(Theme.danger).textSelection(.enabled)
            }
        }
        .task(id: scope) {
            generation += 1
            shelfState = .loading
            error = ""
            guard active, workspace.connection == .connected else { return }
            let mine = generation
            do {
                let shelf = try await workspace.memoryShelf()
                guard !Task.isCancelled, generation == mine else { return }
                shelfState = .loaded(enabled: shelf.enabled, composeEnabled: shelf.composeEnabled)
            } catch {
                guard !Task.isCancelled, generation == mine else { return }
                shelfState = .unavailable
            }
        }
    }

    private func saveComposition(_ composeEnabled: Bool) {
        guard active, !saving, case .loaded(let enabled, _) = shelfState else { return }
        let mine = generation
        saving = true
        error = ""
        Task {
            defer { saving = false }
            do {
                try await workspace.setLibraryComposition(enabled: composeEnabled)
                guard generation == mine else { return }
                shelfState = .loaded(enabled: enabled, composeEnabled: composeEnabled)
            } catch {
                guard generation == mine else { return }
                let msg = CoreError.wrap(error).message
                self.error = msg.isEmpty ? "设置保存失败" : msg
            }
        }
    }
}
