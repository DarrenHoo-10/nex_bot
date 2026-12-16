import SwiftUI
import NexClientKit

private struct TimelineOrigin: PreferenceKey {
    static let defaultValue = CGPoint.zero
    static func reduce(value: inout CGPoint, nextValue: () -> CGPoint) { value = nextValue() }
}

private struct TimelineWindow: Equatable {
    var from: Int
    var to: Int
    var label: String
    var live = false
    static var now: Int { Int(Date.now.timeIntervalSince1970 * 1000) }
    static func recent(_ days: Int) -> Self {
        let end = now
        return Self(from: end-days*TimelineScale.day, to: end,
                    label: days == 1 ? "最近 24 小时" : "最近 \(days) 天", live: true)
    }
    static func start(_ date: Date) -> Int {
        Int(TimelineScale.calendar.startOfDay(for: date).timeIntervalSince1970 * 1000)
    }
    static func date(_ ts: Int) -> Date { Date(timeIntervalSince1970: Double(ts)/1000) }
    static func label(_ ts: Int) -> String {
        let c = TimelineScale.calendar.dateComponents([.year,.month,.day], from: date(ts))
        return String(format:"%04d-%02d-%02d",c.year ?? 0,c.month ?? 0,c.day ?? 0)
    }
    static func day(_ date: Date) -> Self {
        let from = start(date)
        return Self(from:from, to:from+TimelineScale.day, label:label(from))
    }
    func shifted(_ sign: Int) -> Self {
        let delta = (to-from)*sign
        return Self(from:from+delta,to:to+delta,label:Self.label(from+delta)+" – "+Self.label(to+delta-1))
    }
}

