import SwiftUI
import NexClientKit

struct LibraryBookView: View {
    let model: LibraryModel
    let route: LibraryRoute
    let back: () -> Void
    let open: (LibraryRoute) -> Void
    let replace: (LibraryRoute) -> Void
    @State private var document: LibraryDocument?
    @State private var error: String?
    @State private var request = 0

    private var summary: LibraryBookSummary? { model.shelf?.books.first { $0.id == route.bookID } }

    var body: some View {
        ZStack {
            if let document, let summary, compatible(document.book, summary) {
                LibraryReader(document: document, summary: summary, model: model, route: route, back: back, open: open, replace: replace, reload: reload)
                    .id(document.book.revision)
            } else {
                VStack(spacing: 0) {
                    HStack {
                        Button(action: back) { Label("返回", systemImage: "chevron.left").frame(minHeight: 48) }
                            .buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                        Spacer()
                    }.padding(.horizontal, 18)
                    Divider()
                    if let error { LibraryFailure(message: error, retry: reload) }
                    else if document != nil { LibraryFailure(message: "文档已变化", retry: reload) }
                    else { ProgressView("正在打开文档…").frame(maxWidth: .infinity, maxHeight: .infinity) }
                }.libraryBack(back)
            }
        }
        .background(Theme.card)
        .task(id: request) { await load() }
        .onChange(of: model.shelf?.revision) { _, _ in
            guard let book = document?.book, summary.map({ compatible(book, $0) }) != true else { return }
            document = nil; error = "文档已变化"
        }
        .onChange(of: model.workspace.sync?.privacyEpoch) { Task { await renew() } }
    }

    /// The open book may quote withdrawn memory: replace it at the same place, but never under an unsaved edit.
    private func renew() async {
        guard let shown = document?.book, !route.editing,
              let book = try? await model.workspace.memoryBook(id: route.bookID),
              book.id == route.bookID, book.revision != shown.revision else { return }
        await model.refresh()
        guard model.current, !route.editing, let summary, compatible(book, summary) else { return }
        error = nil
        document = LibraryDocument(book)
    }

    /// An ordinary addition can wait for the reader to choose “有更新”. Never keep
    /// rendering a removed book/chapter or a changed access boundary behind a prompt.
    private func compatible(_ book: LibraryBook, _ summary: LibraryBookSummary) -> Bool {
        guard book.scope == summary.scope else { return false }
        if book.revision == summary.revision { return true }
        let ids = Set(summary.chapters.map(\.id))
        return book.chapters.allSatisfy { ids.contains($0.id) }
    }

    private func reload() { document = nil; error = nil; request += 1 }

    private func load() async {
        do {
            let book = try await model.workspace.memoryBook(id: route.bookID)
            guard model.current, !Task.isCancelled else { return }
            guard book.id == route.bookID else { error = "文档已变化"; return }
            if summary?.revision != book.revision { await model.refresh() }
            guard model.current, !Task.isCancelled else { return }
            guard let summary, compatible(book, summary) else { error = "文档已变化"; return }
            document = LibraryDocument(book)
        } catch { if !model.handle(error, stale: true) { self.error = CoreError.wrap(error).message } }
    }
}

private enum ReaderPanel: Equatable { case outline, sources(String?) }
private enum WikiEditorMode { case create, edit }

private struct LibraryReader: View {
    let document: LibraryDocument
    let summary: LibraryBookSummary
    let model: LibraryModel
    let route: LibraryRoute
    let back: () -> Void
    let open: (LibraryRoute) -> Void
    let replace: (LibraryRoute) -> Void
    let reload: () -> Void
    @State private var position: LibraryReadingPosition
    @State private var focus: Bool
    @State private var expanded: Bool
    @State private var panel: ReaderPanel?
    @State private var finding = false
    @State private var term = ""
    @State private var matches = [LibraryMatch]()
    @State private var index = 0
    @State private var saving = Set<String>()
    @State private var showingEditor = false
    @State private var editorMode: WikiEditorMode = .create
    @State private var editTitle = ""
    @State private var editSlug = ""
    @State private var editSummary = ""
    @State private var editContent = ""
    @State private var editTargetPage: String?
    @State private var editExpectedVersion: Int?
    @State private var confirmDelete = false
    @State private var submitting = false
    @State private var editorError: String?
    @State private var sharing: LibraryShareTarget?
    @FocusState private var findFocused: Bool
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("nexbot.library.font") private var font = 16
    @AppStorage("nexbot.library.wide") private var wide = false
    @ScaledMetric(relativeTo: .body) private var scale: CGFloat = 1

