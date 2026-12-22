import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// Full unified Todo workspace shared by Mac and iPhone/iPad, aligned with `src/personal/todo/TodoWorkspace.tsx`:
/// formatted period headings, Day status groups, 7-column Week board, Month calendar with event pills,
/// bottom quick-add bar, 1-click completion, interactive checklist steps, inline property edits,
/// Mac right-hand split detail pane, and non-blocking floating toast.
struct TodosView: View {
    let workspace: WorkspaceStore
    @Binding var selected: String?
    let openAgent: (String) -> Void
    #if os(macOS)
    @Environment(\.macRailExpand) private var macRailExpand
    #endif
    private var items: [TodoItem] { workspace.todoItems ?? [] }
    @State private var period = "day"
    @State private var unscheduledExpanded = true
    @State private var filter = "all"
    @State private var anchor = Date()
    private var quickTarget: String {
        guard let date = workspace.todoQuickDate, !date.isEmpty || workspace.supportsTodoInbox else { return anchorKey }
        return date
    }
    @State private var pickingQuickDate = false
    @State private var editing: TodoItem?
    @State private var errorText = ""
    @State private var toastText = ""
    @State private var busy = false
    @State private var multiMode = false
    @State private var pickedIDs: Set<String> = []
    @State private var lastPickedID: String?
    @State private var pickingBatchDate = false
    @State private var confirmingBatchDelete = false
    @State private var ignoreNextTapID: String?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var toastTask: Task<Void, Never>?

    private var todayKey: String { workspace.todoToday }
    private var anchorKey: String { TodoDates.key(anchor) }
    private var days: [Date] { TodoDates.days(anchor, period: period) }
    private var dayKeys: Set<String> { Set(days.map(TodoDates.key)) }
    private var stageMaxWidth: CGFloat {
        #if os(macOS)
        period == "day" ? 920 : 1360
        #else
        .infinity
        #endif
    }
    private var quickBarMaxWidth: CGFloat {
        #if os(macOS)
        920
        #else
        .infinity
        #endif
    }
    private var monthEventLimit: Int {
        #if os(macOS)
        2
        #else
        1
        #endif
    }

    private var scoped: [TodoItem] {
        let q = workspace.todoSearch.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !q.isEmpty else { return items }
        return items.filter {
            ($0.title + " " + $0.description + " " + ownerName($0.owner)).lowercased().contains(q)
        }
    }
    private var inRange: [TodoItem] {
        scoped.filter { !$0.date.isEmpty && dayKeys.contains($0.date) }
    }
    private var filtered: [TodoItem] {
        inRange.filter { $0.matches(filter) }
    }
    private var unscheduled: [TodoItem] {
        workspace.supportsTodoInbox ? scoped.filter { $0.date.isEmpty && $0.matches(filter) } : []
    }
    private func pinnedOverdue(_ item: TodoItem) -> Bool {
        period == "day" && anchorKey == todayKey && !item.date.isEmpty && item.date < todayKey && item.status != "done"
    }

    private var overdue: [TodoItem] {
        scoped.filter { pinnedOverdue($0) && $0.matches(filter) }.sorted { $0.date < $1.date }
    }

    private var selectedItem: TodoItem? { items.first { $0.id == selected } }
    private var canMulti: Bool { period == "day" }
    private var visibleRows: [TodoItem] {
        guard canMulti else { return [] }
        let running = filtered.filter { $0.status == "running" || $0.status == "review" }
        let todo = filtered.filter { $0.status == "todo" }
        let done = filtered.filter { $0.status == "done" }
        return overdue + running + todo + done + unscheduled
    }
    private var visibleIDs: [String] { visibleRows.map(\.id) }
    private var activePickedIDs: Set<String> { pickedIDs.intersection(Set(visibleIDs)) }
    private var pickedItems: [TodoItem] {
        let picked = activePickedIDs
        return visibleRows.filter { picked.contains($0.id) }
    }
    private var allVisiblePicked: Bool { !visibleIDs.isEmpty && activePickedIDs.count == visibleIDs.count }
    private var allPickedDone: Bool { !pickedItems.isEmpty && pickedItems.allSatisfy { $0.status == "done" } }
    private var canBatchComplete: Bool {
        pickedItems.contains { !$0.runningAI && (allPickedDone ? $0.status == "done" : $0.status != "done") }
    }
    private var canBatchEdit: Bool { pickedItems.contains { !$0.runningAI } }

    private func filterCount(_ id: String) -> Int {
        scoped.filter { (($0.date.isEmpty && workspace.supportsTodoInbox) || dayKeys.contains($0.date) || pinnedOverdue($0)) && $0.matches(id) }.count
    }

    private var periodTitleText: String {
        let cal = TodoDates.calendar
        let comps = cal.dateComponents([.year, .month, .day, .weekday], from: anchor)
        let y = comps.year ?? 0, m = comps.month ?? 0, d = comps.day ?? 0
        switch period {
        case "week":
            guard let first = days.first, let last = days.last else { return "\(y)年\(m)月" }
            let fc = cal.dateComponents([.month, .day], from: first)
            let lc = cal.dateComponents([.month, .day], from: last)
            return "\(fc.month ?? 0)月\(fc.day ?? 0)日 – \(lc.month ?? 0)月\(lc.day ?? 0)日"
        case "month":
            return "\(y)年\(m)月"
        default:
            let names = ["", "周日", "周一", "周二", "周三", "周四", "周五", "周六"]
            let wd = comps.weekday.flatMap { names.indices.contains($0) ? names[$0] : nil } ?? ""
            return "\(y)年\(m)月\(d)日 · \(wd)"
        }
    }

