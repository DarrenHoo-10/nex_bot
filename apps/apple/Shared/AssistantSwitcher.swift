import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// Choosing an assistant is explicit. Filtering and scrolling leave the current chat in place.
struct AssistantSwitcher: View {
    let workspace: WorkspaceStore
    let selectedID: String
    #if os(iOS)
    var compact = false
    #endif
    let choose: (String) -> Void
    @State private var deviceActionBusy = false

    @ViewBuilder private var linkedDeviceRow: some View {
        if let bot = workspace.bot(selectedID), let deviceID = bot.externalLinkedDeviceID {
            let online = workspace.isDeviceOnline(deviceID)
            let failed = bot.externalWakeStatus == "failed"
            let statusLabel = online ? "在线" : (failed ? "唤醒失效" : "休眠")
            let actionLabel = deviceActionBusy ? (online ? "正在休眠…" : "唤醒中…") : (online ? "休眠设备" : "唤醒设备")
            Button {
                guard !deviceActionBusy else { return }
                deviceActionBusy = true
                Task {
                    defer { deviceActionBusy = false }
                    if online {
                        try? await workspace.sleepExternalDevice(deviceID: deviceID)
                    } else {
                        try? await workspace.wakeExternalDevice(deviceID: deviceID)
                    }
                }
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: "power").font(.system(size: 13, weight: .semibold))
                    Text(actionLabel).font(Theme.font(13, weight: .semibold)).lineLimit(1)
                    Spacer(minLength: 4)
                    Text(statusLabel)
                        .font(Theme.font(11.5, weight: .medium))
                        .foregroundStyle(online ? Theme.success : Theme.muted)
                }
                .padding(.horizontal, 10)
                .frame(minHeight: 38)
                .background(Theme.secondary.opacity(0.6), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(deviceActionBusy || workspace.connection != .connected)
        }
    }

    #if os(iOS)
    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if !compact {
                Text("切换助手").font(Theme.font(18, weight: .semibold))
                    .padding(.horizontal, 12).padding(.top, 20)
            }
            linkedDeviceRow
                .padding(.horizontal, compact ? 4 : 0)
            PhoneSwitcherList(items: workspace.bots, selected: selectedID, prompt: "搜索助手",
                              matches: { bot, term in bot.name.localizedStandardContains(term) }) { bot in
                let selected = bot.id == selectedID
                Button { choose(bot.id) } label: {
                    HStack(spacing: compact ? 8 : 12) {
                        workspace.avatar(of: bot, size: compact ? 28 : 34, animated: false)
                        Text(bot.name).lineLimit(1).font(Theme.font(compact ? 15 : 16, weight: .medium))
                        Spacer(minLength: 0)
                        if selected {
                            Image(systemName: "checkmark").font(.system(size: 15, weight: .semibold))
                        } else if bot.unreadCount > 0 {
                            Text("\(bot.unreadCount)").font(.caption.monospacedDigit()).foregroundStyle(Theme.muted)
                        }
                    }
                    .padding(.horizontal, compact ? 9 : 12).frame(minHeight: compact ? 44 : 56)
                    .background(selected ? Theme.secondary : Color.clear, in: RoundedRectangle(cornerRadius: compact ? 11 : 16))
                    .contentShape(Rectangle())
                }
                .chatPress(.row)
                .accessibilityAddTraits(selected ? .isSelected : [])
            }
        }
        .foregroundStyle(Theme.ink)
        .padding(.horizontal, compact ? 6 : 14).padding(.vertical, compact ? 6 : 0)
        .background(Theme.canvas)
    }
    #else
    @State private var centered: Int?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private let rowHeight: CGFloat = 44
    private let copies = 9
    private let maxVisibleRows = 8
    private var assistants: [Bot] { workspace.bots }
    private var count: Int { assistants.count }
    private var middle: Int { (copies / 2) * count }
    private var visibleRows: Int {
        let limit = Int(((NSScreen.main?.visibleFrame.height ?? 600) - 160) / rowHeight)
        return min(count, max(1, min(maxVisibleRows, limit)))
    }
    private var leadingRows: Int { (visibleRows - 1) / 2 }
    private var fittingWidth: CGFloat {
        let font = NSFont.systemFont(ofSize: 14, weight: .semibold)
        let nameWidth = assistants.map { ($0.name as NSString).size(withAttributes: [.font: font]).width }.max() ?? 0
        return min(240, ceil(nameWidth) + 56)
    }

    var body: some View {
        VStack(spacing: 4) {
            linkedDeviceRow
                .padding(.horizontal, 2)
            Group {
            if count == 1, let assistant = assistants.first {
                option(assistant, highlighted: true)
            } else if count > 1 {
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(0..<(copies * count), id: \.self) { index in
                            let distance = index - (centered ?? initialRow)
                            option(assistants[index % count], highlighted: distance == 0)
                                .accessibilityHidden(distance < -(count - 1) / 2 || distance > count / 2)
                                .id(index)
                        }
                    }
                    .scrollTargetLayout()
                }
                .contentMargins(.top, rowHeight * CGFloat(leadingRows), for: .scrollContent)
                .contentMargins(.bottom, rowHeight * CGFloat(visibleRows - leadingRows - 1), for: .scrollContent)
                .scrollIndicators(.hidden)
                .scrollTargetBehavior(.viewAligned)
                .scrollPosition(id: $centered, anchor: UnitPoint(x: 0.5, y: CGFloat(leadingRows) / CGFloat(max(1, visibleRows - 1))))
                .frame(height: rowHeight * CGFloat(visibleRows))
                .onAppear { centered = initialRow }
                .task(id: centered) {
                    guard let index = centered, index < count || index >= (copies - 1) * count else { return }
                    do { try await Task.sleep(for: .milliseconds(220)) } catch { return }
                    guard count > 1 else { return }
                    centered = middle + index % count
                }
                .accessibilityScrollAction { direction in
                    switch direction {
                    case .top: move(-1)
                    case .bottom: move(1)
                    default: break
                    }
                }
            }
        }
        }
        .frame(width: fittingWidth)
        .padding(4)
        .accessibilityLabel("切换助手")
    }

    private var initialRow: Int { middle + (assistants.firstIndex { $0.id == selectedID } ?? 0) }

    private func move(_ amount: Int) {
        guard count > 1 else { return }
        let current = centered ?? initialRow
        let next = (current + amount + count) % count
        withAnimation(reduceMotion ? nil : .easeOut(duration: 0.18)) {
            centered = current + amount < 0 || current + amount >= copies * count ? middle + next : current + amount
        }
    }

    private func option(_ assistant: Bot, highlighted: Bool) -> some View {
        Button { choose(assistant.id) } label: {
            HStack(spacing: 8) {
                AgentAvatar(appearance: .of(assistant, in: assistants), size: 30).accessibilityHidden(true)
                Text(assistant.name).font(Theme.font(14, weight: .semibold)).lineLimit(1)
            }
            .padding(.horizontal, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .frame(height: rowHeight)
            .background(highlighted ? Theme.wash : Color.clear, in: RoundedRectangle(cornerRadius: 11))
            .contentShape(Rectangle())
        }
        .chatPress(.row)
        .accessibilityAddTraits(assistant.id == selectedID ? .isSelected : [])
    }
    #endif
}
