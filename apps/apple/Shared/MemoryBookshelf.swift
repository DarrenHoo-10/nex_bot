import SwiftUI
import NexClientKit

struct LibraryNotice: View {
    let model: LibraryModel
    var body: some View {
        if let notice = model.notice {
            HStack {
                Text(verbatim: notice).font(.subheadline)
                Spacer()
                Button { model.notice = nil } label: { Image(systemName: "xmark") }
                    .buttonStyle(.plain).accessibilityLabel("关闭")
            }
            .padding(.horizontal, 18).padding(.vertical, 8).background(Theme.approvalSoft)
        }
    }
}

enum LibraryTab: String, CaseIterable {
    case memories = "记忆", documents = "资料", saved = "收藏"
}

extension Theme {
    static let memoryAmber = dynamic(light: 0xFFF1DC, dark: 0x37291D)
    static let memoryAmberInk = dynamic(light: 0x8A4A08, dark: 0xFFC884)
    static let memoryText = dynamic(light: 0x474B53, dark: 0xC9C7C0)
}

private struct MemoryFont: ViewModifier {
    @ScaledMetric var size: CGFloat
    let weight: Font.Weight

    func body(content: Content) -> some View {
        content.font(Theme.font(size, weight: weight))
    }
}

extension View {
    func memoryFont(_ size: CGFloat, _ weight: Font.Weight = .regular) -> some View {
        modifier(MemoryFont(size: size, weight: weight))
    }

    func memoryHeading() -> some View {
        memoryFont(18, .semibold).accessibilityAddTraits(.isHeader).padding(.bottom, 4)
    }
}

struct MemoryEmpty: View {
    let title: String
    var create: (() -> Void)?

    var body: some View {
        VStack(spacing: 20) {
            FeltLibraryMark(cover: create == nil ? .notes : .tech, size: create == nil ? 96 : 112)
            Text(title).memoryFont(17, .semibold)
            if let create {
                Button("写第一篇", action: create).buttonStyle(.plain)
                    .memoryFont(14, .medium).foregroundStyle(Theme.onInk)
                    .padding(.horizontal, 16).frame(minHeight: 40)
                    .background(Theme.ink, in: RoundedRectangle(cornerRadius: 11))
            }
        }.padding(.vertical, 78).frame(maxWidth: .infinity)
    }
}

struct MemoryBookshelf: View {
    let model: LibraryModel
    let shelf: MemoryShelf
    let feed: MemoryFeed
    let visible: Bool
    let exit: () -> Void
    @State private var query = ""
    @FocusState private var searching: Bool
    @AccessibilityFocusState private var headingFocused: Bool
    @Environment(\.dynamicTypeSize) private var typeSize
    @State private var results: [LibrarySearchHit]?
    @State private var searchError: String?
    @State private var retry = 0

    private var availableTabs: [LibraryTab] { model.legacyFeed ? [.documents, .saved] : LibraryTab.allCases }
    private var defaultTab: LibraryTab { model.legacyFeed ? .documents : .memories }
    private var tab: LibraryTab {
        if model.legacyFeed && model.navigation.tab == .memories { return .documents }
        return model.navigation.tab
    }
    private var term: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var documents: [LibraryBookSummary] {
        shelf.books.filter { ($0.kind == nil || $0.kind == "document") && !$0.chapters.isEmpty }
    }
    private var entries: [MemoryEntry] {
        let hidden = model.deletions.hidden
        return feed.items.filter { !hidden.contains($0.id) }
    }
    private var saved: [SavedLibraryItem] {
        let memories = entries.filter(\.saved).map(SavedLibraryItem.memory)
        let pages = documents.flatMap { book in
            book.chapters.filter(\.saved).map { SavedLibraryItem.page(book, $0) }
        }
        return (memories + pages).sorted { $0.date > $1.date }
    }
    private var matches: MemoryMatches { MemoryMatches(hits: results ?? [], entries: entries, books: documents) }