    var body: some View {
        ZStack(alignment: .bottom) {
            #if os(macOS)
            HStack(spacing: 0) {
                mainWorkspace
                if let item = selectedItem {
                    Divider().overlay(Theme.border)
                    detail(item)
                        .frame(width: 344)
                        .background(Theme.card)
                }
            }
            .background { WorkspaceSurface(kind: .stage) }
            #else
            mainWorkspace
                .background { WorkspaceSurface(kind: .stage) }
                .sheet(item: Binding(
                    get: { editing == nil ? selectedItem : nil },
                    set: { if $0 == nil { selected = nil } }
                )) { selection in
                    NavigationStack {
                        if let item = workspace.todoItems?.first(where: { $0.id == selection.id }) {
                            detail(item)
                        }
                    }
                    .presentationDetents([.large])
                }
            #endif

            if !toastText.isEmpty {
                HStack(spacing: 7) {
                    Image(systemName: "checkmark.circle.fill")
                        .symbolRenderingMode(.palette)
                        .foregroundStyle(Theme.done, Theme.brandSoft)
                    Text(toastText).font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.foreground)
                }
                .padding(.horizontal, 14).padding(.vertical, 9)
                .glass(Capsule(), strong: true, lift: .card)
                .padding(.bottom, 18)
                .transition(reduceMotion ? .opacity : .move(edge: .bottom).combined(with: .opacity))
            }
        }
        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: toastText)
        .todoList(workspace)
        .onChange(of: todayKey, initial: true) { old, new in
            if anchorKey == old || old == new { anchor = TodoDates.parse(new) ?? Date() }
        }
        .onChange(of: workspace.sync) { old, next in
            if let old, next?.canKeepWorkspace(after: old) != true {
                selected = nil
                editing = nil
                errorText = ""
                toastText = ""
                exitMulti()
            }
        }
        .onChange(of: period) { _, _ in exitMulti() }
        .onChange(of: anchorKey) { _, _ in exitMulti() }
        .onChange(of: filter) { _, _ in exitMulti() }
        .onChange(of: workspace.todoSearch) { _, _ in exitMulti() }
        .confirmationDialog("删除这 \(pickedItems.count) 条待办？", isPresented: $confirmingBatchDelete, titleVisibility: .visible) {
            Button("删除", role: .destructive) { Task { await runBatchDelete() } }
            Button("取消", role: .cancel) {}
        } message: {
            Text("删除后无法恢复。")
        }
        .sheet(item: $editing) { item in
            TodoEditorSheet(workspace: workspace, original: item) { saved in
                selected = saved.id
                showToast("已保存待办")
            }
        }
        .environment(\.timeZone, TodoDates.calendar.timeZone)
    }

    private func detail(_ item: TodoItem) -> some View {
        TodoDetailsPane(
            workspace: workspace, item: item, busy: busy, error: errorText, ownerName: ownerName,
            onAction: { action, feedback in await act(item, action, feedback) },
            onPatch: { patch in await savePatched(patch) },
            onEdit: { editing = item },
            onClose: { selected = nil },
            onOpenAgent: { selected = nil; openAgent(item.owner) }
        )
        .id(item.id)
    }

    private var mainWorkspace: some View {
        VStack(spacing: 12) {
            topBar
            if !errorText.isEmpty {
                HStack(spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Theme.danger)
                    Text(errorText).font(.caption).foregroundStyle(Theme.danger)
                    Spacer()
                    Button("关闭") { errorText = "" }
                        .font(.caption.weight(.medium)).foregroundStyle(Theme.brand).buttonStyle(.plain)
                }
                .padding(.horizontal, 12).padding(.vertical, 8)
                .background(Theme.danger.opacity(0.08), in: RoundedRectangle(cornerRadius: 10))
            }

            VStack(spacing: 0) {
                contentHeader
                Divider().overlay(Theme.border)
                if workspace.todoItems == nil {
                    VStack(spacing: 8) {
                        Spacer()
                        ProgressView()
                        Text("正在读取待办…").font(.caption).foregroundStyle(Theme.muted)
                        Spacer()
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Theme.background)
                } else {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 16) {
                            if period == "month" {
                                monthCalendar
                            } else if period == "week" {
                                weekBoard
                            } else {
                                dayAgenda
                            }
                            if workspace.supportsTodoInbox {
                                DisclosureGroup(isExpanded: $unscheduledExpanded) {
                                    if unscheduled.isEmpty {
                                        Text("没有无日期的待办").font(.caption).foregroundStyle(Theme.muted)
                                    } else {
                                        todoCardGroup(unscheduled)
                                    }
                                } label: {
                                    HStack(spacing: 8) {
                                        Label("收件箱 \(unscheduled.count) · 无日期", systemImage: "tray")
                                            .font(.subheadline.weight(.semibold))
                                        Spacer()
                                        if multiMode && !unscheduled.isEmpty {
                                            groupSelectButton(unscheduled)
                                        }
                                    }
                                }
                                .tint(Theme.muted)
                            }
                        }
                        .frame(maxWidth: stageMaxWidth, alignment: .leading)
                        .frame(maxWidth: .infinity)
                        .padding(18)
                    }
                    .background(Theme.background)
                    #if os(iOS)
                    .scrollDismissesKeyboard(.interactively)
                    #endif
                }
                Divider().overlay(Theme.border)
                if multiMode {
                    batchActionBar
                } else {
                    quickAddBar
                }
            }
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Theme.border))
        }
        #if os(macOS)
        .padding(16)
        #else
        .padding(.horizontal, 14)
        .padding(.top, 8)
        .padding(.bottom, 14)
        #endif
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var topBar: some View {
        HStack(spacing: 10) {
            HStack(spacing: 7) {
                Image(systemName: "magnifyingglass").font(.system(size: 12)).foregroundStyle(Theme.muted)
                TextField("搜索待办", text: Bindable(workspace).todoSearch)
                    .textFieldStyle(.plain)
                    .font(Theme.font(13))
                    .autocorrectionDisabled()
                if !workspace.todoSearch.isEmpty {
                    Button { workspace.todoSearch = "" } label: {
                        Image(systemName: "xmark.circle.fill").font(.system(size: 12)).foregroundStyle(Theme.muted)
                    }.buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 10).frame(height: 34)
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border))
            .frame(maxWidth: 260)

            Spacer(minLength: 6)

            Button { editing = TodoItem(date: anchorKey) } label: {
                HStack(spacing: 5) {
                    Image(systemName: "plus").font(.system(size: 12, weight: .semibold))
                    Text("新建待办").font(Theme.font(13, weight: .semibold))
                }
                .foregroundStyle(Theme.primaryForeground)
                .padding(.horizontal, 13).frame(height: 34)
                .background(Theme.primary, in: Capsule())
            }
            .buttonStyle(.plain)
            .disabled(busy)
        }
    }

    private var contentHeader: some View {
        VStack(alignment: .leading, spacing: 10) {
            #if os(macOS)
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 12) {
                    if let macRailExpand { MacRailExpandButton(action: macRailExpand) }
                    headerTitleBadge
                    Rectangle()
                        .fill(Theme.borderStrong)
                        .frame(width: 1, height: 18)
                    headerDateControl
                        .fixedSize(horizontal: true, vertical: false)
                    Spacer(minLength: 10)
                    dateStepper
                    periodPicker
                }
                VStack(alignment: .leading, spacing: 10) {
                    HStack(spacing: 10) {
                        if let macRailExpand { MacRailExpandButton(action: macRailExpand) }
                        headerTitleBadge
                        Spacer(minLength: 8)
                        periodPicker
                    }
                    HStack(spacing: 8) {
                        headerDateControl
                        Spacer(minLength: 4)
                        dateStepper
                    }
                }
            }
            #else
            if multiMode {
                HStack {
                    Button("取消") { exitMulti() }
                        .font(.subheadline)
                        .disabled(busy)
                    Spacer()
                    Text("已选 \(activePickedIDs.count) 项")
                        .font(.subheadline.weight(.semibold))
                        .monospacedDigit()
                    Spacer()
                    Button(allVisiblePicked ? "取消全选" : "全选") { toggleAllVisible() }
                        .font(.subheadline)
                        .disabled(busy || visibleIDs.isEmpty)
                }
                .padding(.vertical, 2)
            } else {
                HStack(spacing: 10) {
                    headerTitleBadge
                    Spacer(minLength: 8)
                    periodPicker
                }
                HStack(spacing: 8) {
                    headerDateControl
                    Spacer(minLength: 4)
                    dateStepper
                }
            }
            #endif

            if !multiMode || isMac {
                HStack(spacing: 8) {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 6) {
                            filterChip(id: "all", label: "全部")
                            filterChip(id: "running", label: "进行中")
                            filterChip(id: "todo", label: "未开始")
                            filterChip(id: "done", label: "已完成")
                        }
                    }
                    if canMulti {
                        Button(multiMode ? "取消" : "多选") {
                            if multiMode { exitMulti() } else { enterMulti() }
                        }
                        .font(.caption.weight(.medium))
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .background(multiMode ? Theme.secondary : Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.borderStrong))
                        .buttonStyle(.plain)
                        .disabled(busy || (!multiMode && visibleIDs.isEmpty))
                    }
                }
            }
        }
        .frame(maxWidth: stageMaxWidth, alignment: .leading)
        .frame(maxWidth: .infinity)
        .padding(.horizontal, 18).padding(.vertical, 13)
    }

    private var headerTitleBadge: some View {
        HStack(spacing: 7) {
            Text("待办").font(Theme.font(19, weight: .semibold))
            Text("\(filtered.count + unscheduled.count + overdue.count)")
                .font(Theme.font(12, weight: .semibold)).monospacedDigit()
                .foregroundStyle(Theme.brandInk)
                .padding(.horizontal, 8).padding(.vertical, 2)
                .background(Theme.brandSoft, in: Capsule())
        }
        .fixedSize(horizontal: true, vertical: false)
    }

    private var headerDateControl: some View {
        HStack(spacing: 6) {
            Text(periodTitleText)
                .font(Theme.font(14, weight: .semibold))
                .foregroundStyle(Theme.foreground)
                .lineLimit(1)
                .minimumScaleFactor(0.85)
            DatePicker("查看日期", selection: $anchor, displayedComponents: .date)
                .labelsHidden()
                .controlSize(.small)
        }
    }

    private var periodPicker: some View {
        Picker("时间视角", selection: $period) {
            Text("日").tag("day")
            Text("周").tag("week")
            Text("月").tag("month")
        }
        .pickerStyle(.segmented)
        .frame(width: 152)
        .onChange(of: period) { _, _ in selected = nil }
    }

    private var dateStepper: some View {
        HStack(spacing: 4) {
            Button { move(-1) } label: {
                Image(systemName: "chevron.left").font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                    .frame(width: 28, height: 28)
                    .background(Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.borderStrong))
            }.buttonStyle(.plain).accessibilityLabel("上一时段")
            Button("今天") { anchor = TodoDates.parse(todayKey) ?? Date(); selected = nil }
                .font(Theme.font(12, weight: .medium))
                .foregroundStyle(Theme.foreground)
                .padding(.horizontal, 10).frame(height: 28)
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.borderStrong))
                .buttonStyle(.plain)
            Button { move(1) } label: {
                Image(systemName: "chevron.right").font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                    .frame(width: 28, height: 28)
                    .background(Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.borderStrong))
            }.buttonStyle(.plain).accessibilityLabel("下一时段")
        }
    }

    private func filterChip(id: String, label: String) -> some View {
        let on = filter == id
        let count = filterCount(id)
        return Button { filter = id } label: {
            HStack(spacing: 5) {
                Text(label).font(Theme.font(12.5, weight: on ? .semibold : .medium))
                Text("\(count)").font(Theme.font(11, weight: .medium)).monospacedDigit()
                    .foregroundStyle(on ? Theme.brand : Theme.muted)
            }
            .foregroundStyle(on ? Theme.brand : Theme.foreground)
            .padding(.horizontal, 11).frame(height: 30)
            .background(on ? Theme.brandSoft : Theme.secondary, in: Capsule())
            .overlay(Capsule().strokeBorder(on ? Theme.brand.opacity(0.35) : Color.clear, lineWidth: 1))
        }
        .buttonStyle(.plain)
    }

    // MARK: Day View (Status Groups)

    @ViewBuilder private var dayAgenda: some View {
        if !overdue.isEmpty {
            HStack {
                Label("已过期 \(overdue.count)", systemImage: "exclamationmark.circle")
                    .font(.subheadline.weight(.semibold)).foregroundStyle(Theme.danger)
                Spacer()
                if multiMode {
                    groupSelectButton(overdue)
                } else {
                    Button("全部改到今天") { Task { await moveToToday(overdue) } }
                        .disabled(busy || overdue.allSatisfy(\.runningAI))
                }
            }
            todoCardGroup(overdue)
        }
        if filtered.isEmpty {
            if unscheduled.isEmpty && overdue.isEmpty {
                VStack(spacing: 10) {
                    Image(systemName: "calendar").font(.system(size: 28)).foregroundStyle(Theme.muted)
                    Text(workspace.todoSearch.isEmpty ? "这一天暂时没有匹配的待办" : "没有找到相关待办")
                        .font(.subheadline).foregroundStyle(Theme.muted)
                    Button { editing = TodoItem(date: anchorKey) } label: {
                        Label("安排一件事", systemImage: "plus")
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(Theme.brandInk)
                            .padding(.horizontal, 14).padding(.vertical, 7)
                            .background(Theme.brandSoft, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .padding(.top, 2)
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 48)
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 16, style: .continuous)
                        .strokeBorder(Theme.borderStrong, style: StrokeStyle(lineWidth: 1, dash: [5, 4]))
                )
            }
        } else {
            let statusGroups: [(key: String, title: String, icon: String, tint: Color)] = [
                ("running", "进行中", "arrow.triangle.2.circlepath", Theme.brand),
                ("todo", "未开始", "circle", Theme.muted),
                ("done", "已完成", "checkmark.circle.fill", Theme.done),
            ]
            ForEach(statusGroups, id: \.key) { group in
                let list = filtered.filter { item in
                    group.key == "running" ? (item.status == "running" || item.status == "review") : item.status == group.key
                }
                if !list.isEmpty {
                    VStack(alignment: .leading, spacing: 9) {
                        HStack(spacing: 7) {
                            Image(systemName: group.icon).font(.system(size: 12.5, weight: .semibold)).foregroundStyle(group.tint)
                            Text(group.title).font(Theme.font(13, weight: .semibold)).foregroundStyle(Theme.foreground)
                            Text("\(list.count)").font(.caption2.weight(.semibold)).monospacedDigit().foregroundStyle(Theme.muted)
                                .padding(.horizontal, 7).padding(.vertical, 1.5)
                                .background(Theme.secondary, in: Capsule())
                            Spacer()
                            if multiMode {
                                groupSelectButton(list)
                            }
                        }
                        .padding(.horizontal, 4)
                        todoCardGroup(list)
                    }
                }
            }
        }
    }

    private func todoCardGroup(_ list: [TodoItem]) -> some View {
        VStack(spacing: 0) {
            ForEach(Array(list.enumerated()), id: \.element.id) { index, item in
                if index > 0 {
                    Divider().overlay(Theme.border)
                }
                todoRow(item)
            }
        }
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 15, style: .continuous))
        .clipShape(RoundedRectangle(cornerRadius: 15, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).strokeBorder(Theme.border))
    }

    // MARK: Week Board (7 Columns)

    private var weekBoard: some View {
        let names = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"]
        let board = HStack(alignment: .top, spacing: 8) {
            ForEach(Array(days.enumerated()), id: \.offset) { index, day in
                let key = TodoDates.key(day)
                let isToday = key == todayKey
                let dayItems = filtered.filter { $0.date == key }
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 4) {
                        Button { anchor = day; period = "day"; selected = nil } label: {
                            HStack(spacing: 4) {
                                Text(names.indices.contains(index) ? names[index] : "")
                                    .font(.caption2).foregroundStyle(isToday ? Theme.brand : Theme.muted)
                                Text("\(TodoDates.calendar.component(.day, from: day))")
                                    .font(Theme.font(13, weight: .semibold))
                                    .foregroundStyle(isToday ? Theme.brand : Theme.foreground)
                                if isToday { Circle().fill(Theme.brand).frame(width: 5, height: 5) }
                            }
                        }
                        .buttonStyle(.plain)
                        Spacer(minLength: 0)
                        Button { anchor = day; editing = TodoItem(date: key) } label: {
                            Image(systemName: "plus").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted)
                                .frame(width: 22, height: 22).background(Theme.secondary, in: Circle())
                        }
                        .buttonStyle(.plain).accessibilityLabel("在 \(key) 添加待办")
                    }
                    if dayItems.isEmpty {
                        Text("—").font(.caption).foregroundStyle(Theme.muted.opacity(0.6))
                            .frame(maxWidth: .infinity, alignment: .center).padding(.vertical, 12)
                    } else {
                        ForEach(dayItems) { item in weekEventCard(item) }
                    }
                    Spacer(minLength: 0)
                }
                .padding(8)
                .frame(minWidth: 118, maxWidth: .infinity, minHeight: 170, alignment: .topLeading)
                .background(isToday ? Theme.brandSoft.opacity(0.45) : Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(isToday ? Theme.brand.opacity(0.35) : Theme.border))
            }
        }
        #if os(macOS)
        return ViewThatFits(in: .horizontal) {
            board
            ScrollView(.horizontal, showsIndicators: true) { board }
        }
        #else
        return ScrollView(.horizontal, showsIndicators: false) { board }
        #endif
    }

    private func weekEventCard(_ item: TodoItem) -> some View {
        let on = selected == item.id
        return Button { selected = item.id } label: {
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 4) {
                    statusGlyph(item.status, size: 11)
                    Text(item.statusTitle).font(Theme.font(10, weight: .medium)).foregroundStyle(Theme.muted)
                }
                Text(item.title)
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(item.status == "done" ? Theme.muted : Theme.foreground)
                    .strikethrough(item.status == "done")
                    .lineLimit(2)
                    .multilineTextAlignment(.leading)
                HStack(spacing: 5) {
                    ownerAvatar(item.owner, size: 18)
                    Spacer(minLength: 0)
                    if item.priority == "高" {
                        Image(systemName: "flag.fill").font(.system(size: 9.5)).foregroundStyle(Theme.danger)
                    }
                }
            }
            .padding(8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(on ? Theme.brand : Theme.border, lineWidth: on ? 1.5 : 1))
        }
        .buttonStyle(.plain)
    }

    // MARK: Month Calendar (Event Title Pills + Overflow)

    private var monthCalendar: some View {
        VStack(spacing: 6) {
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 5), count: 7), spacing: 5) {
                ForEach(["周一", "周二", "周三", "周四", "周五", "周六", "周日"], id: \.self) { label in
                    Text(label).font(.caption2.weight(.semibold)).foregroundStyle(Theme.muted)
                        .frame(maxWidth: .infinity).padding(.bottom, 2)
                }
                ForEach(days, id: \.self) { day in
                    let key = TodoDates.key(day)
                    let isToday = key == todayKey
                    let inMonth = TodoDates.calendar.isDate(day, equalTo: anchor, toGranularity: .month)
                    let dayNum = TodoDates.calendar.component(.day, from: day)
                    let monthNum = TodoDates.calendar.component(.month, from: day)
                    let dayItems = scoped.filter { $0.date == key && $0.matches(filter) }

                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 2) {
                            Button { anchor = day; period = "day"; selected = nil } label: {
                                Text(dayNum == 1 ? "\(monthNum)月1日" : "\(dayNum)")
                                    .font(Theme.font(11.5, weight: isToday ? .semibold : .medium))
                                    .foregroundStyle(isToday ? Theme.brand : Theme.foreground)
                            }
                            .buttonStyle(.plain)
                            Spacer(minLength: 0)
                            Button { anchor = day; editing = TodoItem(date: key) } label: {
                                Image(systemName: "plus").font(.system(size: 9.5, weight: .semibold)).foregroundStyle(Theme.muted)
                                    .frame(width: 18, height: 18)
                            }
                            .buttonStyle(.plain).accessibilityLabel("在 \(key) 添加待办")
                        }
                        ForEach(Array(dayItems.prefix(monthEventLimit))) { entry in
                            Button { selected = entry.id } label: {
                                HStack(spacing: 3) {
                                    Circle().fill(statusColor(entry.status)).frame(width: 5, height: 5)
                                    Text(entry.title)
                                        .font(Theme.font(10.5))
                                        .foregroundStyle(entry.status == "done" ? Theme.muted : Theme.foreground)
                                        .strikethrough(entry.status == "done")
                                        .lineLimit(1)
                                }
                                .padding(.horizontal, 5).padding(.vertical, 2)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .background(Theme.card, in: RoundedRectangle(cornerRadius: 5))
                            }
                            .buttonStyle(.plain)
                        }
                        if dayItems.count > monthEventLimit {
                            Button { anchor = day; period = "day"; selected = nil } label: {
                                Text("+\(dayItems.count - monthEventLimit)")
                                    .font(Theme.font(10, weight: .semibold))
                                    .foregroundStyle(Theme.brand)
                            }
                            .buttonStyle(.plain)
                        }
                        Spacer(minLength: 0)
                    }
                    .padding(6)
                    .frame(maxWidth: .infinity, minHeight: 74, alignment: .topLeading)
                    .background(isToday ? Theme.brandSoft.opacity(0.45) : Theme.wash, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(isToday ? Theme.brand.opacity(0.4) : Theme.border))
                    .opacity(inMonth ? 1 : 0.45)
                }
            }
        }
    }

    // MARK: Row + Quick Add

    private func todoRow(_ item: TodoItem) -> some View {
        let on = !multiMode && selected == item.id
        let picked = multiMode && activePickedIDs.contains(item.id)
        let isOverdue = !item.date.isEmpty && item.date < todayKey && item.status != "done"
        let runningAI = item.runningAI
        return HStack(spacing: 12) {
            if multiMode {
                Button { togglePick(item.id, shift: isShiftPressed) } label: {
                    Image(systemName: picked ? "checkmark.square.fill" : "square")
                        .font(.system(size: 18, weight: .medium))
                        .foregroundStyle(picked ? Theme.primary : Theme.muted)
                        .frame(width: 28, height: 28)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(busy)
                .accessibilityLabel("\(picked ? "取消选择" : "选择")：\(item.title)")
            } else {
                Button {
                    if canMulti && isCommandPressed {
                        togglePick(item.id, shift: false)
                    } else {
                        let targetAction = item.status == "done" ? "reopen" : "complete"
                        Task { await act(item, targetAction, nil) }
                    }
                } label: {
                    statusGlyph(item.status, size: 17)
                        .frame(width: 28, height: 28)
                        .background(statusBadgeBackground(item.status), in: Circle())
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .disabled(busy || runningAI)
                .accessibilityLabel("\(item.status == "done" ? "重新打开" : "完成")：\(item.title)")
            }

            Button {
                if ignoreNextTapID == item.id {
                    ignoreNextTapID = nil
                    return
                }
                if multiMode || (canMulti && isCommandPressed) {
                    togglePick(item.id, shift: isShiftPressed)
                } else {
                    selected = item.id
                }
            } label: {
                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(item.title)
                            .font(Theme.font(14.5, weight: .medium))
                            .foregroundStyle(item.status == "done" ? Theme.muted : Theme.foreground)
                            .strikethrough(item.status == "done")
                            .lineLimit(2)
                            .multilineTextAlignment(.leading)
                        HStack(spacing: 8) {
                            if item.status == "review" {
                                Text("待验收")
                                    .font(Theme.font(10.5, weight: .semibold))
                                    .foregroundStyle(Theme.approval)
                                    .padding(.horizontal, 7).padding(.vertical, 1.5)
                                    .background(Theme.approvalSoft, in: Capsule())
                            }
                            if item.priority == "高" {
                                Label("高优先级", systemImage: "flag.fill")
                                    .font(Theme.font(11, weight: .medium))
                                    .foregroundStyle(Theme.danger)
                                    .padding(.horizontal, 7).padding(.vertical, 1.5)
                                    .background(Theme.danger.opacity(0.10), in: Capsule())
                            }
                            Label(dueText(item.date), systemImage: "calendar")
                                .font(Theme.font(11.5))
                                .foregroundStyle(isOverdue ? Theme.danger : Theme.muted)
                            if !item.steps.isEmpty {
                                let doneCount = item.steps.filter(\.done).count
                                Label("\(doneCount)/\(item.steps.count)", systemImage: "checklist")
                                    .font(Theme.font(11.5))
                                    .foregroundStyle(Theme.muted)
                            }
                            if !item.attachments.isEmpty {
                                Label("\(item.attachments.count)", systemImage: "photo")
                                    .font(Theme.font(11.5))
                                    .foregroundStyle(Theme.muted)
                            }
                        }
                    }
                    Spacer(minLength: 6)
                    HStack(spacing: 6) {
                        ownerAvatar(item.owner, size: 22)
                        Text(ownerName(item.owner))
                            .font(Theme.font(12, weight: .medium))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                    }
                    .padding(.leading, 4).padding(.trailing, 9).padding(.vertical, 3.5)
                    .background(Theme.secondary, in: Capsule())
                    .overlay(Capsule().strokeBorder(Theme.border))
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if pinnedOverdue(item) && !multiMode {
                Button("改到今天") { Task { await savePatched(item.rescheduled(to: todayKey), message: "已改到今天") } }
                    .font(.caption).disabled(busy || item.runningAI)
            }
        }
        .padding(.horizontal, 14).padding(.vertical, 12)
        .background((on || picked) ? Theme.brandSoft : Color.clear)
        .overlay(alignment: .leading) {
            if on {
                Rectangle().fill(Theme.brand).frame(width: 3)
            }
        }
        #if !os(macOS)
        .simultaneousGesture(
            LongPressGesture(minimumDuration: 0.4).onEnded { _ in
                guard canMulti && !multiMode && !busy else { return }
                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                ignoreNextTapID = item.id
                enterMulti(item.id)
                let id = item.id
                Task {
                    try? await Task.sleep(for: .milliseconds(350))
                    if ignoreNextTapID == id { ignoreNextTapID = nil }
                }
            }
        )
        #endif
    }

    private func statusBadgeBackground(_ status: String) -> Color {
        switch status {
        case "running": Theme.brandSoft
        case "review": Theme.approvalSoft
        case "done": Theme.successSoft
        default: Color.clear
        }
    }

    private var quickAddBar: some View {
        let trimmed = workspace.todoQuickTitle.trimmingCharacters(in: .whitespacesAndNewlines)
        return HStack(spacing: 8) {
            Button { editing = TodoItem(date: quickTarget) } label: {
                Image(systemName: "plus").font(.system(size: 14, weight: .semibold)).foregroundStyle(Theme.muted)
                    .frame(width: 30, height: 30)
                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            }
            .buttonStyle(.plain)
            .help("填写完整待办")
            .accessibilityLabel("填写完整待办")

            TextField("添加待办", text: Bindable(workspace).todoQuickTitle)
                .textFieldStyle(.plain)
                .font(Theme.font(13.5))
                .onSubmit { Task { await addQuick() } }
                .disabled(busy)

            Button {
                pickingQuickDate = true
            } label: {
                Label(dueText(quickTarget), systemImage: quickTarget.isEmpty ? "tray" : "calendar")
                    .font(.caption).padding(.horizontal, 8).padding(.vertical, 5)
                    .background(Theme.secondary, in: Capsule())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("新待办日期，\(dueText(quickTarget))")
            .popover(isPresented: $pickingQuickDate) {
                VStack(alignment: .leading, spacing: 12) {
                    let today = TodoDates.parse(todayKey) ?? Date()
                    let calendar = TodoDates.calendar
                    Button("今天") { pickQuickDate(todayKey) }
                    if let tomorrow = calendar.date(byAdding: .day, value: 1, to: today) {
                        Button("明天") { pickQuickDate(TodoDates.key(tomorrow)) }
                    }
                    if let monday = calendar.dateInterval(of: .weekOfYear, for: today)?.end {
                        Button("下周一") { pickQuickDate(TodoDates.key(monday)) }
                    }
                    if workspace.supportsTodoInbox { Button("无日期") { pickQuickDate("") } }
                    DatePicker("选择日期", selection: Binding(
                        get: { TodoDates.parse(quickTarget) ?? anchor },
                        set: { pickQuickDate(TodoDates.key($0)) }
                    ), displayedComponents: .date)
                }
                .padding().presentationCompactAdaptation(.popover)
            }

            Button { Task { await addQuick() } } label: {
                Image(systemName: "arrow.up").font(.system(size: 13, weight: .bold))
                    .foregroundStyle(!trimmed.isEmpty ? Theme.primaryForeground : Theme.muted)
                    .frame(width: 30, height: 30)
                    .background(!trimmed.isEmpty ? Theme.primary : Theme.secondary, in: Circle())
            }
            .buttonStyle(.plain)
            .disabled(busy || trimmed.isEmpty)
            .accessibilityLabel("添加待办")
        }
        .padding(.horizontal, 10).padding(.vertical, 7)
        .background(Theme.background, in: RoundedRectangle(cornerRadius: 13, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 13, style: .continuous).strokeBorder(Theme.borderStrong))
        .frame(maxWidth: quickBarMaxWidth)
        .frame(maxWidth: .infinity)
        .padding(.horizontal, 18).padding(.vertical, 10)
    }

    private var isMac: Bool {
        #if os(macOS)
        true
        #else
        false
        #endif
    }

    private var isCommandPressed: Bool {
        #if os(macOS)
        NSEvent.modifierFlags.contains(.command)
        #else
        false
        #endif
    }

    private var isShiftPressed: Bool {
        #if os(macOS)
        NSEvent.modifierFlags.contains(.shift)
        #else
        false
        #endif
    }

    private func groupSelectButton(_ list: [TodoItem]) -> some View {
        let picked = activePickedIDs
        let every = list.allSatisfy { picked.contains($0.id) }
        return Button(every ? "取消本组" : "本组全选") { toggleGroupPick(list) }
            .font(.caption)
            .foregroundStyle(Theme.brandInk)
            .buttonStyle(.plain)
            .disabled(busy)
    }

    @ViewBuilder private var batchDatePopoverContent: some View {
        VStack(alignment: .leading, spacing: 12) {
            let today = TodoDates.parse(todayKey) ?? Date()
            let calendar = TodoDates.calendar
            Button("今天") { Task { await runBatchDate(todayKey) } }
            if let tomorrow = calendar.date(byAdding: .day, value: 1, to: today) {
                Button("明天") { Task { await runBatchDate(TodoDates.key(tomorrow)) } }
            }
            if let monday = calendar.dateInterval(of: .weekOfYear, for: today)?.end {
                Button("下周一") { Task { await runBatchDate(TodoDates.key(monday)) } }
            }
            if workspace.supportsTodoInbox {
                Button("无日期（收件箱）") { Task { await runBatchDate("") } }
            }
            DatePicker("选择日期", selection: Binding(
                get: { anchor },
                set: { date in Task { await runBatchDate(TodoDates.key(date)) } }
            ), displayedComponents: .date)
        }
        .padding()
        .presentationCompactAdaptation(.popover)
    }

    @ViewBuilder private var batchActionBar: some View {
        #if os(macOS)
        HStack(spacing: 10) {
            Text("已选 \(activePickedIDs.count) 项")
                .font(Theme.font(13, weight: .medium))
                .monospacedDigit()
            Button(allVisiblePicked ? "取消全选" : "全选") { toggleAllVisible() }
                .font(.caption.weight(.medium))
                .foregroundStyle(Theme.brandInk)
                .buttonStyle(.plain)
                .disabled(busy || visibleIDs.isEmpty)
            Spacer()
            Button { Task { await runBatchComplete() } } label: {
                Label(allPickedDone ? "重新打开" : "完成", systemImage: allPickedDone ? "arrow.uturn.backward" : "checkmark")
                    .font(Theme.font(12.5, weight: .medium))
            }
            .disabled(busy || !canBatchComplete)
            Button { pickingBatchDate = true } label: {
                Label("改日期", systemImage: "calendar")
                    .font(Theme.font(12.5, weight: .medium))
            }
            .disabled(busy || !canBatchEdit)
            .popover(isPresented: $pickingBatchDate) { batchDatePopoverContent }
            Menu {
                ForEach(["高", "普通", "低"], id: \.self) { level in
                    Button(level) { Task { await runBatchPriority(level) } }
                }
            } label: {
                Label("优先级", systemImage: "flag")
                    .font(Theme.font(12.5, weight: .medium))
            }
            .disabled(busy || !canBatchEdit)
            Button(role: .destructive) { confirmingBatchDelete = true } label: {
                Label("删除", systemImage: "trash")
                    .font(Theme.font(12.5, weight: .medium))
            }
            .disabled(busy || pickedItems.isEmpty)
            Button { exitMulti() } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 26, height: 26)
            }
            .buttonStyle(.plain)
            .keyboardShortcut(.cancelAction)
            .accessibilityLabel("退出多选")
        }
        .padding(.horizontal, 14).padding(.vertical, 8)
        .background(Theme.background, in: RoundedRectangle(cornerRadius: 13, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 13, style: .continuous).strokeBorder(Theme.borderStrong))
        .frame(maxWidth: quickBarMaxWidth)
        .frame(maxWidth: .infinity)
        .padding(.horizontal, 18).padding(.vertical, 10)
        #else
        HStack(spacing: 0) {
            Button { Task { await runBatchComplete() } } label: {
                VStack(spacing: 3) {
                    Image(systemName: allPickedDone ? "arrow.uturn.backward" : "checkmark")
                        .font(.system(size: 16, weight: .medium))
                    Text(allPickedDone ? "重新打开" : "完成").font(.caption2)
                }
                .frame(maxWidth: .infinity, minHeight: 46)
            }
            .buttonStyle(.plain)
            .foregroundStyle((busy || !canBatchComplete) ? Theme.muted : Theme.foreground)
            .disabled(busy || !canBatchComplete)

            Button { pickingBatchDate = true } label: {
                VStack(spacing: 3) {
                    Image(systemName: "calendar").font(.system(size: 16, weight: .medium))
                    Text("改日期").font(.caption2)
                }
                .frame(maxWidth: .infinity, minHeight: 46)
            }
            .buttonStyle(.plain)
            .foregroundStyle((busy || !canBatchEdit) ? Theme.muted : Theme.foreground)
            .disabled(busy || !canBatchEdit)
            .popover(isPresented: $pickingBatchDate) { batchDatePopoverContent }

            Menu {
                ForEach(["高", "普通", "低"], id: \.self) { level in
                    Button(level) { Task { await runBatchPriority(level) } }
                }
            } label: {
                VStack(spacing: 3) {
                    Image(systemName: "flag").font(.system(size: 16, weight: .medium))
                    Text("优先级").font(.caption2)
                }
                .frame(maxWidth: .infinity, minHeight: 46)
            }
            .buttonStyle(.plain)
            .foregroundStyle((busy || !canBatchEdit) ? Theme.muted : Theme.foreground)
            .disabled(busy || !canBatchEdit)

            Button { confirmingBatchDelete = true } label: {
                VStack(spacing: 3) {
                    Image(systemName: "trash").font(.system(size: 16, weight: .medium))
                    Text("删除").font(.caption2)
                }
                .frame(maxWidth: .infinity, minHeight: 46)
            }
            .buttonStyle(.plain)
            .foregroundStyle((busy || pickedItems.isEmpty) ? Theme.muted : Theme.danger)
            .disabled(busy || pickedItems.isEmpty)
        }
        .padding(.horizontal, 8).padding(.vertical, 6)
        #endif
    }

    // MARK: Helpers & Actions

    @ViewBuilder private func statusGlyph(_ status: String, size: CGFloat) -> some View {
        switch status {
        case "running": Image(systemName: "arrow.triangle.2.circlepath").font(.system(size: size)).foregroundStyle(Theme.brand)
        case "review": Image(systemName: "checkmark.circle").font(.system(size: size)).foregroundStyle(Theme.approval)
        case "done":
            Image(systemName: "checkmark.circle.fill")
                .font(.system(size: size))
                .symbolRenderingMode(.palette)
                .foregroundStyle(Theme.done, Theme.brandSoft)
        default: Image(systemName: "circle").font(.system(size: size)).foregroundStyle(Theme.muted)
        }
    }

    private func statusColor(_ status: String) -> Color {
        switch status {
        case "running": Theme.brand
        case "review": Theme.approval
        case "done": Theme.done
        default: Theme.muted
        }
    }

    @ViewBuilder private func ownerAvatar(_ owner: String, size: CGFloat) -> some View {
        if owner == "me" {
            UserAvatar(workspace: workspace, size: size, animated: false)
        } else if let bot = workspace.bot(owner) {
            AgentAvatar(appearance: AgentAppearance.of(bot, firstID: workspace.firstCreatedBotID), size: size)
        } else {
            Image(systemName: "person.fill").font(.system(size: size * 0.48)).foregroundStyle(Theme.muted)
                .frame(width: size, height: size).background(Theme.secondary, in: Circle())
        }
    }

    private func ownerName(_ id: String) -> String {
        id == "me" ? "我" : workspace.bot(id)?.name ?? "已归档 Agent"
    }

    private func dueText(_ date: String) -> String {
        if date.isEmpty { return "无日期" }
        if date == todayKey { return "今天" }
        if let tomorrow = TodoDates.calendar.date(byAdding: .day, value: 1, to: TodoDates.parse(todayKey) ?? Date()), date == TodoDates.key(tomorrow) { return "明天" }
        let parts = date.split(separator: "-")
        if parts.count == 3, let m = Int(parts[1]), let d = Int(parts[2]) { return "\(m)月\(d)日" }
        return date
    }

    private func move(_ amount: Int) {
        anchor = TodoDates.calendar.date(byAdding: period == "month" ? .month : .day, value: amount * (period == "week" ? 7 : 1), to: anchor) ?? anchor
        selected = nil
    }

    private func showToast(_ text: String) {
        toastTask?.cancel()
        toastText = text
        toastTask = Task {
            try? await Task.sleep(for: .seconds(3))
            if !Task.isCancelled { toastText = "" }
        }
    }

    private func moveToToday(_ items: [TodoItem]) async {
        guard !busy else { return }
        busy = true
        errorText = ""
        defer { busy = false }
        do {
            let result = try await workspace.moveTodosToToday(items)
            if result.failed == 0 { showToast(result.message) }
            else { errorText = result.message }
        }
        catch { errorText = CoreError.wrap(error).message }
    }

    private func pickQuickDate(_ date: String) {
        workspace.todoQuickDate = date
        pickingQuickDate = false
    }

    private func addQuick() async {
        let title = workspace.todoQuickTitle.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty, !busy else { return }
        busy = true; errorText = ""
        defer { busy = false }
        var item = TodoItem(date: quickTarget)
        item.title = title
        do {
            let created: TodoItem = try await workspace.saveTodo(item)
            if workspace.todoQuickTitle.trimmingCharacters(in: .whitespacesAndNewlines) == title { workspace.todoQuickTitle = "" }
            selected = created.id
            showToast("已添加待办")
        } catch {
            errorText = CoreError.wrap(error).message
        }
    }

    private func savePatched(_ patched: TodoItem, message: String = "已保存待办") async {
        guard !busy else { return }
        busy = true; errorText = ""
        defer { busy = false }
        do {
            try await workspace.saveTodo(patched)
            showToast(message)
        } catch {
            errorText = CoreError.wrap(error).message
        }
    }

    private func act(_ item: TodoItem, _ action: String, _ feedback: String?) async {
        guard !busy else { return }
        busy = true; errorText = ""
        defer { busy = false }
        do {
            try await workspace.actOnTodo(item, action, feedback: feedback)
            if action == "delete" { selected = nil }
            let toast = action == "start" ? "已交给 AI" : action == "stop" ? "正在停止" : action == "delete" ? "已删除待办" : "已更新待办"
            showToast(toast)
        } catch {
            errorText = CoreError.wrap(error).message
        }
    }

    private func enterMulti(_ initialID: String? = nil) {
        selected = nil
        multiMode = true
        pickingBatchDate = false
        if let initialID {
            pickedIDs = [initialID]
            lastPickedID = initialID
        } else {
            pickedIDs = []
            lastPickedID = nil
        }
    }

    private func exitMulti() {
        multiMode = false
        pickedIDs = []
        lastPickedID = nil
        pickingBatchDate = false
        confirmingBatchDelete = false
    }

    private func togglePick(_ id: String, shift: Bool) {
        if !multiMode {
            enterMulti(id)
            return
        }
        if shift, let last = lastPickedID,
           let a = visibleIDs.firstIndex(of: last),
           let b = visibleIDs.firstIndex(of: id) {
            let range = a < b ? a...b : b...a
            let shouldAdd = !pickedIDs.contains(id)
            for idx in range {
                let target = visibleIDs[idx]
                if shouldAdd { pickedIDs.insert(target) } else { pickedIDs.remove(target) }
            }
        } else if pickedIDs.contains(id) {
            pickedIDs.remove(id)
        } else {
            pickedIDs.insert(id)
        }
        lastPickedID = id
    }

    private func toggleGroupPick(_ list: [TodoItem]) {
        let ids = list.map(\.id)
        let every = ids.allSatisfy { pickedIDs.contains($0) }
        for id in ids {
            if every { pickedIDs.remove(id) } else { pickedIDs.insert(id) }
        }
    }

    private func toggleAllVisible() {
        if allVisiblePicked { pickedIDs = [] } else { pickedIDs = Set(visibleIDs) }
    }

    private func finishBatch(_ result: TodoBatchResult, verb: String) {
        let text = result.message(verb)
        if result.failed == 0 { showToast(text) } else { errorText = text }
        exitMulti()
    }

    private func runBatchComplete() async {
        guard !busy, canBatchComplete else { return }
        let kind = allPickedDone ? "reopen" : "complete"
        let targets = pickedItems
        busy = true; errorText = ""
        defer { busy = false }
        do {
            let result = try await workspace.batchActOnTodos(targets, action: kind)
            finishBatch(result, verb: kind == "reopen" ? "已重新打开" : "已完成")
        } catch {
            errorText = CoreError.wrap(error).message
        }
    }

    private func runBatchDate(_ date: String) async {
        pickingBatchDate = false
        guard !busy, canBatchEdit else { return }
        let targets = pickedItems
        busy = true; errorText = ""
        defer { busy = false }
        do {
            let result = try await workspace.batchUpdateTodos(targets, date: date)
            let verb = date.isEmpty ? "已移入收件箱" : date == todayKey ? "已改到今天" : "已修改日期"
            finishBatch(result, verb: verb)
        } catch {
            errorText = CoreError.wrap(error).message
        }
    }

    private func runBatchPriority(_ priority: String) async {
        guard !busy, canBatchEdit else { return }
        let targets = pickedItems
        busy = true; errorText = ""
        defer { busy = false }
        do {
            let result = try await workspace.batchUpdateTodos(targets, priority: priority)
            finishBatch(result, verb: "已设为\(priority)优先级")
        } catch {
            errorText = CoreError.wrap(error).message
        }
    }

    private func runBatchDelete() async {
        guard !busy, !pickedItems.isEmpty else { return }
        let targets = pickedItems
        busy = true; errorText = ""
        defer { busy = false }
        do {
            let result = try await workspace.batchActOnTodos(targets, action: "delete")
            finishBatch(result, verb: "已删除")
        } catch {
            errorText = CoreError.wrap(error).message
        }
    }
}

