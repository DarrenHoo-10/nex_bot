import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

private enum ShelfSection: Hashable {
    case books, recent, favorites, contributor(String), all, pending

    var title: String {
        switch self {
        case .books: "我的书架"
        case .recent: "最近更新"
        case .favorites: "我的收藏"
        case .contributor(let name): name
        case .all: "全部记忆"
        case .pending: "待整理"
        }
    }
    var icon: String {
        switch self {
        case .books: "books.vertical"
        case .recent: "clock.arrow.circlepath"
        case .favorites: "star"
        case .contributor(let name): name == "NexAgent" ? "terminal" : "person"
        case .all: "tray.full"
        case .pending: "tray"
        }
    }
}

private enum ShelfSort: String, CaseIterable {
    case original = "默认顺序", recent = "最近更新", count = "章节数", title = "书名"
}

private struct ShelfChapter: Identifiable {
    let book: LibraryBookSummary
    let chapter: LibraryChapterSummary
    var id: [String] { [book.id, chapter.id] }
}

private struct ShelfItem: Identifiable { let id: String }
private struct ShelfSearch: Equatable {
    let term, revision: String
    let retry: Int
}

struct LibraryAppearancePicker: View {
    @AppStorage("nexbot.dark") private var appearance = "system"
    var body: some View {
        Picker("外观", selection: $appearance) {
            Text("跟随系统").tag("system")
            Text("浅色").tag("light")
            Text("深色").tag("dark")
        }
    }
}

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

struct MemoryBookshelf: View {
    let model: LibraryModel
    let shelf: MemoryShelf
    let visible: Bool
    let exit: () -> Void
    let open: (LibraryRoute) -> Void
    @State private var section = ShelfSection.books
    @State private var collapsed = false
    @State private var sort = ShelfSort.original
    @State private var grid = true
    @State private var confirmComposition = false
    @State private var query = ""
    @State private var hits: [LibrarySearchHit]?
    @State private var searchError: String?
    @State private var retry = 0
    @State private var selection: ShelfItem?
    @State private var showingCreateBook = false
    @State private var newBookTitle = ""
    @State private var newBookDesc = ""
    @State private var newBookContent = ""
    @State private var creatingBook = false
    @State private var createBookError: String?
    @FocusState private var searching: Bool

    private var books: [LibraryBookSummary] {
        let available = shelf.books.filter { !$0.chapters.isEmpty }
        switch sort {
        case .original: return available
        case .recent: return available.sorted { $0.updatedAt > $1.updatedAt }
        case .count: return available.sorted { $0.chapters.count > $1.chapters.count }
        case .title: return available.sorted { $0.title.localizedStandardCompare($1.title) == .orderedAscending }
        }
    }
    private var chapters: [ShelfChapter] {
        shelf.books.flatMap { book in book.chapters.map { ShelfChapter(book: book, chapter: $0) } }
    }
    private var contributors: [(name: String, count: Int)] {
        var totals: [String: Int] = [:]
        for row in chapters {
            for name in Set(row.chapter.contributors) where !name.isEmpty { totals[name, default: 0] += 1 }
        }
        return totals.map { (name: $0.key, count: $0.value) }.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }
    private var browsing: Bool { section == .all || section == .pending || (section == .books && books.isEmpty) }
    private var term: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var search: ShelfSearch { ShelfSearch(term: term, revision: shelf.revision, retry: retry) }

