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
    let select: (CliSessionKey) -> Void
    @State private var window = TimelineWindow.recent(1)
    private struct Query: Equatable { var window: TimelineWindow; var refresh: Int }
    @State private var loadedWindow: TimelineWindow?
    @State private var data: CliTimeline?
    @State private var error = ""
    @State private var refresh = 0
    @State private var pending: Task<Void, Never>?
    @State private var expanded: Set<String> = []
    @State private var calendarOpen = false
    @State private var first = Date.now
    @State private var last = Date.now
    @State private var offset = CGPoint.zero
    #if os(macOS)
    @State private var pan = TimelinePan()
    #endif

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ViewThatFits(in: .horizontal) {
                HStack { Text("时间线").font(.headline); Spacer(); navigation; rangeMenu; expandAll }
                VStack(alignment: .leading) { Text("时间线").font(.headline); HStack { navigation; rangeMenu; expandAll } }
            }.padding(10)
            Divider()
            if !error.isEmpty {
                HStack { Text(error); Button("重试") { refresh += 1 } }.padding()
            } else if let data, loadedWindow == window || (window.live && loadedWindow?.label == window.label) {
                if data.sessions.isEmpty { Text("所选时段没有活动").foregroundStyle(.secondary).padding() }
                else { chart(data) }
            } else { ProgressView().padding() }
            Spacer(minLength: 0)
        }
        .background(Theme.nexAgentCanvas)
        .task(id: Query(window:window,refresh:refresh)) {
            let request = window
            do {
                let next = try await client.timeline(from: request.from, to: request.to)
                guard !Task.isCancelled, request == window else { return }
                error = ""
                loadedWindow = request
                data = next
            } catch {
                if !Task.isCancelled { self.error = error.localizedDescription }
            }
        }
        .task {
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(60)) } catch { return }
                if window.live {
                    let duration = window.to-window.from
                    window.to = TimelineWindow.now
                    window.from = window.to-duration
                } else { refresh += 1 }
            }
        }
        .onChange(of: model.timelineRevision) { _, _ in
            guard pending == nil else { return }
            pending = Task { @MainActor in
                do { try await Task.sleep(for: .seconds(5)) } catch { return }
                pending = nil
                refresh += 1
            }
        }
        .onDisappear { pending?.cancel(); pending = nil }
        .popover(isPresented: $calendarOpen) {
            VStack(alignment: .leading, spacing: 12) {
                DatePicker("开始日期", selection: $first, in: ...Date.now, displayedComponents: .date)
                DatePicker("结束日期", selection: $last, in: first...max(first,min(Date.now,first.addingTimeInterval(6*86400))), displayedComponents: .date)
                Button("应用") {
                    let from = TimelineWindow.start(first), end = TimelineWindow.start(last)
                    window = TimelineWindow(from:from,to:end+TimelineScale.day,label:TimelineWindow.label(from)+" – "+TimelineWindow.label(end))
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
    }
    @ViewBuilder private var expandAll: some View {
        if let data, data.level == .hours, !data.sessions.isEmpty {
            let keys = Set(data.sessions.map(\.key)), all = keys.isSubset(of: expanded)
            Button(all ? "全部收起" : "全部展开") { expanded = all ? [] : keys }
        }
    }
    private func openDay(_ day: String) {
        let pieces = day.split(separator:"-").compactMap { Int($0) }
        guard pieces.count == 3, let date = TimelineScale.calendar.date(from: DateComponents(year:pieces[0],month:pieces[1],day:pieces[2])) else { return }
        window = .day(date)
    }

    private func chart(_ data: CliTimeline) -> some View {
        let days = data.days ?? []
        let now = window.live ? window.to : data.now
        let scale = TimelineScale(activity:data.sessions.flatMap { ($0.turns ?? []).map { $0.s...max($0.s,$0.e) } },
                                  from:window.from,to:window.to,now:now)
        let dayWidth: CGFloat = 88
        let width = data.level == .hours ? scale.width : CGFloat(days.count)*dayWidth
        return GeometryReader { available in
            let name = min(190,max(104,available.size.width*0.25))
            ScrollView([.horizontal,.vertical]) {
                VStack(alignment: .leading, spacing: 0) {
                    ZStack(alignment: .leading) {
                        if data.level == .hours {
                            ZStack(alignment:.topLeading) {
                                ForEach(scale.ticks,id:\.ts) { tick in Text(tick.label).offset(x:scale.x(tick.ts)) }
                                ForEach(scale.parts.filter(\.gap),id:\.start) { p in
                                    Text("\((p.end-p.start)/TimelineScale.hour) 小时").frame(width:p.width).offset(x:p.x)
                                }
                            }.font(.caption2).frame(width:width,height:32,alignment:.leading).clipped().offset(x:name)
                        } else {
                            Grid(horizontalSpacing:0) { GridRow {
                                ForEach(days,id:\.self) { day in Button(String(day.suffix(5))) { openDay(day) }.frame(width:dayWidth) }
                            }}.offset(x:name)
                        }
                        fixedName(name, height: 32) { Text("会话").font(.caption) }
                    }
                    .frame(width:name+width,height:32,alignment:.leading)
                    .background(Theme.nexAgentSurface)
                    .offset(y:max(0,-offset.y)).zIndex(2)
                    ForEach(data.sessions) { row in
                        let open = expanded.contains(row.key)
                        let count = (row.turns ?? []).map { $0.details.count }.max() ?? 0
                        let height: CGFloat = data.level == .hours && open ? CGFloat(60+min(8,count)*19) : 46
                        ZStack(alignment:.leading) {
                            if data.level == .days {
                                Grid(horizontalSpacing:0) { GridRow {
                                    ForEach(days,id:\.self) { day in
                                        Group {
                                            if row.days?.contains(where: { $0.date == day }) == true {
                                                Button { openDay(day) } label: { Capsule().fill(Color.blue.opacity(0.55)).frame(width:60,height:16) }
                                                    .accessibilityLabel(row.title+" "+day)
                                            } else { Color.clear }
                                        }.frame(width:dayWidth,height:height)
                                    }
                                }}.offset(x:name)
                            } else {
                                track(row,scale:scale,now:now,height:height,open:open).offset(x:name)
                            }
                            fixedName(name,height:height) {
                                if data.level == .hours {
                                    Button {
                                        if !expanded.insert(row.key).inserted { expanded.remove(row.key) }
                                    } label: { Label(row.title,systemImage:open ? "chevron.down" : "chevron.right") }
                                } else { Text(row.title) }
                            }
                        }
                        .frame(width:name+width,height:height,alignment:.leading)
                        .overlay(alignment:.bottom) { Divider() }
                    }
                }
                .background(GeometryReader { geo in Color.clear.preference(key:TimelineOrigin.self,value:geo.frame(in:.named("agentTimeline")).origin) })
                #if os(macOS)
                .background(ScrollProbe(pan:pan))
                .simultaneousGesture(DragGesture(minimumDistance:5,coordinateSpace:.global)
                    .onChanged { pan.drag($0.translation) }.onEnded { _ in pan.origin = nil })
                #endif
            }
            .buttonStyle(.plain)
            .coordinateSpace(name:"agentTimeline")
            .onPreferenceChange(TimelineOrigin.self) { offset = $0 }
        }
    }
    private func fixedName<Content: View>(_ width: CGFloat, height: CGFloat, @ViewBuilder content: () -> Content) -> some View {
        content().font(.caption).lineLimit(1).padding(.horizontal,8)
            .frame(width:width,height:height,alignment:.leading).background(Theme.nexAgentSurface)
            .offset(x:max(0,-offset.x)).zIndex(1)
    }

    private func track(_ row: CliTimeline.Row, scale: TimelineScale, now: Int, height: CGFloat, open: Bool) -> some View {
        let turns = row.turns ?? []
        return ZStack(alignment:.topLeading) {
            ForEach(scale.parts.filter(\.gap),id:\.start) { p in
                Rectangle().fill(Theme.nexAgentInset).frame(width:p.width,height:height).offset(x:p.x)
            }
            if now >= window.from && now <= window.to {
                Rectangle().fill(Color.blue).frame(width:1,height:height).offset(x:scale.x(now))
            }
            ForEach(Array(turns.enumerated()), id:\.element.id) { index, turn in
                let space = scale.cardWidth(start:turn.s,next:index+1 < turns.count ? turns[index+1].s : nil)
                let duration = min(space,max(2,scale.x(turn.e)-scale.x(turn.s)))
                let width = open ? min(space,max(220,duration)) : duration
                if width > 0 {
                    segment(turn,key:row.key,width:width,duration:duration,height:height,open:open,now:now)
                        .offset(x:scale.x(turn.s),y:open ? 5 : 10)
                }
            }
        }.frame(width:scale.width,height:height,alignment:.topLeading).clipped()
    }
    private func segment(_ turn: CliTimeline.Turn, key: CliSessionKey, width: CGFloat, duration: CGFloat, height: CGFloat, open: Bool, now: Int) -> some View {
        let live = turn.outcome == "open" && turn.e >= now-1000
        let tone = turn.kind == "wait" ? Color(red:1,green:0.86,blue:0.69) : live ? Color.blue : Color(red:0.8,green:0.89,blue:0.98)
        return Button { select(key) } label: {
            VStack(alignment:.leading,spacing:3) {
                if open { Rectangle().fill(tone).frame(width:duration,height:5) }
                ViewThatFits(in:.horizontal) {
                    ForEach(turn.candidates,id:\.self) { text in Text(text).fixedSize() }
                    Color.clear.frame(width:0,height:1)
                }.padding(.horizontal,4)
                if open && width >= 94 {
                    ScrollView(.vertical) {
                        VStack(alignment:.leading,spacing:2) {
                            ForEach(Array(turn.details.enumerated()),id:\.offset) { _, text in Text(text).lineLimit(1) }
                        }
                    }.padding(.horizontal,4)
                }
            }
            .font(.caption).lineLimit(1)
            .frame(width:width,height:open ? max(24,height-10) : 26,alignment:open ? .topLeading : .leading)
            .foregroundStyle(open ? Theme.nexAgentInk : (live && turn.kind != "wait" ? Color.white : Color.black))
            .background(open ? Theme.nexAgentSurface : tone)
            .clipShape(RoundedRectangle(cornerRadius:4))
        }
        .accessibilityLabel(turn.candidates.first ?? "打开会话")
    }

}
#if os(macOS)
import AppKit
@MainActor private final class TimelinePan {
    weak var marker: NSView?
    var origin: CGPoint?
    func drag(_ translation: CGSize) {
        guard let scroll = marker?.enclosingScrollView else { return }
        let clip = scroll.contentView
        let start = origin ?? clip.bounds.origin
        origin = start
        var bounds = clip.bounds
        bounds.origin = CGPoint(x:start.x-translation.width,y:start.y+(clip.isFlipped ? -translation.height : translation.height))
        clip.scroll(to:clip.constrainBoundsRect(bounds).origin)
        scroll.reflectScrolledClipView(clip)
    }
}
private struct ScrollProbe: NSViewRepresentable {
    let pan: TimelinePan
    func makeNSView(context: Context) -> NSView { let view = NSView(); pan.marker = view; return view }
    func updateNSView(_ nsView: NSView, context: Context) {}
}
#endif