    init(document: LibraryDocument, summary: LibraryBookSummary, model: LibraryModel, route: LibraryRoute,
         back: @escaping () -> Void, open: @escaping (LibraryRoute) -> Void, replace: @escaping (LibraryRoute) -> Void, reload: @escaping () -> Void) {
        self.document = document; self.summary = summary; self.model = model; self.route = route
        self.back = back; self.open = open; self.replace = replace; self.reload = reload
        _position = State(initialValue: LibraryReadingPosition(document: document, route: route, model: model))
        _focus = State(initialValue: route.focus)
        _expanded = State(initialValue: route.outline)
    }

    private var book: LibraryBook { document.book }
    private var active: LibraryMatch? { matches.indices.contains(index) ? matches[index] : nil }
    private var size: CGFloat { CGFloat(font) * scale }
    private var dwell: Set<Int> { panel == nil && !finding && scenePhase == .active ? position.visibleChanges : [] }

    var body: some View {
        GeometryReader { window in
            let drawer = window.size.width <= 1000
            let compact = window.size.width <= 680
            ZStack(alignment: .topTrailing) {
                VStack(spacing: 0) {
                    if finding {
                        findBar
                        Divider()
                    } else if !focus {
                        toolbar(compact: compact, drawer: drawer)
                        Divider()
                    }
                    if book.revision != summary.revision {
                        Button(action: reload) { Label("有更新", systemImage: "arrow.clockwise").padding(7) }
                            .buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                    }
                    LibraryNotice(model: model)
                    HStack(spacing: 0) {
                        if !drawer && expanded && !focus {
                            outline(drawer: false).frame(width: min(280, window.size.width * 0.234))
                            Divider()
                        }
                        pages(compact: compact)
                    }
                }
                .accessibilityHidden(panel != nil).allowsHitTesting(panel == nil)
                if focus && !finding && panel == nil {
                    Button { setFocus(false) } label: {
                        Image(systemName: "arrow.down.right.and.arrow.up.left").frame(width: 42, height: 42)
                            .background(.regularMaterial, in: Circle())
                    }
                    .buttonStyle(.plain).help("退出专注").accessibilityLabel("退出专注").padding(10)
                }
                if let panel { overlay(panel, width: window.size.width) }
            }
        }
        .background(Theme.card).tint(Theme.brandInk)
        .sheet(isPresented: $showingEditor) { editorSheet }
        .sheet(item: $sharing) { LibraryShareView(documentID: $0.id, model: model) }
        .onChange(of: showingEditor || sharing != nil) { _, open in route.editing = open }
        .libraryBack(stepBack)
        .libraryFind(enabled: panel == nil && !findFocused) { finding = true; findFocused = true }
        .onAppear {
            if let id = route.sourceID, !route.openedSource {
                route.openedSource = true
                if book.sourceIds.contains(id) { panel = .sources(id) }
                else { model.handle(CoreError.identityChanged("该来源已不可用"), stale: true) }
            }
        }
        .onChange(of: scenePhase) { _, next in if next != .active { position.flush() } }
        .onDisappear { position.flush(); route.editing = false }
        .task(id: dwell) { [dwell] in await position.acknowledge(dwell) }
        .task(id: position.flash) {
            guard position.flash != nil else { return }
            do { try await Task.sleep(for: .milliseconds(1450)) } catch { return }
            withAnimation(reduceMotion ? nil : .easeOut(duration: 0.25)) { position.flash = nil }
        }
    }

