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
    @State private var fullPath = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let command = content.command {
                WaitingDetail(text: command, limit: limit)
            } else if !content.diffs.isEmpty || !content.fileOperations.isEmpty {
                WaitingScroll(limit: limit) { changes }
            } else if let raw = content.raw {
                WaitingDetail(text: raw, limit: limit)
            } else if !content.fields.isEmpty {
                WaitingDetail(text: content.fields.joined(separator: "\n"), limit: limit)
            }

            VStack(alignment: .leading, spacing: 4) {
                if let directory = content.directory {
                    let original = content.originalDirectory ?? directory
                    Button { fullPath.toggle() } label: {
                        Text("目录 \(fullPath ? original : directory)")
                            .lineLimit(fullPath ? nil : 1).truncationMode(.middle)
                            .multilineTextAlignment(.leading)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .contentShape(Rectangle())
                    }.buttonStyle(.plain).accessibilityLabel("目录 \(original)")
                }
                ForEach(content.notes, id: \.self) { Text(verbatim: $0) }
                if let reason, !reason.isEmpty, !content.notes.contains(reason) { Text(verbatim: reason) }
                ForEach(content.grants, id: \.self) { Text(verbatim: $0).foregroundStyle(Theme.approval) }
                if content.incomplete {
                    Text(content.hasBody ? "内容太长，这里只显示了开头" : "没有收到具体内容，请到电脑上确认")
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
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(content.fileOperations.enumerated()), id: \.offset) { _, operation in
                Text(verbatim: operation.label).font(Theme.font(13, weight: .medium))
                    .foregroundStyle(operation.isDeletion ? Theme.danger : Theme.ink)
                    .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            }
            if !content.fields.isEmpty {
                Text(verbatim: content.fields.joined(separator: "\n")).font(Theme.font(13).monospaced())
                    .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            }
            ForEach(Array(content.diffs.enumerated()), id: \.offset) { _, file in
                DiffBlockView(file: file, scrollsVertically: false)
            }
        }
    }
}
