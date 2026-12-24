import SwiftUI
import NexClientKit

struct MemoryDetailView: View {
    let model: LibraryModel
    let summary: MemoryEntry
    let back: () -> Void

    @State private var detail: MemoryDetail?
    @State private var loadedRequest: [String] = []
    @State private var failure: String?
    @State private var retry = 0
    @State private var sharing: LibraryShareTarget?
    @State private var opening = false
    @AccessibilityFocusState private var headingFocused: Bool
    @ScaledMetric private var blockSize: CGFloat = 16
    @Environment(\.dynamicTypeSize) private var dynamicType
    #if os(macOS)
    @Environment(UIState.self) private var ui
    #else
    @Environment(Navigation.self) private var nav
    #endif

    private var request: [String] {
        [summary.id, model.feed?.revision ?? "", String(model.mutation), String(model.workspace.sync?.privacyEpoch ?? 0), String(retry)]
    }
    /// The list is read again after every write, so it is never behind the page.
    private var entry: MemoryEntry { summary }
    private var project: String { model.project(entry.project)?.name ?? "记忆" }

    var body: some View {
        GeometryReader { geo in
            let width = max(1, min(geo.size.width - 38, 730))
            let compact = geo.size.width < 680 || dynamicType.isAccessibilitySize
            VStack(spacing: 0) {
                toolbar.frame(width: width).padding(.top, compact ? 8 : 18)
                LibraryNotice(model: model)
                ScrollView {
                    VStack(alignment: .leading, spacing: 0) {
                        if failure == nil {
                            heading(compact: compact)
                            if !entry.open.isEmpty { remaining }
                        }
                        if let detail {
                            contents(detail, width: width, compact: compact)
                        } else if let failure {
                            LibraryFailure(message: failure) { retry += 1 }
                        } else { ProgressView().padding(.top, 24) }
                    }
                    .frame(width: width, alignment: .leading)
                    .padding(.top, compact ? 18 : 34).padding(.bottom, 110)
                }
            }.frame(maxWidth: .infinity)
        }
        .background(Theme.card)
        .libraryBack(back)
        .onAppear { headingFocused = true }
        .task(id: request) { await load(request) }
        .sheet(item: $sharing) { target in
            if model.current, detail?.page?.documentId == target.id {
                LibraryShareView(documentID: target.id, model: model)
            }
        }
    }

    private func load(_ key: [String]) async {
        failure = nil
        guard model.current else { return }
        do {
            let next = try await model.workspace.memoryDetail(id: summary.id)
            guard !Task.isCancelled, model.current, key == request else { return }
            guard next.entry.id == summary.id else { failure = "记忆已失效"; return }
            detail = next
            loadedRequest = key
        } catch {
            guard !model.handle(error), key == request else { return }
            detail = nil
            loadedRequest = []
            let wrapped = CoreError.wrap(error)
            if wrapped.status == 404 || wrapped.status == 410 {
                failure = "记忆已失效"
                await model.refresh()
            } else { failure = wrapped.message }
        }
    }

    private var toolbar: some View {
        HStack(spacing: 4) {
            Button(action: back) {
                HStack(spacing: 6) {
                    Image(systemName: "arrow.left")
                    Text(verbatim: project).lineLimit(1)
                }.frame(minHeight: 44).contentShape(Rectangle())
            }.buttonStyle(.plain).foregroundStyle(Theme.memoryText)
            Spacer(minLength: 0)
            if failure == nil { actions }
        }.memoryFont(16)
    }

    @ViewBuilder private var actions: some View {
        let item = entry
        Button {
            Task {
                await model.write { try await $0.saveLibraryMemory(id: item.id, saved: !item.saved) }
            }
        } label: {
            Image(systemName: item.saved ? "star.fill" : "star")
                .foregroundStyle(item.saved ? Theme.approval : Theme.memoryText)
                .frame(width: 40, height: 44).contentShape(Rectangle())
        }.buttonStyle(.plain).accessibilityLabel(item.saved ? "取消收藏" : "收藏")
            .help(item.saved ? "取消收藏" : "收藏").disabled(model.writing)
        let editableText = loadedRequest == request ? detail?.editableText : nil
        if let page = detail?.page {
            Button { edit(page) } label: {
                Image(systemName: "pencil").frame(width: 40, height: 44).contentShape(Rectangle())
            }
            .buttonStyle(.plain).disabled(opening || model.writing).accessibilityLabel("编辑").help("编辑")
            MemoryEntryMenu(model: model, entry: item, editableText: editableText) { sharing = LibraryShareTarget(id: page.documentId) }
        } else {
            MemoryEntryMenu(model: model, entry: item, editableText: editableText)
        }
    }

