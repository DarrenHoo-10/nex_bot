import SwiftUI
import NexClientKit

struct LibraryShareTarget: Identifiable { let id: String }

/// Where a document may be used: always the private chats, and each group the owner opens it to. A change counts at once.
struct LibraryShareView: View {
    let documentID: String
    let model: LibraryModel
    @Environment(\.dismiss) private var dismiss
    @State private var shares: LibraryShares?
    @State private var failure: String?
    @State private var saving = false
    @State private var confirming: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text("可用范围").font(.headline)
                Spacer()
                Button("完成") { dismiss() }.buttonStyle(.plain).foregroundStyle(Theme.brandInk)
            }
            if let shares {
                HStack(alignment: .firstTextBaseline, spacing: 12) {
                    Text(verbatim: shares.title).font(.subheadline.weight(.semibold)).lineLimit(1)
                    Spacer(minLength: 0)
                    Text(verbatim: scope(shares)).font(.footnote).foregroundStyle(Theme.muted).fixedSize()
                }
                if shares.groups.isEmpty {
                    Text("助手还没有加入飞书群").font(.footnote).foregroundStyle(Theme.muted)
                } else {
                    ScrollView {
                        VStack(spacing: 0) {
                            ForEach(shares.groups) { group in
                                Divider()
                                row(group, words: shares.sensitiveWords)
                            }
                        }
                    }
                }
            } else if failure == nil {
                ProgressView().frame(maxWidth: .infinity, minHeight: 120)
            }
            if let failure {
                HStack {
                    Text(verbatim: failure).font(.footnote).foregroundStyle(.red)
                    if shares == nil { Button("重试") { Task { await load() } } }
                }
            }
        }
        .padding(20)
        #if os(iOS)
        .frame(maxHeight: .infinity, alignment: .top)
        .presentationDetents([.medium, .large])
        #else
        .frame(minWidth: 360, idealWidth: 420, minHeight: 200)
        #endif
        .task { await load() }
    }

    private func scope(_ shares: LibraryShares) -> String {
        let open = shares.groups.filter(\.shared).count
        return open == 0 ? "仅私聊" : "私聊和 \(open) 个群"
    }

    private func row(_ group: LibraryShares.Group, words: [String]) -> some View {
        let asked = confirming == group.id
        let mention = "文档提到" + words.prefix(3).map { "「\($0)」" }.joined()
        return HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 1) {
                Text(verbatim: group.name).lineLimit(1)
                Text(verbatim: asked ? mention : group.assistant)
                    .font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
            }
            Spacer(minLength: 0)
            if asked {
                Button("取消") { confirming = nil }.buttonStyle(.bordered).controlSize(.small)
                Button("确认开放") { save(group, shared: true, confirmed: true) }.buttonStyle(.bordered).controlSize(.small)
            } else {
                if group.shared, let usage = group.usage {
                    Picker("用法", selection: Binding(get: { usage }, set: { value in
                        if value != usage { save(group, shared: true, usage: value) }
                    })) {
                        Text("整篇").tag("full")
                        Text("语录").tag("phrases")
                    }
                    .pickerStyle(.menu).labelsHidden().fixedSize()
                    .accessibilityLabel(Text(verbatim: "群「\(group.name)」的用法"))
                }
                Toggle("", isOn: Binding(get: { group.shared }, set: { on in
                    if on && !words.isEmpty { confirming = group.id } else { save(group, shared: on) }
                }))
                .labelsHidden().toggleStyle(.switch).accessibilityLabel(Text(verbatim: "允许群「\(group.name)」使用"))
            }
        }
        .frame(minHeight: 52).disabled(saving)
    }

    private func load() async {
        failure = nil
        do { shares = try await model.workspace.client.libraryShares(documentID: documentID) }
        catch { if !model.handle(error) { failure = CoreError.wrap(error).message } }
    }

    private func save(_ group: LibraryShares.Group, shared: Bool, confirmed: Bool = false, usage: String? = nil) {
        guard !saving else { return }
        saving = true; failure = nil
        Task {
            defer { saving = false }
            do {
                shares = try await model.workspace.client.setLibraryShare(documentID: documentID, group: group, shared: shared, confirmed: confirmed, usage: usage)
                confirming = nil
            } catch { if !model.handle(error) { failure = CoreError.wrap(error).message } }
        }
    }
}