    var body: some View {
        GeometryReader { frame in
            let rail = frame.size.width >= 930 && !collapsed
            let width = frame.size.width - (rail ? 232 : 0)
            HStack(spacing: 0) {
                if rail { sidebar.frame(width: 232) }
                VStack(spacing: 0) {
                    header(rail: rail, compact: width <= 680)
                    LibraryNotice(model: model)
                    if !shelf.enabled && !browsing {
                        Text("长期记忆已关闭").font(.subheadline).foregroundStyle(Theme.muted).padding(.bottom, 10)
                    }
                    if browsing {
                        LibraryBrowser(model: model, pendingOnly: section == .pending).id(shelf.revision)
                    } else {
                        results(width: width)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            }
        }
        .libraryBack(back)
        .libraryFind(enabled: visible && !browsing && !searching && selection == nil) { searching = true }
        .sheet(item: $selection) { selected in LibraryItemSheet(model: model, itemID: selected.id) }
        .sheet(isPresented: $showingCreateBook) { createBookSheet }
        .alert("开启后台整理？", isPresented: $confirmComposition) {
            Button("取消", role: .cancel) {}
            Button("开启") { changeOption(true) }
        } message: { Text("后台整理章节会额外调用记忆模型。") }
        .onChange(of: shelf.revision) { _, _ in
            selection = nil
            if case .contributor(let name) = section, !contributors.contains(where: { $0.name == name }) { select(.books) }
        }
        .task(id: search) { [search] in await runSearch(search) }
    }

    private func back() {
        guard visible else { return }
        if selection != nil { selection = nil }
        else if searching || !query.isEmpty { query = ""; searching = false }
        else if section != .books { select(.books) }
        else { exit() }
    }

    private func select(_ next: ShelfSection) { query = ""; searching = false; section = next }
    private func read(_ route: LibraryRoute) { searching = false; open(route) }

    private var sidebar: some View {
        VStack(spacing: 14) {
            HStack {
                Button(action: exit) {
                    HStack(spacing: 8) {
                        Image(systemName: "chevron.left").font(.caption)
                        BrandMark(size: 29)
                        Text("NexBot").font(.system(size: 19, weight: .bold))
                    }
                }
                .accessibilityLabel("返回 NexBot")
                Spacer()
                Button { collapsed = true } label: { Image(systemName: "sidebar.left").padding(8) }
                    .foregroundStyle(Theme.muted).accessibilityLabel("收起导航")
            }
            .padding(.horizontal, 6).padding(.top, 18).padding(.bottom, 8)
            ScrollView {
                VStack(alignment: .leading, spacing: 5) {
                    navigationRows(inMenu: false)
                    if !contributors.isEmpty {
                        Text("记忆来源").font(.subheadline).foregroundStyle(Theme.muted).padding(.leading, 12).padding(.top, 23).padding(.bottom, 5)
                        ForEach(contributors, id: \.name) { contributor in
                            navigationRow(.contributor(contributor.name), count: contributor.count, inMenu: false)
                        }
                    }
                }
            }
            Divider()
            HStack {
                if let name = model.workspace.account?.displayName, !name.isEmpty {
                    Text(verbatim: String(name.prefix(1))).font(.headline).foregroundStyle(Theme.brandInk)
                        .frame(width: 32, height: 32).background(Theme.brandSoft, in: Circle())
                    Text(verbatim: name).font(.body.weight(.medium)).lineLimit(1)
                }
                Spacer()
                options
            }.padding(.horizontal, 6).padding(.bottom, 16)
        }
        .buttonStyle(.plain).padding(.horizontal, 13).background(Theme.background)
        .overlay(alignment: .trailing) { Divider() }
    }

    @ViewBuilder private func navigationRows(inMenu: Bool) -> some View {
        navigationRow(.books, inMenu: inMenu)
        navigationRow(.recent, count: chapters.filter { $0.chapter.unread }.count, inMenu: inMenu)
        navigationRow(.favorites, count: chapters.filter { $0.chapter.saved }.count, inMenu: inMenu)
        Divider().padding(.vertical, 6)
        navigationRow(.all, inMenu: inMenu)
        navigationRow(.pending, count: shelf.pendingCount, inMenu: inMenu)
    }

    @ViewBuilder private func navigationRow(_ value: ShelfSection, count: Int? = nil, inMenu: Bool) -> some View {
        let active = section == value
        if inMenu {
            Button { select(value) } label: {
                Label(value.title + (count.map { "  \($0)" } ?? ""), systemImage: active ? "checkmark" : value.icon)
            }
        } else {
            Button { select(value) } label: {
                HStack(spacing: 12) {
                    if case .contributor(let name) = value {
                        Group {
                            if name == "NexAgent" { Image(systemName: "terminal") }
                            else { Text(verbatim: String(name.prefix(1))) }
                        }
                        .font(.system(size: 13, weight: .semibold)).foregroundStyle(Theme.brandInk)
                        .frame(width: 26, height: 26).background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 8))
                    } else { Image(systemName: value.icon).frame(width: 26) }
                    Text(verbatim: value.title).lineLimit(1)
                    Spacer(minLength: 4)
                    if let count, count > 0 {
                        Text(verbatim: (value == .recent ? "+" : "") + String(count))
                            .font(.subheadline).monospacedDigit().foregroundStyle(Theme.muted)
                    }
                }
                .font(.system(size: 15, weight: active ? .semibold : .regular))
                .foregroundStyle(active ? Theme.brandInk : Theme.foreground)
                .padding(.horizontal, 11).frame(minHeight: 44)
                .background(active ? Theme.card : Color.clear, in: RoundedRectangle(cornerRadius: 11))
                .contentShape(Rectangle())
            }
            .accessibilityAddTraits(active ? .isSelected : [])
        }
    }

