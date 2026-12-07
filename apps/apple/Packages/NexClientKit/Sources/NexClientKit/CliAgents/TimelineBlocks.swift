import Foundation

/// A stretch of work on the timeline: turns less than a quarter hour apart, drawn as one bar collapsed and one card
/// expanded, with its waits striped inside (same rules as the web timeline).
public struct TimelineBlock: Identifiable, Sendable {
    public let id: String
    public let start: Int
    public var end: Int
    public var turns: [CliTimeline.Turn]
}

public enum TimelineTone: String, Sendable { case live, wait, waited, done }

/// What the wording of a row depends on: its title (to drop a team line's repeat of it) and its state.
public struct TimelineRowFacts: Sendable {
    public var title: String
    public var state: CliSessionState
    public var online: Bool
    public var waitingFor: String?
    public var hasLedger: Bool
    public init(title: String, state: CliSessionState, online: Bool, waitingFor: String? = nil, hasLedger: Bool = true) {
        self.title = title
        self.state = state
        self.online = online
        self.waitingFor = waitingFor
        self.hasLedger = hasLedger
    }
}

/// An expanded card: its title choices (groups in order of preference, each longest first), what came after the
/// first request, and what it is doing or waiting for now.
public struct TimelineCard: Sendable, Equatable {
    public let titles: [[String]]
    public let items: [String]
    public let now: String
    public let wait: String
}

public enum TimelineText {
    public static let blockGap = 15 * 60_000
    static let stop: Set<String> = ["继续", "好的", "好", "可以", "嗯", "行", "对", "是的", "ok", "okay", "yes", "go", "continue"]

    public static func blocks(_ turns: [CliTimeline.Turn], gap: Int = blockGap) -> [TimelineBlock] {
        var out: [TimelineBlock] = []
        for turn in turns {
            if var last = out.last, turn.s - last.end <= gap {
                last.turns.append(turn)
                last.end = max(last.end, turn.e)
                out[out.count - 1] = last
            } else {
                out.append(TimelineBlock(id: turn.id, start: turn.s, end: turn.e, turns: [turn]))
            }
        }
        return out
    }

    /// A turn is live while its session still runs it; a wait is the session waiting for you.
    public static func tone(_ row: TimelineRowFacts, _ turn: CliTimeline.Turn) -> TimelineTone {
        if turn.kind == "wait" { return turn.outcome == "open" && row.state == .waiting ? .wait : .waited }
        return turn.outcome == "open" && row.state == .running && row.online ? .live : .done
    }
    /// Live while the session runs it. A block of waits only is waiting (or was); any other block is done.
    public static func tone(_ row: TimelineRowFacts, _ block: TimelineBlock) -> TimelineTone {
        let tones = block.turns.map { tone(row, $0) }
        if tones.contains(.live) { return .live }
        return block.turns.allSatisfy { $0.kind == "wait" } ? (tones.last ?? .done) : .done
    }

