import SwiftUI
import NexClientKit

struct LibraryShareTarget: Identifiable { let id: String }

/// Document access tier selector (L1 public / L2 internal & group chats / L3 owner-only). Changes take effect at once.
struct LibraryShareView: View {
    let documentID: String
    let model: LibraryModel
    @Environment(\.dismiss) private var dismiss
    @State private var shares: LibraryShares?
    @State private var failure: String?
    @State private var saving = false
    @State private var confirming: DocumentAccessLevel?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text("权限级别").font(.headline)
                Spacer()
                Button("完成") { dismiss() }.buttonStyle(.plain).foregroundStyle(Theme.brandInk)
            }
            if let shares {
                HStack(alignment: .firstTextBaseline, spacing: 12) {
                    Text(verbatim: shares.title).font(.subheadline.weight(.semibold)).lineLimit(1)
                    Spacer(minLength: 0)
                    Text(verbatim: shares.accessLevel.label).font(.footnote).foregroundStyle(Theme.muted).fixedSize()
                }
                VStack(spacing: 0) {
                    ForEach(DocumentAccessLevel.allCases) { option in
                        Divider()
                        row(option, current: shares.accessLevel, words: shares.sensitiveWords)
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

    private func row(_ option: DocumentAccessLevel, current: DocumentAccessLevel, words: [String]) -> some View {
        let selected = option == current
        let asked = confirming == option
        let broadening = option.rank > current.rank
        let mention = "文档提到" + words.prefix(3).map { "「\($0)」" }.joined()
        return HStack(spacing: 10) {
            VStack(alignment: .leading, spacing: 1) {
                Text(verbatim: option.label)
                    .font(selected ? .body.weight(.semibold) : .body)
                    .lineLimit(1)
                Text(verbatim: asked ? mention : option.detail)
                    .font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
            }
            Spacer(minLength: 0)
            if asked {
                Button("取消") { confirming = nil }.buttonStyle(.bordered).controlSize(.small)
                Button("确认开放") { save(option, confirmed: true) }.buttonStyle(.borderedProminent).controlSize(.small)
            } else if selected {
                Text("当前").font(.caption.weight(.semibold)).foregroundStyle(Theme.brandInk)
            } else {
                Button("选择") {
                    if broadening && !words.isEmpty { confirming = option } else { save(option) }
                }
                .buttonStyle(.bordered).controlSize(.small)
                .accessibilityLabel(Text(verbatim: "设为 \(option.label)"))
            }
        }
        .frame(minHeight: 52).disabled(saving)
    }

    private func load() async {
        failure = nil
        do { shares = try await model.workspace.client.libraryShares(documentID: documentID) }
        catch { if !model.handle(error) { failure = CoreError.wrap(error).message } }
    }

    private func save(_ accessLevel: DocumentAccessLevel, confirmed: Bool = false) {
        guard !saving else { return }
        saving = true; failure = nil
        Task {
            defer { saving = false }
            do {
                shares = try await model.workspace.client.setLibraryShare(documentID: documentID, accessLevel: accessLevel, confirmed: confirmed)
                confirming = nil
            } catch { if !model.handle(error) { failure = CoreError.wrap(error).message } }
        }
    }
}
