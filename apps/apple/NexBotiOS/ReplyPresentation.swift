import Foundation
import NexClientKit
import NexMarkdown

/// What a chat row needs to know about a reply before it can lay it out: the attachment regexes, the document-card
/// decision and the outline all scan the whole text, and SwiftUI re-evaluates visible rows on every snapshot.
struct ReplyPresentation: Sendable {
    let body: String
    let pictures: [AttachmentLink]
    /// Shown as a document card, with these outline chips, instead of a bubble.
    let document: Bool
    let outline: [String]

    private init(_ content: String) {
        body = AttachmentLink.stripped(content)
        pictures = AttachmentLink.embeddedImages(content)
        document = ReplyLayout.of(body).document
        outline = document ? ReplyLayout.outline(body) : []
    }

    private final class Box: Sendable {
        let value: ReplyPresentation
        init(_ value: ReplyPresentation) { self.value = value }
    }

    /// `NSCache` is thread-safe: rows read it on the main thread while ``prepare(_:)`` fills it in the background.
    nonisolated(unsafe) private static let cache: NSCache<NSString, Box> = {
        let cache = NSCache<NSString, Box>()
        cache.countLimit = 400
        cache.totalCostLimit = 4_000_000
        return cache
    }()

    static func of(_ content: String) -> ReplyPresentation {
        let key = content as NSString
        if let hit = cache.object(forKey: key) { return hit.value }
        let value = ReplyPresentation(content)
        cache.setObject(Box(value), forKey: key, cost: content.utf8.count)
        return value
    }

    /// Scans and parses replies off the main thread, in order, so the rows find them ready. Parsed Markdown goes into
    /// the shared `ChatDocument` cache that `MarkdownText` reads.
    nonisolated static func prepare(_ contents: [String]) async {
        for content in contents {
            guard !Task.isCancelled else { return }
            prepareMarkdown(of(content).body)
            await Task.yield()
        }
    }

    /// The same for texts shown as they are, such as NexAgent replies.
    nonisolated static func prepareMarkdown(_ sources: [String]) async {
        for source in sources {
            guard !Task.isCancelled else { return }
            prepareMarkdown(source)
            await Task.yield()
        }
    }

    private static func prepareMarkdown(_ source: String) {
        for case .markdown(let text) in HTMLPreview.cachedParts(source) where !text.isEmpty { _ = ChatDocument.cached(text) }
    }
}