    private func setFocus(_ enabled: Bool) { focus = enabled; route.focus = enabled }
    private func setExpanded(_ enabled: Bool) { expanded = enabled; route.outline = enabled }
    private func stepBack() {
        if panel != nil { panel = nil }
        else if finding { finding = false; findFocused = false; term = ""; matches = []; index = 0 }
        else if focus { setFocus(false) }
        else { position.flush(); back() }
    }

    private func control(_ title: String, _ symbol: String, action: @escaping () -> Void) -> some View {
        Button(action: action) { Image(systemName: symbol).frame(width: 35, height: 44).contentShape(Rectangle()) }
            .buttonStyle(.plain).help(title).accessibilityLabel(title)
    }

    private func toolbar(compact: Bool, drawer: Bool) -> some View {
        HStack(spacing: compact ? 1 : 9) {
            Button(action: stepBack) {
                HStack(spacing: 7) {
                    Image(systemName: "arrow.left")
                    if !compact { Text("返回") }
                }.frame(minWidth: 34, minHeight: 44).contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityLabel("返回")
            if !compact { Divider().frame(height: 18) }
            Button { position.move(to: 0) } label: {
                HStack(spacing: 8) {
                    if !compact { Image(systemName: "doc.text.fill").foregroundStyle(Theme.brand) }
                    Text(verbatim: book.title).fontWeight(.semibold).lineLimit(1).truncationMode(.middle)
                }.frame(minHeight: 44).contentShape(Rectangle())
            }.buttonStyle(.plain).help("回到开头").accessibilityHint("回到开头")
            Spacer(minLength: 0)
            if drawer || !expanded {
                control("大纲", "list.bullet.indent") { if drawer { panel = .outline } else { setExpanded(true) } }
            }
            if book.editable == true {
                control("新建专题页", "doc.badge.plus") { openCreatePage() }
                control("编辑当前页", "pencil") { openEditPage() }
            }
            if let documentID = activeChapter?.documentId ?? book.chapters.compactMap(\.documentId).first {
                control("可用范围", "person.2") { sharing = LibraryShareTarget(id: documentID) }
            }
            control("文内查找", "magnifyingglass") { finding = true }
            Button { panel = .sources(nil) } label: {
                HStack(spacing: 6) {
                    Image(systemName: "quote.closing")
                    if !compact { Text("来源") }
                }.frame(minWidth: 35, minHeight: 44).contentShape(Rectangle())
            }
            .buttonStyle(.plain).help("文档来源").accessibilityLabel("文档来源").disabled(book.sourceIds.isEmpty)
            if !compact { Divider().frame(height: 18) }
            control("专注阅读", "arrow.up.left.and.arrow.down.right") { setFocus(true) }
        }
        .font(Theme.font(compact ? 15 : 16))
        .padding(.horizontal, compact ? 7 : 20).frame(height: compact ? 48 : 54)
    }

    private var findBar: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass").foregroundStyle(Theme.muted)
            TextField("文内查找", text: $term)
                .textFieldStyle(.plain).autocorrectionDisabled().focused($findFocused)
                .onAppear { findFocused = true }
                .onSubmit { step(1) }
                #if os(macOS)
                .onExitCommand { stepBack() }
                .onKeyPress(.return, phases: .down) { press in
                    guard press.modifiers.contains(.shift) else { return .ignored }
                    step(-1); return .handled
                }
                #else
                .textInputAutocapitalization(.never).submitLabel(.search)
                #endif
            Text("\(matches.isEmpty ? 0 : index + 1) / \(matches.count)").monospacedDigit().font(.caption).foregroundStyle(Theme.muted).fixedSize()
            control("上一处", "chevron.up") { step(-1) }.disabled(matches.isEmpty)
            control("下一处", "chevron.down") { step(1) }.disabled(matches.isEmpty)
            control("关闭查找", "xmark", action: stepBack)
        }
        .padding(.horizontal, 14).frame(height: 54)
        .task(id: term) {
            let text = term.trimmingCharacters(in: .whitespacesAndNewlines)
            matches = []; index = 0
            guard !text.isEmpty else { return }
            do { try await Task.sleep(for: .milliseconds(120)) } catch { return }
            matches = document.lines.flatMap { $0.matches(text) }
            if let active { position.show(active) }
        }
    }

    private func step(_ delta: Int) {
        guard !matches.isEmpty else { return }
        index = (index + delta + matches.count) % matches.count
        if let active { position.show(active) }
    }

    private var activeChapter: LibraryChapter? {
        if document.lines.indices.contains(position.current),
           let idx = document.lines[position.current].chapter,
           book.chapters.indices.contains(idx) {
            return book.chapters[idx]
        }
        return book.chapters.first
    }

    private var legacyPrimaryChapter: LibraryChapter? {
        book.chapters.first { $0.documentId != nil && $0.rawContent != nil }
    }

    private var bookRef: String {
        if book.wikiBook == true { return book.id }
        return legacyPrimaryChapter?.documentId ?? book.chapters.compactMap(\.documentId).first ?? book.id
    }

    private func openCreatePage() {
        editorMode = .create
        editTitle = ""
        editSlug = ""
        editSummary = ""
        editContent = ""
        editTargetPage = nil
        editExpectedVersion = nil
        confirmDelete = false
        editorError = nil
        showingEditor = true
    }

    private func openEditPage() {
        if book.wikiBook != true {
            guard let primary = legacyPrimaryChapter, let raw = primary.rawContent, primary.version != nil else {
                model.notice = "当前文档缺少完整原文，请刷新后重试"
                return
            }
            editorMode = .edit
            editTitle = book.title
            editSlug = ""
            editSummary = primary.summary ?? ""
            editContent = raw
            editTargetPage = nil
            editExpectedVersion = primary.version
            confirmDelete = false
            editorError = nil
            showingEditor = true
            return
        }
        guard let chapter = activeChapter else { openCreatePage(); return }
        guard let raw = chapter.rawContent, let docId = chapter.documentId else {
            model.notice = "当前页面缺少完整原文，请刷新后重试"
            return
        }
        editorMode = .edit
        editTitle = chapter.title
        editSlug = chapter.pageSlug ?? ""
        editSummary = chapter.summary ?? ""
        editContent = raw
        editTargetPage = docId
        editExpectedVersion = chapter.version
        confirmDelete = false
        editorError = nil
        showingEditor = true
    }

    private var editorSheet: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text(editorMode == .create ? "新建专题页" : "编辑专题页").font(.headline)
                Spacer()
                Button("取消") { showingEditor = false }.buttonStyle(.plain)
            }
            TextField("页面标题", text: $editTitle).textFieldStyle(.roundedBorder)
            if editorMode == .create {
                TextField("页面标识（slug，可选）", text: $editSlug).textFieldStyle(.roundedBorder)
            }
            TextField("摘要（可选）", text: $editSummary).textFieldStyle(.roundedBorder)
            TextEditor(text: $editContent)
                .font(.system(.body, design: .monospaced))
                .frame(minHeight: 200)
                .overlay(RoundedRectangle(cornerRadius: 8).stroke(Theme.border, lineWidth: 1))
            if let editorError {
                Text(editorError).font(.footnote).foregroundStyle(.red)
            }
            HStack {
                if editorMode == .edit {
                    Button(confirmDelete ? "确认删除" : "删除", role: .destructive) {
                        if !confirmDelete { confirmDelete = true; return }
                        submitDelete()
                    }
                    .disabled(submitting)
                }
                Spacer()
                Button(submitting ? "保存中…" : "保存") { submitEditor() }
                    .primaryProminentButton().disabled(submitting)
            }
        }
        .padding(20)
        .frame(minWidth: 360, idealWidth: 540)
    }

    private func submitEditor() {
        let title = editTitle.trimmingCharacters(in: .whitespacesAndNewlines)
        let content = editContent.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty else { editorError = "请填写标题"; return }
        guard !content.isEmpty else { editorError = "请填写正文"; return }
        let slug = editSlug.trimmingCharacters(in: .whitespacesAndNewlines)
        let summary = editSummary.trimmingCharacters(in: .whitespacesAndNewlines)
        submitting = true; editorError = nil
        let targetKind = book.wikiBook == true ? "book" : "legacy_doc"
        Task {
            defer { submitting = false }
            do {
                if editorMode == .create {
                    let result = try await model.workspace.client.createLibraryPage(
                        book: bookRef, targetKind: targetKind, title: title,
                        slug: slug.isEmpty ? nil : slug,
                        summary: summary.isEmpty ? nil : summary,
                        content: content
                    )
                    if let warning = result.warnings.first { model.notice = warning }
                    showingEditor = false
                    await model.refresh()
                    if result.bookId != book.id {
                        replace(LibraryRoute(bookID: result.bookId, chapterID: result.chapterId))
                    } else {
                        reload()
                    }
                    return
                } else {
                    let result = try await model.workspace.client.updateLibraryPage(
                        book: bookRef, targetKind: targetKind, page: editTargetPage, title: title,
                        summary: summary,
                        content: content, expectedVersion: editExpectedVersion
                    )
                    if let warning = result.warnings.first { model.notice = warning }
                }
                showingEditor = false
                await model.refresh()
                reload()
            } catch {
                editorError = CoreError.wrap(error).message
            }
        }
    }

    private func submitDelete() {
        submitting = true; editorError = nil
        let targetKind = book.wikiBook == true ? "book" : "legacy_doc"
        let targetPage: String? = book.wikiBook == true ? editTargetPage : nil
        if book.wikiBook == true && targetPage == nil {
            submitting = false
            editorError = "缺少页面标识，请刷新后重试"
            return
        }
        Task {
            defer { submitting = false }
            do {
                let result = try await model.workspace.client.deleteLibraryTarget(
                    book: bookRef,
                    targetKind: targetKind,
                    page: targetPage,
                    expectedVersion: editExpectedVersion
                )
                showingEditor = false
                await model.refresh()
                if result.bookDeleted { back() } else { reload() }
            } catch {
                editorError = CoreError.wrap(error).message
            }
        }
    }

    private func outline(drawer: Bool) -> some View {
        VStack(spacing: 0) {
            HStack {
                Text("大纲").font(.headline)
                Spacer()
                control("收起大纲", drawer ? "xmark" : "sidebar.left") {
                    if drawer { panel = nil } else { setExpanded(false) }
                }
            }.padding(.horizontal, 18).padding(.top, 14)
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 1) {
                        ForEach(document.headings) { heading in
                            let selected = position.current == heading.id
                            Button {
                                if drawer { panel = nil }
                                position.move(to: heading.id)
                            } label: {
                                Text(verbatim: heading.content.plain)
                                    .font(Theme.font(heading.kind == .heading ? 14 : 15, weight: selected || heading.kind == nil ? .semibold : .regular))
                                    .foregroundStyle(selected ? Theme.brandInk : heading.kind == nil ? Theme.foreground : Theme.muted)
                                    .multilineTextAlignment(.leading).lineLimit(3)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .padding(.leading, heading.kind == .heading ? 29 : 14).padding(.vertical, drawer ? 12 : 9)
                                    .overlay(alignment: .leading) {
                                        Rectangle().fill(selected ? Theme.brand : Theme.border).frame(width: selected ? 2.5 : 1)
                                    }
                                    .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : []).id(heading.id)
                        }
                    }.padding(.horizontal, 20).padding(.vertical, 12)
                }
                .onChange(of: position.current, initial: true) { _, id in if id != 0 { proxy.scrollTo(id) } }
            }
        }.background(Theme.card)
    }

    @ViewBuilder private func overlay(_ panel: ReaderPanel, width: CGFloat) -> some View {
        let leading = panel == .outline
        ZStack(alignment: leading ? .leading : .trailing) {
            Color.black.opacity(0.18).ignoresSafeArea().onTapGesture { self.panel = nil }
            Group {
                switch panel {
                case .outline: outline(drawer: true)
                case .sources(let target):
                    LibrarySources(model: model, book: book, target: target) { self.panel = nil }
                }
            }
            .frame(width: leading ? min(width * 0.87, 360) : (width <= 680 ? width : min(width * 0.48, 480)))
            .frame(maxHeight: .infinity).background(Theme.card).accessibilityAddTraits(.isModal)
        }
    }

    private func pages(compact: Bool) -> some View {
        GeometryReader { viewport in
            let height = viewport.size.height
            let margin: CGFloat = compact ? 19 : 38
            let width = max(1, min(viewport.size.width - 2 * margin, wide ? 1020 : 770))
            ScrollViewReader { proxy in
                ScrollView {
                    ZStack(alignment: .topLeading) {
                        VStack(alignment: .leading, spacing: 0) {
                            ForEach(document.lines) { line in
                                row(line, width: width)
                                    .background {
                                        GeometryReader { frame in
                                            Color.clear.preference(key: LibraryFrames.self, value: [line.id: frame.frame(in: .named("library.text"))])
                                        }
                                    }
                            }
                        }
                        .padding(.top, compact ? 20 : 42).padding(.bottom, 78)
                        .coordinateSpace(name: "library.text")
                        .onPreferenceChange(LibraryFrames.self) { [position, height] frames in
                            MainActor.assumeIsolated { position.layout(frames, height: height) }
                        }
                        // A one-point target allows precise fractional restoration even
                        // on iOS 17 / macOS 14, independent of the current font metrics.
                        if let jump = position.jump {
                            VStack(spacing: 0) {
                                Color.clear.frame(width: 1, height: jump.y)
                                Color.clear.frame(width: 1, height: 1).id(jump.id)
                            }
                            .allowsHitTesting(false).accessibilityHidden(true)
                            .task(id: jump.id) {
                                await Task.yield()
                                guard !Task.isCancelled, jump.id == position.jump?.id else { return }
                                proxy.scrollTo(jump.id, anchor: .top)
                                do { try await Task.sleep(for: .milliseconds(80)) } catch { return }
                                position.settled(jump)
                            }
                        }
                    }
                    .frame(maxWidth: .infinity)
                    .onGeometryChange(for: CGFloat.self) { -$0.frame(in: .named("library.viewport")).minY } action: { y in
                        position.scroll(to: y)
                    }
                }
                .coordinateSpace(name: "library.viewport")
                .onChange(of: height) { _, h in
                    position.resize(height: h)
                    if let active { position.show(active) }
                }
                .environment(\.openURL, OpenURLAction { url in
                    guard url.scheme == "nxb-citation", url.host == "source", let number = Int(url.lastPathComponent),
                          number > 0, number <= book.sourceIds.count else { return .discarded }
                    findFocused = false
                    panel = .sources(book.sourceIds[number - 1]); return .handled
                })
            }
        }
    }

    private func row(_ line: LibraryLine, width: CGFloat) -> some View {
        let chapter = line.chapter.map { book.chapters[$0] }
        let status = line.kind == nil ? summary.chapters.first(where: { $0.id == chapter?.id }) : nil
        let isSaved = status?.saved ?? chapter?.saved ?? false
        return LibraryLineView(line: line, book: book, size: size, width: width,
                               match: active?.line == line.id ? active : nil, saved: isSaved,
                               saving: chapter.map { saving.contains($0.id) } ?? false,
                               toggleSaved: {
                                   guard let chapter, saving.insert(chapter.id).inserted else { return }
                                   let update = LibraryReadingUpdate(bookId: book.id, chapter: chapter, saved: !isSaved)
                                   Task { await model.record(update); saving.remove(chapter.id) }
                               }, open: { next in
                                   if next.bookID == book.id, let cid = next.chapterID,
                                      let targetLine = document.lines.first(where: { $0.location == .chapter(cid) }) {
                                       position.move(to: targetLine.id)
                                       return
                                   }
                                   position.flush()
                                   open(next)
                               })
            .background(position.flash == line.id && !finding ? Theme.brandSoft : Color.clear, in: RoundedRectangle(cornerRadius: 7))
    }
}

