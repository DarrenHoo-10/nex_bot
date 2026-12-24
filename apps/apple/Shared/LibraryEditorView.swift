import SwiftUI
import NexClientKit

struct LibraryEditorView: View {
    let model: LibraryModel
    @Bindable var draft: LibraryDraft
    @State private var input: LibraryTextInput
    @State private var preview = false
    @State private var confirming = false
    @State private var choosingPage = false
    private struct Review: Identifiable {
        let id: String
        let title: String
        let blocks: [LibraryBlock]
        let links: LibraryPageLinks
    }
    @State private var review: Review?
    @State private var loading = false
    @State private var refocusTask: Task<Void, Never>?
    @FocusState private var naming: Bool
    @AppStorage("nexbot.library.font") private var font = 16
    @ScaledMetric(relativeTo: .body) private var scale: CGFloat = 1

    init(model: LibraryModel, draft: LibraryDraft) {
        self.model = model
        self.draft = draft
        _input = State(initialValue: LibraryTextInput(draft))
    }

    private var size: CGFloat { CGFloat(font) * scale }
    private var book: LibraryBookSummary? { model.shelf?.books.first { $0.id == draft.bookID } }
    private var busy: Bool { draft.saving || draft.receipt != nil }

    var body: some View {
        GeometryReader { frame in
            layout(frame.size)
        }
        .background(Theme.card.ignoresSafeArea()).foregroundStyle(Theme.foreground).tint(Theme.brandInk)
        .disabled(busy || confirming)
        #if os(iOS)
        .libraryBack(cancel)
        .simultaneousGesture(DragGesture(minimumDistance: 32).onEnded { drag in
            guard drag.startLocation.y <= 54, drag.translation.height > 80,
                  drag.translation.height > abs(drag.translation.width) * 1.5 else { return }
            cancel()
        })
        #else
        .background(MacEditorEscapeMonitor(input: input, active: !busy && !confirming && review == nil, onCancel: cancel))
        #endif
        .libraryDiscardConfirmation($confirming) { model.editor.draft = nil }
        .sheet(item: $review) { page in reviewPage(page) }
        .onChange(of: draft.content) { previous, next in
            guard !preview, !choosingPage, !input.composing, draft.wiki,
                  next.utf16.count == previous.utf16.count + 1 else { return }
            choosingPage = input.prepareLink(typed: true)
        }
        .onChange(of: choosingPage) { wasOpen, isOpen in
            if wasOpen && !isOpen { input.cancelLink() }
        }
        .onDisappear { refocusTask?.cancel() }
        .task {
            if draft.title.isEmpty { naming = true }
            else if !draft.conflict {
                await Task.yield()
                if !Task.isCancelled { input.focus() }
            }
        }
    }

