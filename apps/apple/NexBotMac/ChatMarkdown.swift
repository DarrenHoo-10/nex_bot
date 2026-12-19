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
    var handoffTaskID: String? = nil

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        UTF8StringKey.equals(lhs.source, rhs.source) && lhs.fontSize == rhs.fontSize
            && lhs.hug == rhs.hug && lhs.pending == rhs.pending && lhs.handoffTaskID == rhs.handoffTaskID
    }

    var body: some View {
        let parts = pending ? HTMLPreview.parts(source) : HTMLPreview.cachedParts(source)
        VStack(alignment: .leading, spacing: fontSize * 0.6) {
            ForEach(Array(parts.enumerated()), id: \.offset) { partIndex, part in
                switch part {
                case .markdown(let text):
                    MarkdownDocumentPart(
                        source: text,
                        live: pending,
                        fontSize: fontSize,
                        hug: hug,
                        handoffTaskID: handoffTaskID,
                        partIndex: partIndex
                    ) { ordinary($0) }
                case .preview(let html, let complete): HTMLPreviewMessage(source: html, complete: complete, pending: pending)
                }
            }
        }
    }

    @ViewBuilder private func ordinary(_ document: ChatDocument) -> some View {
        if let html = document.staticHTML {
            StaticHTMLMessage(fragment: html, fontSize: fontSize, pending: pending)
        } else {
            ChatMarkdownBlocks(blocks: document.blocks, fontSize: fontSize, hug: hug)
                .textSelection(.enabled)
                .frame(maxWidth: hug ? nil : .infinity, alignment: .leading)
        }
    }
}
