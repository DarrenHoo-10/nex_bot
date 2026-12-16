import SwiftUI
import NexClientKit

/// One-sentence routine creator (docs/plans/2026-12-16-tone-ui-redesign.md §11.10,
/// ported from `src/personal/components/RoutineSentence.tsx`). Recognises daily, interval and
/// one-shot Chinese time phrases in place, displays schedule + kind tags, and submits `POST /api/routines`.
struct RoutineSentenceView: View {
    let workspace: WorkspaceStore
    let botID: String
    let onDone: () -> Void

    @State private var text = ""
    @State private var anchorNow = Date()
    @State private var pending = false
    @State private var errorText = ""
    @State private var savedLabel = ""
    @State private var savedAction = ""
    @FocusState private var fieldFocused: Bool

    private var parsed: ParsedRoutine {
        RoutineSentence.parse(text, now: anchorNow)
    }

    private static let inkPrimary = Theme.dynamic(light: 0x1A1A17, dark: 0xF0F0EC)
    private static let onInkPrimary = Theme.dynamic(light: 0xFDFDFC, dark: 0x111110)
    private static let doneColor = Theme.dynamic(light: 0x1A1A17, dark: 0x3DD68C)

    var body: some View {
        Group {
            if !savedLabel.isEmpty {
                HStack(spacing: 8) {
                    Image(systemName: "checkmark")
                        .font(.system(size: 13, weight: .bold))
                        .foregroundStyle(Self.doneColor)
                    Text("已建立")
                        .font(.system(size: 13.5, weight: .medium))
                        .foregroundStyle(Theme.foreground)
                    Text("\(savedLabel) · \(savedAction)")
                        .font(.system(size: 12.5))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                        .truncationMode(.tail)
                }
                .frame(maxWidth: .infinity, minHeight: 40, alignment: .leading)
                .accessibilityElement(children: .combine)
            } else {
                editorBody
            }
        }
        .padding(12)
        .onAppear {
            anchorNow = Date()
            fieldFocused = true
        }
        .task(id: savedLabel) {
            guard !savedLabel.isEmpty else { return }
            try? await Task.sleep(for: .milliseconds(1400))
            if !Task.isCancelled { onDone() }
        }
    }

    private var editorBody: some View {
        let current = parsed
        let note = !errorText.isEmpty
            ? errorText
            : (text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "" : (current.problem ?? ""))

        return VStack(alignment: .leading, spacing: 10) {
            VStack(alignment: .leading, spacing: 6) {
                TextField("每天 9:00 整理昨天的待办", text: $text)
                    .textFieldStyle(.plain)
                    .font(.system(size: 14))
                    .foregroundStyle(Theme.foreground)
                    .focused($fieldFocused)
                    .disabled(pending)
                    .padding(.horizontal, 12)
                    .frame(height: 40)
                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .strokeBorder(fieldFocused ? Theme.borderStrong : Theme.border, lineWidth: 1)
                    )
                    .accessibilityLabel("用一句话写定时任务")
                    #if os(iOS)
                    .submitLabel(.done)
                    #endif
                    .onSubmit { save() }
                    .onChange(of: text) { _, next in
                        if next.count > 300 {
                            text = String(next.prefix(300))
                        }
                        if !errorText.isEmpty { errorText = "" }
                    }

                if let span = current.span, let highlighted = highlightedSentence(text, span: span) {
                    Text(highlighted)
                        .font(.system(size: 12.5))
                        .lineLimit(2)
                        .padding(.horizontal, 2)
                        .accessibilityHidden(true)
                }
            }

            if current.schedule != nil || current.taskKind != nil {
                HStack(spacing: 6) {
                    if let schedule = current.schedule {
                        HStack(spacing: 4) {
                            Image(systemName: "alarm")
                                .font(.system(size: 11, weight: .medium))
                            Text(schedule.label)
                                .font(.system(size: 12, weight: .medium))
                                .monospacedDigit()
                        }
                        .foregroundStyle(Self.onInkPrimary)
                        .padding(.horizontal, 8)
                        .frame(height: 24)
                        .background(Self.inkPrimary, in: Capsule())
                    }
                    if let kind = current.taskKind {
                        Text(RoutineSentence.taskKindLabel(kind))
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                            .padding(.horizontal, 8)
                            .frame(height: 24)
                            .background(Theme.wash, in: Capsule())
                    }
                    if current.schedule != nil, !current.action.isEmpty {
                        Text(current.action)
                            .font(.system(size: 12.5))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                }
            }

            HStack(alignment: .center, spacing: 10) {
                Text(note)
                    .font(.system(size: 12))
                    .foregroundStyle(!errorText.isEmpty ? Theme.danger : Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)

                Button(action: save) {
                    Text(pending ? "建立中…" : "建立")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Self.onInkPrimary)
                        .padding(.horizontal, 14)
                        .frame(height: 32)
                        .background(Self.inkPrimary, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                        .contentShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                }
                .buttonStyle(.plain)
                .disabled(!current.isReady || pending)
                .opacity(!current.isReady || pending ? 0.4 : 1)
            }
        }
    }

    private func highlightedSentence(_ sentence: String, span: RoutineTextSpan) -> AttributedString? {
        guard let swiftRange = span.range(in: sentence) else { return nil }
        var attributed = AttributedString(sentence)
        attributed.foregroundColor = Theme.muted
        if let attrLower = AttributedString.Index(swiftRange.lowerBound, within: attributed),
           let attrUpper = AttributedString.Index(swiftRange.upperBound, within: attributed) {
            attributed[attrLower..<attrUpper].foregroundColor = Theme.foreground
            attributed[attrLower..<attrUpper].backgroundColor = Theme.foreground.opacity(0.11)
        }
        return attributed
    }

    private func save() {
        guard !pending else { return }
        // Re-evaluate against current time so relative phrases ("30 分钟后") count from saving.
        let fresh = RoutineSentence.parse(text, now: Date())
        guard let draft = fresh.makeDraft(botID: botID), let schedule = fresh.schedule else {
            errorText = fresh.problem ?? ""
            return
        }
        pending = true
        errorText = ""
        Task {
            do {
                _ = try await workspace.saveRoutine(draft)
                savedLabel = schedule.label
                savedAction = fresh.action
                pending = false
            } catch {
                let message = CoreError.wrap(error).message
                errorText = message.isEmpty ? "没能建立定时任务" : message
                pending = false
            }
        }
    }
}
