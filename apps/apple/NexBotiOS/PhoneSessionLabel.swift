import SwiftUI
import NexClientKit

extension AgentSessionList {
    struct PhoneSessionLabel: View {
        @Environment(Navigation.self) private var nav: Navigation?
        struct Identity: Hashable {
            let owner: ObjectIdentifier
            let key: CliSessionKey
            let account: String?
        }

        let model: CliAgentsModel
        let session: CliSession
        let title: String
        let status: PhoneStatus
        let workerName: String?
        let tone: CliTone
        let metadata: String
        let snippet: String?
        let asked: Int
        let history: Bool
        let depth: Int
        let selected: Bool
        let hasChildren: Bool
        private struct SnapshotItemStamp {
            let id: String
            let kind: CliItemKind
            let replyPhase: String?
            let queued: Bool
            let queuedByUser: Bool?
            let hasImages: Bool
            let sample: String
        }

        private struct SnapshotStamp {
            let view: String?
            let title: String
            let statusText: String
            let inspected: [SnapshotItemStamp]
            let foundMatch: Bool
            let tailCount: Int
        }

        /// Non-observable so recording an unchanged snapshot stamp never invalidates the row.
        @MainActor private final class SnapshotCache {
            var stamp: SnapshotStamp?
        }

        @Environment(\.dynamicTypeSize) private var typeSize
        @ScaledMetric(relativeTo: .body) private var iconSize: CGFloat = 34
        @State private var recent: String?
        @State private var snapshotCache = SnapshotCache()

