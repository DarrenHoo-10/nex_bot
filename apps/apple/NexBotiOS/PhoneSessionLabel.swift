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
                case .permission:
                    if request.isMessageConfirmation { return preview(request.permissionPreview) ?? CliRequest.messageConfirmationTitle }
                    return "请求操作权限"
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
            if AgentSessionLayout.isPhone,
               let inboxLine = nav?.inbox.line(for: "agent:" + session.key) {
                return inboxLine
            }
            return model.waitingLine(for: session.key)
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

    /// Layout D ("最近") main session row shared by iPhone and iPad.
    /// Uses cached `title` from `directory()`, `CliSessionOverview.resolveLayoutDBrief` for brief copy,
    /// `OverviewTrailingFlowLayout` for non-overlapping bottom-right child count & time, and skips
    /// transcript snapshot reading whenever `session.brief` / `resolvedBrief` is available.
    struct PhoneOverviewRow: View {
        @Environment(Navigation.self) private var nav: Navigation?
        @Environment(\.dynamicTypeSize) private var typeSize
        @Environment(\.accessibilityReduceMotion) private var reduceMotion
        @Environment(\.overviewRowWidth) private var rowWidth
        @ScaledMetric(relativeTo: .body) private var scale: CGFloat = 1

        let model: CliAgentsModel
        let session: CliSession
        let title: String
        let groupName: String?
        let variant: OverviewRowVariant
        let muted: Bool
        let showProjectName: Bool
        let allowRepoFallback: Bool
        let showDevice: Bool
        let asked: Int
        let hasChildren: Bool
        let childCount: Int
        let folded: Bool
        let autoOpen: Bool
        let childWaiting: Bool
        let branchWaitingLine: String?
        let selected: Bool
        let snippet: String?
        let accountName: String?
        let sessionsByKey: [CliSessionKey: CliSession]
        let pending: [CliSessionKey: Int]
        let onSelect: () -> Void
        let onToggleBranch: () -> Void

        private struct FallbackStamp {
            let view: String?
            let title: String
            let tailCount: Int
            let lastId: String?
        }

        @MainActor private final class FallbackCache {
            var stamp: FallbackStamp?
        }

        @State private var fallbackBrief: String?
        @State private var fallbackCache = FallbackCache()

        private func pendingLine(hasChildWaiting: Bool) -> String? {
            if AgentSessionLayout.isPhone,
               let inboxLine = nav?.inbox.line(for: "agent:" + session.key),
               let clean = CliSessionOverview.safeSidebarSummary(inboxLine) {
                return clean
            }
            if let direct = model.waitingLine(for: session.key) {
                return direct
            }
            if hasChildWaiting {
                return branchWaitingLine
            }
            return nil
        }

        private func readFallbackSnapshot(needed: Bool) {
            guard needed else {
                if fallbackBrief != nil { fallbackBrief = nil }
                fallbackCache.stamp = nil
                return
            }
            guard let snapshot = model.transcripts[session.key], !snapshot.items.isEmpty else {
                fallbackCache.stamp = nil
                if fallbackBrief != nil { fallbackBrief = nil }
                return
            }
            let tail = snapshot.items.suffix(16)
            let lastId = tail.last?.id
            if let stamp = fallbackCache.stamp,
               stamp.view == snapshot.view,
               stamp.title == title,
               stamp.tailCount == tail.count,
               stamp.lastId == lastId {
                return
            }
            var next: String?
            for item in tail.reversed() {
                switch item.kind {
                case .assistant:
                    guard item.replyPhase == "final" || (item.replyPhase == nil && snapshot.view == "conversation") else { continue }
                case .user:
                    guard !item.queued || item.queuedByUser == true else { continue }
                    if item.text.isEmpty && !item.images.isEmpty {
                        next = "图片消息"
                    }
                default:
                    continue
                }
                if next != nil { break }
                if let candidate = CliSessionOverview.safeSidebarSummary(item.text), candidate != title {
                    next = candidate
                    break
                }
            }
            fallbackCache.stamp = FallbackStamp(
                view: snapshot.view,
                title: title,
                tailCount: tail.count,
                lastId: lastId
            )
            if fallbackBrief != next { fallbackBrief = next }
        }

        private func statusTextForVoiceOver(
            brief: LayoutDBrief?,
            progress: OverviewRowProgress,
            waiting: Bool,
            isError: Bool,
            waitingLine: String?
        ) -> String? {
            if let waitingLine, !waitingLine.isEmpty { return "等你处理，\(waitingLine)" }
            if waiting { return progress.statusLabel ?? "等你处理" }
            if isError || brief?.kind == .error { return "出错" }
            if brief?.kind == .open { return "没做完" }
            if let label = progress.statusLabel, !label.isEmpty {
                if let text = progress.text, !text.isEmpty { return "\(label)，\(text)" }
                return label
            }
            if progress.showDoneDot { return "有新结果" }
            return nil
        }

        @ViewBuilder
        private func trailingMeta(
            timeText: String,
            hasChildWaiting: Bool,
            inlineDevice: String? = nil
        ) -> some View {
            let metaFont = Theme.font(12 * min(scale, 1.35))
            let maxInlineDeviceWidth = OverviewTrailingMetaMetrics.phoneMaxInlineDeviceWidth(scale: scale)
            HStack(spacing: 6) {
                if let inlineDevice, !inlineDevice.isEmpty {
                    Text(verbatim: inlineDevice)
                        .font(metaFont)
                        .foregroundStyle(Theme.muted.opacity(0.8))
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .frame(maxWidth: maxInlineDeviceWidth, alignment: .trailing)
                        .allowsHitTesting(false)
                }
                if hasChildren {
                    Button(action: onToggleBranch) {
                        HStack(spacing: 3) {
                            Image(systemName: "arrow.triangle.branch")
                                .font(.system(size: min(11 * scale, 15), weight: .medium))
                            Text("\(childCount)")
                                .font(Theme.font(12 * min(scale, 1.35), weight: .medium))
                                .monospacedDigit()
                        }
                        .foregroundStyle(hasChildWaiting ? Theme.approval : Theme.muted)
                        .padding(.horizontal, 4)
                        .contentShape(OverviewBranchHitShape())
                    }
                    .buttonStyle(.plain)
                    .disabled(autoOpen)
                }
                if !timeText.isEmpty {
                    Text(verbatim: timeText)
                        .font(metaFont)
                        .monospacedDigit()
                        .foregroundStyle(Theme.muted.opacity(0.85))
                        .lineLimit(1)
                        .fixedSize()
                        .allowsHitTesting(false)
                }
            }
            .fixedSize()
        }

        var body: some View {
            let attentionView = model.attention(for: session.key)
            let shown = CliSessions.asked(session, pending: asked)
            let baseTone = model.teamIndex.directoryTone(for: shown)
            let waiting = asked > 0 || baseTone == .waiting
            let effectiveTone: CliTone = waiting ? .waiting : baseTone
            let activeRun = model.teamIndex.activeRunByLead[session.key]
            let teamCounts: (working: Int, waiting: Int)? = activeRun.map { _ in
                model.teamIndex.activeWorkingWorkers(for: session.key, sessionsByKey: sessionsByKey, pending: pending)
            }
            let teamWorkers: [CliTeamWorkerView]? = (variant == .now)
                ? activeRun?.workers.filter(\.isVisible)
                : nil
            let hasChildWaiting = childWaiting || (teamCounts?.waiting ?? 0) > 0
            let inboxWaiting = pendingLine(hasChildWaiting: hasChildWaiting)

            let progress = AgentOverviewHelpers.resolveProgress(
                session: session,
                title: title,
                tone: effectiveTone,
                waiting: waiting,
                asked: asked,
                waitingLine: inboxWaiting,
                hasChildWaiting: hasChildWaiting,
                attention: attentionView,
                activeRun: activeRun,
                teamCounts: teamCounts
            )

            let resolvedBrief: LayoutDBrief? = variant == .compact
                ? nil
                : CliSessionOverview.resolveLayoutDBrief(
                    session: session,
                    title: title,
                    progressText: variant == .now ? progress.text : nil,
                    attentionError: attentionView?.error,
                    attentionPhase: attentionView?.phase,
                    teamWorkers: teamWorkers,
                    sessionsByKey: variant == .now ? sessionsByKey : nil,
                    pending: variant == .now ? pending : nil
                )
            let needsTranscriptFallback = variant != .compact && session.brief == nil && resolvedBrief == nil
            let displayBrief: LayoutDBrief? = resolvedBrief
                ?? (needsTranscriptFallback ? fallbackBrief.map { LayoutDBrief(text: $0, kind: .done) } : nil)

            let isError = attentionView?.phase == .error || displayBrief?.kind == .error
            let timeText = session.lastActivityAt > 1_000_000_000_000
                ? CliBoard.relativeTime(session.lastActivityAt, now: model.now)
                : ""
            let device = model.device(session.deviceId)
            let projectTag: String? = (variant == .now || showProjectName)
                ? CliSessionOverview.fallbackProjectName(for: session, allowRepoFallback: allowRepoFallback)
                : nil
            let deviceTag: String? = {
                if showDevice {
                    let name = model.deviceDisplayName(for: session.deviceId)
                    if let device {
                        return device.online ? name : "\(name) · \(device.wakeable ? "休眠" : "离线")"
                    }
                    return session.online ? name : "\(name) · 离线"
                }
                if !session.online {
                    return device?.wakeable == true ? "休眠" : "离线"
                }
                return nil
            }()
            let placeFooter = [projectTag, deviceTag].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")

            let isA11y = typeSize.isAccessibilitySize
            let titleSize: CGFloat = (variant == .compact ? 14 : 15) * scale
            let briefSize: CGFloat = 13 * scale
            let iconSize: CGFloat = min(22 * scale, 30)
            let titleWeight: Font.Weight = variant == .compact || muted ? .regular : .medium
            let titleColor: Color = variant == .compact
                ? Theme.muted
                : (muted ? Theme.ink.opacity(0.74) : Theme.ink)
            let titleLines = variant == .compact ? (isA11y ? 2 : 1) : (isA11y ? 3 : 2)
            let briefLines = isA11y ? 3 : 2
            let dotHalo: Color = selected
                ? Theme.selectedRow
                : (variant == .now ? Theme.wash : (AgentSessionLayout.isPhone ? Theme.nexAgentCanvas : Theme.sidebar))
            let hasTailMeta = hasChildren || !timeText.isEmpty
            let showUnreadDot = variant != .now && progress.showDoneDot && !isError
            // Row horizontal padding (8 * 2) + engine icon (iconSize) + HStack spacing (9).
            let textColumnWidth = max(0, rowWidth - 16 - iconSize - 9)

            let a11yProject = groupName ?? projectTag
            let a11yStatus = statusTextForVoiceOver(
                brief: displayBrief,
                progress: progress,
                waiting: waiting,
                isError: isError,
                waitingLine: inboxWaiting
            )
            let a11yBrief: String? = {
                guard let text = displayBrief?.text, !text.isEmpty else { return nil }
                if a11yStatus == "出错" && (text == "出错了" || text == "出错") { return nil }
                return text
            }()
            let a11yParts: [String] = [
                a11yProject,
                title,
                a11yStatus,
                a11yBrief,
                hasChildren ? "\(childCount) 个子会话" : nil,
                timeText.isEmpty ? nil : timeText,
            ].compactMap { $0 }.filter { !$0.isEmpty }
            let rowShape = RoundedRectangle(cornerRadius: 10, style: .continuous)
            let branchToggleA11yLabel = (folded ? "展开 \(childCount) 个子会话" : "收起 \(childCount) 个子会话")
                + (hasChildWaiting ? "，有待处理" : "")

            let iconTone: CliTone = (AgentSessionLayout.isPhone && progress.tone == .waiting && effectiveTone != .waiting)
                ? .waiting
                : effectiveTone
            HStack(alignment: .top, spacing: 9) {
                AgentEngineIcon(
                    engine: session.engine,
                    tone: iconTone,
                    size: iconSize,
                    failed: isError,
                    showStatusDot: isError || iconTone == .running || iconTone == .waiting,
                    dotHalo: dotHalo
                )
                .padding(.top, variant == .compact && placeFooter.isEmpty ? 1 : 2)
                .allowsHitTesting(false)

                VStack(alignment: .leading, spacing: 3) {
                    if variant == .compact {
                        if !placeFooter.isEmpty {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: titleLines,
                                showUnreadDot: showUnreadDot
                            )
                            footerRow(
                                left: placeFooter,
                                timeText: timeText,
                                hasChildWaiting: hasChildWaiting,
                                forceStack: isA11y
                            )
                        } else if hasTailMeta {
                            OverviewTrailingFlowLayout(
                                text: title,
                                fontSize: titleSize,
                                fontWeight: titleWeight,
                                maxLines: titleLines,
                                prefixWidth: showUnreadDot ? 12 : 0,
                                forceStack: isA11y
                            ) {
                                titleHeader(
                                    titleColor: titleColor,
                                    titleSize: titleSize,
                                    titleWeight: titleWeight,
                                    lineLimit: titleLines,
                                    showUnreadDot: showUnreadDot
                                )
                                trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                            }
                        } else {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: titleLines,
                                showUnreadDot: showUnreadDot
                            )
                        }
                    } else if variant == .now {
                        titleHeader(
                            titleColor: titleColor,
                            titleSize: titleSize,
                            titleWeight: titleWeight,
                            lineLimit: titleLines,
                            showUnreadDot: false
                        )
                        if progress.hasVisibleProgress {
                            OverviewProgressText(progress: progress, fontSize: briefSize, lineLimit: briefLines)
                                .allowsHitTesting(false)
                        }

                        if !placeFooter.isEmpty {
                            if let displayBrief {
                                OverviewBriefText(
                                    brief: displayBrief,
                                    fontSize: briefSize,
                                    availableWidth: textColumnWidth,
                                    lineLimit: briefLines
                                )
                                .allowsHitTesting(false)
                            }
                            footerRow(
                                left: placeFooter,
                                timeText: timeText,
                                hasChildWaiting: hasChildWaiting,
                                forceStack: isA11y
                            )
                        } else if let displayBrief, hasTailMeta {
                            let metaWidth = OverviewTrailingMetaMetrics.phoneWidth(
                                inlineDevice: nil,
                                hasChildren: hasChildren,
                                childCount: childCount,
                                timeText: timeText,
                                scale: scale
                            )
                            OverviewBriefWithTrailingMeta(
                                brief: displayBrief,
                                fontSize: briefSize,
                                availableWidth: textColumnWidth,
                                trailingWidth: metaWidth,
                                maxLines: briefLines,
                                forceStack: isA11y
                            ) {
                                trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                            }
                        } else if let displayBrief {
                            OverviewBriefText(
                                brief: displayBrief,
                                fontSize: briefSize,
                                availableWidth: textColumnWidth,
                                lineLimit: briefLines
                            )
                            .allowsHitTesting(false)
                        } else if hasTailMeta {
                            HStack {
                                Spacer(minLength: 0)
                                trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                            }
                        }
                    } else {
                        // .default variant (project group primary / duplicate-title overflow / Other)
                        if let projectTag, !projectTag.isEmpty {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: titleLines,
                                showUnreadDot: showUnreadDot && displayBrief == nil
                            )
                            if let inboxWaiting, !inboxWaiting.isEmpty {
                                Text(verbatim: inboxWaiting)
                                    .font(Theme.font(briefSize, weight: .medium))
                                    .foregroundStyle(Theme.approval)
                                    .lineLimit(briefLines)
                                    .fixedSize(horizontal: false, vertical: true)
                                    .allowsHitTesting(false)
                            }
                            if let displayBrief {
                                OverviewBriefText(
                                    brief: displayBrief,
                                    fontSize: briefSize,
                                    showUnreadDot: showUnreadDot,
                                    availableWidth: textColumnWidth,
                                    lineLimit: briefLines
                                )
                                .allowsHitTesting(false)
                            }
                            footerRow(
                                left: placeFooter,
                                timeText: timeText,
                                hasChildWaiting: hasChildWaiting,
                                forceStack: isA11y
                            )
                        } else if let displayBrief {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: titleLines,
                                showUnreadDot: false
                            )
                            if let inboxWaiting, !inboxWaiting.isEmpty {
                                Text(verbatim: inboxWaiting)
                                    .font(Theme.font(briefSize, weight: .medium))
                                    .foregroundStyle(Theme.approval)
                                    .lineLimit(briefLines)
                                    .fixedSize(horizontal: false, vertical: true)
                                    .allowsHitTesting(false)
                            }
                            if hasTailMeta || deviceTag != nil {
                                let metaWidth = OverviewTrailingMetaMetrics.phoneWidth(
                                    inlineDevice: deviceTag,
                                    hasChildren: hasChildren,
                                    childCount: childCount,
                                    timeText: timeText,
                                    scale: scale
                                )
                                OverviewBriefWithTrailingMeta(
                                    brief: displayBrief,
                                    fontSize: briefSize,
                                    availableWidth: textColumnWidth,
                                    trailingWidth: metaWidth,
                                    showUnreadDot: showUnreadDot,
                                    maxLines: briefLines,
                                    forceStack: isA11y
                                ) {
                                    trailingMeta(
                                        timeText: timeText,
                                        hasChildWaiting: hasChildWaiting,
                                        inlineDevice: deviceTag
                                    )
                                }
                            } else {
                                OverviewBriefText(
                                    brief: displayBrief,
                                    fontSize: briefSize,
                                    showUnreadDot: showUnreadDot,
                                    availableWidth: textColumnWidth,
                                    lineLimit: briefLines
                                )
                                .allowsHitTesting(false)
                            }
                        } else if let inboxWaiting, !inboxWaiting.isEmpty {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: titleLines,
                                showUnreadDot: showUnreadDot
                            )
                            if hasTailMeta || deviceTag != nil {
                                OverviewTrailingFlowLayout(
                                    text: inboxWaiting,
                                    fontSize: briefSize,
                                    fontWeight: .medium,
                                    maxLines: briefLines,
                                    forceStack: isA11y
                                ) {
                                    Text(verbatim: inboxWaiting)
                                        .font(Theme.font(briefSize, weight: .medium))
                                        .foregroundStyle(Theme.approval)
                                        .lineLimit(briefLines)
                                        .fixedSize(horizontal: false, vertical: true)
                                        .allowsHitTesting(false)
                                    trailingMeta(
                                        timeText: timeText,
                                        hasChildWaiting: hasChildWaiting,
                                        inlineDevice: deviceTag
                                    )
                                }
                            } else {
                                Text(verbatim: inboxWaiting)
                                    .font(Theme.font(briefSize, weight: .medium))
                                    .foregroundStyle(Theme.approval)
                                    .lineLimit(briefLines)
                                    .fixedSize(horizontal: false, vertical: true)
                                    .allowsHitTesting(false)
                            }
                        } else if let deviceTag, !deviceTag.isEmpty {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: titleLines,
                                showUnreadDot: showUnreadDot
                            )
                            footerRow(
                                left: deviceTag,
                                timeText: timeText,
                                hasChildWaiting: hasChildWaiting,
                                forceStack: isA11y
                            )
                        } else if hasTailMeta {
                            OverviewTrailingFlowLayout(
                                text: title,
                                fontSize: titleSize,
                                fontWeight: titleWeight,
                                maxLines: titleLines,
                                prefixWidth: showUnreadDot ? 12 : 0,
                                forceStack: isA11y
                            ) {
                                titleHeader(
                                    titleColor: titleColor,
                                    titleSize: titleSize,
                                    titleWeight: titleWeight,
                                    lineLimit: titleLines,
                                    showUnreadDot: showUnreadDot
                                )
                                trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                            }
                        } else {
                            titleHeader(
                                titleColor: titleColor,
                                titleSize: titleSize,
                                titleWeight: titleWeight,
                                lineLimit: titleLines,
                                showUnreadDot: showUnreadDot
                            )
                        }
                    }

                    if let snippet, !snippet.isEmpty {
                        Text(verbatim: snippet)
                            .font(Theme.font(12 * scale))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(2)
                            .fixedSize(horizontal: false, vertical: true)
                            .allowsHitTesting(false)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .accessibilityHidden(true)
            .multilineTextAlignment(.leading)
            .padding(.horizontal, 8)
            .padding(.vertical, variant == .compact ? 7 : 8)
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .background {
                let rowButton = Button(action: onSelect) {
                    rowShape.fill(Color.clear)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .contentShape(rowShape)
                }
                .buttonStyle(OverviewRowButtonStyle(
                    shape: rowShape,
                    selected: selected,
                    inNowCard: variant == .now,
                    reduceMotion: reduceMotion
                ))
                .accessibilityLabel(a11yParts.joined(separator: "，"))
                .accessibilityAddTraits(selected ? .isSelected : [])
                if hasChildren && !autoOpen {
                    rowButton.accessibilityAction(named: Text(branchToggleA11yLabel)) {
                        onToggleBranch()
                    }
                } else {
                    rowButton
                }
            }
            .privacySensitive()
            .onAppear { readFallbackSnapshot(needed: needsTranscriptFallback) }
            .onChange(of: session.lastActivityAt) { _, _ in readFallbackSnapshot(needed: needsTranscriptFallback) }
            .onChange(of: needsTranscriptFallback) { _, needed in readFallbackSnapshot(needed: needed) }
        }

        @ViewBuilder
        private func titleHeader(
            titleColor: Color,
            titleSize: CGFloat,
            titleWeight: Font.Weight,
            lineLimit: Int,
            showUnreadDot: Bool
        ) -> some View {
            HStack(alignment: .firstTextBaseline, spacing: 5) {
                if showUnreadDot {
                    AgentResultDot()
                        .padding(.trailing, 1)
                }
                Text(verbatim: title)
                    .font(Theme.font(titleSize, weight: titleWeight))
                    .foregroundStyle(titleColor)
                    .lineLimit(lineLimit)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if let accountName, !accountName.isEmpty {
                    Text(verbatim: accountName)
                        .font(Theme.font(11 * min(scale, 1.25)))
                        .foregroundStyle(Theme.muted)
                        .padding(.horizontal, 5)
                        .padding(.vertical, 1)
                        .background(Theme.inset, in: RoundedRectangle(cornerRadius: 4, style: .continuous))
                        .lineLimit(1)
                        .fixedSize()
                }
            }
            .allowsHitTesting(false)
        }

        @ViewBuilder
        private func footerRow(
            left: String,
            timeText: String,
            hasChildWaiting: Bool,
            forceStack: Bool
        ) -> some View {
            if forceStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: left)
                        .font(Theme.font(12 * min(scale, 1.35)))
                        .foregroundStyle(Theme.muted.opacity(0.82))
                        .lineLimit(2)
                        .allowsHitTesting(false)
                    if hasChildren || !timeText.isEmpty {
                        HStack {
                            Spacer(minLength: 0)
                            trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                        }
                    }
                }
            } else {
                HStack(alignment: .center, spacing: 6) {
                    Text(verbatim: left)
                        .font(Theme.font(12 * min(scale, 1.35)))
                        .foregroundStyle(Theme.muted.opacity(0.82))
                        .lineLimit(1)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .allowsHitTesting(false)
                    if hasChildren || !timeText.isEmpty {
                        trailingMeta(timeText: timeText, hasChildWaiting: hasChildWaiting)
                    }
                }
            }
        }
    }

    private struct OverviewBranchHitShape: Shape {
        func path(in rect: CGRect) -> Path {
            Path(rect.insetBy(dx: -4, dy: -6))
        }
    }

    private struct OverviewRowButtonStyle: ButtonStyle {
        let shape: RoundedRectangle
        let selected: Bool
        let inNowCard: Bool
        let reduceMotion: Bool

        func makeBody(configuration: Configuration) -> some View {
            configuration.label
                .background {
                    if selected {
                        shape.fill(Theme.selectedRow)
                            .overlay(shape.strokeBorder(inNowCard ? Theme.borderStrong : Theme.border, lineWidth: 1))
                    } else if configuration.isPressed {
                        shape.fill(inNowCard ? Theme.selectedRow.opacity(0.75) : Theme.wash)
                    }
                }
                .animation(reduceMotion ? nil : .easeOut(duration: 0.12), value: configuration.isPressed)
        }
    }
}