    private func layout(_ viewport: CGSize) -> some View {
        let compact = viewport.width <= 680
        let width = libraryColumnWidth(viewport.width, compact: compact)
        return VStack(spacing: 0) {
            toolbar(compact: compact)
            VStack(alignment: .leading, spacing: compact ? 14 : 19) {
                if draft.conflict { conflictBar }
                if let error = draft.error { Text(verbatim: error).foregroundStyle(Theme.danger).font(.footnote) }
                if preview {
                    LibraryPreview(title: draft.title, blocks: LibraryMarkdown.blocks(draft.content),
                                   links: LibraryPageLinks(book), width: width, size: size, open: openPage)
                } else {
                    writing(width: width, height: viewport.height)
                }
            }
            .frame(width: width, alignment: .leading)
            .padding(.top, viewport.height < 360 ? 4 : (compact ? 20 : 42))
            if !preview { formatBar.layoutPriority(1) }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    }

    private func cancel() {
        guard !busy else { return }
        if choosingPage { choosingPage = false }
        else if review != nil { review = nil }
        else if draft.dirty { confirming = true }
        else { model.editor.draft = nil }
    }

    private func toolbar(compact: Bool) -> some View {
        HStack(spacing: compact ? 8 : 14) {
            Button("取消", action: cancel).buttonStyle(.plain).frame(minHeight: 44)
            if !compact, !draft.isBook, let book {
                Text(verbatim: book.title).foregroundStyle(Theme.muted).lineLimit(1)
            }
            Spacer(minLength: 0)
            if !draft.isBook {
                Picker("模式", selection: $preview) {
                    Text("编辑").tag(false)
                    Text("预览").tag(true)
                }
                .labelsHidden().pickerStyle(.segmented).frame(width: 116)
            }
            Button(busy ? "保存中…" : draft.bookID == nil ? "创建" : "保存") { draft.save(in: model) }
                .primaryProminentButton().disabled(!draft.canSave || draft.conflict)
                .keyboardShortcut("s", modifiers: .command)
        }
        .font(Theme.font(compact ? 15 : 16))
        .padding(.horizontal, compact ? 13 : 20).frame(height: compact ? 48 : 54)
    }

    @ViewBuilder private func writing(width: CGFloat, height: CGFloat) -> some View {
        if draft.isBook && height > 355 {
            LibraryCoverPicker(cover: $draft.cover, width: width, small: height < 500)
        }
        TextField(draft.isBook ? "书名" : "标题", text: $draft.title)
            .textFieldStyle(.plain).lineLimit(1)
            .font(Theme.font(size * (width <= 640 ? 1.875 : 2.1875), weight: .semibold))
            .focused($naming).submitLabel(.next).onSubmit { input.focus() }
            .onChange(of: draft.title) { _, next in
                let singleLine = next.replacingOccurrences(of: #"[\r\n]+"#, with: " ", options: .regularExpression)
                let clamped = singleLine.count > 200 ? String(singleLine.prefix(200)) : singleLine
                if clamped != next { draft.title = clamped }
            }
        ZStack(alignment: .topLeading) {
            if draft.content.isEmpty && !input.composing {
                Text(draft.isBook ? "写点开头，也可以先空着" : "正文")
                    .font(Theme.font(size)).foregroundStyle(Theme.muted.opacity(0.7)).allowsHitTesting(false)
            }
            LibraryTextEditor(input: input, size: size, onCancel: cancel)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        if draft.content.utf16.count > 45_000 {
            Text(verbatim: "\(draft.content.utf16.count) / 50000").font(.caption).monospacedDigit()
                .foregroundStyle(draft.content.utf16.count > 50_000 ? Theme.danger : Theme.muted)
        }
    }

    private var conflictBar: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("这一页刚在别处改过。").fontWeight(.medium)
            HStack(spacing: 18) {
                Button("查看新内容") { openPage(draft.documentID) }
                Button("用我的覆盖") { draft.save(in: model, overwrite: true) }.disabled(!draft.canSave)
                if loading { ProgressView().controlSize(.small) }
            }.buttonStyle(.plain).foregroundStyle(Theme.brandInk).disabled(loading)
        }.font(.subheadline)
    }

    private func openPage(_ id: String?) {
        guard !loading, let id, let bookID = draft.bookID else { return }
        loading = true
        Task {
            defer { loading = false }
            do {
                let fresh: LibraryBook
                if draft.conflict && id == draft.documentID {
                    fresh = try await draft.latest(in: model)
                } else {
                    fresh = try await model.workspace.memoryBook(id: bookID)
                }
                guard draft.matches(model) else { return }
                guard fresh.id == bookID, let page = fresh.chapters.first(where: { $0.documentId == id }) else {
                    draft.error = "该页面已不可用"
                    return
                }
                let title = page.isIndex == true || fresh.wikiBook != true ? fresh.title : page.title
                let blocks = fresh.wikiBook == true ? LibraryMarkdown.readingBlocks(page, bookTitle: fresh.title)
                    : LibraryMarkdown.blocks(page.rawContent ?? "")
                draft.error = nil
                review = Review(id: page.id, title: title, blocks: blocks, links: LibraryPageLinks(fresh))
            } catch {
                if !model.handle(error) { draft.error = CoreError.wrap(error).message }
            }
        }
    }

    private func reviewPage(_ page: Review) -> some View {
        VStack(spacing: 12) {
            HStack {
                Spacer()
                Button("继续编辑") { review = nil }.buttonStyle(.plain).foregroundStyle(Theme.brandInk)
            }
            GeometryReader { frame in
                LibraryPreview(title: page.title, blocks: page.blocks, links: page.links,
                               width: frame.size.width, size: size, open: { _ in })
            }
        }
        .padding(20).background(Theme.card)
        #if os(macOS)
        .frame(minWidth: 460, idealWidth: 640, minHeight: 380, idealHeight: 550)
        #endif
    }

    private var formatBar: some View {
        HStack(spacing: 0) {
            ForEach(LibraryFormat.allCases, id: \.self) { format in
                Button { input.apply(format) } label: {
                    Image(systemName: format.symbol)
                        .frame(maxWidth: .infinity, minHeight: 44).contentShape(Rectangle())
                }
                .help(format.rawValue).accessibilityLabel(format.rawValue)
            }
            if draft.wiki {
                Button { choosingPage = input.prepareLink() } label: {
                    HStack(spacing: 6) {
                        Image(systemName: "link")
                        #if os(macOS)
                        Text("链接页面").font(.subheadline).fixedSize()
                        #endif
                    }
                    .frame(maxWidth: .infinity, minHeight: 44).contentShape(Rectangle())
                }
                .help("链接页面").accessibilityLabel("链接页面")
                .popover(isPresented: $choosingPage, arrowEdge: .bottom) {
                    LibraryPagePicker(book: book, excluding: draft.documentID) { page in
                        choosingPage = false
                        if let page {
                            input.link(LibraryPageLinks.markup(page))
                        } else {
                            input.cancelLink()
                        }
                        refocusEditor()
                    }
                }
            }
        }
        .buttonStyle(.plain).font(Theme.font(16)).padding(.horizontal, 8)
        #if os(macOS)
        .frame(maxWidth: 366)
        .background(Theme.popover, in: RoundedRectangle(cornerRadius: 15))
        .shadow(color: Theme.shadowInk.opacity(0.14), radius: 12, y: 3)
        .padding(.vertical, 18)
        #else
        .padding(.vertical, 4).background(Theme.card)
        #endif
    }

    private func refocusEditor() {
        refocusTask?.cancel()
        refocusTask = Task { @MainActor in
            for delay in [80, 220] {
                try? await Task.sleep(for: .milliseconds(delay))
                guard !Task.isCancelled, !preview, !choosingPage, review == nil, !confirming,
                      draft.matches(model) else { return }
                if input.focus() { return }
            }
        }
    }
}

private struct LibraryCoverPicker: View {
    @Binding var cover: LibraryCover
    let width: CGFloat
    let small: Bool
    private let options: [LibraryCover] = [.nex, .tech, .work, .read, .travel, .notes]

