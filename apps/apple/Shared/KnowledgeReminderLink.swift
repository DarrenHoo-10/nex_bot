import SwiftUI
import NexClientKit

/// Fetch the current list only when opened. Old messages must never embed a snapshot of titles.
struct KnowledgeReminderLink: View {
    let workspace: WorkspaceStore
    var fromShelf = false
    @State private var presenting = false
    @State private var enterSettings = false
    @State private var enabled = false
    #if os(macOS)
    @Environment(UIState.self) private var ui
    #else
    @Environment(Navigation.self) private var nav
    #endif

    private func openSettings() {
        enterSettings = true
        presenting = false
    }

    private func didDismiss() {
        enabled = false
        guard enterSettings else { return }
        enterSettings = false
        #if os(macOS)
        ui.openSettings(.library)
        #else
        nav.openSettings(.library, direct: true)
        #endif
    }

    var body: some View {
        Button { presenting = true } label: {
            if fromShelf {
                HStack(spacing: 5) {
                    PlushAvatarBody(avatar: .apricot, state: .idle, size: 24, animated: false)
                        .accessibilityHidden(true)
                    Text("提醒")
                }
                .font(.subheadline.weight(.medium))
                .foregroundStyle(Theme.memoryAmberInk)
                .padding(.leading, 9).padding(.trailing, 12).frame(height: 39)
                .background(Theme.memoryAmber, in: RoundedRectangle(cornerRadius: 12))
                .fixedSize().frame(minHeight: 44).contentShape(Rectangle())
                .accessibilityLabel("回顾与提醒")
            } else {
                Text("查看当前提醒").font(.subheadline)
                    .frame(maxWidth: .infinity, minHeight: 44).contentShape(Rectangle())
            }
        }
            .buttonStyle(.plain)
            .foregroundStyle(Theme.brand)
            .sheet(isPresented: $presenting, onDismiss: didDismiss) {
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        PlushAvatarBody(avatar: .apricot, state: .idle, size: 30, animated: false)
                            .accessibilityHidden(true)
                        Text("回顾与提醒").font(.headline)
                        Spacer()
                        if enabled { LibrarySettingsButton(action: openSettings) }
                        Button("完成") { presenting = false }
                    }
                    ScrollView {
                        KnowledgeRemindersSection(workspace: workspace, enabled: $enabled, openSettings: openSettings)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.vertical, 4)
                    }
                }
                .padding(20)
                .privacySensitive()
                #if os(macOS)
                .frame(width: 500, height: 600)
                #endif
            }
    }
}

struct LibrarySettingsButton: View {
    var action: (() -> Void)? = nil
    #if os(macOS)
    @Environment(UIState.self) private var ui
    #else
    @Environment(Navigation.self) private var nav
    #endif

    var body: some View {
        Button {
            if let action { action(); return }
            #if os(macOS)
            ui.openSettings(.library)
            #else
            nav.openSettings(.library, direct: true)
            #endif
        } label: {
            Image(systemName: "gearshape").frame(width: 34, height: 44).contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityLabel("知识库设置").help("知识库设置")
    }
}