/// Modal editor for creating or editing a Todo item, including clearable due date.
private struct TodoEditorSheet: View {
    let workspace: WorkspaceStore
    let original: TodoItem
    let saved: @MainActor (TodoItem) async -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var draft: TodoItem
    @State private var undated: Bool
    @State private var busy = false
    @State private var errorText = ""

    init(workspace: WorkspaceStore, original: TodoItem, saved: @escaping @MainActor (TodoItem) async -> Void) {
        self.workspace = workspace; self.original = original; self.saved = saved
        _draft = State(initialValue: original)
        _undated = State(initialValue: original.date.isEmpty)
    }

    private var lockedOwner: Bool { original.runningAI }

    var body: some View {
        #if os(macOS)
        macBody
        #else
        iosBody
        #endif
    }

    #if os(macOS)
    private var macBody: some View {
        VStack(spacing: 0) {
            HStack {
                Text(original.version == 0 ? "新建待办" : "编辑待办")
                    .font(Theme.font(15, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                Spacer()
                Button { dismiss() } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(Theme.muted)
                        .frame(width: 26, height: 26)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .disabled(busy)
                .accessibilityLabel("关闭")
            }
            .padding(.horizontal, 20)
            .padding(.top, 16)
            .padding(.bottom, 12)

            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("待办内容")
                            .font(Theme.font(12, weight: .medium))
                            .foregroundStyle(Theme.muted)
                        TextField("要做什么（例如：整理这周的项目进展）", text: $draft.title)
                            .textFieldStyle(.plain)
                            .font(Theme.font(14, weight: .medium))
                            .padding(.horizontal, 12)
                            .padding(.vertical, 9)
                            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
                            .accessibilityLabel("待办内容")
                    }

                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text("备注")
                                .font(Theme.font(12, weight: .medium))
                                .foregroundStyle(Theme.muted)
                            Spacer()
                            Text("选填")
                                .font(Theme.font(11))
                                .foregroundStyle(Theme.muted.opacity(0.75))
                        }
                        MultilinePlaceholderEditor(
                            placeholder: "补充背景、细节或完成标准",
                            text: $draft.description,
                            fontSize: 13,
                            placeholderColor: Theme.muted.opacity(0.65),
                            horizontalInset: 12,
                            verticalInset: 10,
                            accessibilityLabelText: "备注"
                        )
                        .frame(minHeight: 88, maxHeight: 140)
                        .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
                    }

                    VStack(alignment: .leading, spacing: 10) {
                        Text("安排")
                            .font(Theme.font(12, weight: .medium))
                            .foregroundStyle(Theme.muted)

                        VStack(spacing: 10) {
                            HStack(spacing: 12) {
                                Text("交给谁")
                                    .font(Theme.font(13))
                                    .foregroundStyle(Theme.foreground)
                                    .frame(width: 64, alignment: .leading)
                                Picker("交给谁", selection: $draft.owner) {
                                    Text("我").tag("me")
                                    ForEach(workspace.bots) { bot in Text(bot.name).tag(bot.id) }
                                }
                                .labelsHidden()
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .disabled(lockedOwner)
                            }

                            HStack(spacing: 12) {
                                Text("截止日期")
                                    .font(Theme.font(13))
                                    .foregroundStyle(Theme.foreground)
                                    .frame(width: 64, alignment: .leading)
                                if !undated || !workspace.supportsTodoInbox {
                                    DatePicker("截止日期", selection: Binding(
                                        get: { TodoDates.parse(draft.date) ?? Date() },
                                        set: { draft.date = TodoDates.key($0) }
                                    ), displayedComponents: .date)
                                    .labelsHidden()
                                }
                                if workspace.supportsTodoInbox {
                                    Toggle("无日期", isOn: $undated)
                                        .toggleStyle(.checkbox)
                                        .font(Theme.font(12.5))
                                        .onChange(of: undated) { _, on in
                                            draft.date = on ? "" : workspace.todoToday
                                        }
                                }
                                Spacer(minLength: 0)
                            }

                            HStack(spacing: 12) {
                                Text("优先级")
                                    .font(Theme.font(13))
                                    .foregroundStyle(Theme.foreground)
                                    .frame(width: 64, alignment: .leading)
                                Picker("优先级", selection: $draft.priority) {
                                    Text("高").tag("高")
                                    Text("普通").tag("普通")
                                    Text("低").tag("低")
                                }
                                .labelsHidden()
                                .pickerStyle(.segmented)
                                .frame(maxWidth: 200)
                                Spacer(minLength: 0)
                            }
                        }
                        .padding(12)
                        .background(Theme.secondary.opacity(0.6), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
                    }

                    if !errorText.isEmpty {
                        Text(errorText)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.danger)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                .padding(.horizontal, 20)
                .padding(.bottom, 16)
            }

            Divider()

            HStack(spacing: 10) {
                Spacer()
                Button("取消") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                    .disabled(busy)
                Button(busy ? "保存中…" : "保存") { Task { await save() } }
                    .primaryProminentButton()
                    .keyboardShortcut(.defaultAction)
                    .disabled(busy || draft.title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 12)
        }
        .background(Theme.card)
        .frame(width: 480)
        .frame(minHeight: 420, idealHeight: 460)
        .interactiveDismissDisabled(busy)
    }
    #endif

