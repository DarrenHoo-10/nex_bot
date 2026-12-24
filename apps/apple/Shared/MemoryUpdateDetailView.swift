import SwiftUI
import NexClientKit

/// Tracks a recently updated long-term memory shown in the chat header/banner pill.
struct MemoryUpdateNotice: Identifiable, Equatable, Sendable {
    let id: String
    let title: String
    let fromVersion: Int
    let toVersion: Int

    /// Computes the baseline version from a `"<version>:<updated_at>"` signature entry.
    static func fromVersion(in previousSignature: String?, toVersion: Int) -> Int {
        guard let previousSignature else { return 0 }
        let prefix = previousSignature.split(separator: ":", maxSplits: 1).first.map(String.init) ?? ""
        if let parsed = Int(prefix), parsed > 0, parsed < toVersion { return parsed }
        return max(0, toVersion - 1)
    }
}

/// Modal/sheet displaying what changed in a memory document (`变更` diff + `全文` view).
struct MemoryUpdateDetailView: View {
    let workspace: WorkspaceStore
    let notice: MemoryUpdateNotice
    let onClose: () -> Void
    var onEdit: ((Memory) -> Void)? = nil

    private enum Mode: String, CaseIterable, Identifiable {
        case diff = "变更"
        case full = "全文"
        var id: String { rawValue }
    }

    @State private var detail: MemoryDocumentDetail?
    @State private var loading = true
    @State private var error: String?
    @State private var mode: Mode = .diff
    @State private var openedFolds: Set<Int> = []

    private var diffFile: DiffFile? {
        guard let detail, let previous = detail.previous, previous.content != detail.content else { return nil }
        return TextDiff.diffFile(path: detail.title.isEmpty ? notice.title : detail.title, before: previous.content, after: detail.content)
    }

    private func versionLabel(for detail: MemoryDocumentDetail) -> String {
        if let previous = detail.previous {
            return "v\(previous.version) → v\(detail.version)"
        }
        if detail.version == 1 || notice.fromVersion == 0 {
            return "新增 · v\(detail.version)"
        }
        return "v\(detail.version)"
    }

