import Foundation

public struct CliTimeline: Decodable, Sendable {
    public enum Level: String, Decodable, Sendable { case hours, days }
    public let level: Level
    public let now: Int
    public let days: [String]?
    public let sessions: [Row]

    public struct Row: Decodable, Sendable, Identifiable {
        public var id: String { key }
        public let key: CliSessionKey
        public let title: String
        public let state: CliSessionState
        public let online: Bool?
        public let hasLedger: Bool?
        public let waitingFor: String?
        public let days: [Day]?
        public let turns: [Turn]?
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
                if let boundary = trimmed.firstIndex(where: { "。！？!?\n.".contains($0) }) {
                    options.append(String(trimmed[...boundary]).trimmingCharacters(in: .whitespacesAndNewlines))
                } else { options.append(trimmed) }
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
