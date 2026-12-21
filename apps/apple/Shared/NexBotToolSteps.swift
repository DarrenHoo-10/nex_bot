import SwiftUI
import NexClientKit

/// Icon and typography rules for NexBot tool step rows (ported from `src/personal/components/ToolSteps.tsx`).
enum NexBotToolStyle {
    /// SF Symbol matching Web `toolIcon(tool)` by broker tool family.
    static func symbol(for tool: String) -> String {
        if tool == "web.fetch" { return "globe" }
        if tool == "memory.search" || tool == "tool.search" { return "magnifyingglass" }
        if tool.hasPrefix("memory.") { return "brain" }
        if tool == "device.exec" || tool == "device.linux_command" { return "terminal" }
        if tool == "device.computer" { return "display" }
        if tool == "device.phone" { return "iphone" }
        if tool.hasPrefix("device.") || tool == "attachment.read" || tool.hasPrefix("skill.") { return "doc.text" }
        if tool.hasPrefix("todo.") { return "checklist" }
        if tool.hasPrefix("routine.") || tool.hasPrefix("job.") { return "clock" }
        if tool.hasPrefix("agent.") || tool.hasPrefix("group.") { return "person.2" }
        if tool.hasPrefix("image.") || tool == "html.render" { return "photo" }
        if tool.hasPrefix("connector.") { return "square.grid.2x2" }
        if tool.hasPrefix("cli.") { return "bubble.left" }
        return "wrench"
    }

    /// Commands, file paths and URLs render in monospace (`monoTool` in `ToolSteps.tsx`).
    static func isMonospace(_ tool: String) -> Bool {
        tool == "device.exec"
            || tool == "device.linux_command"
            || tool == "device.read"
            || tool == "device.list"
            || tool == "web.fetch"
    }
}

/// Expandable "思考" row for `AgentMessage.streamProgress`.
struct NexBotThinkingSection<Content: View>: View {
    let preview: String
    @State private var open: Bool
    @State private var hovering = false
    @ViewBuilder let content: () -> Content

    init(preview: String, initiallyOpen: Bool = true, @ViewBuilder content: @escaping () -> Content) {
        self.preview = preview
        _open = State(initialValue: initiallyOpen)
        self.content = content
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Button {
                withAnimation(.easeOut(duration: 0.16)) { open.toggle() }
            } label: {
                HStack(spacing: 8) {
                    ZStack {
                        if open || hovering {
                            Image(systemName: "chevron.right")
                                .font(.system(size: 10.5, weight: .semibold))
                                .rotationEffect(.degrees(open ? 90 : 0))
                        } else {
                            Image(systemName: "sparkles")
                                .font(.system(size: 12))
                        }
                    }
                    .foregroundStyle(Theme.foreground.opacity(0.50))
                    .frame(width: 16, height: 16)

                    Text("思考")
                        .font(Theme.font(12.5, weight: .medium))
                        .foregroundStyle(Theme.foreground)

                    if !open && !preview.isEmpty {
                        Text(preview)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.foreground.opacity(0.72))
                            .lineLimit(1)
                            .truncationMode(.tail)
                            .padding(.horizontal, 7)
                            .frame(height: 22)
                            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(Theme.border, lineWidth: 0.5))
                    }

                    Spacer(minLength: 4)
                }
                .padding(.leading, 6)
                .padding(.trailing, 8)
                .frame(minHeight: 30, alignment: .leading)
                .background(hovering ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
            }
            .buttonStyle(.plain)
            #if os(macOS)
            .onHover { hovering = $0 }
            #endif
            .accessibilityValue(open ? "已展开" : "已收起")

            if open {
                content()
                    .padding(.vertical, 4)
                    .padding(.leading, 14)
                    .overlay(alignment: .leading) {
                        Rectangle().fill(Theme.border).frame(width: 1)
                    }
                    .padding(.leading, 13)
                    .padding(.bottom, 6)
            }
        }
    }
}

