import SwiftUI
import Observation
import NexClientKit

/// Line frames are measured in document coordinates, not screen coordinates.
/// Only the origin changes on scroll. Avoid invalidating the text for every pixel.
struct LibraryFrames: PreferenceKey {
    static let defaultValue: [Int: CGRect] = [:]
    static func reduce(value: inout [Int: CGRect], nextValue: () -> [Int: CGRect]) {
        value.merge(nextValue(), uniquingKeysWith: { _, rect in rect })
    }
}

struct LibraryScrollRequest: Identifiable {
    let id = UUID()
    let y: CGFloat
}

@MainActor @Observable final class LibraryReadingPosition {
    let document: LibraryDocument
    let route: LibraryRoute
    let model: LibraryModel
    private(set) var current = 0
    private(set) var jump: LibraryScrollRequest?
    private(set) var visibleChanges = Set<Int>()
    var flash: Int?

    @ObservationIgnored private var frames: [Int: CGRect] = [:]
    @ObservationIgnored private var top: CGFloat = 0
    @ObservationIgnored private var height: CGFloat = 0
    @ObservationIgnored private var pinned: Int?
    @ObservationIgnored private var pending: LibraryReadingUpdate?
    @ObservationIgnored private var lastWrite: LibraryReadingUpdate?
    @ObservationIgnored private var writeTask: Task<Void, Never>?
    @ObservationIgnored private var viewed = Set<Int>()
    @ObservationIgnored private var acknowledged = Set<String>()
    @ObservationIgnored private var moved = false

    init(document: LibraryDocument, route: LibraryRoute, model: LibraryModel) {
        self.document = document; self.route = route; self.model = model
    }

    func layout(_ next: [Int: CGRect], height: CGFloat) {
        guard next.count == document.lines.count, height > 0 else { return }
        let first = frames.isEmpty
        self.height = height; frames = next
        let entry = document.resolve(document.entry(for: route))
        let explicit = first && route.resume == nil && (route.fromSearch || route.chapterID != nil)
        move(to: entry.index, fraction: entry.offset, explicit: explicit)
    }

    func resize(height: CGFloat) {
        guard height > 0, !frames.isEmpty else { return }
        self.height = height
        let entry = document.resolve(document.entry(for: route))
        move(to: entry.index, fraction: entry.offset, explicit: false)
    }

    func move(to index: Int, fraction: CGFloat = 0, explicit: Bool = true) {
        guard let rect = frames[index] else { return }
        let y = index == 0 ? 0 : rect.minY + rect.height * fraction
        if explicit { moved = true; flash = index }
        // Several outline entries can clamp to the same final scroll offset.
        // Preserve the exact click until the user actually scrolls away from it.
        pinned = document.lines[index].heading ? index : nil
        current = pinned ?? heading(at: y)
        jump = LibraryScrollRequest(y: max(0, y))
        visibleChanges = []
        writeTask?.cancel()
    }

    func show(_ match: LibraryMatch) {
        guard let rect = frames[match.line] else { return }
        let rows = document.lines[match.line].cells.count
        var proportion: CGFloat = 0
        if rect.height > height {
            if rows > 0 { proportion = CGFloat(max(0, match.row)) / CGFloat(rows) }
            else { proportion = CGFloat(match.range.lowerBound) / CGFloat(max(1, match.textLength)) }
            proportion = max(0, proportion - height * 0.22 / rect.height)
        }
        move(to: match.line, fraction: proportion)
    }

    func settled(_ request: LibraryScrollRequest) {
        guard jump?.id == request.id else { return }
        jump = nil
        sample()
    }

    func scroll(to y: CGFloat) {
        let next = max(0, y)
        let distance = abs(next - top)
        top = next
        guard jump == nil, !frames.isEmpty else { return }
        if distance > 0.5 { pinned = nil; moved = true }
        sample()
    }

    private func heading(at y: CGFloat) -> Int {
        document.headings.last(where: { (frames[$0.id]?.minY ?? .infinity) <= y + 20 })?.id ?? 0
    }

    private func firstVisible() -> Int {
        var lo = 0, hi = document.lines.count - 1
        while lo < hi {
            let mid = (lo + hi) / 2
            if (frames[mid]?.maxY ?? 0) < top + 1 { lo = mid + 1 } else { hi = mid }
        }
        return lo
    }

    private func sample() {
        let index = firstVisible()
        guard let rect = frames[index] else { return }
        let outline = pinned ?? heading(at: top)
        if outline != current { current = outline }
        let line = document.lines[index]
        let fraction = Double(max(0, min(1, (top - rect.minY) / max(1, rect.height))))
        if let pinned {
            route.resume = LibraryBookmark(location: document.lines[pinned].location)
        } else {
            route.resume = LibraryBookmark(location: line.location, offset: fraction)
        }
        let short = (frames[document.lines.count - 1]?.maxY ?? .infinity) <= height
        let visible = Set(document.changes.filter { id in
            guard moved || short || top > 0, let frame = frames[id] else { return false }
            let overlap = min(frame.maxY, top + height) - max(frame.minY, top)
            return overlap >= min(frame.height * 0.65, height * 0.4)
        })
        if visible != visibleChanges { visibleChanges = visible }
        guard moved else { return }
        let chapterIndex = line.chapter ?? (index == 0 ? 0 : document.book.chapters.count - 1)
        guard document.book.chapters.indices.contains(chapterIndex) else { return }
        let chapter = document.book.chapters[chapterIndex]
        let anchor: LibraryReadingUpdate.Anchor
        if case .block(_, let blockID) = line.location {
            anchor = .init(blockId: blockID, offset: fraction)
        } else if let block = index == document.lines.count - 1 ? chapter.blocks.last : chapter.blocks.first {
            anchor = .init(blockId: block.id, offset: 0)
        } else { return }
        let update = LibraryReadingUpdate(bookId: document.book.id, chapter: chapter, position: anchor)
        writeTask?.cancel()
        pending = update
        writeTask = Task { [weak self] in
            do { try await Task.sleep(for: .milliseconds(950)) } catch { return }
            self?.flush()
        }
    }

    func flush() {
        writeTask?.cancel(); writeTask = nil
        guard let pending, pending != lastWrite else { return }
        lastWrite = pending; self.pending = nil
        model.enqueuePosition(pending)
    }

    /// A cover open, a scroll past a paragraph, or a source sheet covering the
    /// document is not a read receipt. Accumulate dwell on every changed block.
    func acknowledge(_ visible: Set<Int>) async {
        guard !visible.isEmpty else { return }
        do { try await Task.sleep(for: .milliseconds(1300)) } catch { return }
        guard model.current, visible == visibleChanges, !Task.isCancelled else { return }
        viewed.formUnion(visible)
        for index in Set(visible.compactMap({ document.lines[$0].chapter })) {
            let chapter = document.book.chapters[index]
            guard !acknowledged.contains(chapter.id),
                  document.changes.allSatisfy({ document.lines[$0].chapter != index || viewed.contains($0) }),
                  model.shelf?.books.first(where: { $0.id == document.book.id })?.chapters.contains(where: {
                      $0.id == chapter.id && $0.revision == chapter.revision && $0.unread
                  }) == true else { continue }
            await model.record(LibraryReadingUpdate(bookId: document.book.id, chapter: chapter, seen: true))
            guard model.current, !Task.isCancelled else { return }
            if model.shelf?.books.first(where: { $0.id == document.book.id })?.chapters.first(where: { $0.id == chapter.id })?.unread == false {
                acknowledged.insert(chapter.id)
            }
        }
    }
}
