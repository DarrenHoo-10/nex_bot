import SwiftUI
import Observation
import NexClientKit

/// Shared macOS and iOS sheet to preview and batch-archive or batch-restore historical
/// collaboration worker sessions (`POST /api/cli-agents/sessions/worker-history`).
/// Mirrors `src/personal/cli-agents/WorkerHistoryDialog.tsx`.
struct AgentWorkerHistorySheet: View {
    let client: CoreClient
    var onSessionsChanged: (@MainActor @Sendable () async -> Void)? = nil

    @Environment(\.dismiss) private var dismiss
    @Environment(\.locale) private var locale
    @State private var model = AgentWorkerHistoryModel()

    private var labels: CliWorkerHistoryLabels {
        CliWorkerHistoryLabels.forLocale(locale)
    }

    private var counts: (total: Int, unarchived: Int, archived: Int) {
        CliWorkerHistory.counts(in: model.items)
    }

    private var visibleItems: [CliWorkerHistoryItem] {
        CliWorkerHistory.filter(model.items, by: model.filter)
    }

    private var visibleSelected: [CliWorkerHistoryItem] {
        visibleItems.filter { model.selected.contains($0.key) }
    }

    private var selectedUnarchived: [CliWorkerHistoryItem] {
        visibleSelected.filter { !$0.archived }
    }

    private var selectedArchived: [CliWorkerHistoryItem] {
        visibleSelected.filter(\.archived)
    }

    private var allVisibleSelected: Bool {
        !visibleItems.isEmpty && visibleSelected.count == visibleItems.count
    }

    private var someVisibleSelected: Bool {
        !visibleSelected.isEmpty && visibleSelected.count < visibleItems.count
    }

    private var showFilterTabs: Bool {
        counts.total > 0 && counts.unarchived > 0 && counts.archived > 0
    }

    private var emptyMessage: String {
        if counts.total == 0 { return labels.empty }
        switch model.filter {
        case .all: return labels.empty
        case .unarchived: return labels.emptyUnarchived
        case .archived: return labels.emptyArchived
        }
    }

    private var archiveButtonTitle: String {
        let suffix = progressSuffix
        if model.mutating == .archive { return labels.archiving + suffix }
        return selectedUnarchived.isEmpty ? labels.archive : labels.archiveCount(selectedUnarchived.count)
    }

    private var restoreButtonTitle: String {
        let suffix = progressSuffix
        if model.mutating == .restore { return labels.restoring + suffix }
        return selectedArchived.isEmpty ? labels.restore : labels.restoreCount(selectedArchived.count)
    }

    private var progressSuffix: String {
        guard let progress = model.progress, progress.total > CliWorkerHistory.maxBatchSize else { return "" }
        return " (\(progress.done)/\(progress.total))"
    }

    private var summaryText: String {
        visibleSelected.isEmpty
            ? labels.totalCount(visibleItems.count)
            : labels.selectedCount(visibleSelected.count, total: visibleItems.count)
    }