    @ViewBuilder private var menuOptions: some View {
        Button { Task { await model.refresh() } } label: { Label("刷新知识库", systemImage: "arrow.clockwise") }
        LibraryAppearancePicker()
        Toggle("后台整理章节（额外调用记忆模型）", isOn: Binding(get: { shelf.composeEnabled }, set: { enabled in
            if enabled { confirmComposition = true } else { changeOption(false) }
        }))
        .disabled(model.savingOption || (!shelf.enabled && !shelf.composeEnabled))
    }

    private func changeOption(_ enabled: Bool) { Task { await model.setComposition(enabled) } }

    private var createBookSheet: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text("新建知识库").font(.headline)
                Spacer()
                Button("取消") { showingCreateBook = false }.buttonStyle(.plain)
            }
            TextField("书名（例如：前端规范）", text: $newBookTitle).textFieldStyle(.roundedBorder)
            TextField("简介（可选）", text: $newBookDesc).textFieldStyle(.roundedBorder)
            TextEditor(text: $newBookContent)
                .font(.system(.body, design: .monospaced))
                .frame(minHeight: 160)
                .overlay(RoundedRectangle(cornerRadius: 8).stroke(Theme.border, lineWidth: 1))
            if let createBookError {
                Text(createBookError).font(.footnote).foregroundStyle(.red)
            }
            HStack {
                Spacer()
                Button(creatingBook ? "创建中…" : "创建") {
                    let trimmed = newBookTitle.trimmingCharacters(in: .whitespacesAndNewlines)
                    guard !trimmed.isEmpty else { createBookError = "请填写书名"; return }
                    creatingBook = true; createBookError = nil
                    let desc = newBookDesc.trimmingCharacters(in: .whitespacesAndNewlines)
                    let body = newBookContent.trimmingCharacters(in: .whitespacesAndNewlines)
                    Task {
                        defer { creatingBook = false }
                        do {
                            let created = try await model.workspace.client.createLibraryBook(
                                title: trimmed,
                                description: desc.isEmpty ? nil : desc,
                                indexContent: body.isEmpty ? "# \(trimmed)\n\n待补充索引与专题页。" : body
                            )
                            showingCreateBook = false
                            await model.refresh()
                            open(LibraryRoute(bookID: created.bookId))
                        } catch {
                            createBookError = CoreError.wrap(error).message
                        }
                    }
                }
                .buttonStyle(.borderedProminent).disabled(creatingBook)
            }
        }
        .padding(20)
        .frame(minWidth: 340, idealWidth: 480)
    }

    private var options: some View {
        Menu { menuOptions } label: { Image(systemName: "gearshape").frame(width: 36, height: 40) }
            .libraryMenuStyle().accessibilityLabel("知识库设置").help("知识库设置")
    }

    private var navigationMenu: some View {
        Menu {
            navigationRows(inMenu: true)
            if !contributors.isEmpty {
                Menu("记忆来源") {
                    ForEach(contributors, id: \.name) { contributor in
                        navigationRow(.contributor(contributor.name), count: contributor.count, inMenu: true)
                    }
                }
            }
            Divider()
            if collapsed { Button("展开导航") { collapsed = false } }
            menuOptions
        } label: { Image(systemName: "line.3.horizontal").frame(width: 36, height: 44) }
        .libraryMenuStyle().accessibilityLabel("知识库导航")
    }

    private func header(rail: Bool, compact: Bool) -> some View {
        VStack(spacing: 6) {
            HStack(spacing: compact ? 4 : 13) {
                if !rail {
                    Button(action: back) { Image(systemName: "chevron.left").frame(width: 30, height: 44).contentShape(Rectangle()) }
                        .buttonStyle(.plain).accessibilityLabel("返回")
                    navigationMenu
                }
                Text(verbatim: section == .books ? "知识库" : section.title)
                    .font(.system(size: compact ? 20 : 26, weight: .bold)).lineLimit(1).minimumScaleFactor(0.8).layoutPriority(1)
                if section == .books, !browsing {
                    Text("\(books.count) 本书 · \(chapters.count) 章").font(.subheadline)
                        .foregroundStyle(Theme.muted).monospacedDigit().lineLimit(1).minimumScaleFactor(0.7)
                }
                Spacer(minLength: 0)
                if !browsing && !compact { searchBox.frame(minWidth: 150, idealWidth: 250, maxWidth: 300) }
                Button {
                    newBookTitle = ""; newBookDesc = ""; newBookContent = ""; createBookError = nil; showingCreateBook = true
                } label: { Image(systemName: "plus").frame(width: 35, height: 40).contentShape(Rectangle()) }
                .buttonStyle(.plain).help("新建知识库").accessibilityLabel("新建知识库")
                if section == .books && !browsing && term.isEmpty { viewOptions }
            }
            if !browsing && compact { searchBox }
        }
        .padding(.horizontal, compact ? 12 : 30).padding(.top, compact ? 6 : 20).padding(.bottom, compact ? 14 : 20)
    }

    private var viewOptions: some View {
        HStack(spacing: 4) {
            Menu {
                Picker("排序", selection: $sort) {
                    ForEach(ShelfSort.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                }
            } label: { Image(systemName: "arrow.up.arrow.down").frame(width: 35, height: 40) }
            .libraryMenuStyle().accessibilityLabel("排序").help("排序")
            HStack(spacing: 0) {
                displayButton(true, title: "封面", symbol: "square.grid.2x2")
                displayButton(false, title: "列表", symbol: "list.bullet")
            }.padding(3).background(Theme.wash, in: RoundedRectangle(cornerRadius: 10))
        }
    }

    private func displayButton(_ value: Bool, title: String, symbol: String) -> some View {
        Button { grid = value } label: {
            Image(systemName: symbol).frame(width: 33, height: 31).contentShape(Rectangle())
                .foregroundStyle(grid == value ? Theme.brandInk : Theme.muted)
                .background(grid == value ? Theme.card : Color.clear, in: RoundedRectangle(cornerRadius: 7))
        }
        .buttonStyle(.plain).accessibilityLabel(title).help(title).accessibilityAddTraits(grid == value ? .isSelected : [])
    }

    private var searchBox: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass").foregroundStyle(Theme.muted)
            TextField("搜索知识或记忆", text: $query)
                .textFieldStyle(.plain).autocorrectionDisabled().focused($searching)
                #if os(iOS)
                .textInputAutocapitalization(.never).submitLabel(.search)
                #else
                .onExitCommand { query = ""; searching = false }
                #endif
            if !query.isEmpty {
                Button { query = "" } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted) }
                    .buttonStyle(.plain).accessibilityLabel("清空搜索")
            } else if !searching {
                #if os(macOS)
                Text("/").foregroundStyle(Theme.muted).padding(.horizontal, 6).padding(.vertical, 1).background(Theme.card, in: RoundedRectangle(cornerRadius: 4))
                #endif
            }
        }
        .padding(.horizontal, 12).frame(minHeight: 39)
        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 11))
        .overlay(RoundedRectangle(cornerRadius: 11).strokeBorder(searching ? Theme.brandRing : Color.clear))
    }

    @ViewBuilder private func results(width: CGFloat) -> some View {
        ScrollView {
            Group {
                if !term.isEmpty { searchResults }
                else if section != .books { chapterList }
                else if grid { bookGrid(width: width) }
                else { bookList }
            }
            .frame(maxWidth: 1120).frame(maxWidth: .infinity).padding(.bottom, 32)
        }
        #if os(iOS)
        .scrollDismissesKeyboard(.interactively)
        #endif
        .id(section).refreshable { [model] in await model.refresh() }
    }

    private func bookGrid(width: CGFloat) -> some View {
        let columns = width > 680 ? 4 : 2
        let gap: CGFloat = width > 680 ? min(64, width * 0.048) : 26
        let side: CGFloat = width > 680 ? min(60, width * 0.05) : 25
        let sorted = books
        return LazyVStack(spacing: width > 680 ? 36 : 26) {
            ForEach(Array(stride(from: 0, to: sorted.count, by: columns)), id: \.self) { start in
                HStack(alignment: .top, spacing: gap) {
                    ForEach(0..<columns, id: \.self) { index in
                        if sorted.indices.contains(start + index) {
                            let book = sorted[start + index]
                            Button { read(LibraryRoute(bookID: book.id)) } label: {
                                VStack(spacing: 0) {
                                    BookCover(book: book)
                                    BookCaption(book: book).frame(height: 38)
                                }.contentShape(Rectangle())
                            }
                            .buttonStyle(.plain).accessibilityElement(children: .combine).help(book.title)
                        } else { Color.clear.frame(maxWidth: .infinity, maxHeight: 1) }
                    }
                }
                .padding(.horizontal, side)
                .background(alignment: .bottom) {
                    Rectangle().fill(Theme.card).frame(height: 8)
                        .overlay(alignment: .bottom) { Divider() }
                        .shadow(color: Theme.shadowInk.opacity(0.19), radius: 5, y: 4)
                        .padding(.bottom, 30).padding(.horizontal, 8)
                }
            }
        }
        .padding(.top, 12)
    }

    private var bookList: some View {
        LazyVStack(spacing: 0) {
            HStack(spacing: 20) {
                Button("全部记忆") { select(.all) }
                Button("待整理 \(shelf.pendingCount)") { select(.pending) }
                Spacer()
            }.buttonStyle(.plain).foregroundStyle(Theme.brandInk).padding(.bottom, 12)
            ForEach(books) { book in
                Divider()
                Button { read(LibraryRoute(bookID: book.id)) } label: {
                    HStack(spacing: 18) {
                        BookCover(book: book).frame(width: 52).accessibilityHidden(true)
                        VStack(alignment: .leading, spacing: 8) {
                            Text(verbatim: book.title).font(.headline).lineLimit(2)
                            BookCaption(book: book)
                        }
                        Spacer()
                        Image(systemName: "chevron.right").foregroundStyle(Theme.muted)
                    }.multilineTextAlignment(.leading).padding(.vertical, 14).contentShape(Rectangle())
                }.buttonStyle(.plain)
            }
        }.padding(.horizontal, 22)
    }

    private var chapterList: some View {
        let rows = chapters.filter { entry in
            switch section {
            case .favorites: entry.chapter.saved
            case .contributor(let name): entry.chapter.contributors.contains(name)
            default: true
            }
        }.sorted { $0.chapter.updatedAt > $1.chapter.updatedAt }
        return LazyVStack(spacing: 0) {
            if rows.isEmpty { empty(section == .favorites ? "暂无收藏" : "暂无章节") }
            ForEach(rows) { entry in
                let chapter = entry.chapter
                let date = Date(timeIntervalSince1970: chapter.updatedAt / 1000).formatted(date: .abbreviated, time: .omitted)
                resultRow(chapter.title, caption: entry.book.title + " · " + date, unread: chapter.unread, restricted: entry.book.scope == .restricted) {
                    read(LibraryRoute(bookID: entry.book.id, chapterID: chapter.id, preferChange: section == .recent && chapter.unread))
                }
            }
        }.padding(.horizontal, 22)
    }

    private func resultRow(_ title: String, caption: String, unread: Bool = false, restricted: Bool = false, action: @escaping () -> Void) -> some View {
        VStack(spacing: 0) {
            Button(action: action) {
                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 7) {
                        HStack(spacing: 5) {
                            if restricted { Image(systemName: "lock.fill").font(.caption).accessibilityLabel("受限") }
                            Text(verbatim: title).font(.headline).lineLimit(2)
                        }
                        Text(verbatim: caption).font(.subheadline).foregroundStyle(Theme.muted).lineLimit(3)
                    }
                    Spacer()
                    if unread { Image(systemName: "bookmark.fill").foregroundStyle(Theme.danger).accessibilityLabel("有更新") }
                    Image(systemName: "chevron.right").font(.caption).foregroundStyle(Theme.muted)
                }.multilineTextAlignment(.leading).padding(.vertical, 16).contentShape(Rectangle())
            }.buttonStyle(.plain)
            Divider()
        }
    }

    private func empty(_ message: String) -> some View {
        Text(verbatim: message).foregroundStyle(Theme.muted).padding(.top, 54)
    }

    @ViewBuilder private var searchResults: some View {
        if let searchError {
            LibraryFailure(message: searchError) { retry += 1 }
        } else if let hits {
            LazyVStack(spacing: 0) {
                if hits.isEmpty { empty("没有匹配的知识或记忆") }
                ForEach(hits.indices, id: \.self) { i in
                    let hit = hits[i]
                    let book = shelf.books.first { $0.id == hit.bookId }
                    let label = hit.itemId != nil ? "记忆" : (book?.title ?? "")
                    resultRow(hit.title, caption: [label, hit.snippet].filter { !$0.isEmpty }.joined(separator: " · "), restricted: book?.scope == .restricted) {
                        if let id = hit.itemId { searching = false; selection = ShelfItem(id: id) }
                        else if let id = hit.bookId {
                            read(LibraryRoute(bookID: id, chapterID: hit.chapterId, blockID: hit.blockId, sourceID: hit.sourceId, fromSearch: true))
                        }
                    }
                }
            }.padding(.horizontal, 22)
        } else { ProgressView("正在搜索…").padding(.top, 32) }
    }

    private func runSearch(_ request: ShelfSearch) async {
        hits = nil; searchError = nil
        guard !request.term.isEmpty else { return }
        do {
            try await Task.sleep(for: .milliseconds(260))
            let results = try await model.workspace.searchLibrary(query: request.term)
            guard model.current, !Task.isCancelled, search == request else { return }
            hits = results
        } catch { if !model.handle(error), search == request { searchError = CoreError.wrap(error).message } }
    }
}