/// Compact tool-step rows for NexBot's "更多内容" section (docs/plans/2026-12-16-tone-ui-redesign.md §11.3):
/// Icon (chevron on hover/open, spinner while running) · action label · argument chip (mono for commands/paths/URLs) ·
/// status only when not plain `succeeded`. Tapping expands `ToolStepDetailView` in place.
struct NexBotToolStepsList: View {
    let workspace: WorkspaceStore
    let steps: [ToolStep]
    var onPreviewFile: ((String) -> Void)? = nil
    @State private var expandedID: String?
    @State private var previews: [String: PreviewItem] = [:]
    @State private var loadingIDs: Set<String> = []
    @State private var hoveredID: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 1) {
            ForEach(steps) { step in
                let isOpen = expandedID == step.id
                let isRunning = step.status == "running"
                let isFailed = step.status == "failed" || step.status == "rejected"
                let isHovering = hoveredID == step.id
                let isMono = NexBotToolStyle.isMonospace(step.toolName)

                VStack(alignment: .leading, spacing: 2) {
                    Button { toggle(step) } label: {
                        HStack(spacing: 8) {
                            ZStack {
                                if isRunning {
                                    ProgressView().controlSize(.mini)
                                } else if isOpen || isHovering {
                                    Image(systemName: "chevron.right")
                                        .font(.system(size: 10.5, weight: .semibold))
                                        .rotationEffect(.degrees(isOpen ? 90 : 0))
                                } else {
                                    Image(systemName: NexBotToolStyle.symbol(for: step.toolName))
                                        .font(.system(size: 12))
                                }
                            }
                            .foregroundStyle(isFailed ? Theme.danger : Theme.foreground.opacity(0.50))
                            .frame(width: 16, height: 16)

                            Text(step.label)
                                .font(Theme.font(12.5, weight: .medium))
                                .foregroundStyle(Theme.foreground)
                                .fixedSize(horizontal: true, vertical: false)

                            if !step.summary.isEmpty {
                                Text(step.summary)
                                    .font(.system(size: isMono ? 11.5 : 12, design: isMono ? .monospaced : .default))
                                    .foregroundStyle(Theme.foreground.opacity(0.72))
                                    .lineLimit(1)
                                    .truncationMode(isMono ? .middle : .tail)
                                    .padding(.horizontal, 7)
                                    .frame(height: 22)
                                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(Theme.border, lineWidth: 0.5))
                            }

                            Spacer(minLength: 4)

                            if step.status == "succeeded" {
                                Image(systemName: "checkmark.circle.fill")
                                    .symbolRenderingMode(.palette)
                                    .foregroundStyle(Theme.done, Theme.brandSoft)
                                    .font(.system(size: 16))
                                    .accessibilityHidden(true)
                            } else {
                                Text(ToolLabels.statusText(step.status))
                                    .font(Theme.font(11.5))
                                    .foregroundStyle(isFailed ? Theme.danger : Theme.muted)
                                    .fixedSize(horizontal: true, vertical: false)
                            }
                        }
                        .padding(.leading, 6)
                        .padding(.trailing, 8)
                        .frame(minHeight: 30, alignment: .leading)
                        .background(isHovering ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    #if os(macOS)
                    .onHover { inside in hoveredID = inside ? step.id : (hoveredID == step.id ? nil : hoveredID) }
                    #endif
                    .accessibilityHint(isOpen ? "点击收起" : "点击展开详情")

                    if isOpen {
                        ToolStepDetailView(
                            tool: step.toolName,
                            item: previews[step.id],
                            loading: loadingIDs.contains(step.id),
                            fallback: step.preview
                        )
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.vertical, 4)
                        .padding(.leading, 14)
                        .overlay(alignment: .leading) {
                            Rectangle().fill(Theme.border).frame(width: 1)
                        }
                        .padding(.leading, 13)
                        .padding(.bottom, 6)
                    }
                }
            }
        }
        .frame(maxWidth: 560, alignment: .leading)
    }

    private func toggle(_ step: ToolStep) {
        if step.toolName == "device.read", !step.summary.isEmpty, let onPreviewFile {
            onPreviewFile(step.summary)
            return
        }
        if expandedID == step.id {
            withAnimation(.easeOut(duration: 0.14)) { expandedID = nil }
            return
        }
        withAnimation(.easeOut(duration: 0.14)) { expandedID = step.id }
        guard previews[step.id] == nil, !loadingIDs.contains(step.id) else { return }
        loadingIDs.insert(step.id)
        Task {
            defer { loadingIDs.remove(step.id) }
            do {
                previews[step.id] = try await workspace.previewTool(callID: step.id)
            } catch {
                previews[step.id] = .fallback(step: step)
            }
        }
    }
}