struct AgentTimelineView: View {
    let model: CliAgentsModel
    let client: CoreClient
    let openModelSettings: () -> Void
    let select: (CliSessionKey) -> Void
    @State private var window = TimelineWindow.recent(1)
    private struct Query: Equatable { var window: TimelineWindow; var refresh: Int }
    @State private var snapshot: TimelineChartData?
    @State private var unsupported = false
    @State private var error = ""
    @State private var refresh = 0
    @State private var pending: Task<Void, Never>?
    @State private var expanded: Set<String> = []
    @State private var calendarOpen = false
    @State private var first = Date.now
    @State private var last = Date.now
    @State private var offset = TimelineOffset()
    #if os(macOS)
    @State private var pan = TimelinePan()
    @GestureState private var panning = false
    #endif

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                #if os(macOS)
                ViewThatFits(in: .horizontal) {
                    HStack { Text("时间线").font(.system(size: 15, weight: .semibold)); Spacer(); navigation }
                    VStack(alignment: .leading) { Text("时间线").font(.system(size: 15, weight: .semibold)); navigation }
                }
                #else
                navigation
                #endif
                rangeMenu
                expandAll
            }
            #if os(macOS)
            .workspaceHeaderRow()
            #else
            .padding(10)
            #endif
            if let snapshot, snapshot.supportsSummaries {
                Button(snapshot.summaryModel.map { "摘要 · " + $0 } ?? "设置摘要模型", action: openModelSettings)
                    .font(.caption).padding(.horizontal,10).padding(.bottom,6)
            }
            Divider()
            if !error.isEmpty {
                HStack { Text(error); Button("重试") { unsupported = false; refresh += 1 } }.padding()
            } else if let snapshot, snapshot.window == window || (window.live && snapshot.window.label == window.label) {
                if snapshot.rows.isEmpty { Text("所选时段没有活动").foregroundStyle(.secondary).padding() }
                else { chart(snapshot) }
            } else { ProgressView().padding() }
            Spacer(minLength: 0)
        }
        .background(Theme.nexAgentCanvas)
        .task(id: Query(window:window,refresh:refresh)) {
            guard !unsupported else { return }
            let request = window
            do {
                let next = try await client.timeline(from: request.from, to: request.to)
                guard !Task.isCancelled, request == window else { return }
                error = ""
                // The session list's names and nesting, so a worker reads as it does there and sits under its lead.
                var names: [CliSessionKey: (title: String, parent: CliSessionKey?)] = [:]
                for session in model.sessions { names[session.key] = (model.displayTitle(for: session), model.parentKey(of: session)) }
                snapshot = TimelineChartData(next, window: request) { names[$0] }
            } catch {
                guard !Task.isCancelled, request == window else { return }
                if (error as? CoreError)?.status == 404 {
                    unsupported = true
                    pending?.cancel()
                    pending = nil
                    self.error = "当前 Core 版本过旧，升级后可查看时间线"
                } else { self.error = error.localizedDescription }
            }
        }
        .task(id: unsupported) {
            guard !unsupported else { return }
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(60)) } catch { return }
                if window.live {
                    let duration = window.to-window.from
                    window.to = TimelineWindow.now
                    window.from = window.to-duration
                }
            }
        }
        .onChange(of: model.timelineRevision) { _, _ in
            guard !unsupported, pending == nil else { return }
            pending = Task { @MainActor in
                do { try await Task.sleep(for: .seconds(5)) } catch { return }
                pending = nil
                refresh += 1
            }
        }
        .onDisappear { pending?.cancel(); pending = nil }

    }

    private var navigation: some View {
        HStack(spacing: 3) {
            Button { window = window.shifted(-1) } label: { Image(systemName:"chevron.left") }.accessibilityLabel("上一时段")
            Button("现在") { window = .recent(1) }
            Button { window = window.shifted(1) } label: { Image(systemName:"chevron.right") }
                .accessibilityLabel("下一时段").disabled(window.to >= TimelineWindow.now-60000)
        }
    }
    private var rangeMenu: some View {
        Menu(window.label) {
            Button("最近 24 小时") { window = .recent(1) }
            Button("今天") { window = .day(.now) }
            Button("昨天") { window = .day(Date.now.addingTimeInterval(-86400)) }
            Button("最近 3 天") { window = .recent(3) }
            Button("最近 7 天") { window = .recent(7) }
            Button("自选日期") {
                first = TimelineWindow.date(min(TimelineWindow.start(.now), TimelineWindow.start(TimelineWindow.date(window.from))))
                last = TimelineWindow.date(min(TimelineWindow.now,TimelineWindow.start(TimelineWindow.date(window.to-1))))
                calendarOpen = true
            }
        }
        .popover(isPresented: $calendarOpen) {
            VStack(alignment: .leading, spacing: 12) {
                DatePicker("开始日期", selection: $first, in: ...Date.now, displayedComponents: .date)
                DatePicker("结束日期", selection: $last, in: first...max(first,min(Date.now,first.addingTimeInterval(6*86400))), displayedComponents: .date)
                Button("应用") {
                    let from = TimelineWindow.start(first), end = TimelineWindow.start(last)
                    window = TimelineWindow(from:from,to:end+TimelineScale.day,label:from == end ? TimelineWindow.label(from) : TimelineWindow.label(from)+" – "+TimelineWindow.label(end))
                    calendarOpen = false
                }.disabled(last < first || TimelineWindow.start(last)-TimelineWindow.start(first) >= 7*TimelineScale.day)
            }
            .onChange(of: first) { _, value in
                last = max(value,min(last,value.addingTimeInterval(6*86400)))
            }
            .environment(\.timeZone, TimelineScale.calendar.timeZone)
            .padding()
        }
    }
    @ViewBuilder private var expandAll: some View {
        if let snapshot, snapshot.level == .hours, !snapshot.rows.isEmpty {
            let keys = Set(snapshot.rows.map(\.id)), all = keys.isSubset(of: expanded)
            Button(all ? "全部收起" : "全部展开") { expanded = all ? [] : keys }
        }
    }
    private func openDay(_ day: String) {
        let pieces = day.split(separator:"-").compactMap { Int($0) }
        guard pieces.count == 3, let date = TimelineScale.calendar.date(from: DateComponents(year:pieces[0],month:pieces[1],day:pieces[2])) else { return }
        window = .day(date)
    }

    private func chart(_ chart: TimelineChartData) -> some View {
        GeometryReader { available in
            let name = min(190,max(104,available.size.width*0.25))
            ScrollView([.horizontal,.vertical]) {
                VStack(alignment:.leading,spacing:0) {
                    ZStack(alignment:.leading) {
                        if chart.level == .hours {
                            ZStack(alignment:.topLeading) {
                                ForEach(chart.ticks,id:\.ts) { tick in Text(tick.label).offset(x:chart.scale.x(tick.ts)) }
                                ForEach(chart.gaps,id:\.start) { p in
                                    Text("\((p.end-p.start)/TimelineScale.hour) 小时").frame(width:p.width).offset(x:p.x)
                                }
                            }.font(.caption2).frame(width:chart.width,height:32,alignment:.leading).clipped().offset(x:name)
                        } else {
                            HStack(spacing:0) {
                                ForEach(chart.days,id:\.self) { day in
                                    Button(String(day.suffix(5))) { activate { openDay(day) } }.frame(width:TimelineChartData.dayWidth)
                                }
                            }.offset(x:name)
                        }
                        Text("会话").font(.caption).modifier(FixedName(offset:offset,width:name,height:32))
                    }
                    .frame(width:name+chart.width,height:32,alignment:.leading)
                    .background(Theme.nexAgentSurface)
                    .modifier(FixedAxis(offset:offset)).zIndex(2)
                    LazyVStack(alignment:.leading,spacing:0) {
                        ForEach(chart.rows) { row in
                            TimelineRowView(chart:chart,row:row,nameWidth:name,visibleWidth:max(1,available.size.width-name),open:expanded.contains(row.id),offset:offset,
                                toggle:{ activate { if !expanded.insert(row.id).inserted { expanded.remove(row.id) } } },
                                openDay:{ day in activate { openDay(day) } }, select:{ key in activate { select(key) } })
                        }
                    }
                }
                .background(GeometryReader { geo in Color.clear.preference(key:TimelineOrigin.self,value:geo.frame(in:.named("agentTimeline")).origin) })
                #if os(macOS)
                .background(ScrollProbe(pan:pan))
                .simultaneousGesture(DragGesture(minimumDistance:5,coordinateSpace:.global)
                    .updating($panning) { _, active, _ in active = true }
                    .onChanged { pan.drag($0.translation) },
                    including:pan.available ? .all : .subviews)
                .onChange(of:panning) { _, active in if !active { pan.end() } }
                .onDisappear { pan.reset() }
                #endif
            }
            .buttonStyle(.plain)
            .coordinateSpace(name:"agentTimeline")
            .onPreferenceChange(TimelineOrigin.self) { [offset] point in MainActor.assumeIsolated { offset.update(point) } }
        }
    }
    private func activate(_ action: () -> Void) {
        #if os(macOS)
        guard !pan.dragged else { return }
        #endif
        action()
    }
}