private struct LibrarySources: View {
    let model: LibraryModel
    let book: LibraryBook
    let target: String?
    let close: () -> Void
    @State private var sources: [LibrarySource]?
    @State private var failure: String?
    @State private var retry = 0

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("文档来源").font(.headline)
                Spacer()
                Button(action: close) { Image(systemName: "xmark").frame(width: 44, height: 44).contentShape(Rectangle()) }
                    .buttonStyle(.plain).accessibilityLabel("关闭来源")
            }.padding(.leading, 19).padding(.trailing, 6).frame(minHeight: 50)
            Divider()
            if let sources { list(sources) }
            else if let failure { LibraryFailure(message: failure) { retry += 1 } }
            else { ProgressView("正在读取来源…").frame(maxWidth: .infinity, maxHeight: .infinity) }
        }.task(id: retry) { await load() }
    }

    private func load() async {
        failure = nil
        do {
            let result = try await model.workspace.librarySources(bookID: book.id, revision: book.revision)
            guard !Task.isCancelled, model.current else { return }
            let indexed = Dictionary(result.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            let ordered = book.sourceIds.compactMap { indexed[$0] }
            guard ordered.count == book.sourceIds.count else { throw CoreError.identityChanged("来源已变化") }
            sources = ordered
        } catch { if !model.handle(error, stale: true) { failure = CoreError.wrap(error).message } }
    }

    private func list(_ sources: [LibrarySource]) -> some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    Text(verbatim: book.title).font(.title2.bold()).padding(.horizontal, 18).padding(.top, 22)
                    Text(verbatim: book.byline).font(.subheadline).foregroundStyle(Theme.muted).padding(.horizontal, 18).padding(.top, 6)
                    ForEach(sources.indices, id: \.self) { i in
                        let source = sources[i]
                        if i == 0 || sources[i - 1].chapterId != source.chapterId,
                           let title = book.chapters.first(where: { $0.id == source.chapterId })?.title {
                            Text(verbatim: title).font(.headline).accessibilityAddTraits(.isHeader)
                                .padding(.horizontal, 18).padding(.top, 26).padding(.bottom, 6)
                        }
                        sourceRow(source, number: i + 1).id(source.id)
                        Divider().padding(.horizontal, 18)
                    }
                }.padding(.bottom, 30)
            }
            .task {
                if let target {
                    await Task.yield()
                    if !Task.isCancelled { proxy.scrollTo(target, anchor: .center) }
                }
            }
        }
    }

    private func sourceKind(_ source: LibrarySource) -> String {
        if source.quote?.isEmpty == false { return "原话" }
        switch source.origin {
        case .manual, .nexagent: return "文档摘录"
        case .user, .conversation: return "提取的记忆"
        default: return source.origin.label
        }
    }

    private func sourceRow(_ source: LibrarySource, number: Int) -> some View {
        let kind = sourceKind(source)
        return VStack(alignment: .leading, spacing: 9) {
            HStack(alignment: .firstTextBaseline) {
                Text(verbatim: "[\(number)]").fontWeight(.semibold).foregroundStyle(Theme.brandInk)
                Text(verbatim: source.contributor.map { $0 + " · " + kind } ?? kind).fontWeight(.medium)
                Spacer(minLength: 4)
                if source.updatedAt > 0 {
                    let date = Date(timeIntervalSince1970: source.updatedAt / 1000)
                    Text("更新于 \(date.formatted(date: .abbreviated, time: .shortened))").foregroundStyle(Theme.muted).font(.caption)
                }
            }.font(.subheadline)
            if !source.title.isEmpty, source.title != source.contributor, source.title != source.content {
                Text(verbatim: source.title).font(.subheadline.weight(.medium)).textSelection(.enabled)
            }
            if let quote = source.quote, !quote.isEmpty {
                Text(verbatim: "“" + quote + "”").lineSpacing(5).textSelection(.enabled).accessibilityLabel("原话：\(quote)")
                DisclosureGroup("提取的记忆") { Text(verbatim: source.content).lineSpacing(4).textSelection(.enabled) }
                    .font(.subheadline)
            } else {
                Text(verbatim: source.content).lineSpacing(5).textSelection(.enabled)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 18).padding(.vertical, 15)
        .background(source.id == target ? Theme.brandSoft : Color.clear)
    }
}
