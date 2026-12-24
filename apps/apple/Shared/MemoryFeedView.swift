import SwiftUI
import NexClientKit

enum MemoryTime {
    static func date(_ value: Double) -> Date { Date(timeIntervalSince1970: value / 1000) }

    static func display(_ value: Double, source: Bool = false) -> String {
        var calendar = Calendar.current
        calendar.firstWeekday = 2
        let date = date(value)
        let now = Date()
        let parts = calendar.dateComponents([.year, .month, .day, .hour, .minute], from: date)
        let time = String(format: "%02d:%02d", parts.hour ?? 0, parts.minute ?? 0)
        let year = calendar.isDate(date, equalTo: now, toGranularity: .year) ? "" : "\(parts.year ?? 0)/"
        let day = year + "\(parts.month ?? 0)/\(parts.day ?? 0)"
        if source { return day + " " + time }
        if calendar.isDateInToday(date) { return time }
        if calendar.isDateInYesterday(date) { return "昨天 " + time }
        if year.isEmpty, calendar.isDate(date, equalTo: now, toGranularity: .weekOfYear) {
            return ["周日","周一","周二","周三","周四","周五","周六"][calendar.component(.weekday, from: date) - 1]
        }
        return day
    }

    enum Group: String, CaseIterable {
        case today = "今天", yesterday = "昨天", older = "更早"

        init(_ item: MemoryEntry) {
            let date = MemoryTime.date(item.updatedAt)
            if Calendar.current.isDateInToday(date) { self = .today }
            else if Calendar.current.isDateInYesterday(date) { self = .yesterday }
            else { self = .older }
        }
    }
}

struct MemoryFeedView: View {
    let model: LibraryModel
    let feed: MemoryFeed
    let entries: [MemoryEntry]
    let compact: Bool
    var phone: Bool = false
    #if os(macOS)
    @Environment(UIState.self) private var ui
    #else
    @Environment(Navigation.self) private var nav
    #endif

    private var selected: MemoryProject? { model.project(model.navigation.project) }

    var body: some View {
        LazyVStack(alignment: .leading, spacing: 0) {
            if !feed.enabled {
                Button("自动收集已关闭") {
                    #if os(macOS)
                    ui.openSettings(.library)
                    #else
                    nav.openSettings(.library, direct: true)
                    #endif
                }.buttonStyle(.plain).foregroundStyle(Theme.brandInk).padding(.bottom, 12)
            }
            projectStrip
            if let selected {
                if selected.kind == "project" || (selected.kind == "daily" && !(selected.merged ?? []).isEmpty) {
                    MemoryProjectMenu(model: model, project: selected)
                }
                let filtered = entries.filter { $0.project == selected.key }
                if filtered.isEmpty { MemoryEmpty(title: "还没有记忆") }
                rows(filtered, showProject: false)
            } else if entries.isEmpty {
                MemoryEmpty(title: "还没有记忆")
            } else {
                let groups = Dictionary(grouping: entries, by: MemoryTime.Group.init)
                ForEach(MemoryTime.Group.allCases, id: \.self) { group in
                    if let items = groups[group] {
                        Text(group.rawValue).memoryHeading().padding(.top, 26)
                        rows(items, showProject: true)
                    }
                }
            }
        }
    }

    private func rows(_ items: [MemoryEntry], showProject: Bool) -> some View {
        ForEach(items) { entry in
            MemoryRow(model: model, entry: entry, compact: compact, showProject: showProject)
        }
    }

    private var usesHorizontalStrip: Bool {
        #if os(macOS)
        false
        #else
        phone
        #endif
    }

    private var projectStrip: some View {
        let counts = Dictionary(grouping: entries, by: \.project).mapValues(\.count)
        return Group {
            if usesHorizontalStrip {
                ScrollView(.horizontal) {
                    HStack(spacing: 6) { tiles(counts) }.padding(.horizontal, 13)
                }.scrollIndicators(.hidden)
            } else {
                // A mouse cannot scroll sideways: every project stays in sight.
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 104), spacing: 6)], spacing: 6) { tiles(counts) }
            }
        }
        .padding(.horizontal, usesHorizontalStrip ? -19 : -14)
        .padding(.bottom, selected == nil ? 0 : (usesHorizontalStrip ? 14 : 22))
    }

    @ViewBuilder private func tiles(_ counts: [String: Int]) -> some View {
        tile(nil, count: entries.count)
        ForEach(feed.projects) { project in
            tile(project, count: counts[project.key] ?? 0)
        }
    }

    private func tile(_ project: MemoryProject?, count: Int) -> some View {
        let active = selected?.key == project?.key
        let title = project?.name ?? "全部"
        return Button {
            model.navigation.project = active ? nil : project?.key
        } label: {
            VStack(spacing: 3) {
                if let project { FeltLibraryMark(cover: project.cover, size: 62) }
                else { allMark }
                Text(verbatim: title).memoryFont(usesHorizontalStrip ? 13 : 14, .semibold).lineLimit(1).padding(.top, 6)
                Text("\(count)").memoryFont(12).foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 4).padding(.vertical, usesHorizontalStrip ? 10 : 14)
            .frame(minWidth: 88, maxWidth: usesHorizontalStrip ? 88 : .infinity)
            .background(active ? Theme.ink.opacity(0.08) : .clear, in: RoundedRectangle(cornerRadius: 20))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).help(title).accessibilityLabel(title).accessibilityValue("\(count) 条")
        .accessibilityAddTraits(active ? .isSelected : [])
    }

    private var allMark: some View {
        ZStack {
            PlushAvatarBody(avatar: .green, state: .idle, size: 36, animated: false).offset(x: -14, y: 6)
            PlushAvatarBody(avatar: .petal, state: .idle, size: 36, animated: false).offset(x: 14, y: 6)
            PlushAvatarBody(avatar: .blue, state: .idle, size: 39, animated: false).offset(y: -10)
        }.frame(width: 62, height: 62).accessibilityHidden(true)
    }
}

