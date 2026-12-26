import SwiftUI
import Observation
import NexClientKit

/// Connects keyboard events in the sidebar search field (↑ / ↓ / Enter) to the active results list.
@MainActor @Observable
final class ConversationSearchKeyboard {
    enum Action { case up, down, enter }

    @ObservationIgnored private var ownerToken: UUID?
    @ObservationIgnored private var handler: (@MainActor (Action) -> Bool)?

    func register(token: UUID, handler: @escaping @MainActor (Action) -> Bool) {
        ownerToken = token
        self.handler = handler
    }

    func unregister(token: UUID) {
        guard ownerToken == token else { return }
        ownerToken = nil
        handler = nil
    }

    func handle(_ action: Action) -> Bool {
        handler?(action) ?? false
    }
}

/// The sidebar list while the search field has text: message hits across assistants, newest first. Choosing one opens the
/// conversation around that message. The parent gives it a new identity per query and sync generation.
struct ConversationSearchResults: View {
    let workspace: WorkspaceStore
    var keyboard: ConversationSearchKeyboard? = nil
    @Environment(UIState.self) private var ui
    @Environment(GroupSearch.self) private var groupSearch
    @State private var search: ConversationSearch
    @State private var activeIndex = -1
    @State private var keyed = false
    @State private var keyboardToken = UUID()
    @State private var glide = ToneHoverGlideState()
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    init(workspace: WorkspaceStore, query: String, keyboard: ConversationSearchKeyboard? = nil) {
        self.workspace = workspace
        self.keyboard = keyboard
        _search = State(initialValue: ConversationSearch(query: query, workspace: workspace))
    }

    var body: some View {
        let status = groupSearch.status(for: search, sync: workspace.sync)
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 2) {
                    ForEach(Array(search.results.enumerated()), id: \.element.id) { index, match in
                        Button { open(match) } label: { row(match) }
                            .buttonStyle(TonePressStyle(.row))
                            .id(match.id)
                            .toneGlideItem(id: match.id, isActive: index == activeIndex) { hovering in
                                if hovering, activeIndex != index {
                                    activeIndex = index
                                    keyed = false
                                }
                            }
                            .accessibilityLabel("\(match.botName)：\(SearchExcerpt.plain(match.snippet, query: search.query))")
                            .accessibilityAddTraits(index == activeIndex ? .isSelected : [])
                    }
                    if status.isLoading {
                        HStack(spacing: 8) {
                            ProgressView().controlSize(.small)
                            Text("正在搜索…").font(Theme.font(12)).foregroundStyle(Theme.muted)
                        }
                        .frame(maxWidth: .infinity).padding(.top, 20)
                    } else if status.isEmpty {
                        VStack(spacing: 6) {
                            Image(systemName: "magnifyingglass")
                                .font(.system(size: 14, weight: .medium))
                                .foregroundStyle(Theme.muted)
                                .frame(width: 32, height: 32)
                                .background(Theme.secondary, in: Circle())
                                .accessibilityHidden(true)
                            Text("没有找到会话记录")
                                .font(Theme.font(12.5, weight: .semibold))
                                .foregroundStyle(Theme.foreground)
                            Text("换个关键词试试")
                                .font(Theme.font(12))
                                .foregroundStyle(Theme.muted)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.top, 28)
                    }
                    if let error = status.error {
                        VStack(spacing: 8) {
                            Text(error).font(Theme.font(12)).foregroundStyle(Theme.muted).multilineTextAlignment(.center)
                            Button { groupSearch.retry(search) } label: {
                                Text("重试").font(Theme.font(12)).foregroundStyle(Theme.brand).contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                        }
                        .frame(maxWidth: .infinity).padding(.top, 28)
                    }
                    if search.error == nil && search.hasMore && !search.isLoading {
                        Button { Task { await search.loadMore() } } label: {
                            Text("加载更多结果").font(Theme.font(12)).foregroundStyle(Theme.brand)
                                .frame(maxWidth: .infinity).frame(height: 32).contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 12)
                .toneGlideContainer(fill: Theme.hoverLens, cornerRadius: 10, border: Theme.hoverLensEdge, clearsOnExit: false, state: glide)
            }
            .onChange(of: activeIndex) { _, newIndex in
                guard keyed, search.results.indices.contains(newIndex) else { return }
                withAnimation(reduceMotion ? nil : .easeOut(duration: 0.12)) {
                    proxy.scrollTo(search.results[newIndex].id, anchor: nil)
                }
            }
        }
        .accessibilityLabel("会话搜索结果")
        .onAppear { installKeyboard() }
        .onDisappear { keyboard?.unregister(token: keyboardToken) }
        .onChange(of: search.results.count) { _, count in
            if count == 0 {
                activeIndex = -1
                keyed = false
                glide.clearImmediately()
            } else if activeIndex >= count {
                activeIndex = count - 1
            }
        }
        .task { await search.start() }
        .onChange(of: workspace.sync?.privacyEpoch) { Task { await search.refresh() } }
    }

    private func open(_ match: ConversationMatch) {
        ui.closeTopic(botID: match.botID)
        ui.page = .conversation
        workspace.openSearchResult(match)
    }

    private func installKeyboard() {
        keyboard?.register(token: keyboardToken) { action in
            let items = search.results
            guard !items.isEmpty else { return false }
            switch action {
            case .down:
                glide.suppressHoverUntilPointerMoves()
                activeIndex = min(items.count - 1, activeIndex + 1)
                keyed = true
                return true
            case .up:
                glide.suppressHoverUntilPointerMoves()
                activeIndex = max(0, activeIndex - 1)
                keyed = true
                return true
            case .enter:
                let index = max(0, min(items.count - 1, activeIndex))
                open(items[index])
                return true
            }
        }
    }

    private func row(_ match: ConversationMatch) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(match.botName).font(Theme.font(13, weight: .semibold)).lineLimit(1)
                Spacer(minLength: 4)
                if let at = match.createdAt {
                    Text(TimeFormat.formatTime(at)).font(Theme.font(12)).foregroundStyle(Theme.muted)
                }
            }
            Text(highlightedSnippet(match.snippet, query: search.query))
                .font(Theme.font(12))
                .foregroundStyle(Theme.muted)
                .lineLimit(3)
                .multilineTextAlignment(.leading)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(12)
        .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    private func highlightedSnippet(_ snippet: String, query: String) -> AttributedString {
        var result = AttributedString()
        for segment in SearchExcerpt.segments(snippet: snippet, query: query) {
            var part = AttributedString(segment.text)
            if segment.isHit {
                part.font = Theme.font(12, weight: .semibold)
                part.foregroundColor = Theme.foreground
                part.backgroundColor = Theme.brandSoft
            }
            result.append(part)
        }
        return result
    }
}