    private var iosBody: some View {
        NavigationStack {
            Form {
                Section("基本内容") {
                    TextField("要做什么（例如：整理这周的项目进展）", text: $draft.title)
                    MultilinePlaceholderEditor(
                        placeholder: "补充背景、细节或完成标准",
                        text: $draft.description,
                        fontSize: 14,
                        placeholderColor: Theme.muted.opacity(0.65),
                        horizontalInset: 4,
                        verticalInset: 8,
                        accessibilityLabelText: "备注"
                    )
                    .frame(minHeight: 90, maxHeight: 160)
                }
                Section("安排") {
                    Picker("交给谁", selection: $draft.owner) {
                        Text("我").tag("me")
                        ForEach(workspace.bots) { bot in Text(bot.name).tag(bot.id) }
                    }
                    .disabled(lockedOwner)
                    if workspace.supportsTodoInbox {
                        Toggle("无日期", isOn: $undated)
                            .onChange(of: undated) { _, on in
                                draft.date = on ? "" : workspace.todoToday
                            }
                    }
                    if !undated || !workspace.supportsTodoInbox {
                        DatePicker("截止日期", selection: Binding(
                            get: { TodoDates.parse(draft.date) ?? Date() },
                            set: { draft.date = TodoDates.key($0) }
                        ), displayedComponents: .date)
                    }
                    Picker("优先级", selection: $draft.priority) {
                        Text("高").tag("高")
                        Text("普通").tag("普通")
                        Text("低").tag("低")
                    }
                    .pickerStyle(.segmented)
                }
                if !errorText.isEmpty {
                    Section { Text(errorText).font(.caption).foregroundStyle(Theme.danger) }
                }
            }
            .navigationTitle(original.version == 0 ? "新建待办" : "编辑待办")
            #if os(iOS)
            .navigationBarTitleDisplayMode(.inline)
            #endif
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("取消") { dismiss() }.disabled(busy) }
                ToolbarItem(placement: .confirmationAction) {
                    Button(busy ? "保存中…" : "保存") { Task { await save() } }
                        .disabled(busy || draft.title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
        .interactiveDismissDisabled(busy)
    }

    private func save() async {
        guard !busy else { return }
        busy = true; errorText = ""
        defer { busy = false }
        var body = draft
        body.title = draft.title.trimmingCharacters(in: .whitespacesAndNewlines)
        if undated && workspace.supportsTodoInbox { body.date = "" }
        do {
            let updated: TodoItem = try await workspace.saveTodo(body)
            await saved(updated)
            dismiss()
        } catch {
            errorText = CoreError.wrap(error).message
        }
    }
}

/// Interactive detail panel (Mac right split sidebar / iOS sheet) with inline edits, interactive checklist,
/// delivery card, failed-task banner, and exact Web footer actions.
struct TodoDetailsPane: View {
    let workspace: WorkspaceStore
    let item: TodoItem
    let busy: Bool
    let error: String
    let ownerName: (String) -> String
    let onAction: @MainActor (String, String?) async -> Void
    let onPatch: @MainActor (TodoItem) async -> Void
    let onEdit: () -> Void
    let onClose: () -> Void
    let onOpenAgent: () -> Void

    @State private var feedback = ""
    @State private var revising = false
    @State private var showingResult = false
    @State private var deleting = false
    @State private var previewAttachment: TodoAttachment?

    private var lockedByAI: Bool { item.runningAI }
    private var failedTaskStatus: String? {
        guard item.status == "todo", let s = item.taskStatus, ["failed", "rejected", "cancelled"].contains(s) else { return nil }
        return s
    }

    private var statusPillForeground: Color {
        switch item.status {
        case "running": Theme.brandInk
        case "review": Theme.approval
        case "done": Theme.done
        default: Theme.muted
        }
    }

    private var statusPillBackground: Color {
        switch item.status {
        case "running": Theme.brandSoft
        case "review": Theme.approvalSoft
        case "done": Theme.done.opacity(0.12)
        default: Theme.secondary
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Text(item.statusTitle)
                    .font(Theme.font(11.5, weight: .semibold))
                    .foregroundStyle(statusPillForeground)
                    .padding(.horizontal, 10).padding(.vertical, 3.5)
                    .background(statusPillBackground, in: Capsule())
                Spacer()
                Button { deleting = true } label: {
                    Image(systemName: "trash").font(.system(size: 13)).foregroundStyle(Theme.danger)
                        .frame(width: 28, height: 28)
                }
                .buttonStyle(.plain).disabled(busy).accessibilityLabel("删除待办")
                Button(action: onClose) {
                    Image(systemName: "xmark").font(.system(size: 13, weight: .semibold)).foregroundStyle(Theme.muted)
                        .frame(width: 28, height: 28)
                }
                .buttonStyle(.plain).accessibilityLabel("关闭详情")
            }
            .padding(.horizontal, 16).padding(.vertical, 12)
            Divider().overlay(Theme.border)

            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Button(action: onEdit) {
                        Text(item.title)
                            .font(Theme.font(17, weight: .semibold))
                            .foregroundStyle(Theme.foreground)
                            .multilineTextAlignment(.leading)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .buttonStyle(.plain)
                    .disabled(busy || lockedByAI)

                    // Inline property controls
                    VStack(spacing: 10) {
                        HStack {
                            Label("负责人", systemImage: "person").font(.caption).foregroundStyle(Theme.muted)
                            Spacer()
                            Picker("负责人", selection: Binding(
                                get: { item.owner },
                                set: { next in
                                    guard next != item.owner else { return }
                                    var copy = item; copy.owner = next
                                    Task { await onPatch(copy) }
                                }
                            )) {
                                Text("我").tag("me")
                                ForEach(workspace.bots) { bot in Text(bot.name).tag(bot.id) }
                            }
                            .labelsHidden().pickerStyle(.menu).disabled(busy || lockedByAI)
                        }
                        Divider().overlay(Theme.border)
                        HStack {
                            Label("截止日期", systemImage: "calendar").font(.caption).foregroundStyle(Theme.muted)
                            Spacer()
                            if item.date.isEmpty {
                                Button("设置日期") {
                                    var copy = item; copy.date = workspace.todoToday
                                    Task { await onPatch(copy) }
                                }
                                .font(.caption.weight(.medium)).foregroundStyle(Theme.brand).buttonStyle(.plain)
                                .disabled(busy || lockedByAI)
                            } else {
                                DatePicker("截止日期", selection: Binding(
                                    get: { TodoDates.parse(item.date) ?? Date() },
                                    set: { next in
                                        let key = TodoDates.key(next)
                                        guard key != item.date else { return }
                                        var copy = item; copy.date = key
                                        Task { await onPatch(copy) }
                                    }
                                ), displayedComponents: .date)
                                .labelsHidden().controlSize(.small).disabled(busy || lockedByAI)
                                if workspace.supportsTodoInbox {
                                    Button {
                                        var copy = item; copy.date = ""
                                        Task { await onPatch(copy) }
                                    } label: {
                                        Image(systemName: "xmark.circle.fill").font(.caption).foregroundStyle(Theme.muted)
                                    }
                                    .buttonStyle(.plain).disabled(busy || lockedByAI).help("无日期").accessibilityLabel("无日期，放进收件箱")
                                }
                            }
                        }
                        Divider().overlay(Theme.border)
                        HStack {
                            Label("优先级", systemImage: "flag").font(.caption).foregroundStyle(Theme.muted)
                            Spacer()
                            Picker("优先级", selection: Binding(
                                get: { item.priority },
                                set: { next in
                                    guard next != item.priority else { return }
                                    var copy = item; copy.priority = next
                                    Task { await onPatch(copy) }
                                }
                            )) {
                                Text("高").tag("高"); Text("普通").tag("普通"); Text("低").tag("低")
                            }
                            .labelsHidden().pickerStyle(.menu).disabled(busy || lockedByAI)
                        }
                    }
                    .padding(12)
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))

                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text("完成要求").font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
                            Spacer()
                            Button("编辑", action: onEdit)
                                .font(.caption.weight(.medium)).foregroundStyle(Theme.brand).buttonStyle(.plain)
                                .disabled(busy || lockedByAI)
                        }
                        Text(item.description.isEmpty ? "还没有添加说明" : item.description)
                            .font(Theme.font(13.5))
                            .foregroundStyle(item.description.isEmpty ? Theme.muted : Theme.foreground)
                            .textSelection(.enabled)
                    }

