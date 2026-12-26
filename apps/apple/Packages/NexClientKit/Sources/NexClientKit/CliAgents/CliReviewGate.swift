import Foundation

public struct CliReviewIssue: Sendable, Hashable, Decodable {
    public let severity: String
    public let issue: String
    public var severe: Bool { ["p0", "p1", "critical", "high"].contains(severity.lowercased()) }
}

/// How a review gate reads to a person, matching `src/personal/review-phase.ts`. The writer and the reviewer of a pair
/// carry the same phase, so what it means depends on which of the two is asked.
public struct CliReviewGate: Sendable, Hashable {
    public let isReviewer: Bool
    public let phase: String
    public let round, rounds: Int
    public let issues: [CliReviewIssue]

    /// Core gives the reviewer it starts for a gate exactly the role 审查.
    public init?(role: String?, phase: String?, round: Int?, rounds: Int?, issues: [CliReviewIssue]?) {
        guard let phase else { return nil }
        isReviewer = role == "审查"
        self.phase = phase
        self.round = round ?? 0
        self.rounds = rounds ?? round ?? 0
        self.issues = issues ?? []
    }

    /// Nil when the plain working state already says it.
    public var state: (label: String, tone: BotCollaboration.Tone)? {
        switch (isReviewer, phase) {
        case (true, "waiting"), (true, "implementing"): ("待审查", .idle)
        case (true, "reviewing"): ("审查中 \(round)/\(rounds)", .running)
        case (true, "fixing"): (issues.isEmpty ? "等修改" : "\(issues.count) 个问题", .idle)
        case (true, "needs_decision"): (issues.isEmpty ? "没审成" : "\(issues.count) 个问题", .idle)
        case (true, "accepted"): ("已通过", .done)
        case (false, "reviewing"): ("等审查结果", .idle)
        case (false, "fixing"): ("第 \(round) 次修改", .running)
        case (false, "needs_decision"): ("等把关裁决", .idle)
        case (false, "accepted"): (round > 0 ? "审查通过" : "已完成", .done)
        default: nil
        }
    }

    public var openIssues: [CliReviewIssue] { isReviewer && (phase == "fixing" || phase == "needs_decision") ? issues : [] }
}
