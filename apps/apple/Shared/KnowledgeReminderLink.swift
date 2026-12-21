import SwiftUI
import NexClientKit

/// Fetch the current list only when opened. Old messages must never embed a snapshot of titles.
struct KnowledgeReminderLink: View {
    let workspace: WorkspaceStore
    var fromShelf = false
    @State private var presenting = false

    var body: some View {
        Button { presenting = true } label: {
            if fromShelf {
                HStack(spacing: 5) {
                    PlushAvatarBody(avatar: .apricot, state: .idle, size: 24, animated: false)
                        .accessibilityHidden(true)
                    Text("提醒")
                }
                .font(.subheadline.weight(.medium))
                .foregroundStyle(Theme.dynamic(light: 0x824407, dark: 0xFFC884))
                .padding(.leading, 9).padding(.trailing, 12).frame(height: 39)
                .background(Theme.dynamic(light: 0xFFF1DC, dark: 0x37291D), in: RoundedRectangle(cornerRadius: 11))
                .fixedSize().frame(minHeight: 44).contentShape(Rectangle())
                .accessibilityLabel("回顾与提醒")
            } else {
                Text("查看当前提醒").font(.subheadline)
                    .frame(maxWidth: .infinity, minHeight: 44).contentShape(Rectangle())
            }
        }
            .buttonStyle(.plain)
            .foregroundStyle(Theme.brand)
            .sheet(isPresented: $presenting) {
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        PlushAvatarBody(avatar: .apricot, state: .idle, size: 30, animated: false)
                            .accessibilityHidden(true)
                        Text("回顾与提醒").font(.headline)
                        Spacer()
                        Button("完成") { presenting = false }
                    }
                    ScrollView {
                        KnowledgeRemindersSection(workspace: workspace, active: presenting, showTopDivider: false)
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
