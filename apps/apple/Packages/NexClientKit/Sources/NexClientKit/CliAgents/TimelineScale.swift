import Foundation

public struct TimelineScale: Sendable {
    public static let hour = 3_600_000
    public static let day = hour * 24
    public struct Part: Sendable {
        public let start: Int
        public let end: Int
        public let gap: Bool
        public let x: CGFloat
        public let width: CGFloat
    }
    public struct Tick: Sendable {
        public let ts: Int
        public let label: String
    }
    public let parts: [Part]
    public let width: CGFloat

    public init(activity: [ClosedRange<Int>], from: Int, to: Int, now: Int?) {
        let hour = Self.hour
        var points = activity.compactMap { r -> ClosedRange<Int>? in
            guard r.lowerBound < to, r.upperBound > from else { return nil }
            return max(from,r.lowerBound)...min(to,r.upperBound)
        }
        if let now, (from...to).contains(now) { points.append(now...now) }
        if points.isEmpty { points = [from...to] }
        var clusters: [ClosedRange<Int>] = []
        for point in points.sorted(by: { $0.lowerBound < $1.lowerBound }) {
            if let last = clusters.last, point.lowerBound - last.upperBound < 2 * hour {
                clusters[clusters.count-1] = last.lowerBound...max(last.upperBound,point.upperBound)
            } else { clusters.append(point) }
        }
        var spans: [ClosedRange<Int>] = []
        for cluster in clusters {
            let start = max(from, cluster.lowerBound / hour * hour)
            let end = min(to, (cluster.upperBound + hour - 1) / hour * hour)
            if let last = spans.last, start-last.upperBound < hour {
                spans[spans.count-1] = last.lowerBound...max(end,last.upperBound)
            } else { spans.append(start...end) }
        }
        var result: [Part] = []
        var offset: CGFloat = 0
        for span in spans {
            if let previous = result.last {
                result.append(Part(start: previous.end, end: span.lowerBound, gap: true, x: offset, width: 44))
                offset += 44
            }
            let w = max(1, CGFloat(span.upperBound-span.lowerBound) * 132 / CGFloat(hour))
            result.append(Part(start: span.lowerBound, end: span.upperBound, gap: false, x: offset, width: w))
            offset += w
        }
        self.parts = result
        self.width = offset
    }

    public func x(_ ts: Int) -> CGFloat {
        guard let p = parts.first(where: { ts <= $0.end }) else { return width }
        return p.x + CGFloat(max(0,ts-p.start)) / CGFloat(max(1,p.end-p.start)) * p.width
    }
    public func cardWidth(start: Int, next: Int?) -> CGFloat {
        let boundary = parts.first { $0.gap && $0.start >= start }?.x ?? width
        return max(0, min(boundary, next.map(x) ?? width) - x(start) - 2)
    }
    public var ticks: [Tick] {
        let h = Self.hour
        var result: [Tick] = []
        for (index,p) in parts.enumerated() where !p.gap {
            let aligned = (p.start+h-1)/h*h
            let first = index > 0 && aligned == p.start ? aligned+h : aligned
            for t in stride(from: first, through: p.end, by: h) {
                if t == p.end && index+1 < parts.count { continue }
                let hour = (t/h+8)%24
                let newDay = index > 0 && t == first && (t+8*h)/Self.day != (parts[index-1].start+8*h)/Self.day
                var label = String(format: "%02d:00",hour)
                if hour == 0 || newDay {
                    let components = Self.calendar.dateComponents([.month,.day], from: Date(timeIntervalSince1970: Double(t)/1000))
                    let date = String(format:"%02d-%02d", components.month ?? 1, components.day ?? 1)
                    label = hour == 0 ? date : date + " " + label
                }
                result.append(Tick(ts:t,label:label))
            }
        }
        return result
    }
    public static var calendar: Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "Asia/Shanghai")!
        return calendar
    }
}
