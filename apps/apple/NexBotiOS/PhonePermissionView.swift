import SwiftUI
import NexClientKit

struct PhonePermissionView: View {
    let content: PermissionContent
    let reason: String?
    let limit: CGFloat
    let inConversation: Bool
    let deny: () -> Void
    let allow: () -> Void
    let open: () -> Void
    @State private var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let command = content.command {
                WaitingDetail(text: command, limit: limit)
            } else if !content.diffs.isEmpty {
                ViewThatFits(in: .vertical) {
                    changes.fixedSize(horizontal: false, vertical: true)
                    ScrollView { changes }.frame(height: limit)
                }
                .frame(maxHeight: limit)
            } else if let raw = content.raw {
                WaitingDetail(text: raw, limit: limit)
            } else if !content.fields.isEmpty {
                WaitingDetail(text: content.fields.joined(separator: "\n"), limit: limit)
            }

            VStack(alignment: .leading, spacing: 4) {
                if let directory = content.directory {
                    Text("目录 \(directory)").lineLimit(1).truncationMode(.middle)
                        .accessibilityLabel("目录 \(directory)")
                }
                ForEach(content.notes, id: \.self) { Text(verbatim: $0) }
                if let reason, !reason.isEmpty, !content.notes.contains(reason) { Text(verbatim: reason) }
                ForEach(content.grants, id: \.self) { Text(verbatim: $0).foregroundStyle(Theme.approval) }
                if content.incomplete {
                    Text(content.raw == nil ? "未收到完整内容" : "内容太长，这里只显示了开头")
                        .foregroundStyle(Theme.approval)
                }
            }
            .font(Theme.font(12)).foregroundStyle(Theme.muted)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.top, 6)

            if let other = content.otherArguments {
                Button { expanded.toggle() } label: {
                    Text(expanded ? "收起其他参数" : "其他参数")
                        .frame(minHeight: 44).contentShape(Rectangle())
                }
                .buttonStyle(.plain).font(Theme.font(13)).foregroundStyle(Theme.muted)
                if expanded { WaitingDetail(text: other, limit: limit) }
            }
            if content.canAllow(inConversation: inConversation) {
                WaitingDecisionButtons(deny: deny, allow: allow)
            } else if !inConversation {
                WaitingDecisionButtons(deny: deny, allow: open, primaryTitle: "打开会话")
            } else {
                Button("拒绝", action: deny).foregroundStyle(Theme.danger).frame(minHeight: 44)
            }
        }
    }

    private var changes: some View {
        VStack(spacing: 8) {
            ForEach(Array(content.diffs.enumerated()), id: \.offset) { _, file in
                DiffBlockView(file: file, scrollsVertically: false)
            }
        }
    }
}