                    if !item.attachments.isEmpty {
                        let imageAttachments = item.attachments.filter(\.isImage)
                        let fileAttachments = item.attachments.filter { !$0.isImage }
                        VStack(alignment: .leading, spacing: 8) {
                            HStack {
                                Text("附件").font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
                                Spacer()
                                Text("\(item.attachments.count)").font(.caption2).foregroundStyle(Theme.muted).monospacedDigit()
                            }
                            if !imageAttachments.isEmpty {
                                LazyVGrid(columns: [GridItem(.adaptive(minimum: 84, maximum: 116), spacing: 8)], alignment: .leading, spacing: 8) {
                                    ForEach(imageAttachments) { attachment in
                                        TodoAttachmentThumbnail(workspace: workspace, attachment: attachment) {
                                            previewAttachment = attachment
                                        }
                                    }
                                }
                            }
                            if !fileAttachments.isEmpty {
                                VStack(alignment: .leading, spacing: 6) {
                                    ForEach(fileAttachments) { attachment in
                                        HStack(spacing: 6) {
                                            Image(systemName: "doc.fill").font(.caption).foregroundStyle(Theme.muted)
                                            Text(attachment.name).font(.caption).foregroundStyle(Theme.foreground).lineLimit(1)
                                            Spacer(minLength: 0)
                                        }
                                        .padding(.horizontal, 10).padding(.vertical, 6)
                                        .background(Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.border))
                                    }
                                }
                            }
                        }
                        .padding(12)
                        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }

                    if !item.steps.isEmpty {
                        VStack(alignment: .leading, spacing: 8) {
                            HStack {
                                Text("步骤").font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
                                Spacer()
                                Text("\(item.steps.filter(\.done).count) / \(item.steps.count)").font(.caption2).foregroundStyle(Theme.muted)
                            }
                            ForEach(Array(item.steps.enumerated()), id: \.offset) { index, step in
                                Button {
                                    var copy = item
                                    copy.steps[index].done.toggle()
                                    Task { await onPatch(copy) }
                                } label: {
                                    HStack(alignment: .top, spacing: 8) {
                                        Group {
                                            if step.done {
                                                Image(systemName: "checkmark.square.fill")
                                                    .symbolRenderingMode(.palette)
                                                    .foregroundStyle(Theme.done, Theme.brandSoft)
                                            } else {
                                                Image(systemName: "square")
                                                    .foregroundStyle(Theme.muted)
                                            }
                                        }
                                        Text(step.text)
                                            .font(Theme.font(13))
                                            .foregroundStyle(step.done ? Theme.muted : Theme.foreground)
                                            .strikethrough(step.done)
                                            .multilineTextAlignment(.leading)
                                        Spacer(minLength: 0)
                                    }
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                                .disabled(busy || lockedByAI)
                            }
                        }
                        .padding(12)
                        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }

                    if (item.status == "review" || item.status == "done"), !item.result.isEmpty {
                        Button { showingResult = true } label: {
                            HStack(spacing: 10) {
                                Image(systemName: "doc.text.fill").font(.title3).foregroundStyle(Theme.brand)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(item.result.split(separator: "\n").first.map(String.init) ?? item.title)
                                        .font(Theme.font(13, weight: .semibold)).foregroundStyle(Theme.foreground).lineLimit(1)
                                    Text(item.status == "done" ? "已确认完成 · 查看交付内容" : "已完成，等你看看 · 查看交付内容")
                                        .font(.caption2).foregroundStyle(Theme.muted)
                                }
                                Spacer(minLength: 4)
                                Image(systemName: "chevron.right").font(.caption).foregroundStyle(Theme.muted)
                            }
                            .padding(12)
                            .background(Theme.brandSoft.opacity(0.6), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        }
                        .buttonStyle(.plain)
                    }

                    if lockedByAI {
                        HStack(spacing: 8) {
                            ProgressView().controlSize(.small)
                            Text(ToolLabels.statusText(item.taskStatus ?? "running")).font(.caption.weight(.medium))
                            Spacer()
                            Button("打开对话与审批", action: onOpenAgent)
                                .font(.caption.weight(.semibold)).foregroundStyle(Theme.brand).buttonStyle(.plain)
                        }
                        .padding(12)
                        .background(Theme.brandSoft.opacity(0.5), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }

                    if let failedStatus = failedTaskStatus {
                        VStack(alignment: .leading, spacing: 6) {
                            Text("上次执行：\(ToolLabels.statusText(failedStatus))")
                                .font(.caption.weight(.semibold)).foregroundStyle(Theme.danger)
                            if !item.result.isEmpty {
                                Text(item.result).font(.caption).foregroundStyle(Theme.muted).textSelection(.enabled)
                            }
                        }
                        .padding(12)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Theme.danger.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }

                    if revising && item.status == "review" {
                        VStack(alignment: .leading, spacing: 8) {
                            Text("告诉 AI 要调整什么").font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
                            TextField("例如：补充每项工作的下一步安排", text: $feedback, axis: .vertical)
                                .lineLimit(2...5).textFieldStyle(.roundedBorder)
                            HStack(spacing: 8) {
                                Button("提交修改要求") {
                                    let text = feedback.trimmingCharacters(in: .whitespacesAndNewlines)
                                    guard !text.isEmpty else { return }
                                    Task {
                                        await onAction("start", text)
                                        feedback = ""; revising = false
                                    }
                                }
                                .buttonStyle(ConversationActionButtonStyle(size: .compact))
                                .disabled(busy || feedback.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                                Button("取消") { feedback = ""; revising = false }
                                    .font(.caption).foregroundStyle(Theme.muted).buttonStyle(.plain)
                            }
                        }
                        .padding(12)
                        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }

                    if !item.log.isEmpty {
                        DisclosureGroup("动态记录 (\(item.log.count))") {
                            VStack(alignment: .leading, spacing: 6) {
                                ForEach(Array(item.log.enumerated()), id: \.offset) { _, entry in
                                    Text(entry).font(.caption).foregroundStyle(Theme.muted).frame(maxWidth: .infinity, alignment: .leading)
                                }
                            }
                            .padding(.top, 6)
                        }
                        .font(.caption.weight(.semibold)).tint(Theme.muted)
                    }

                    if !error.isEmpty {
                        Text(error).font(.caption).foregroundStyle(Theme.danger).textSelection(.enabled)
                    }
                }
                .padding(16)
            }

            Divider().overlay(Theme.border)
            footerActions
                .padding(14)
        }
        .onChange(of: item.id) { _, _ in feedback = ""; revising = false; previewAttachment = nil }
        .sheet(item: $previewAttachment) { attachment in
            TodoAttachmentPreviewSheet(workspace: workspace, attachment: attachment)
        }
        .confirmationDialog("删除这条待办？", isPresented: $deleting, titleVisibility: .visible) {
            Button("删除", role: .destructive) { Task { await onAction("delete", nil) } }
            Button("取消", role: .cancel) {}
        } message: {
            Text(item.title)
        }
        .sheet(isPresented: $showingResult) {
            NavigationStack {
                ScrollView {
                    MarkdownText(source: item.result)
                        .padding(20)
                }
                .navigationTitle("交付内容")
                #if os(iOS)
                .navigationBarTitleDisplayMode(.inline)
                #endif
                .toolbar {
                    ToolbarItem(placement: .confirmationAction) { Button("关闭") { showingResult = false } }
                }
            }
            #if os(macOS)
            .frame(minWidth: 460, idealWidth: 560, minHeight: 380)
            #endif
        }
    }

    @ViewBuilder private var footerActions: some View {
        HStack(spacing: 10) {
            if item.status == "review" {
                Button("继续修改") { revising.toggle() }
                    .buttonStyle(ConversationActionButtonStyle(tone: .dark))
                Button("确认完成") { Task { await onAction("complete", nil) } }
                    .buttonStyle(ConversationActionButtonStyle())
            } else if item.status == "running" && item.taskId == nil {
                Button("暂停处理") { Task { await onAction("stop", nil) } }
                    .buttonStyle(ConversationActionButtonStyle(tone: .dark))
                Button("标记完成") { Task { await onAction("complete", nil) } }
                    .buttonStyle(ConversationActionButtonStyle())
            } else if item.status == "running" {
                Button("停止执行") { Task { await onAction("stop", nil) } }
                    .buttonStyle(ConversationActionButtonStyle(tone: .dark))
            } else if item.status == "done" {
                Button("重新打开") { Task { await onAction("reopen", nil) } }
                    .buttonStyle(ConversationActionButtonStyle(tone: .dark))
            } else if item.owner == "me" {
                Button("开始处理") { Task { await onAction("begin", nil) } }
                    .buttonStyle(ConversationActionButtonStyle(tone: .dark))
                Button("标记完成") { Task { await onAction("complete", nil) } }
                    .buttonStyle(ConversationActionButtonStyle())
            } else {
                Button("交给 \(ownerName(item.owner))") { Task { await onAction("start", nil) } }
                    .buttonStyle(ConversationActionButtonStyle())
            }
            Spacer(minLength: 0)
            if busy { ProgressView().controlSize(.small) }
        }
        .disabled(busy)
    }
}