    var body: some View {
        HStack(alignment: width < 460 ? .center : .bottom, spacing: 20) {
            FeltLibraryMark(cover: cover, size: small ? 68 : min(100, width * 0.3))
            let columns = width < 460 ? 3 : 6
            LazyVGrid(columns: Array(repeating: GridItem(.fixed(42)), count: columns), spacing: 6) {
                ForEach(options, id: \.rawValue) { choice in
                    let selected = choice == cover
                    let shape = RoundedRectangle(cornerRadius: 12)
                    Button { cover = choice } label: {
                        PlushAvatarBody(avatar: FeltLibraryMark(cover: choice).companion, state: .idle, size: 28, animated: false)
                            .frame(width: 42, height: 42).background(selected ? Theme.wash : .clear, in: shape)
                            .overlay { if selected { shape.strokeBorder(Theme.foreground, lineWidth: 2) } }
                            .contentShape(shape)
                    }
                    .buttonStyle(.plain).accessibilityLabel(choice.rawValue)
                    .accessibilityAddTraits(selected ? .isSelected : [])
                }
            }.fixedSize()
        }.padding(.bottom, small ? 0 : 12)
    }
}

private struct LibraryPagePicker: View {
    let book: LibraryBookSummary?
    let excluding: String?
    let choose: (LibraryChapterSummary?) -> Void
    @State private var query = ""
    @State private var selected = 0
    @FocusState private var searching: Bool

    private var pages: [LibraryChapterSummary] {
        (book?.chapters ?? []).filter { page in
            page.documentId != nil && page.documentId != excluding && page.pageSlug != nil &&
                (query.isEmpty || page.title.localizedStandardContains(query) || page.pageSlug?.localizedStandardContains(query) == true ||
                 (page.isIndex == true && "总览".localizedStandardContains(query)))
        }
    }

    var body: some View {
        VStack(spacing: 12) {
            HStack {
                TextField("查找页面", text: $query).textFieldStyle(.plain).focused($searching)
                    .onChange(of: query) { selected = 0 }
                    .onSubmit { if pages.indices.contains(selected) { choose(pages[selected]) } }
                    .onKeyPress(.upArrow) { move(-1); return .handled }
                    .onKeyPress(.downArrow) { move(1); return .handled }
                Button("取消") { choose(nil) }.buttonStyle(.plain).keyboardShortcut(.cancelAction)
            }
            if pages.isEmpty {
                Text("没有可链接的页面").foregroundStyle(Theme.muted).frame(maxHeight: .infinity)
            } else {
                results
            }
        }
        .padding(16).background(Theme.card).onAppear { searching = true }
        #if os(macOS)
        .frame(width: 310, height: 280)
        #else
        .presentationDetents([.medium, .large])
        #endif
    }

    private func move(_ step: Int) {
        let count = pages.count
        guard count > 0 else { return }
        selected = (selected + step + count) % count
    }

    private var results: some View {
        let visible = pages
        return ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(visible.indices, id: \.self) { index in
                        let page = visible[index]
                        Button { choose(page) } label: {
                            Label(page.isIndex == true ? "总览" : page.title, systemImage: "doc.text").lineLimit(1)
                                .padding(.horizontal, 8)
                                .frame(maxWidth: .infinity, minHeight: 42, alignment: .leading)
                                .background(selected == index ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: 8))
                                .contentShape(Rectangle())
                        }.buttonStyle(.plain).id(index)
                    }
                }
            }.onChange(of: selected) { _, next in proxy.scrollTo(next) }
        }
    }
}

private struct LibraryPreview: View {
    let title: String
    let blocks: [LibraryBlock]
    let links: LibraryPageLinks
    let width, size: CGFloat
    let open: (String?) -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                Text(verbatim: title).font(Theme.font(size * (width <= 640 ? 1.875 : 2.1875), weight: .semibold))
                ForEach(blocks.indices, id: \.self) { i in
                    let block = blocks[i]
                    let line = LibraryLine(i, .block("", block.id), title: block.text, block: block, links: links)
                    LibraryBlockView(line: line, size: size, width: width, match: nil)
                        .padding(.top, block.kind == .heading ? 26 : 15)
                }
            }
            .frame(width: width, alignment: .leading).padding(.bottom, 44)
        }
        .environment(\.openURL, OpenURLAction { url in
            guard url.scheme == "nxb-page", let index = Int(url.lastPathComponent),
                  let id = links.documentID(at: index) else { return .discarded }
            open(id)
            return .handled
        })
    }
}
