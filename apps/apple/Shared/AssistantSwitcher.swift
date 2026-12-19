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
    let choose: (String) -> Void
    #if os(iOS)
    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("切换助手").font(Theme.font(18, weight: .semibold))
                .padding(.horizontal, 12).padding(.top, 20)
            PhoneSwitcherList(items: workspace.bots, selected: selectedID, prompt: "搜索助手",
                              matches: { bot, term in bot.name.localizedStandardContains(term) }) { bot in
                let selected = bot.id == selectedID
                Button { choose(bot.id) } label: {
                    HStack(spacing: 12) {
                        workspace.avatar(of: bot, size: 34, animated: false)
                        Text(bot.name).lineLimit(1).font(Theme.font(16, weight: .medium))
                        Spacer()
                        if selected {
                            Image(systemName: "checkmark").font(.system(size: 15, weight: .semibold))
                        } else if bot.unreadCount > 0 {
                            Text("\(bot.unreadCount)").font(.caption.monospacedDigit()).foregroundStyle(Theme.muted)
                        }
                    }
                    .padding(.horizontal, 12).frame(minHeight: 56)
                    .background(selected ? Theme.secondary : Color.clear, in: RoundedRectangle(cornerRadius: 16))
                    .contentShape(Rectangle())
                }
                .chatPress(.row)
                .accessibilityAddTraits(selected ? .isSelected : [])
            }
        }
        .foregroundStyle(Theme.ink).padding(.horizontal, 14).background(Theme.canvas)
    }
    #else
    @State private var centered: Int?
    @State private var query = ""
    @FocusState private var searchFocused: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private let rowHeight: CGFloat = 44
    private let copies = 9
    private let maxVisibleRows = 8
    private var assistants: [Bot] { workspace.bots }
    private var count: Int { assistants.count }
    private var searchable: Bool { count > maxVisibleRows }
    private var middle: Int { (copies / 2) * count }
    private var filtered: [Bot] {
        let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !term.isEmpty else { return assistants }
        return assistants.filter { $0.name.localizedStandardContains(term) }
    }
    private var maxRows: Int {
        let screenLimit = Int(((NSScreen.main?.visibleFrame.height ?? 600) - (searchable ? 210 : 160)) / rowHeight)
        return max(1, min(maxVisibleRows, screenLimit))
    }
    private var visibleRows: Int {
        min(count, maxRows)
    }
    private var leadingRows: Int { (visibleRows - 1) / 2 }
    private var fittingWidth: CGFloat {
        let font = NSFont.systemFont(ofSize: 14, weight: .semibold)
        let nameWidth = assistants.map { ($0.name as NSString).size(withAttributes: [.font: font]).width }.max() ?? 0
        let base = min(240, ceil(nameWidth) + 56)
        return searchable ? max(204, base) : base
    }

    var body: some View {
        Group {
            if searchable {
                VStack(spacing: 4) {
                    HStack(spacing: 6) {
                        Image(systemName: "magnifyingglass")
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.muted)
                        TextField("搜索助手", text: $query)
                            .textFieldStyle(.plain)
                            .focusEffectDisabled()
                            .font(Theme.font(13))
                            .focused($searchFocused)
                            .accessibilityLabel("搜索助手")
                            .onSubmit {
                                if let first = filtered.first { choose(first.id) }
                            }
                        if !query.isEmpty {
                            Button {
                                query = ""
                                searchFocused = true
                            } label: {
                                Image(systemName: "xmark.circle.fill")
                                    .font(.system(size: 12))
                                    .foregroundStyle(Theme.muted)
                            }
                            .buttonStyle(.plain)
                            .accessibilityLabel("清空搜索")
                        }
                    }
                    .padding(.horizontal, 9)
                    .frame(height: 32)
                    .background(Theme.trough, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .padding(.horizontal, 2)
                    .padding(.top, 2)

                    if filtered.isEmpty {
                        Text("未找到助手")
                            .font(Theme.font(13))
                            .foregroundStyle(Theme.muted)
                            .frame(maxWidth: .infinity, minHeight: rowHeight)
                    } else {
                        ScrollViewReader { proxy in
                            ScrollView {
                                LazyVStack(spacing: 0) {
                                    ForEach(filtered) { assistant in
                                        option(assistant, highlighted: assistant.id == selectedID)
                                            .id(assistant.id)
                                    }
                                }
                            }
                            .scrollIndicators(.visible)
                            .frame(height: rowHeight * CGFloat(min(filtered.count, maxRows)))
                            .onAppear {
                                searchFocused = true
                                if filtered.contains(where: { $0.id == selectedID }) {
                                    proxy.scrollTo(selectedID, anchor: .center)
                                }
                            }
                        }
                    }
                }
            } else if count == 1, let assistant = assistants.first {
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