    var body: some View {
        #if os(macOS)
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Text(labels.title)
                    .font(Theme.font(15, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                Spacer(minLength: 8)
                if model.busy || model.loading {
                    ProgressView().controlSize(.small)
                }
                Button {
                    model.loadPreview(client: client, labels: labels, reset: false)
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 12.5, weight: .medium))
                        .frame(width: 26, height: 26)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(Theme.nexAgentMuted)
                .disabled(model.busy || model.loading)
                .help(labels.refresh)
                .accessibilityLabel(labels.refresh)

                Button(labels.done) { dismiss() }
                    .disabled(model.busy)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)

            contentBody

            Divider().overlay(Theme.nexAgentBorder)

            HStack(spacing: 8) {
                Button {
                    runBatch(.archive)
                } label: {
                    Label(archiveButtonTitle, systemImage: "archivebox")
                }
                .disabled(model.busy || model.loading || selectedUnarchived.isEmpty)

                Button {
                    runBatch(.restore)
                } label: {
                    Label(restoreButtonTitle, systemImage: "arrow.uturn.backward")
                }
                .disabled(model.busy || model.loading || selectedArchived.isEmpty)

                Spacer()
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 11)
        }
        .frame(minWidth: 480, idealWidth: 520, minHeight: 400, idealHeight: 500)
        .background(Theme.nexAgentCanvas)
        .interactiveDismissDisabled(model.busy)
        .onAppear {
            model.loadPreview(client: client, labels: labels, reset: true)
        }
        .onDisappear {
            model.cancelPreview()
        }
        #else
        NavigationStack {
            VStack(spacing: 0) {
                contentBody
            }
            .background(Theme.nexAgentCanvas)
            .navigationTitle(labels.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button {
                        model.loadPreview(client: client, labels: labels, reset: false)
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .disabled(model.busy || model.loading)
                    .accessibilityLabel(labels.refresh)
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button(labels.done) { dismiss() }
                        .disabled(model.busy)
                }
                ToolbarItem(placement: .bottomBar) {
                    HStack {
                        Button {
                            runBatch(.archive)
                        } label: {
                            Label(archiveButtonTitle, systemImage: "archivebox")
                        }
                        .disabled(model.busy || model.loading || selectedUnarchived.isEmpty)

                        Spacer()

                        Button {
                            runBatch(.restore)
                        } label: {
                            Label(restoreButtonTitle, systemImage: "arrow.uturn.backward")
                        }
                        .disabled(model.busy || model.loading || selectedArchived.isEmpty)
                    }
                }
            }
            .overlay {
                if model.busy {
                    ProgressView()
                }
            }
            .interactiveDismissDisabled(model.busy)
        }
        .onAppear {
            model.loadPreview(client: client, labels: labels, reset: true)
        }
        .onDisappear {
            model.cancelPreview()
        }
        #endif
    }

    @ViewBuilder
    private var contentBody: some View {
        if let banner = model.banner {
            bannerView(banner)
                .padding(.horizontal, 16)
                .padding(.bottom, 8)
        }

        if showFilterTabs {
            filterBar
                .padding(.horizontal, 16)
                .padding(.bottom, 6)
        }

        if model.loaded && !visibleItems.isEmpty {
            selectionBar
            Divider().overlay(Theme.nexAgentBorder)
        }

        if model.loading && !model.loaded {
            VStack(spacing: 10) {
                ProgressView()
                Text(labels.loading)
                    .font(Theme.font(12.5))
                    .foregroundStyle(Theme.nexAgentMuted)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .padding(24)
        } else if model.loadFailedEmpty && !model.loading {
            VStack(spacing: 10) {
                Button {
                    model.loadPreview(client: client, labels: labels, reset: true)
                } label: {
                    Label(labels.retry, systemImage: "arrow.clockwise")
                }
                .buttonStyle(.bordered)
                .disabled(model.loading)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .padding(24)
        } else if visibleItems.isEmpty {
            Text(emptyMessage)
                .font(Theme.font(13))
                .foregroundStyle(Theme.nexAgentMuted)
                .multilineTextAlignment(.center)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .padding(24)
        } else {
            let nowMs = Int(Date().timeIntervalSince1970 * 1000)
            List(visibleItems) { item in
                itemRow(item, nowMs: nowMs)
            }
            .listStyle(.plain)
            .scrollBounceBehavior(.basedOnSize)
        }
    }

    private var filterBar: some View {
        HStack(spacing: 6) {
            filterChip(.all, count: counts.total)
            filterChip(.unarchived, count: counts.unarchived)
            filterChip(.archived, count: counts.archived)
            Spacer(minLength: 0)
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(labels.filterLabel)
    }

    private func filterChip(_ tab: CliWorkerHistoryFilter, count: Int) -> some View {
        let active = model.filter == tab
        return Button {
            model.filter = tab
        } label: {
            HStack(spacing: 4) {
                Text(labels.filterTitle(tab))
                Text("\(count)")
                    .font(Theme.font(11))
                    .monospacedDigit()
                    .opacity(0.8)
            }
            .font(Theme.font(12, weight: active ? .semibold : .medium))
            .foregroundStyle(active ? Theme.nexAgentAccent : Theme.nexAgentMuted)
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .background(active ? Theme.nexAgentSoft : Color.clear, in: Capsule())
            .overlay(
                Capsule().strokeBorder(active ? Theme.nexAgentAccent.opacity(0.35) : Theme.nexAgentBorder)
            )
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .disabled(model.busy)
        .accessibilityAddTraits(active ? .isSelected : [])
    }

    private var selectionBar: some View {
        HStack {
            Button(action: toggleSelectAllVisible) {
                HStack(spacing: 6) {
                    Image(systemName: allVisibleSelected ? "checkmark.square.fill" : (someVisibleSelected ? "minus.square.fill" : "square"))
                        .font(.system(size: 14))
                        .foregroundStyle(allVisibleSelected || someVisibleSelected ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                    Text(labels.selectAll)
                        .font(Theme.font(12.5, weight: .medium))
                        .foregroundStyle(Theme.nexAgentInk)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(model.busy)

            Spacer()

            Text(summaryText)
                .font(Theme.font(12))
                .foregroundStyle(Theme.nexAgentMuted)
                .monospacedDigit()
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 7)
    }

    private func bannerView(_ banner: AgentWorkerHistoryModel.Banner) -> some View {
        let fg: Color = switch banner.tone {
        case .success: Theme.success
        case .partial: Theme.approval
        case .error: Theme.danger
        }
        let iconName = banner.tone == .success ? "checkmark.circle.fill" : "exclamationmark.triangle.fill"
        return HStack(alignment: .top, spacing: 8) {
            Image(systemName: iconName)
                .font(.system(size: 13))
                .foregroundStyle(fg)
                .padding(.top, 1)
            VStack(alignment: .leading, spacing: 2) {
                Text(banner.text)
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(fg)
                    .fixedSize(horizontal: false, vertical: true)
                if let detail = banner.detail, !detail.isEmpty {
                    Text(detail)
                        .font(Theme.font(11.5))
                        .foregroundStyle(fg.opacity(0.88))
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            Spacer(minLength: 4)
            if banner.retryPreview {
                Button(labels.retry) {
                    model.loadPreview(client: client, labels: labels, reset: model.loadFailedEmpty)
                }
                .font(Theme.font(11.5, weight: .semibold))
                .buttonStyle(.plain)
                .foregroundStyle(fg)
                .disabled(model.busy || model.loading)
            } else {
                Button {
                    model.banner = nil
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(fg.opacity(0.8))
                        .frame(width: 22, height: 22)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(labels.dismissNotice)
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(fg.opacity(0.12), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    private func itemRow(_ item: CliWorkerHistoryItem, nowMs: Int) -> some View {
        let isPicked = model.selected.contains(item.key)
        let isFailed = model.failedKeys.contains(item.key)
        let trimmedTitle = item.title.trimmingCharacters(in: .whitespacesAndNewlines)
        let displayTitle = trimmedTitle.isEmpty ? labels.untitled : trimmedTitle
        let timeText = labels.formatTime(timestampMs: item.lastActivityAt, nowMs: nowMs, locale: locale)
        let subtitle = timeText.isEmpty ? item.engineLabel : "\(item.engineLabel) · \(timeText)"

        return HStack(spacing: 10) {
            Image(systemName: isPicked ? "checkmark.square.fill" : "square")
                .font(.system(size: 15))
                .foregroundStyle(isPicked ? Theme.nexAgentAccent : Theme.nexAgentMuted)

            if let parsedEngine = item.parsedEngine {
                AgentEngineIcon(engine: parsedEngine, tone: item.archived ? .stopped : .idle, size: 22, showStatusDot: false)
            } else {
                Image(systemName: "terminal")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .frame(width: 22, height: 22)
                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            }

            VStack(alignment: .leading, spacing: 2) {
                Text(displayTitle)
                    .font(Theme.font(13.5, weight: .medium))
                    .foregroundStyle(item.archived ? Theme.nexAgentMuted : Theme.nexAgentInk)
                    .lineLimit(1)
                Text(subtitle)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .lineLimit(1)
                    .monospacedDigit()
            }

            Spacer(minLength: 6)

            if isFailed {
                Text(labels.statusFailed)
                    .font(Theme.font(10.5, weight: .semibold))
                    .foregroundStyle(Theme.danger)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 2)
                    .background(Theme.danger.opacity(0.14), in: Capsule())
            }

            Text(item.archived ? labels.statusArchived : labels.statusUnarchived)
                .font(Theme.font(10.5, weight: .medium))
                .foregroundStyle(Theme.nexAgentMuted)
                .padding(.horizontal, 7)
                .padding(.vertical, 2)
                .background(Theme.nexAgentInset, in: Capsule())
        }
        .padding(.vertical, 4)
        .padding(.horizontal, 6)
        .background(
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .fill(isPicked ? Theme.nexAgentSoft : Color.clear)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .strokeBorder(isFailed ? Theme.danger.opacity(0.35) : (isPicked ? Theme.nexAgentAccent.opacity(0.28) : Color.clear))
        )
        .contentShape(Rectangle())
        .onTapGesture {
            guard !model.busy else { return }
            if model.selected.contains(item.key) {
                model.selected.remove(item.key)
            } else {
                model.selected.insert(item.key)
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel(labels.selectItemLabel(displayTitle))
        .accessibilityAddTraits(isPicked ? .isSelected : [])
        .listRowBackground(Color.clear)
        .listRowSeparator(.hidden)
        .listRowInsets(EdgeInsets(top: 2, leading: 10, bottom: 2, trailing: 10))
    }

    private func toggleSelectAllVisible() {
        guard !model.busy, !visibleItems.isEmpty else { return }
        if allVisibleSelected {
            for item in visibleItems { model.selected.remove(item.key) }
        } else {
            for item in visibleItems { model.selected.insert(item.key) }
        }
    }

    private func runBatch(_ action: CliWorkerHistoryAction) {
        let targets = (action == .archive ? selectedUnarchived : selectedArchived)
            .map { CliWorkerHistoryTarget(key: $0.key, lastActivityAt: $0.lastActivityAt) }
        guard !targets.isEmpty else { return }
        model.applyBatch(
            client: client,
            action: action,
            targets: targets,
            labels: labels,
            onSessionsChanged: onSessionsChanged
        )
    }
}

@MainActor @Observable
private final class AgentWorkerHistoryModel {
    struct Banner: Equatable {
        enum Tone { case success, partial, error }
        let tone: Tone
        let text: String
        var detail: String?
        var retryPreview = false
    }

    var items: [CliWorkerHistoryItem] = []
    var loaded = false
    var loading = false
    var loadFailedEmpty = false
    var mutating: CliWorkerHistoryAction? = nil
    var progress: (done: Int, total: Int)? = nil
    var filter: CliWorkerHistoryFilter = .all
    var selected: Set<CliSessionKey> = []
    var failedKeys: Set<CliSessionKey> = []
    var banner: Banner? = nil

    var busy: Bool { mutating != nil }

    @ObservationIgnored private var previewTask: Task<Void, Never>?
    @ObservationIgnored private var previewSeq = 0

    func cancelPreview() {
        previewTask?.cancel()
        previewTask = nil
    }

    func loadPreview(client: CoreClient, labels: CliWorkerHistoryLabels, reset: Bool) {
        guard !busy else { return }
        previewTask?.cancel()
        previewSeq += 1
        let seq = previewSeq
        loading = true
        if reset {
            loaded = false
            loadFailedEmpty = false
            banner = nil
            failedKeys = []
            selected = []
            filter = .all
        } else if banner?.retryPreview == true {
            banner = nil
        }

        previewTask = Task { @MainActor [weak self] in
            guard let self else { return }
            defer {
                if self.previewSeq == seq {
                    self.loading = false
                    self.previewTask = nil
                }
            }
            do {
                let fetched = try await client.cliPreviewWorkerHistory()
                guard !Task.isCancelled, self.previewSeq == seq else { return }
                self.items = fetched
                self.loaded = true
                self.loadFailedEmpty = false
                self.failedKeys = []
                if !reset { self.banner = nil }
                if !reset && !self.selected.isEmpty {
                    let valid = Set(fetched.map(\.key))
                    self.selected = self.selected.intersection(valid)
                }
            } catch is CancellationError {
                return
            } catch {
                guard !Task.isCancelled, self.previewSeq == seq else { return }
                let msg = Self.formatError(error, labels: labels, fallback: labels.loadFailed)
                self.banner = Banner(tone: .error, text: msg, retryPreview: true)
                if reset {
                    self.items = []
                    self.loaded = true
                    self.loadFailedEmpty = true
                }
            }
        }
    }

    func applyBatch(
        client: CoreClient,
        action: CliWorkerHistoryAction,
        targets: [CliWorkerHistoryTarget],
        labels: CliWorkerHistoryLabels,
        onSessionsChanged: (@MainActor @Sendable () async -> Void)?
    ) {
        guard !busy, !loading, !targets.isEmpty else { return }
        previewTask?.cancel()
        previewTask = nil
        mutating = action
        progress = targets.count > CliWorkerHistory.maxBatchSize ? (0, targets.count) : nil
        banner = nil

        let reportProgress: (@Sendable (Int, Int) -> Void)?
        if targets.count > CliWorkerHistory.maxBatchSize {
            reportProgress = { [weak self] done, total in
                Task { @MainActor [weak self] in
                    guard let self, self.mutating == action else { return }
                    self.progress = (done, total)
                }
            }
        } else {
            reportProgress = nil
        }

        Task { @MainActor [weak self] in
            guard let self else { return }
            defer {
                self.mutating = nil
                self.progress = nil
            }
            do {
                let outcome = try await client.cliApplyWorkerHistory(
                    action: action,
                    items: targets,
                    formatError: { error in
                        Self.formatError(error, labels: labels, fallback: labels.actionFailed)
                    },
                    onProgress: reportProgress
                )

                if !outcome.succeeded.isEmpty, let onSessionsChanged {
                    Task { @MainActor in
                        await onSessionsChanged()
                    }
                }

                let nextBanner: Banner
                if !outcome.succeeded.isEmpty && outcome.failed.isEmpty {
                    nextBanner = Banner(
                        tone: .success,
                        text: action == .archive
                            ? labels.archivedAll(outcome.succeeded.count)
                            : labels.restoredAll(outcome.succeeded.count)
                    )
                } else if !outcome.succeeded.isEmpty && !outcome.failed.isEmpty {
                    nextBanner = Banner(
                        tone: .partial,
                        text: action == .archive
                            ? labels.archivedPartial(succeeded: outcome.succeeded.count, failed: outcome.failed.count)
                            : labels.restoredPartial(succeeded: outcome.succeeded.count, failed: outcome.failed.count),
                        detail: outcome.errorMessage
                    )
                } else {
                    let count = outcome.failed.isEmpty ? targets.count : outcome.failed.count
                    nextBanner = Banner(
                        tone: .error,
                        text: action == .archive
                            ? labels.archiveFailedCount(count)
                            : labels.restoreFailedCount(count),
                        detail: outcome.errorMessage
                    )
                }

                self.previewSeq += 1
                let refreshSeq = self.previewSeq
                do {
                    let refreshed = try await client.cliPreviewWorkerHistory()
                    guard self.previewSeq == refreshSeq else { return }
                    let validKeys = Set(refreshed.map(\.key))
                    self.items = refreshed
                    self.loaded = true
                    self.loadFailedEmpty = false
                    self.selected = CliWorkerHistory.reconcileSelection(
                        current: self.selected,
                        succeeded: outcome.succeeded,
                        failed: outcome.failed,
                        refreshedItems: refreshed
                    )
                    self.failedKeys = Set(outcome.failed.filter { validKeys.contains($0) })
                    self.banner = nextBanner
                } catch {
                    let fallbackItems = CliWorkerHistory.optimisticallyApply(
                        self.items,
                        action: action,
                        succeededKeys: outcome.succeeded
                    )
                    let validKeys = Set(fallbackItems.map(\.key))
                    self.items = fallbackItems
                    self.selected = CliWorkerHistory.reconcileSelection(
                        current: self.selected,
                        succeeded: outcome.succeeded,
                        failed: outcome.failed,
                        refreshedItems: fallbackItems
                    )
                    self.failedKeys = Set(outcome.failed.filter { validKeys.contains($0) })
                    let refreshMsg = Self.formatError(error, labels: labels, fallback: labels.loadFailed)
                    let combinedDetail = [nextBanner.detail, "\(labels.refreshFailed)：\(refreshMsg)"]
                        .compactMap { $0 }
                        .filter { !$0.isEmpty }
                        .joined(separator: " · ")
                    var updated = nextBanner
                    updated.detail = combinedDetail.isEmpty ? nil : combinedDetail
                    updated.retryPreview = true
                    self.banner = updated
                }
            } catch is CancellationError {
                return
            } catch {
                self.banner = Banner(
                    tone: .error,
                    text: Self.formatError(error, labels: labels, fallback: labels.actionFailed)
                )
            }
        }
    }

    private nonisolated static func formatError(_ error: any Error, labels: CliWorkerHistoryLabels, fallback: String) -> String {
        if CliWorkerHistory.isUnsupported(error) { return labels.unsupported }
        return CliErrorText.text(for: error, fallback: fallback)
    }
}