@MainActor @Observable private final class TimelineOffset {
    var x: CGFloat = 0
    var y: CGFloat = 0
    func update(_ point: CGPoint) {
        let left = max(0,-point.x), top = max(0,-point.y)
        if x != left { x = left }
        if y != top { y = top }
    }
}
private struct FixedName: ViewModifier {
    let offset: TimelineOffset
    let width: CGFloat
    let height: CGFloat?
    func body(content: Content) -> some View {
        content.lineLimit(1).padding(.horizontal,8)
            .frame(width:width,height:height,alignment:.leading).frame(maxHeight:height == nil ? .infinity : height).background(Theme.nexAgentSurface)
            .offset(x:offset.x).zIndex(1)
    }
}
private struct FixedSummary: ViewModifier {
    let offset: TimelineOffset
    func body(content: Content) -> some View { content.offset(x:offset.x) }
}
private struct SummaryHint: ViewModifier {
    let summary: CliSessionSummary?
    @ViewBuilder func body(content: Content) -> some View {
        if let summary {
            #if os(macOS)
            content.help(summary.lines.joined(separator:"\n"))
            #else
            content.contextMenu { ForEach(Array(summary.lines.enumerated()), id:\.offset) { entry in Text(entry.element) } }
            #endif
        } else { content }
    }
}
private struct FixedAxis: ViewModifier {
    let offset: TimelineOffset
    func body(content: Content) -> some View { content.offset(y:offset.y) }
}

