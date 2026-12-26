import SwiftUI
import NexClientKit

/// The contact list's rows while the search field has text: message hits across assistants, newest first. A tap opens the
/// chat around that message. The parent gives it a new identity per query and sync generation.
struct ConversationSearchRows: View {
    let workspace: WorkspaceStore
    let open: (ConversationMatch) -> Void
    @Environment(GroupSearch.self) private var groupSearch
    @State private var search: ConversationSearch

    init(workspace: WorkspaceStore, query: String, open: @escaping (ConversationMatch) -> Void) {
        self.workspace = workspace; self.open = open
        _search = State(initialValue: ConversationSearch(query: query, workspace: workspace))
    }

    var body: some View {
        let status = groupSearch.status(for: search, sync: workspace.sync)
        Group {
            ForEach(search.results) { match in
                Button { open(match) } label: { row(match) }
                    .iosTonePress(.row)
                    .listRowInsets(EdgeInsets(top: 0, leading: 12, bottom: 0, trailing: 12)).plainRow()
                    .accessibilityLabel("\(match.botName)：\(SearchExcerpt.plain(match.snippet, query: search.query))")
            }
            if status.isLoading {
                HStack(spacing: 8) { ProgressView().controlSize(.small); Text("正在搜索…").font(.footnote).foregroundStyle(Theme.muted) }
                    .frame(maxWidth: .infinity).padding(.vertical, 20).plainRow()
            } else if status.isEmpty {
                VStack(spacing: 6) {
                    Image(systemName: "magnifyingglass")
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(Theme.muted)
                        .frame(width: 34, height: 34)
                        .background(Theme.secondary, in: Circle())
                        .accessibilityHidden(true)
                    Text("没有找到会话记录")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(Theme.foreground)
                    Text("换个关键词试试")
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                }
                .frame(maxWidth: .infinity).padding(.vertical, 28).plainRow()
            }
            if let error = status.error {
                VStack(spacing: 8) {
                    Text(error).font(.footnote).foregroundStyle(Theme.muted).multilineTextAlignment(.center)
                    Button { groupSearch.retry(search) } label: {
                        Text("重试").font(.footnote).foregroundStyle(Theme.brand).chatHitTarget()
                    }
                }
                .frame(maxWidth: .infinity).padding(.vertical, 28).plainRow()
            }
            if search.error == nil && search.hasMore && !search.isLoading {
                Button { Task { await search.loadMore() } } label: {
                    Text("加载更多结果").font(.footnote).foregroundStyle(Theme.brand).frame(maxWidth: .infinity).chatHitTarget()
                }
                .iosTonePress(.button).plainRow()
            }
        }
        .task { await search.start() }
        .onChange(of: workspace.sync?.privacyEpoch) { Task { await search.refresh() } }
        .debugCommand { command, arg in
            // searchopen <n>: the n-th hit, like a tap on its row.
            if command == "searchopen", let n = Int(arg), search.results.indices.contains(n) { open(search.results[n]) }
        }
    }

    private func row(_ match: ConversationMatch) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(match.botName).font(.subheadline.weight(.semibold)).lineLimit(1)
                Spacer(minLength: 4)
                if let at = match.createdAt { Text(TimeFormat.formatTime(at)).font(.caption.monospacedDigit()).foregroundStyle(Theme.muted) }
            }
            Text(highlightedSnippet(match.snippet, query: search.query))
                .font(.footnote)
                .foregroundStyle(Theme.muted)
                .lineLimit(3)
                .multilineTextAlignment(.leading)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(12)
        .contentShape(Rectangle())
    }

    private func highlightedSnippet(_ snippet: String, query: String) -> AttributedString {
        var result = AttributedString()
        for segment in SearchExcerpt.segments(snippet: snippet, query: query) {
            var part = AttributedString(segment.text)
            if segment.isHit {
                part.font = .footnote.weight(.semibold)
                part.foregroundColor = Theme.foreground
                part.backgroundColor = Theme.brandSoft
            }
            result.append(part)
        }
        return result
    }
}
