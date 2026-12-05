import Foundation

public struct CliSessionSummary: Decodable, Sendable {
    public let goal: String
    public let done: [String]
    public let now: String
    public let next: String
    public let generatedAt: Int
    public var lines: [String] { [goal] + done.map { "• " + $0 } + ["当前：" + now] + (next.isEmpty ? [] : ["下一步：" + next]) }
}

public struct CliTimeline: Decodable, Sendable {
    public enum Level: String, Decodable, Sendable { case hours, days }
    public let level: Level
    public let now: Int
    public let supportsSummaries: Bool
    public let summaryModel: String?
    public let days: [String]?
    private let rows: LossyList<Row>
    public var sessions: [Row] { rows.values }
    private enum CodingKeys: String, CodingKey { case level, now, summaryModel, days, rows = "sessions" }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        level = try values.decode(Level.self, forKey: .level)
        now = try values.decode(Int.self, forKey: .now)
        supportsSummaries = values.contains(.summaryModel)
        summaryModel = try values.decodeIfPresent(String.self, forKey: .summaryModel)
        days = try values.decodeIfPresent([String].self, forKey: .days)
        rows = try values.decode(LossyList<Row>.self, forKey: .rows)
    }

    public struct Row: Decodable, Sendable, Identifiable {
        public var id: String { key }
        public let key: CliSessionKey
        public let summary: CliSessionSummary?
        public let title: String
        public let state: CliSessionState
        public let online: Bool?
        public let hasLedger: Bool?
        public let waitingFor: String?
        public let days: [Day]?
        public let turns: [Turn]?

        private enum CodingKeys: String, CodingKey { case key, title, summary, state, online, hasLedger, waitingFor, days, turns }
        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            summary = try? c.decode(CliSessionSummary.self, forKey: .summary)
            key = try c.decode(String.self, forKey: .key)
            title = try c.decode(String.self, forKey: .title)
            state = (try? c.decode(CliSessionState.self, forKey: .state)) ?? .idle
            online = try c.decodeIfPresent(Bool.self, forKey: .online)
            hasLedger = try c.decodeIfPresent(Bool.self, forKey: .hasLedger)
            waitingFor = try c.decodeIfPresent(String.self, forKey: .waitingFor)
            days = try c.decodeIfPresent([Day].self, forKey: .days)
            turns = try c.decodeIfPresent([Turn].self, forKey: .turns)
        }
    }
    public struct Day: Decodable, Sendable {
        public let date: String
        public let turns: Int
        public let activeMs: Int
    }
    public struct Turn: Decodable, Sendable, Identifiable {
        public let id: String
        public let s: Int
        public let e: Int
        public let kind: String
        public let outcome: String
        public let prompt: String?
        public let reply: String?
        public let plan: Plan?
        public let events: [Event]?

        public var candidates: [String] {
            let steps = plan?.done ?? []
            var options = [steps.joined(separator: "、")]
            if let first = steps.first, steps.count > 1 { options.append("\(first) 等 \(steps.count) 项") }
            options += steps
            for text in [prompt, reply].compactMap({ $0 }) {
                let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
                var sentence = trimmed[...]
                if let boundary = sentence.firstIndex(where: { $0 == "\r" || $0 == "\n" || $0 == "\r\n" || "。！？!?".contains($0) }) {
                    sentence = sentence[..<(sentence[boundary].isNewline ? boundary : sentence.index(after: boundary))]
                }
                if let dot = sentence.range(of: #"\.\s"#, options: .regularExpression) {
                    sentence = sentence[..<dot.lowerBound]
                }
                options.append(String(sentence))
            }
            var seen = Set<String>()
            return options.filter { !$0.isEmpty && seen.insert($0).inserted }
        }
        public var details: [String] {
            var values = (plan?.done ?? []) + (events ?? []).map(\.label)
            if outcome == "open", let doing = plan?.doing { values.append("正在：" + doing) }
            return values
        }
    }
    public struct Plan: Decodable, Sendable { public let done: [String]; public let doing: String? }
    public struct Event: Decodable, Sendable { public let ts: Int; public let kind: String; public let label: String }
}

extension CoreClient {
    public func timeline(from: Int, to: Int) async throws -> CliTimeline {
        try await get(Self.cliBase + "/timeline", query: [("from", String(from)), ("to", String(to))], timeout: 15)
    }
}