    private func count(_ section: LibraryTab) -> Int {
        switch section {
        case .memories: entries.count
        case .documents: documents.count
        case .saved:
            entries.lazy.filter(\.saved).count + documents.reduce(0) { $0 + $1.chapters.lazy.filter(\.saved).count }
        }
    }

    private func back() {
        if !query.isEmpty || searching { query = ""; searching = false }
        else if tab == .memories && model.navigation.project != nil { model.navigation.project = nil }
        else if tab != defaultTab { model.navigation.tab = defaultTab }
        else { exit() }
    }

    var body: some View {
        GeometryReader { geo in
            let phone = memoryUsesTabs(geo.size.width)
            let width = geo.size.width - (phone ? 0 : 222)
            HStack(spacing: 0) {
                if !phone { sidebar }
                VStack(spacing: 0) {
                    header(phone: phone, stacked: phone || width < 650 || typeSize.isAccessibilitySize)
                    LibraryNotice(model: model)
                    ScrollView {
                        content(compact: phone || width < 590, phone: phone)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.horizontal, phone ? 19 : 40)
                            .padding(.bottom, phone ? 110 : 90)
                    }
                    .id(term.isEmpty ? tab.rawValue : "搜索")
                    .scrollDismissesKeyboard(.interactively)
                    .refreshable { await model.refresh() }
                }
                .frame(maxWidth: 980)
                .frame(maxWidth: .infinity)
            }
            .overlay(alignment: .bottom) {
                if phone && !searching { tabs }
            }
        }
        .libraryFind(enabled: visible && !searching && model.form == nil) { searching = true }
        .libraryBack { if visible { back() } }
        .onChange(of: model.form?.id) { if model.form != nil { searching = false } }
        .onChange(of: visible) {
            if visible { headingFocused = true } else { searching = false }
        }
        .task(id: [term, feed.revision, shelf.revision, String(model.workspace.sync?.privacyEpoch ?? 0), String(retry)]) { await search(term) }
    }

    private func search(_ text: String) async {
        results = nil
        searchError = nil
        guard !text.isEmpty else { return }
        do {
            try await Task.sleep(for: .milliseconds(230))
            guard model.current else { return }
            let hits = try await model.workspace.searchLibrary(query: text)
            guard !Task.isCancelled, model.current, term == text else { return }
            results = hits
        } catch {
            guard !model.handle(error), term == text else { return }
            searchError = CoreError.wrap(error).message
        }
    }

    @ViewBuilder private func content(compact: Bool, phone: Bool) -> some View {
        if !term.isEmpty {
            if let searchError { LibraryFailure(message: searchError) { retry += 1 } }
            else if results == nil { ProgressView().frame(maxWidth: .infinity).padding() }
            else { MemorySearchResults(model: model, matches: matches, term: term, compact: compact) }
        } else {
            switch tab {
            case .memories:
                MemoryFeedView(model: model, feed: feed, entries: entries, compact: compact, phone: phone)
            case .documents:
                LibraryDocuments(model: model, books: documents, compact: phone)
            case .saved:
                SavedLibraryList(model: model, items: saved, compact: compact)
            }
        }
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 5) {
            Button(action: exit) {
                HStack(spacing: 8) {
                    Image(systemName: "arrow.left").foregroundStyle(Theme.muted)
                    PlushAvatarBody(avatar: .blue, state: .idle, size: 32, animated: false)
                    Text("NexBot").memoryFont(19, .semibold)
                }.frame(minHeight: 44).contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityLabel("返回 NexBot").padding(.bottom, 23)
            ForEach(availableTabs, id: \.self) { section in
                tabButton(section, phone: false)
            }
            Spacer()
            LibrarySettingsButton()
        }.padding(.horizontal, 14).padding(.top, 22).padding(.bottom, 16)
            .frame(width: 222).background(Theme.sidebar)
    }

    private var tabs: some View {
        HStack(spacing: 3) {
            ForEach(availableTabs, id: \.self) { section in
                tabButton(section, phone: true)
            }
        }
        .padding(4).background(Theme.popover, in: RoundedRectangle(cornerRadius: 17))
        .shadow(color: Theme.shadowInk.opacity(0.17), radius: 14, y: 5)
        .shadow(color: Theme.borderStrong, radius: 1)
        .padding(.bottom, 16).padding(.horizontal, 12)
    }

    private func tabButton(_ section: LibraryTab, phone: Bool) -> some View {
        let selected = tab == section && term.isEmpty
        let fill = phone ? Theme.ink.opacity(0.08) : Theme.selectedRow
        return Button {
            query = ""; searching = false
            model.navigation.tab = section
        } label: {
            HStack(spacing: 11) {
                if !phone {
                    if section == .memories { FeltLibraryMark(size: 24) }
                    else { Image(systemName: section == .documents ? "doc.text" : "star").frame(width: 24) }
                }
                Text(section.rawValue).memoryFont(14, selected ? .semibold : .medium)
                if !phone {
                    Spacer()
                    Text("\(count(section))").memoryFont(12).foregroundStyle(Theme.muted)
                }
            }
            .foregroundStyle(phone && !selected ? Theme.muted : Theme.ink)
            .padding(.horizontal, phone ? (typeSize.isAccessibilitySize ? 8 : 21) : 13).frame(minHeight: phone ? 42 : 44)
            .background(selected ? fill : .clear, in: RoundedRectangle(cornerRadius: 13))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(section.rawValue).accessibilityValue("\(count(section))")
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func header(phone: Bool, stacked: Bool) -> some View {
        let document = (tab == .documents && term.isEmpty) || model.legacyFeed
        let countText: String? = if !term.isEmpty {
            results == nil ? nil : "\(matches.count) 条"
        } else {
            "\(count(tab)) " + (tab == .documents ? "份" : "条")
        }
        return VStack(spacing: 10) {
            HStack(spacing: 10) {
                if phone {
                    Button(action: back) { Image(systemName: "arrow.left").frame(width: 32, height: 44) }
                        .buttonStyle(.plain).accessibilityLabel("返回")
                }
                Text(term.isEmpty ? tab.rawValue : "搜索").memoryFont(26, .semibold)
                    .accessibilityAddTraits(.isHeader).accessibilityFocused($headingFocused)
                if let countText {
                    Text(countText).memoryFont(13)
                        .foregroundStyle(Theme.muted).padding(.top, 6)
                }
                Spacer(minLength: 0)
                if !stacked { searchBox.frame(maxWidth: 240); reminders }
                Button {
                    searching = false
                    if document { model.beginEditing() }
                    else { model.form = .add }
                } label: {
                    Image(systemName: "plus").memoryFont(20).frame(width: 36, height: 44).contentShape(Rectangle())
                }
                .buttonStyle(.plain).accessibilityLabel(document ? "新建" : "记一条")
                .help(document ? "新建" : "记一条")
            }
            if stacked { HStack(spacing: 8) { searchBox; reminders } }
        }
        .padding(.horizontal, phone ? 19 : 40).padding(.top, phone ? 14 : 32).padding(.bottom, phone ? 16 : 24)
    }

    @ViewBuilder private var reminders: some View {
        if shelf.remindersAvailable == true {
            KnowledgeReminderLink(workspace: model.workspace, fromShelf: true)
        }
    }

    private var searchBox: some View {
        HStack(spacing: 9) {
            Image(systemName: "magnifyingglass").foregroundStyle(Theme.muted)
            TextField("搜索", text: $query).textFieldStyle(.plain).focused($searching)
                .autocorrectionDisabled().onSubmit { searching = false }
                #if os(macOS)
                .onExitCommand { back() }
                #endif
                #if os(iOS)
                .textInputAutocapitalization(.never).submitLabel(.search)
                #endif
            if !query.isEmpty {
                Button { query = ""; searching = true } label: {
                    Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted)
                }.buttonStyle(.plain).accessibilityLabel("清空搜索")
            }
        }
        .padding(.horizontal, 13).frame(minHeight: 40)
        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12))
    }
}

@MainActor func memoryUsesTabs(_ width: CGFloat) -> Bool {
    #if os(macOS)
    false
    #else
    UIDevice.current.userInterfaceIdiom == .phone || width < 760
    #endif
}