    private func edit(_ page: MemoryDetail.Page) {
        guard !opening, model.current else { return }
        opening = true
        let key = request
        Task {
            defer { opening = false }
            do {
                let book = try await model.workspace.memoryBook(id: page.bookId)
                guard model.current, model.navigation.memoryID == summary.id, request == key else { return }
                guard book.id == page.bookId, book.editable == true,
                      let chapter = book.chapters.first(where: { $0.id == page.chapterId && $0.documentId == page.documentId }),
                      chapter.rawContent != nil else { model.notice = "该页面已不可用"; return }
                model.beginEditing(book, chapter: chapter)
            } catch {
                if !model.handle(error) { model.notice = CoreError.wrap(error).message }
            }
        }
    }

    private func heading(compact: Bool) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(verbatim: entry.title).memoryFont(compact ? 26 : 31, .semibold)
                    .accessibilityAddTraits(.isHeader).accessibilityFocused($headingFocused).textSelection(.enabled)
                if entry.scope == .restricted { Image(systemName: "lock.fill").accessibilityLabel("受限") }
            }
            if !entry.conclusion.isEmpty {
                Text(verbatim: entry.conclusion).memoryFont(17).lineSpacing(6)
                    .foregroundStyle(Theme.memoryText).textSelection(.enabled)
            }
        }
    }

    private var remaining: some View {
        HStack(spacing: 12) {
            Text(verbatim: "还差：" + entry.open).memoryFont(15)
            Spacer(minLength: 0)
            Button("已解决") {
                Task { await model.write { try await $0.resolveLibraryMemory(id: summary.id) } }
            }.memoryFont(15, .semibold).buttonStyle(.plain).disabled(model.writing).fixedSize()
        }
        .padding(.horizontal, 16).padding(.vertical, 14)
        .foregroundStyle(Theme.memoryAmberInk)
        .background(Theme.memoryAmber, in: RoundedRectangle(cornerRadius: 14)).padding(.top, 22)
    }

    @ViewBuilder private func contents(_ page: MemoryDetail, width: CGFloat, compact: Bool) -> some View {
        if page.sections.isEmpty {
            ForEach(page.blocks.indices, id: \.self) { index in
                let block = page.blocks[index]
                let line = LibraryLine(index, .block("", block.id), title: block.text, block: block)
                LibraryBlockView(line: line, size: blockSize, width: width, match: nil)
                    .padding(.top, block.kind == .heading ? 26 : 15)
            }
        } else {
            ForEach(page.sections.indices, id: \.self) { index in
                let section = page.sections[index]
                sectionTitle(section.title)
                ForEach(section.lines.indices, id: \.self) { number in
                    line(section.lines[number], compact: compact)
                }
            }
        }
        if !page.origins.isEmpty {
            sectionTitle("来自")
            ForEach(page.origins.indices, id: \.self) { index in
                origin(page.origins[index])
            }
        }
    }

    private func sectionTitle(_ name: String) -> some View {
        Text(verbatim: name).memoryFont(20, .semibold).accessibilityAddTraits(.isHeader)
            .padding(.top, 34).padding(.bottom, 6)
    }

    private func line(_ item: MemoryDetail.Line, compact: Bool) -> some View {
        let layout = compact ? AnyLayout(VStackLayout(alignment: .leading, spacing: 3))
                             : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 16))
        return layout {
            Text(verbatim: item.text).memoryFont(16).lineSpacing(5).textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
            if !item.label.isEmpty {
                Text(verbatim: item.label).memoryFont(12.5, item.mine ? .medium : .regular)
                    .foregroundStyle(item.mine ? Theme.brandInk : Theme.muted)
            }
        }.padding(.vertical, 8)
    }

    @ViewBuilder private func origin(_ item: MemoryOrigin) -> some View {
        let label = HStack(alignment: .firstTextBaseline, spacing: 12) {
            Image(systemName: "bubble.left").foregroundStyle(Theme.muted).accessibilityHidden(true)
            Text(verbatim: item.title).memoryFont(15).multilineTextAlignment(.leading)
            Spacer(minLength: 0)
            Text(verbatim: MemoryTime.display(item.at, source: true)).memoryFont(12.5).foregroundStyle(Theme.muted)
        }.frame(minHeight: 44).contentShape(Rectangle())
        if let key = item.sessionKey, !key.isEmpty, canOpenSession {
            Button { openSession(key) } label: { label }.buttonStyle(.plain)
        } else { label }
    }

    private var canOpenSession: Bool {
        #if os(macOS)
        ui.activeAgents != nil
        #else
        true
        #endif
    }

    private func openSession(_ key: String) {
        guard model.current else { return }
        #if os(macOS)
        guard let agents = ui.activeAgents else { return }
        ui.page = .agents
        ui.agentTimeline = false
        ui.agentBoard = false
        ui.agentComposing = nil
        agents.start()
        agents.select(key)
        #else
        nav.selectTab(.agent, target: key)
        #endif
    }
}
