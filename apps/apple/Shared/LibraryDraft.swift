import Foundation
import Observation
import NexClientKit

/// Owned by the library window, above the foreground revalidation boundary.
/// Never retain the open book, the shelf or the editor's model here.
@MainActor @Observable
final class LibraryEditing {
    var draft: LibraryDraft?
}

extension LibraryModel {
    func beginEditing(_ book: LibraryBook? = nil, chapter: LibraryChapter? = nil) {
        guard current, editor.draft == nil, let epoch = workspace.sync?.privacyEpoch else { return }
        editor.draft = LibraryDraft(book: book, chapter: chapter, epoch: epoch)
    }
}

@MainActor @Observable
final class LibraryDraft {
    struct Receipt {
        let bookID: String
        let chapterID: String?
        let documentID: String?
        let warning: String?
    }

    let epoch: Int
    let bookID, documentID: String?
    let isBook, wiki: Bool
    private let bookRef, originalTitle, originalContent: String
    private let originalCover: LibraryCover
    private let originalVersion: Int?
    private var viewedVersion: Int?
    var title: String
    var content: String
    var cover: LibraryCover
    var saving = false
    var composing = false
    var conflict = false
    var error: String?
    var receipt: Receipt?
    @ObservationIgnored var selection: NSRange?

    init(book: LibraryBook?, chapter: LibraryChapter?, epoch: Int) {
        self.epoch = epoch
        bookID = book?.id
        documentID = chapter?.documentId
        originalVersion = chapter?.version
        let isWiki = book?.wikiBook == true
        wiki = isWiki
        let overview = isWiki && chapter?.isIndex == true
        isBook = book == nil || overview
        let ref = book?.chapters.compactMap(\.documentId).first
        bookRef = (isWiki ? book?.id : ref) ?? ""
        let pageTitle = chapter == nil ? "" : ((overview || !isWiki) ? book?.title : chapter?.title) ?? ""
        let raw = (chapter?.rawContent ?? "")
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        let body = overview ? LibraryMarkdown.overview(raw, title: pageTitle) : raw
        let selected: LibraryCover
        switch book?.cover ?? .nex {
        case .invest: selected = .work
        case .me: selected = .travel
        case let other: selected = other
        }
        originalTitle = pageTitle; title = pageTitle
        originalContent = body; content = body
        originalCover = selected; cover = selected
    }

    var dirty: Bool { title != originalTitle || content != originalContent || cover != originalCover }
    var trimmedTitle: String { title.trimmingCharacters(in: .whitespacesAndNewlines) }
    var canSave: Bool {
        !composing && dirty && !trimmedTitle.isEmpty && !saving && receipt == nil && content.utf16.count <= 50_000
            && (isBook || !content.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
    }

    func matches(_ model: LibraryModel) -> Bool {
        model.current && model.editor.draft === self && model.workspace.sync?.privacyEpoch == epoch
    }

    func latest(in model: LibraryModel) async throws -> LibraryBook {
        guard matches(model), let bookID, let documentID else { throw CoreError.cancelled }
        let book = try await model.workspace.memoryBook(id: bookID)
        guard matches(model), book.id == bookID, book.editable == true,
              let page = book.chapters.first(where: { $0.documentId == documentID }),
              page.rawContent != nil, (page.isIndex == true) == isBook, let version = page.version else {
            throw CoreError(kind: .unsupported, message: "该页面已不可用")
        }
        viewedVersion = version
        return book
    }

    func save(in model: LibraryModel, overwrite: Bool = false) {
        guard matches(model), canSave, !conflict || overwrite else { return }
        let body = content.trimmingCharacters(in: .whitespacesAndNewlines)
        saving = true
        error = nil
        Task {
            defer { saving = false }
            do {
                // Even a deliberate overwrite must not clobber a third revision
                // that arrived after the user viewed the conflicting version.
                if overwrite && viewedVersion == nil { _ = try await latest(in: model) }
                guard matches(model) else { return }
                let version = overwrite ? viewedVersion : originalVersion
                receipt = try await write(model, body: body, expected: version)
            } catch {
                let failure = CoreError.wrap(error)
                if failure.status == 409 && documentID != nil && failure.kind != .identityChanged {
                    viewedVersion = nil
                    conflict = true
                    if overwrite { self.error = "期间又有新修改，请再次确认覆盖" }
                } else if !model.handle(error) || !model.current {
                    self.error = failure.message
                }
            }
        }
    }

    private func write(_ model: LibraryModel, body: String, expected: Int?) async throws -> Receipt {
        let client = model.workspace.client
        let name = trimmedTitle
        guard let bookID else {
            let result = try await client.createLibraryBook(title: name, cover: cover, indexContent: body.isEmpty ? nil : body)
            return Receipt(bookID: result.bookId, chapterID: nil, documentID: nil, warning: result.warnings.first)
        }
        let kind = wiki ? "book" : "legacy_doc"
        guard !bookRef.isEmpty else { throw CoreError(kind: .unsupported, message: "当前页面已不可用") }
        guard let documentID else {
            let result = try await client.createLibraryPage(book: bookRef, targetKind: kind, title: name, content: body)
            return Receipt(bookID: result.bookId, chapterID: result.chapterId, documentID: result.documentId, warning: result.warnings.first)
        }
        var warning: String?
        if isBook {
            // update-book addresses the current overview, not a supplied page ID.
            // Never redirect an old draft to a newly appointed overview.
            let current = model.shelf?.books.first { $0.id == bookID }
            if let index = current?.chapters.first(where: { $0.isIndex == true }), index.documentId != documentID {
                throw CoreError(kind: .unsupported, message: "总览页已变化，请重新打开")
            }
            do {
                let result = try await client.updateLibraryBook(
                    book: bookID, title: name, cover: cover == originalCover ? nil : cover,
                    content: body, expectedVersion: expected
                )
                return Receipt(bookID: result.bookId, chapterID: nil, documentID: result.documentId, warning: result.warnings.first)
            } catch let failure as CoreError where failure.status == 404 {
                guard matches(model) else { throw CoreError.cancelled }
                // Older Core can update only the page, never book metadata.
                if cover != originalCover || name != originalTitle {
                    guard content != originalContent else {
                        throw CoreError(kind: .unsupported, message: "当前版本不支持修改书名或封面")
                    }
                    warning = "已保存总览正文，当前版本不支持修改书名或封面"
                }
            }
        }
        let result = try await client.updateLibraryPage(
            book: bookRef, targetKind: kind, page: wiki ? documentID : nil, title: isBook ? nil : name,
            content: isBook && body.isEmpty ? "# " + originalTitle : body, expectedVersion: expected
        )
        return Receipt(bookID: bookID, chapterID: nil, documentID: result.documentId, warning: warning ?? result.warnings.first)
    }
}