struct MemoryRow: View {
    let model: LibraryModel
    let entry: MemoryEntry
    let compact: Bool
    var showProject = true
    var snippet: String?
    var query = ""

    var body: some View {
        let project = showProject ? model.project(entry.project) : nil
        LibrarySummaryRow(title: entry.title, summary: snippet ?? entry.conclusion, compact: compact,
                          label: project?.name, date: entry.updatedAt, cover: project?.cover,
                          restricted: entry.scope == .restricted, open: entry.open, query: query) {
            model.navigation.memoryID = entry.id
        } menu: {
            MemoryEntryMenu(model: model, entry: entry)
        }
    }
}

struct LibrarySummaryRow<MenuContent: View>: View {
    let title, summary: String
    let compact: Bool
    var label: String?
    var date: Double?
    var cover: LibraryCover?
    var restricted = false
    var open = ""
    var query = ""
    let action: () -> Void
    @ViewBuilder let menu: () -> MenuContent
    @State private var hovered = false
    @Environment(\.dynamicTypeSize) private var dynamicType

    var body: some View {
        HStack(alignment: .top, spacing: 6) {
            Button(action: action) {
                VStack(alignment: .leading, spacing: 4) {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        marked(title).memoryFont(summary.isEmpty ? 16 : 15.5, summary.isEmpty ? .medium : .semibold)
                        if restricted { Image(systemName: "lock.fill").font(.caption).accessibilityLabel("受限") }
                    }
                    if !summary.isEmpty {
                        marked(summary).memoryFont(14).lineSpacing(4).foregroundStyle(Theme.memoryText)
                    }
                    if !open.isEmpty {
                        marked("还差：" + open).memoryFont(12.5).foregroundStyle(Theme.memoryAmberInk)
                            .padding(.horizontal, 9).padding(.vertical, 4)
                            .background(Theme.memoryAmber, in: RoundedRectangle(cornerRadius: 8)).padding(.top, 3)
                    }
                    if compact || dynamicType.isAccessibilitySize { metadata.padding(.top, 3) }
                }
                .padding(.vertical, 5).frame(maxWidth: .infinity, alignment: .leading)
                .multilineTextAlignment(.leading).contentShape(Rectangle())
            }.buttonStyle(.plain)
            if !compact && !dynamicType.isAccessibilitySize { metadata.padding(.top, 7) }
            menu()
        }
        .padding(.horizontal, 14).padding(.vertical, 8)
        .background(hovered ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: 14))
        .padding(.horizontal, -14).onHover { hovered = $0 }
    }

    private var metadata: some View {
        HStack(spacing: 5) {
            if let cover {
                Circle().fill(FeltLibraryMark(cover: cover).projectColor).frame(width: 8, height: 8)
                    .accessibilityHidden(true)
            }
            if let label {
                marked(label).lineLimit(1).frame(maxWidth: compact ? nil : 155, alignment: .trailing)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let date {
                Text((label == nil ? "" : "· ") + MemoryTime.display(date)).fixedSize()
            }
        }.memoryFont(12.5).foregroundStyle(Theme.muted)
    }

    private func marked(_ text: String) -> Text {
        guard !query.isEmpty else { return Text(verbatim: text) }
        var styled = AttributedString()
        var rest = text[...]
        while let hit = rest.range(of: query, options: [.caseInsensitive, .diacriticInsensitive]), !hit.isEmpty {
            styled.append(AttributedString(rest[..<hit.lowerBound]))
            var mark = AttributedString(rest[hit])
            mark.backgroundColor = Theme.dynamic(light: 0xFFE995, dark: 0x625024)
            styled.append(mark)
            rest = rest[hit.upperBound...]
        }
        styled.append(AttributedString(rest))
        return Text(styled)
    }
}