// This snapshot is replaced only when a query for its window completes. Rows are named and nested the way the
// session list shows them; turns less than a quarter hour apart form one block (same rules as the web timeline).
private struct TimelineChartData {
    static let dayWidth: CGFloat = 88
    static let cardMin: CGFloat = 184
    let window: TimelineWindow
    let supportsSummaries: Bool
    let summaryModel: String?
    let level: CliTimeline.Level
    let days: [String]
    let rows: [Row]
    let scale: TimelineScale
    let ticks: [TimelineScale.Tick]
    let gaps: [TimelineScale.Part]
    let nowX: CGFloat?
    let width: CGFloat

    struct Row: Identifiable {
        let id: String
        let title: String
        let depth: Int
        let hasLedger: Bool
        let days: Set<String>
        let summary: CliSessionSummary?
        let bars: [Bar]
        /// List lines of the tallest expanded card.
        let lines: Int
    }
    struct Wait: Identifiable {
        let id: String
        let x: CGFloat
        let width: CGFloat
        let open: Bool
    }
    struct Bar: Identifiable {
        let id: String
        let tone: TimelineTone
        let x: CGFloat
        /// The block's own span, and the room until the next block or a folded break.
        let width: CGFloat
        let available: CGFloat
        let groups: [[String]]
        let card: TimelineCard
        let waits: [Wait]
        let time: String
        let label: String
    }
    init(_ data: CliTimeline, window: TimelineWindow, name: (CliSessionKey) -> (title: String, parent: CliSessionKey?)?) {
        let now = window.live ? window.to : data.now
        let scale = TimelineScale(activity:data.sessions.flatMap { ($0.turns ?? []).map { $0.s...max($0.s,$0.e) } },
                                  from:window.from,to:window.to,now:now)
        self.scale = scale
        self.window = window
        supportsSummaries = data.supportsSummaries
        summaryModel = data.summaryModel
        level = data.level
        days = data.days ?? []
        width = data.level == .hours ? scale.width : CGFloat(days.count)*Self.dayWidth
        ticks = scale.ticks
        gaps = scale.parts.filter(\.gap)
        nowX = (window.from...window.to).contains(now) ? scale.x(now) : nil
        let today = TimelineWindow.label(now)
        rows = TimelineText.arrange(data.sessions, name: name).map { entry in
            let row = entry.row
            let facts = TimelineRowFacts(title: entry.title, state: row.state, online: row.online ?? false,
                                         waitingFor: row.waitingFor, hasLedger: row.hasLedger ?? true)
            let blocks = TimelineText.blocks(row.turns ?? [])
            let bars = blocks.enumerated().map { index, block -> Bar in
                let x = scale.x(block.start)
                let available = scale.cardWidth(start:block.start,next:index+1 < blocks.count ? blocks[index+1].start : nil)
                let tone = TimelineText.tone(facts, block)
                let waiting = block.turns.last.map { TimelineText.tone(facts, $0) == .wait } ?? false
                let time = Self.day(block.start, today) + TimelineText.hm(block.start) + "–" + (tone == .live || waiting ? "现在" : TimelineText.hm(block.end))
                let onlyWaits = block.turns.allSatisfy { $0.kind == "wait" }
                let waits = onlyWaits ? [] : block.turns.filter { $0.kind == "wait" }.map { turn in
                    Wait(id:turn.id,x:scale.x(turn.s)-x,width:max(3,scale.x(turn.e)-scale.x(turn.s)),open:TimelineText.tone(facts, turn) == .wait)
                }
                return Bar(id:block.id,tone:tone,x:x,width:min(available,max(4,scale.x(block.end)-x)),available:available,
                           groups:facts.hasLedger || onlyWaits ? TimelineText.barCandidates(facts, block) : [],
                           card:TimelineText.card(facts, block),waits:waits,time:time,
                           label:TimelineText.describe(facts, block, time: time))
            }
            let lines = bars.map { $0.card.items.count + ($0.card.now.isEmpty ? 0 : 1) + ($0.card.wait.isEmpty ? 0 : 1) }.max() ?? 0
            return Row(id:row.key,title:entry.title,depth:entry.depth,hasLedger:facts.hasLedger,days:Set((row.days ?? []).map(\.date)),
                       summary:row.summary,bars:bars,lines:lines)
        }
    }
    /// A block on another day than the window's end carries its date.
    static func day(_ ts: Int, _ today: String) -> String {
        let date = TimelineWindow.label(ts)
        return date == today ? "" : String(date.suffix(5)) + " "
    }
}