    var body: some View {
        #if os(macOS)
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 12) {
                Text(detail?.title.isEmpty == false ? (detail?.title ?? notice.title) : notice.title)
                    .font(Theme.font(16, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                Spacer(minLength: 0)
                Button(action: onClose) {
                    Image(systemName: "xmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                        .frame(width: 28, height: 28)
                        .contentShape(Circle()).hitSlop()
                }
                .buttonStyle(.plain)
                .help("关闭")
                .accessibilityLabel("关闭记忆详情")
                .keyboardShortcut(.cancelAction)
            }
            .padding(.horizontal, 20)
            .padding(.top, 18)
            .padding(.bottom, 12)

            contentBody
                .padding(.horizontal, 20)

            HStack {
                if let detail, let onEdit {
                    Button {
                        onEdit(detail.asMemory)
                    } label: {
                        Label("编辑", systemImage: "pencil")
                            .font(Theme.font(12, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                            .padding(.horizontal, 12)
                            .frame(height: 30)
                            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.border))
                            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
                Spacer(minLength: 0)
                Button(action: onClose) {
                    Text("关闭")
                        .font(Theme.font(12, weight: .medium))
                        .foregroundStyle(Theme.primaryForeground)
                        .padding(.horizontal, 16)
                        .frame(height: 30)
                        .background(Theme.primary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 14)
        }
        .background(Theme.card)
        .task(id: "\(notice.id)|\(notice.fromVersion)|\(notice.toVersion)") { await load() }
        #else
        NavigationStack {
            contentBody
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
                .background(Theme.canvas.ignoresSafeArea())
                .navigationTitle(detail?.title.isEmpty == false ? (detail?.title ?? notice.title) : notice.title)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    if let detail, let onEdit {
                        ToolbarItem(placement: .topBarLeading) {
                            Button("编辑") { onEdit(detail.asMemory) }
                        }
                    }
                    ToolbarItem(placement: .topBarTrailing) {
                        Button("关闭", action: onClose).fontWeight(.semibold)
                    }
                }
        }
        .task(id: "\(notice.id)|\(notice.fromVersion)|\(notice.toVersion)") { await load() }
        #endif
    }

    @ViewBuilder
    private var contentBody: some View {
        VStack(alignment: .leading, spacing: 12) {
            if loading && detail == nil {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("加载中…").font(Theme.font(12.5)).foregroundStyle(Theme.muted)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.vertical, 8)
            }

            if let error {
                FailureNotice(text: error)
            }

            if let detail {
                HStack(spacing: 8) {
                    HStack(spacing: 8) {
                        Text(detail.scopeLabel)
                            .font(Theme.font(11, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(Theme.secondary, in: Capsule())
                        Text(versionLabel(for: detail))
                            .font(Theme.font(11.5, weight: .medium))
                            .monospacedDigit()
                            .foregroundStyle(Theme.muted)
                        if let date = detail.updatedDate {
                            Text(TimeFormat.formatShortTime(date))
                                .font(Theme.font(11.5))
                                .foregroundStyle(Theme.muted)
                        }
                    }
                    .lineLimit(1)
                    Spacer(minLength: 4)
                    if detail.previous != nil {
                        Picker("查看方式", selection: $mode) {
                            ForEach(Mode.allCases) { item in
                                Text(item.rawValue).tag(item)
                            }
                        }
                        .pickerStyle(.segmented)
                        .labelsHidden()
                        .frame(width: 112)
                    }
                }

                if let previous = detail.previous, previous.title != detail.title {
                    HStack(spacing: 6) {
                        Text("标题").font(Theme.font(11)).foregroundStyle(Theme.muted)
                        Text(previous.title)
                            .font(Theme.font(12))
                            .foregroundStyle(CodeBlockColors.del)
                            .strikethrough()
                        Text("→").font(Theme.font(12)).foregroundStyle(Theme.muted)
                        Text(detail.title)
                            .font(Theme.font(12, weight: .medium))
                            .foregroundStyle(CodeBlockColors.add)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 7)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                }

                ScrollView {
                    if mode == .diff, detail.previous != nil {
                        if let file = diffFile {
                            proseDiff(file)
                        } else {
                            Text("正文无变动")
                                .font(Theme.font(12.5))
                                .foregroundStyle(Theme.muted)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.vertical, 8)
                        }
                    } else {
                        Text(verbatim: detail.content.isEmpty ? "（空）" : detail.content)
                            .font(Theme.font(13))
                            .foregroundStyle(Theme.foreground)
                            .lineSpacing(4)
                            .textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(12)
                            .background(Theme.canvas, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.border))
                    }
                }
            } else if !loading && error == nil {
                Spacer(minLength: 0)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }

    private func proseDiff(_ file: DiffFile) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Text(file.path.isEmpty ? "改动" : file.path)
                    .font(Theme.font(12, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                Spacer(minLength: 8)
                HStack(spacing: 8) {
                    Text("+\(file.added)").foregroundStyle(CodeBlockColors.add)
                    Text("−\(file.removed)").foregroundStyle(CodeBlockColors.del)
                }
                .font(.system(size: 11.5, design: .monospaced))
                .monospacedDigit()
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .background(Theme.secondary.opacity(0.6))

            Divider().overlay(Theme.border)

            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(Array(file.lines.enumerated()), id: \.offset) { index, line in
                    switch line {
                    case .row(let row):
                        diffRow(row)
                    case .hunk(let header):
                        Text(verbatim: header)
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(Theme.muted)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 4)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Theme.secondary.opacity(0.45))
                    case .fold(let rows):
                        if openedFolds.contains(index) {
                            ForEach(Array(rows.enumerated()), id: \.offset) { _, inner in
                                diffRow(inner)
                            }
                        } else {
                            Button {
                                openedFolds.insert(index)
                            } label: {
                                HStack(spacing: 5) {
                                    Image(systemName: "chevron.up.chevron.down").font(.system(size: 10))
                                    Text("\(rows.count) 行未改动").font(Theme.font(11.5))
                                }
                                .foregroundStyle(Theme.muted)
                                .padding(.horizontal, 12)
                                .padding(.vertical, 5)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .background(Theme.secondary.opacity(0.5))
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
            }
        }
        .background(Theme.canvas, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.border))
    }

    private func diffRow(_ row: DiffRow) -> some View {
        let markerColor: Color = switch row.kind {
        case .add: CodeBlockColors.add
        case .del: CodeBlockColors.del
        case .ctx: .clear
        }
        let bgColor: Color = switch row.kind {
        case .add: CodeBlockColors.addRowBackground
        case .del: CodeBlockColors.delRowBackground
        case .ctx: .clear
        }
        let lineNumber = (row.kind == .del ? row.old : row.cur).map(String.init) ?? ""
        let sign = switch row.kind {
        case .add: "+"
        case .del: "−"
        case .ctx: " "
        }
        return HStack(alignment: .top, spacing: 0) {
            Rectangle().fill(markerColor).frame(width: 3)
            Text(verbatim: lineNumber)
                .font(.system(size: 10.5, design: .monospaced))
                .monospacedDigit()
                .foregroundStyle(row.kind == .ctx ? CodeBlockColors.gutter : markerColor)
                .frame(width: 34, alignment: .trailing)
                .padding(.trailing, 8)
                .padding(.vertical, 3)
            Text(verbatim: sign)
                .font(.system(size: 12, weight: .medium, design: .monospaced))
                .foregroundStyle(markerColor)
                .frame(width: 12, alignment: .center)
                .padding(.vertical, 2)
            Text(attributed(row.pieces))
                .font(Theme.font(12.5))
                .foregroundStyle(Theme.foreground)
                .lineSpacing(3)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.trailing, 10)
                .padding(.vertical, 2)
        }
        .background(bgColor)
    }

    private func attributed(_ pieces: [DiffPiece]) -> AttributedString {
        guard pieces.contains(where: { !$0.text.isEmpty }) else { return AttributedString(" ") }
        var result = AttributedString()
        for piece in pieces {
            var part = AttributedString(piece.text)
            if let change = piece.change {
                part.backgroundColor = change == .add ? CodeBlockColors.addMarkBackground : CodeBlockColors.delMarkBackground
            }
            result.append(part)
        }
        return result
    }

    @MainActor
    private func load() async {
        loading = true
        error = nil
        openedFolds = []
        do {
            let fetched = try await workspace.client.memoryDocument(id: notice.id, fromVersion: notice.fromVersion)
            detail = fetched
            mode = fetched.previous != nil ? .diff : .full
        } catch {
            if !Task.isCancelled {
                self.error = message(of: error)
            }
        }
        loading = false
    }
}
