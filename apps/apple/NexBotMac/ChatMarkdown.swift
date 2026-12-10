import SwiftUI
import NexClientKit
import NexMarkdown

/// Native GFM renderer plus file-path chips and inline attachment links (`Shared/ChatMarkdownBlocks.swift`).
struct ChatMarkdown: View, Equatable {
    let source: String
    var fontSize: CGFloat = 14
    /// Shrink to the content width (user bubbles) instead of filling the column.
    var hug = false
    var pending = false

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.source == rhs.source && lhs.fontSize == rhs.fontSize && lhs.hug == rhs.hug && lhs.pending == rhs.pending
    }

    var body: some View {
        VStack(alignment: .leading, spacing: fontSize * 0.6) {
            ForEach(Array(HTMLPreview.parts(source).enumerated()), id: \.offset) { _, part in
                switch part {
                case .markdown(let text): ordinary(text)
                case .preview(let html, let complete): HTMLPreviewMessage(source: html, complete: complete, pending: pending)
                }
            }
        }
    }

    @ViewBuilder private func ordinary(_ source: String) -> some View {
        let document = pending ? ChatDocument(source) : ChatDocument.cached(source)
        if let html = document.staticHTML {
            StaticHTMLMessage(fragment: html, fontSize: fontSize, pending: pending)
        } else {
            ChatMarkdownBlocks(blocks: document.blocks, fontSize: fontSize)
                .textSelection(.enabled)
                .frame(maxWidth: hug ? nil : .infinity, alignment: .leading)
        }
    }
}