/// Diagonal hatching for a stretch that waits for you, so it reads apart from the accent in every skin.
private struct Stripes: Shape {
    func path(in rect: CGRect) -> Path {
        var path = Path()
        var x = -rect.height
        while x < rect.width {
            path.move(to: CGPoint(x: x, y: rect.height))
            path.addLine(to: CGPoint(x: x + rect.height, y: 0))
            x += 9
        }
        return path
    }
}

/// A bar's words: the longest of its first group that fits what shows of the bar, else that group's shortest cut short.
/// While the bar runs under the pinned names its words keep to the visible part.
private struct BarText: View {
    let groups: [[String]]
    let x: CGFloat
    let width: CGFloat
    let offset: TimelineOffset
    let color: Color
    var body: some View {
        let hidden = min(width, max(0, offset.x - x))
        let room = width - hidden - 16
        if room >= 40, let group = groups.first(where: { !$0.isEmpty }), let shortest = group.last {
            ViewThatFits(in: .horizontal) {
                ForEach(group, id: \.self) { text in Text(text).fixedSize() }
                Text(shortest).lineLimit(1).truncationMode(.tail)
            }
            .font(.caption.weight(.medium))
            .foregroundStyle(color)
            .frame(width: room, alignment: .leading)
            .offset(x: hidden + 8)
        }
    }
}

private struct TimelineRowView: View {
    let chart: TimelineChartData
    let row: TimelineChartData.Row
    let nameWidth: CGFloat
    let visibleWidth: CGFloat
    let open: Bool
    let offset: TimelineOffset
    let toggle: () -> Void
    let openDay: (String) -> Void
    let select: (CliSessionKey) -> Void
    private var height: CGFloat { chart.level == .hours && open ? CGFloat(62+min(5,row.lines)*17) : 46 }