private struct BookCaption: View {
    let book: LibraryBookSummary
    var body: some View {
        HStack(spacing: 4) {
            if book.scope == .restricted { Image(systemName: "lock.fill").font(.caption).accessibilityLabel("受限") }
            Text("\(book.chapters.count) 章").monospacedDigit()
            if book.chapters.contains(where: \.unread) { Text("· 有更新").foregroundStyle(Theme.brandInk) }
        }
        .foregroundStyle(Theme.muted).font(.subheadline).lineLimit(1).minimumScaleFactor(0.7)
    }
}

@MainActor private struct BookCover: View {
    let book: LibraryBookSummary
    @State private var hovered = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    // The only cache is immutable bundled artwork, never a titled cover or private response.
    private static var artwork: [LibraryCover: Image] = [:]
    private static func image(_ cover: LibraryCover) -> Image? {
        if let image = artwork[cover] { return image }
        guard let url = Bundle.main.url(forResource: "nxb-library-" + cover.rawValue, withExtension: "jpg") else { return nil }
        #if os(macOS)
        guard let local = NSImage(contentsOf: url) else { return nil }
        let image = Image(nsImage: local)
        #else
        guard let local = UIImage(contentsOfFile: url.path) else { return nil }
        let image = Image(uiImage: local)
        #endif
        artwork[cover] = image
        return image
    }