        // Exclude pasted blocks, media tickets and possible credentials before cleaning Markdown.
        private static let privateText = try! NSRegularExpression(
            pattern: #"(?i)\x60{3}|<[^>]+>|://|/api/|[?&]\w+=|[A-Za-z0-9_+/=-]{28,}|(?:authorization|bearer|cookie|password|passwd|secret|token|api[_ -]?key|private[_ -]?key)\b|密码|口令|令牌|密钥|验证码|私钥|凭据|凭证"#)

        private func preview(_ raw: String?) -> String? {
            guard let raw else { return nil }
            let sample = String(raw.prefix(360)).trimmingCharacters(in: .whitespacesAndNewlines)
            guard !sample.isEmpty, !sample.hasPrefix("[NexAgent"), !sample.hasPrefix("<"),
                  !sample.hasPrefix("$ "), !sample.hasPrefix("{"),
                  Self.privateText.firstMatch(in: sample, range: NSRange(sample.startIndex..., in: sample)) == nil,
                  !CliTranscript.isInterruptRecord(sample), !CliTranscript.isCommandRecord(sample) else { return nil }
            let text = AgentTimelineBuilder.cleanPreview(sample, maxChars: 96)
            return text.isEmpty || text == title || text == status.text ? nil : text
        }

        // Sample only on appearance or directory changes. Reading the observable transcript
        // dictionary in body would subscribe every visible row to every streaming delta.
        private func readSnapshot() {
            guard let snapshot = model.transcripts[session.key], !snapshot.items.isEmpty else {
                snapshotCache.stamp = nil
                if recent != nil { recent = nil }
                return
            }
            let tail = snapshot.items.suffix(16)
            if let sampled = snapshotCache.stamp,
               sampled.view == snapshot.view,
               sampled.title == title,
               sampled.statusText == status.text,
               sampled.foundMatch ? tail.count >= sampled.inspected.count : tail.count == sampled.tailCount {
                var matched = true
                for (item, stamp) in zip(tail.reversed(), sampled.inspected) {
                    let checkText = item.kind == .assistant || item.kind == .user
                    if item.id != stamp.id
                        || item.kind != stamp.kind
                        || item.replyPhase != stamp.replyPhase
                        || item.queued != stamp.queued
                        || item.queuedByUser != stamp.queuedByUser
                        || item.images.isEmpty == stamp.hasImages
                        || (checkText && item.text.prefix(360) != stamp.sample[...]) {
                        matched = false
                        break
                    }
                }
                if matched { return }
            }
            var inspected: [SnapshotItemStamp] = []
            var next: String?
            var foundMatch = false
            for item in tail.reversed() {
                let isMessage = item.kind == .assistant || item.kind == .user
                inspected.append(SnapshotItemStamp(
                    id: item.id,
                    kind: item.kind,
                    replyPhase: item.replyPhase,
                    queued: item.queued,
                    queuedByUser: item.queuedByUser,
                    hasImages: !item.images.isEmpty,
                    sample: isMessage ? String(item.text.prefix(360)) : ""
                ))
                switch item.kind {
                case .assistant:
                    guard item.replyPhase == "final" || (item.replyPhase == nil && snapshot.view == "conversation") else { continue }
                case .user:
                    guard !item.queued || item.queuedByUser == true else { continue }
                    if item.text.isEmpty && !item.images.isEmpty {
                        next = "图片消息"
                        foundMatch = true
                    }
                default: continue
                }
                if foundMatch { break }
                if let line = preview(item.text) {
                    next = line
                    foundMatch = true
                    break
                }
            }
            snapshotCache.stamp = SnapshotStamp(
                view: snapshot.view,
                title: title,
                statusText: status.text,
                inspected: inspected,
                foundMatch: foundMatch,
                tailCount: tail.count
            )
            if recent != next { recent = next }
        }

        private var detail: String? {
            if let snippet, !snippet.isEmpty {
                let sample = String(snippet.prefix(360))
                return Self.privateText.firstMatch(in: sample, range: NSRange(sample.startIndex..., in: sample)) == nil
                    ? sample : "正文匹配"
            }
            if !AgentSessionLayout.isPhone, asked > 0, let request = model.requests.pending(session.key, now: model.now).last?.view {
                switch request.kind {
                case .question: return preview(request.questions?.first?.question) ?? preview(request.summary) ?? "等待回答"
                case .permission: return "请求操作权限"
                case .secretFill, .secretReveal: return "需要安全确认"
                }
            }
            let dispatch = model.attention(for: session.key)?.dispatch
            if dispatch?.status == .needsUser, let question = preview(dispatch?.question) { return question }
            if tone == .waiting, let reason = preview(session.waitingFor) { return reason }
            if let recent, recent != title { return recent }
            if let task = preview(dispatch?.title) { return task }
            return metadata.isEmpty ? preview(session.model) : nil
        }

        private var pendingLine: String? {
            guard AgentSessionLayout.isPhone, session.online, !model.isArchived(session), !model.isDeleted(session) else { return nil }
            let cards = model.cards(session.key).filter { model.cardState($0) == .pending }
            for card in cards.sorted(by: { $0.view.createdAt < $1.view.createdAt }) {
                let item = WaitingItem(card.view)
                if nav?.inbox.isDeferred(item) != true { return item.line }
            }
            guard let view = model.attention(for: session.key),
                  let item = WaitingItem(view, waitingSession: cards.isEmpty ? session : nil),
                  nav?.inbox.isDeferred(item) != true else { return nil }
            return item.line
        }

        private var avatar: some View {
            let running = AgentSessionLayout.isPhone && tone == .running
            let size = depth > 0 ? min(iconSize * 0.62, 28) : AgentSessionLayout.isPhone ? 38 : min(iconSize, 36)
            return AgentEngineIcon(engine: session.engine, tone: tone, size: size, showStatusDot: running, dotHalo: Theme.sidebar)
                .overlay(alignment: .bottomTrailing) {
                    if status.marked && !running {
                        Circle().fill(status.color).frame(width: depth > 0 ? 8 : 10, height: depth > 0 ? 8 : 10)
                            .overlay(Circle().stroke(selected ? Theme.selectedRow : Theme.sidebar, lineWidth: 2))
                            .offset(x: 2, y: 2)
                    }
                }
                .accessibilityHidden(true)
        }

        private func previewLine(_ text: String) -> some View {
            Text(verbatim: text).font(typeSize >= .xxLarge ? .subheadline : Theme.font(12.5)).foregroundStyle(Theme.muted)
                .lineLimit(typeSize.isAccessibilitySize || snippet != nil ? 2 : 1)
        }

        var body: some View {
            let large = typeSize >= .xxLarge
            let top = large ? AnyLayout(VStackLayout(alignment: .leading, spacing: 3))
                            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 6))
            let time = CliBoard.relativeTime(session.lastActivityAt, now: model.now)
            let pending = pendingLine
            let line = pending ?? detail
            let child = depth > 0
            let inline = metadata.isEmpty && snippet == nil && !large
            HStack(alignment: .top, spacing: child ? 8 : 11) {
                avatar.padding(.top, child ? 1 : 3)
                if AgentSessionLayout.isPhone {
                    let summary = snippet == nil && !metadata.isEmpty ? metadata : line ?? ""
                    PhoneSessionSummary(title: title, time: child ? "" : time,
                                        line: pending ?? summary, waiting: pending != nil,
                                        history: history, children: hasChildren)
                } else {
                    VStack(alignment: .leading, spacing: 4) {
                        top {
                            Text(title).font(large ? .callout.weight(.medium) : Theme.font(14, weight: .medium))
                                .foregroundStyle(history ? Theme.muted : Theme.ink)
                                .lineLimit(large ? 3 : child ? 2 : 1)
                                .frame(minWidth: large ? 0 : 60, maxWidth: .infinity, alignment: .leading)
                            if !child && !time.isEmpty {
                                Text(time).font(.caption).monospacedDigit().foregroundStyle(Theme.muted)
                                    .lineLimit(1).minimumScaleFactor(0.85)
                            }
                        }
                        let showStatus = tone != .idle || status.marked || (line == nil && metadata.isEmpty)
                        let showMeta = !metadata.isEmpty
                        top {
                            if showStatus {
                                Text(status.text).font(.footnote.weight(.medium)).foregroundStyle(status.color)
                                    .lineLimit(large ? 2 : 1).layoutPriority(1)
                            }
                            if showStatus && showMeta && !large {
                                Text("·").font(large ? .footnote : Theme.font(12.5)).foregroundStyle(Theme.muted)
                            }
                            if showMeta {
                                Text(metadata).font(large ? .footnote : Theme.font(12.5)).foregroundStyle(Theme.muted)
                                    .lineLimit(large ? 2 : 1)
                            } else if inline, let line {
                                previewLine(line)
                            }
                        }
                        .padding(.trailing, hasChildren && (inline || line == nil) ? 48 : 0)
                        if !inline, let line, !child || tone == .waiting || snippet != nil || large {
                            previewLine(line)
                                .padding(.trailing, hasChildren ? 48 : 0)
                        }
                    }
                }
            }
            .multilineTextAlignment(.leading)
            .padding(.leading, child ? 4 : 10).padding(.vertical, child ? 7 : 11)
            .frame(maxWidth: .infinity, minHeight: child ? 48 : AgentSessionLayout.isPhone ? 60 : 64, alignment: .leading)
            .contentShape(Rectangle())
            .accessibilityElement(children: .ignore)
            .accessibilityLabel((workerName != nil ? "委派，" : child ? "第\(depth + 1)级，" : "")
                                + "\(title)，\(workerName ?? agentName(session.engine))，\(status.text)")
            .accessibilityValue([metadata, time, line ?? ""].filter { !$0.isEmpty }.joined(separator: "，"))
            .privacySensitive()
            .onAppear(perform: readSnapshot)
            .onChange(of: session.lastActivityAt) { _, _ in readSnapshot() }
            .onChange(of: status.text) { _, _ in readSnapshot() }
        }
    }
}