    var body: some View {
        ZStack(alignment:.leading) {
            if chart.level == .days {
                Grid(horizontalSpacing:0) { GridRow {
                    ForEach(chart.days,id:\.self) { day in
                        Group {
                            if row.days.contains(day) {
                                Button { openDay(day) } label: { Capsule().fill(Theme.nexAgentAccent.opacity(0.45)).frame(width:60,height:16) }
                                    .accessibilityLabel(row.title+" "+day)
                            } else { Color.clear }
                        }.frame(width:TimelineChartData.dayWidth,height:height)
                    }
                }}.offset(x:nameWidth)
            } else {
                VStack(alignment:.leading,spacing:0) {
                    if open, let summary = row.summary {
                        Text(summary.lines.joined(separator:"\n")).font(.caption)
                            .padding(6).frame(width:min(visibleWidth,chart.width),alignment:.leading)
                            .modifier(FixedSummary(offset:offset))
                    }
                    track
                }.offset(x:nameWidth)
            }
            Group {
                if chart.level == .hours {
                    Button(action:toggle) { Label(row.title,systemImage:open ? "chevron.down" : "chevron.right") }
                } else { Text(row.title) }
            }
            .font(.caption)
            // A worker or fork sits under its lead, as in the session list.
            .foregroundStyle(row.depth > 0 ? Theme.nexAgentMuted : Theme.nexAgentInk)
            .padding(.leading,CGFloat(row.depth)*12)
            .modifier(FixedName(offset:offset,width:nameWidth,height:nil))
            .modifier(SummaryHint(summary:row.summary))
        }
        .frame(width:nameWidth+chart.width,alignment:.leading)
        .overlay(alignment:.bottom) { Divider() }
    }
    private var track: some View {
        let scale = chart.scale
        return ZStack(alignment:.topLeading) {
            ForEach(chart.gaps,id:\.start) { p in
                Rectangle().fill(Theme.nexAgentInset).frame(width:p.width,height:height).offset(x:p.x)
            }
            if let nowX = chart.nowX {
                Rectangle().fill(Theme.nexAgentSolid.opacity(0.6)).frame(width:1,height:height).offset(x:nowX)
            }
            ForEach(row.bars) { bar in
                if open { card(bar).offset(x:bar.x,y:6) }
                else { strip(bar).offset(x:bar.x,y:10) }
            }
        }.frame(width:scale.width,height:height,alignment:.topLeading).clipped()
    }
    private func fill(_ tone: TimelineTone) -> Color {
        switch tone {
        case .live: Theme.nexAgentSolid
        case .wait: Theme.nexAgentWarn.opacity(0.14)
        case .waited: Theme.nexAgentWarn.opacity(0.07)
        case .done: Theme.nexAgentSoft
        }
    }
    private func ink(_ tone: TimelineTone) -> Color {
        switch tone {
        case .live: Color.white
        case .wait: Theme.nexAgentWarn
        case .waited: Theme.nexAgentMuted
        case .done: Theme.nexAgentInk
        }
    }
    @ViewBuilder private func waitMark(_ wait: TimelineChartData.Wait) -> some View {
        if wait.open {
            ZStack { Theme.nexAgentWarn.opacity(0.16); Stripes().stroke(Theme.nexAgentWarn.opacity(0.4), lineWidth: 2) }
        } else { Theme.nexAgentWarn.opacity(0.12) }
    }
    private func strip(_ bar: TimelineChartData.Bar) -> some View {
        Button { select(row.id) } label: {
            ZStack(alignment:.leading) {
                fill(bar.tone)
                if bar.tone == .wait { Stripes().stroke(Theme.nexAgentWarn.opacity(0.35),lineWidth:2) }
                ForEach(bar.waits) { wait in waitMark(wait).frame(width:wait.width).offset(x:wait.x) }
                BarText(groups:bar.groups,x:bar.x,width:bar.width,offset:offset,color:ink(bar.tone))
            }
            .frame(width:bar.width,height:26,alignment:.leading)
            .clipShape(RoundedRectangle(cornerRadius:6))
        }
        .help(bar.label)
        .accessibilityLabel(bar.label.replacingOccurrences(of:"\n",with:"，"))
    }
    private func card(_ bar: TimelineChartData.Bar) -> some View {
        let width = max(4, min(bar.available - 8, max(bar.width, TimelineChartData.cardMin)))
        let title = bar.card.titles.first(where: { !$0.isEmpty })?.first ?? (row.hasLedger ? "" : "活动时段")
        let warm = bar.tone == .wait || !bar.card.wait.isEmpty
        return Button { select(row.id) } label: {
            VStack(alignment:.leading,spacing:5) {
                ZStack(alignment:.leading) {
                    bar.tone == .live ? Theme.nexAgentSolid : bar.tone == .wait ? Theme.nexAgentWarn : Theme.nexAgentAccent.opacity(0.35)
                    ForEach(bar.waits) { wait in
                        (wait.open ? Theme.nexAgentWarn : Theme.nexAgentWarn.opacity(0.35)).frame(width:wait.width).offset(x:wait.x)
                    }
                }
                .frame(width:min(bar.width,width),height:5)
                .clipShape(Capsule())
                if width >= 40 {
                    VStack(alignment:.leading,spacing:2) {
                        HStack(alignment:.firstTextBaseline,spacing:6) {
                            Text(title).font(.caption.weight(.semibold)).foregroundStyle(bar.tone == .wait ? Theme.nexAgentWarn : Theme.nexAgentInk)
                            if width >= 160 {
                                Spacer(minLength:4)
                                Text(bar.time).font(.caption2.monospacedDigit()).foregroundStyle(Theme.nexAgentMuted).fixedSize()
                            }
                        }
                        if width >= 120 {
                            ForEach(Array(bar.card.items.enumerated()),id:\.offset) { _, item in Text("· "+item) }
                            if !bar.card.now.isEmpty { Text("正在："+bar.card.now).foregroundStyle(Theme.nexAgentAccent) }
                            if !bar.card.wait.isEmpty { Text("等你："+bar.card.wait).foregroundStyle(Theme.nexAgentWarn) }
                        }
                    }
                    .font(.caption).lineLimit(1)
                    .foregroundStyle(Theme.nexAgentInk.opacity(0.8))
                    .padding(8)
                    .frame(width:width,alignment:.topLeading)
                    .background(warm ? Theme.nexAgentWarn.opacity(0.06) : Theme.nexAgentSurface)
                    .overlay(RoundedRectangle(cornerRadius:9).stroke(warm ? Theme.nexAgentWarn.opacity(0.45) : Theme.nexAgentBorder))
                    .clipShape(RoundedRectangle(cornerRadius:9))
                }
            }.frame(width:width,alignment:.topLeading)
        }
        .help(bar.label)
        .accessibilityLabel(bar.label.replacingOccurrences(of:"\n",with:"，"))
    }
}
#if os(macOS)
import AppKit
@MainActor @Observable private final class TimelinePan {
    @ObservationIgnored weak var scroll: NSScrollView?
    @ObservationIgnored private var origin: CGPoint?
    @ObservationIgnored private(set) var dragged = false
    private(set) var available = false