private func todoPlatformImage(from data: Data) -> Image? {
    #if os(macOS)
    guard let image = NSImage(data: data) else { return nil }
    return Image(nsImage: image)
    #else
    guard let image = UIImage(data: data) else { return nil }
    return Image(uiImage: image)
    #endif
}

private struct TodoAttachmentThumbnail: View {
    let workspace: WorkspaceStore
    let attachment: TodoAttachment
    let onTap: () -> Void

    @State private var image: Image?
    @State private var animationData: Data?
    @State private var failed = false

    var body: some View {
        Button(action: onTap) {
            ZStack {
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .fill(Theme.card)
                if let image {
                    ChatAnimatedImage(still: image, data: animationData, contentMode: .fill, maxPixels: 320)
                        .frame(width: 88, height: 88)
                        .clipped()
                } else if failed {
                    VStack(spacing: 4) {
                        Image(systemName: "photo").font(.system(size: 16)).foregroundStyle(Theme.muted)
                        Text("加载失败").font(Theme.font(10)).foregroundStyle(Theme.muted)
                    }
                } else {
                    ProgressView().controlSize(.small)
                }
            }
            .frame(width: 88, height: 88)
            .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.border))
        }
        .buttonStyle(.plain)
        .help("查看原图：\(attachment.name)")
        .accessibilityLabel("附件图片 \(attachment.name)")
        .task(id: attachment.id) {
            image = nil
            animationData = nil
            failed = false
            do {
                let bytes = try await workspace.attachmentImage(id: attachment.id)
                guard !Task.isCancelled else { return }
                animationData = bytes.starts(with: [0x47, 0x49, 0x46]) ? bytes : nil
                image = todoPlatformImage(from: bytes)
                failed = image == nil
            } catch {
                if !Task.isCancelled { failed = true }
            }
        }
    }
}