    var body: some View {
        let darkInk = [LibraryCover.me, .travel, .notes].contains(book.cover)
        let ink = Color(hex: darkInk ? 0x173B3B : 0xFFF5DC)
        let unread = book.chapters.contains(where: \.unread)
        Rectangle().fill(Color(hex: darkInk ? 0xEAE1C9 : 0x193442)).aspectRatio(200.0 / 282, contentMode: .fit)
            .overlay { Self.image(book.cover)?.resizable().scaledToFill() }
            .overlay {
                GeometryReader { geo in
                    let width = geo.size.width
                    let height = geo.size.height
                    Text(verbatim: book.title)
                        .font(.system(size: width * 0.15, weight: .bold, design: book.cover == .nex ? .default : .serif))
                        .multilineTextAlignment(.center).foregroundStyle(ink).minimumScaleFactor(0.48).lineLimit(2)
                        .frame(width: width * 0.79, height: height * 0.205)
                        .position(x: width * 0.515, y: height * 0.195)
                    if unread {
                        Path { path in
                            let left = width * 0.82, right = width * 0.906, end = height * 0.126
                            path.move(to: CGPoint(x: left, y: 0)); path.addLine(to: CGPoint(x: right, y: 0))
                            path.addLine(to: CGPoint(x: right, y: end)); path.addLine(to: CGPoint(x: (left + right) / 2, y: end * 0.83))
                            path.addLine(to: CGPoint(x: left, y: end)); path.closeSubpath()
                        }.fill(Color(hex: 0xDA3933)).shadow(color: .black.opacity(0.2), radius: 1, y: 1)
                    }
                }
            }
            .overlay(alignment: .leading) {
                LinearGradient(colors: [.black.opacity(0.22), .white.opacity(0.13), .black.opacity(0.1), .clear], startPoint: .leading, endPoint: .trailing)
                    .frame(width: 10)
            }
            .clipShape(RoundedRectangle(cornerRadius: 4))
            .shadow(color: Theme.shadowInk.opacity(0.24), radius: 5, x: 2, y: 4)
            .offset(y: hovered && !reduceMotion ? -3 : 0).animation(.easeOut(duration: 0.16), value: hovered)
            .onHover { hovered = $0 }
            .accessibilityElement(children: .ignore).accessibilityLabel(Text(verbatim: book.title))
    }
}