    func attach(_ scroll: NSScrollView?) {
        self.scroll = scroll
        available = scroll != nil
    }
    func drag(_ translation: CGSize) {
        guard let scroll else { return }
        dragged = true
        let clip = scroll.contentView
        let start = origin ?? clip.bounds.origin
        origin = start
        var bounds = clip.bounds
        bounds.origin = CGPoint(x:start.x-translation.width,y:start.y+(clip.isFlipped ? -translation.height : translation.height))
        clip.scroll(to:clip.constrainBoundsRect(bounds).origin)
        scroll.reflectScrolledClipView(clip)
    }
    func reset() { origin = nil; dragged = false }
    func end() {
        origin = nil
        // Button release and the gesture ending may be delivered in either order.
        DispatchQueue.main.async { [weak self] in
            guard self?.origin == nil else { return }
            self?.dragged = false
        }
    }
}
private struct ScrollProbe: NSViewRepresentable {
    let pan: TimelinePan
    final class Marker: NSView {
        weak var pan: TimelinePan?
        override func viewDidMoveToWindow() { super.viewDidMoveToWindow(); resolve() }
        override func viewDidMoveToSuperview() { super.viewDidMoveToSuperview(); resolve() }
        func resolve() {
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                // Leave wheel and trackpad scrolling entirely native when the custom pan has no host.
                self.pan?.attach(self.enclosingScrollView)
            }
        }
    }
    func makeNSView(context: Context) -> Marker { let view = Marker(); view.pan = pan; return view }
    func updateNSView(_ nsView: Marker, context: Context) {
        if nsView.enclosingScrollView !== pan.scroll { nsView.resolve() }
    }
}
#endif