    /// The first sentence, on one line.
    public static func sentence(_ text: String?) -> String {
        let trimmed = (text ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        var first = trimmed.components(separatedBy: .newlines).first ?? ""
        if let end = first.firstIndex(where: { "。！？!?".contains($0) }) { first = String(first[...end]) }
        if let dot = first.range(of: #"\.\s"#, options: .regularExpression) { first = String(first[..<dot.lowerBound]) }
        return first.trimmingCharacters(in: .whitespacesAndNewlines)
    }
    /// Words that say something: more than a one-word nudge such as "ok" or "继续".
    static func says(_ text: String) -> Bool {
        let words = text.replacingOccurrences(of: #"[。！？!?.~～]+$"#, with: "", options: .regularExpression).lowercased()
        return text.unicodeScalars.count >= 4 && !stop.contains(words)
    }
    /// The first clause of a sentence, for when the sentence does not fit; "" when that clause says nothing alone.
    static func clause(_ text: String) -> String {
        let head = (text.components(separatedBy: CharacterSet(charactersIn: "，,；;：:")).first ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return !head.isEmpty && head != text && says(head) ? head : ""
    }
    static func unique(_ values: [String?]) -> [String] {
        var seen = Set<String>()
        return values.compactMap { $0 }.filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && seen.insert($0).inserted }
    }

    struct Said { let turn: CliTimeline.Turn; let text: String; let rank: Int }
    /// One turn's request. A team line that repeats the row's title keeps only who sent it and what kind.
    /// Rank 0: the user's words, 1: a team message, 2: a nudge or routine line.
    static func said(_ row: TimelineRowFacts, _ turn: CliTimeline.Turn) -> Said {
        let text = sentence(CliTurnText.request(turn.prompt ?? ""))
        let tail = " · " + row.title
        let own = !row.title.isEmpty && text.hasSuffix(tail) && text.count > tail.count ? String(text.dropLast(tail.count)) : text
        let rank = CliTurnText.routine.contains(own) ? 2 : CliTurnText.isTeamLine(own) ? 1 : says(own) ? 0 : 2
        return Said(turn: turn, text: own, rank: rank)
    }
    static func requests(_ row: TimelineRowFacts, _ turns: [CliTimeline.Turn]) -> [Said] {
        turns.filter { $0.kind == "run" }.map { said(row, $0) }.filter { !$0.text.isEmpty }
    }
    /// The last reply of a block worth a line.
    static func lastReply(_ block: TimelineBlock) -> String {
        for turn in block.turns.reversed() where turn.kind == "run" {
            let text = sentence(CliTurnText.reply(turn.reply ?? ""))
            if !text.isEmpty { return text }
        }
        return ""
    }
    /// The question a block ends in while the session waits for you.
    static func openWait(_ row: TimelineRowFacts, _ block: TimelineBlock) -> String {
        guard let last = block.turns.last, last.kind == "wait", tone(row, last) == .wait else { return "" }
        let ask = sentence(last.prompt)
        if !ask.isEmpty { return ask }
        let waiting = sentence(row.waitingFor)
        return waiting.isEmpty ? "处理请求" : waiting
    }

    /// What a wait says: its question, else that it waits.
    public static func waitCandidates(_ row: TimelineRowFacts, _ turn: CliTimeline.Turn) -> [String] {
        var ask = sentence(turn.prompt)
        if ask.isEmpty, turn.outcome == "open" { ask = sentence(row.waitingFor) }
        return unique([ask, clause(ask), "等你处理", "等你"])
    }
    /// What a bar may say, as groups in order of preference, each longest first: the plan, the user's request, a team
    /// message, the last reply, the commits, a routine line. Never a model. A bar keeps to the first group, so a reply
    /// never stands in for a request only because it is shorter.
    public static func barCandidates(_ row: TimelineRowFacts, _ block: TimelineBlock) -> [[String]] {
        let runs = block.turns.filter { $0.kind == "run" }
        guard !runs.isEmpty else { return block.turns.last.map { [waitCandidates(row, $0)] } ?? [] }
        var groups: [[String?]] = []
        let doing = runs.first(where: { tone(row, $0) == .live })?.plan?.doing
        let done = unique(runs.flatMap { $0.plan?.done ?? [] })
        if let doing, !doing.isEmpty {
            let short = clause(doing)
            groups.append([done.isEmpty ? nil : "\(done.joined(separator: "、"))；进行中：\(doing)", "进行中：\(doing)",
                           short.isEmpty ? nil : "进行中：\(short)", doing, short])
        } else if !done.isEmpty {
            groups.append([done.joined(separator: "、"), done.count > 1 ? "\(done[0]) 等 \(done.count) 项" : nil, done[0]])
        }
        let asked = requests(row, runs)
        for rank in [0, 1] {
            if let text = asked.first(where: { $0.rank == rank })?.text { groups.append([text, clause(text)]) }
        }
        let reply = lastReply(block)
        groups.append([reply, clause(reply)])
        let events = unique(runs.flatMap { ($0.events ?? []).map(\.label) })
        groups.append([events.joined(separator: " · "), events.first])
        groups.append(asked.filter { $0.rank == 2 }.map { $0.text as String? })
        return groups.map { unique($0) }.filter { !$0.isEmpty }
    }
    /// An expanded card is titled by the block's first request and lists, in order, what came after it: later
    /// requests, finished plan steps and commits. A request sent again (same opening words) is listed once.
    public static func card(_ row: TimelineRowFacts, _ block: TimelineBlock) -> TimelineCard {
        let runs = block.turns.filter { $0.kind == "run" }, wait = openWait(row, block)
        if runs.isEmpty {
            let ask = sentence(block.turns.last?.prompt)
            return TimelineCard(titles: [wait.isEmpty ? ["已处理"] : ["等你处理", "等你"]], items: wait.isEmpty && !ask.isEmpty ? [ask] : [], now: "", wait: wait)
        }
        let asked = requests(row, runs)
        let lead = asked.first { $0.rank == 0 } ?? asked.first { $0.rank == 1 }
        let titles = (lead.map { [unique([$0.text, clause($0.text)])] } ?? []) + barCandidates(row, block)
        func opening(_ text: String) -> String { let head = clause(text); return head.unicodeScalars.count >= 6 ? head : text }
        var seen = Set(lead.map { [opening($0.text)] } ?? [])
        var items: [String] = []
        for turn in runs {
            if let own = asked.first(where: { $0.turn.id == turn.id }), own.rank < 2, seen.insert(opening(own.text)).inserted {
                items.append(own.text)
            }
            items += (turn.plan?.done ?? []) + (turn.events ?? []).map(\.label)
        }
        // The lead itself never repeats in its own list.
        if let lead { items.removeAll { $0 == lead.text } }
        var list = unique(items)
        // The last reply ends a list that holds nothing but team messages, or fills an empty one.
        let reply = lastReply(block), title = titles.first?.first ?? ""
        list.removeAll { $0 == title }
        if !reply.isEmpty, reply != title, list.allSatisfy(CliTurnText.isTeamLine) { list.append(reply) }
        let doing = runs.first(where: { tone(row, $0) == .live })?.plan?.doing ?? ""
        let now = tone(row, block) == .live ? doing : ""
        return TimelineCard(titles: titles, items: list.count > 4 ? Array(list.prefix(3)) + ["还有 \(list.count - 3) 项"] : list, now: now, wait: wait)
    }

    /// Clock time in China, where Core keeps its days.
    public static func hm(_ ts: Int) -> String {
        let minutes = ((ts + 8 * 3_600_000) / 60_000) % 1440
        return String(format: "%02d:%02d", minutes / 60, minutes % 60)
    }
    public static func duration(_ ms: Int) -> String {
        let minutes = max(1, Int((Double(ms) / 60_000).rounded()))
        if minutes < 60 { return "\(minutes) 分钟" }
        return minutes % 60 == 0 ? "\(minutes / 60) 小时" : "\(minutes / 60) 小时 \(minutes % 60) 分"
    }
    private static func clip(_ text: String, _ count: Int) -> String { text.count > count ? String(text.prefix(count)) + "…" : text }
    /// The hover text of a bar or card: when, how long, then each turn on a line (routine pings left out).
    public static func describe(_ row: TimelineRowFacts, _ block: TimelineBlock, time: String) -> String {
        let runs = block.turns.filter { $0.kind == "run" }.count
        var lines = ["\(time) · \(duration(block.end - block.start))\(runs > 1 ? " · \(runs) 轮" : "")"]
        if runs > 0, !row.hasLedger { lines.append("这台电脑的客户端只记录活动时段") }
        let turns: [String] = block.turns.compactMap { turn -> String? in
            if turn.kind == "wait" {
                var ask = sentence(turn.prompt)
                if ask.isEmpty, turn.outcome == "open" { ask = sentence(row.waitingFor) }
                return "\(hm(turn.s)) 等你：\(clip(ask.isEmpty ? "处理请求" : ask, 34))"
            }
            guard row.hasLedger else { return nil }
            var own = said(row, turn).text
            if own.isEmpty { own = sentence(CliTurnText.reply(turn.reply ?? "")) }
            return own.isEmpty || CliTurnText.routine.contains(own) ? nil : "\(hm(turn.s)) \(clip(own, 34))"
        }
        lines += turns.count > 8 ? Array(turns.prefix(7)) + ["还有 \(turns.count - 7) 轮"] : turns
        let events = block.turns.flatMap { turn in (turn.events ?? []).map { "\(hm($0.ts)) \($0.label)" } }
        if !events.isEmpty { lines.append(events.suffix(4).joined(separator: " · ")) }
        return lines.joined(separator: "\n")
    }

    public struct Arranged: Sendable {
        public let row: CliTimeline.Row
        public let title: String
        public let depth: Int
    }
    /// Waiting sessions first, then running ones, each by latest activity; a lead keeps its workers right under it
    /// and moves with the most urgent of them. Titles and nesting follow the session list through `name`.
    public static func arrange(_ rows: [CliTimeline.Row], name: (CliSessionKey) -> (title: String, parent: CliSessionKey?)?) -> [Arranged] {
        let keys = Set(rows.map(\.key))
        var titles: [CliSessionKey: String] = [:]
        var parent: [CliSessionKey: CliSessionKey] = [:]
        for row in rows {
            let named = name(row.key)
            if let title = named?.title, !title.isEmpty { titles[row.key] = title }
            else { let cleaned = CliTurnText.request(row.title); titles[row.key] = cleaned.isEmpty ? row.title : cleaned }
            if let p = named?.parent, p != row.key, keys.contains(p) { parent[row.key] = p }
        }
        // A loop would hide every session in it: cut it where it closes.
        for row in rows {
            var seen: Set<CliSessionKey> = [row.key]
            var next = parent[row.key]
            while let p = next {
                if seen.contains(p) { parent[row.key] = nil; break }
                seen.insert(p)
                next = parent[p]
            }
        }
        var children: [CliSessionKey: [CliTimeline.Row]] = [:]
        var roots: [CliTimeline.Row] = []
        for row in rows {
            if let p = parent[row.key] { children[p, default: []].append(row) } else { roots.append(row) }
        }
        func rank(_ row: CliTimeline.Row) -> Int { row.state == .waiting ? 0 : row.state == .running ? 1 : 2 }
        func latest(_ row: CliTimeline.Row) -> Int { (row.turns ?? []).map(\.e).max() ?? 0 }
        var weights: [CliSessionKey: (rank: Int, latest: Int)] = [:]
        func weigh(_ row: CliTimeline.Row) -> (rank: Int, latest: Int) {
            if let known = weights[row.key] { return known }
            var own = (rank: rank(row), latest: latest(row))
            for child in children[row.key] ?? [] {
                let w = weigh(child)
                own = (min(own.rank, w.rank), max(own.latest, w.latest))
            }
            weights[row.key] = own
            return own
        }
        func order(_ list: [CliTimeline.Row]) -> [CliTimeline.Row] {
            list.sorted { a, b in
                let wa = weigh(a), wb = weigh(b)
                return wa.rank != wb.rank ? wa.rank < wb.rank : wa.latest > wb.latest
            }
        }
        var out: [Arranged] = []
        func visit(_ row: CliTimeline.Row, _ depth: Int) {
            out.append(Arranged(row: row, title: titles[row.key] ?? row.title, depth: depth))
            for child in order(children[row.key] ?? []) { visit(child, min(depth + 1, 3)) }
        }
        for root in order(roots) { visit(root, 0) }
        return out
    }
}