private struct TodoAttachmentPreviewSheet: View {
    let workspace: WorkspaceStore
    let attachment: TodoAttachment
    @Environment(\.dismiss) private var dismiss

    @State private var image: Image?
    @State private var animationData: Data?
    @State private var loading = true
    @State private var errorText = ""
    @State private var reloadToken = 0

    var body: some View {
        NavigationStack {
            ZStack {
                Theme.background.ignoresSafeArea()
                if let image {
                    ChatAnimatedImage(still: image, data: animationData, contentMode: .fit, maxPixels: 2048)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .padding(16)
                } else if loading {
                    VStack(spacing: 10) {
                        ProgressView()
                        Text("正在加载原图…").font(.caption).foregroundStyle(Theme.muted)
                    }
                } else {
                    VStack(spacing: 10) {
                        Image(systemName: "photo").font(.title2).foregroundStyle(Theme.muted)
                        Text(errorText.isEmpty ? "无法加载原图" : errorText)
                            .font(.caption).foregroundStyle(Theme.danger)
                            .multilineTextAlignment(.center)
                        Button("重试") { reloadToken += 1 }
                            .buttonStyle(.bordered)
                    }
                    .padding(24)
                }
            }
            .navigationTitle(attachment.name.isEmpty ? "查看原图" : attachment.name)
            #if os(iOS)
            .navigationBarTitleDisplayMode(.inline)
            #endif
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("关闭") { dismiss() }
                }
            }
        }
        #if os(macOS)
        .frame(minWidth: 540, idealWidth: 720, minHeight: 420, idealHeight: 560)
        #endif
        .task(id: "\(attachment.id)#\(reloadToken)") {
            loading = true
            errorText = ""
            do {
                let bytes = try await workspace.attachmentFullImage(id: attachment.id)
                guard !Task.isCancelled else { return }
                animationData = bytes.starts(with: [0x47, 0x49, 0x46]) ? bytes : nil
                if let decoded = todoPlatformImage(from: bytes) {
                    image = decoded
                } else {
                    errorText = "无法解析图片内容"
                }
            } catch {
                if !Task.isCancelled {
                    errorText = CoreError.wrap(error).message
                }
            }
            if !Task.isCancelled { loading = false }
        }
    }
}
