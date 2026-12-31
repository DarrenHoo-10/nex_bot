import SwiftUI
import NexClientKit

/// Shared group/work status board for macOS and iOS, equivalent to `src/personal/GroupBoardPanel.tsx`.
struct NativeGroupBoardView: View {
    let workspace: WorkspaceStore
    let group: NativeGroup
    let revision: String
    let active: Bool
    let onContinueWork: (GroupBoardWork) -> Void
    let onJumpMessage: (String) -> Void

    @State private var store: GroupBoardStore
    @State private var creating = false
    @State private var createKind: GroupBoardKind = .task
    @State private var createSummary = ""
    @State private var editingDraft: EditDraft?
    @State private var confirmDeleteID: String?
    @State private var highlightedID: String?
    @State private var manualReloadTick = 0
    @FocusState private var createFocused: Bool
    @FocusState private var editFocused: Bool
    @Environment(\.scenePhase) private var phase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private struct EditDraft: Equatable {
        let id: String
        var baseVersion: Int
        var summary: String
    }

    private static let charCounterThreshold = GroupBoard.maxSummaryLength - 40

    init(
        workspace: WorkspaceStore,
        group: NativeGroup,
        revision: String,
        active: Bool,
        labels: GroupBoardLabels = .zh,
        onContinueWork: @escaping (GroupBoardWork) -> Void,
        onJumpMessage: @escaping (String) -> Void
    ) {
        self.workspace = workspace
        self.group = group
        self.revision = revision
        self.active = active
        self.onContinueWork = onContinueWork
        self.onJumpMessage = onJumpMessage
        _store = State(initialValue: GroupBoardStore(groupID: group.id, labels: labels))
    }

    private var copy: GroupBoardLabels { store.labels }
    private var archived: Bool { group.archived }
    private var createLength: Int { GroupBoard.summaryLength(createSummary) }

    private var pollKey: String {
        "\(group.id)|\(store.target.scope.rawValue)|\(store.target.workID ?? "")|\(store.includeClosed)|\(phase == .active)|\(active)|\(manualReloadTick)"
    }

    var body: some View {
        VStack(spacing: 0) {
            if !store.unsupported {
                controlsBar
                if store.hasLoadedCurrentScope, let work = store.currentWork, let status = work.status {
                    workControls(work, status: status)
                }
                Divider().overlay(Theme.border)
            }
            if archived && !store.unsupported {
                noticeBanner(copy.archivedReadOnly)
            }
            if !store.actionError.isEmpty {
                errorBanner(store.actionError, dismiss: { store.clearActionError() })
            }
            if !store.loadError.isEmpty && store.hasLoadedCurrentScope {
                errorBanner(store.loadError, retry: manualRefresh)
            }
            mainContent
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.canvas)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(copy.panelLabel(groupName: group.name))
        .task(id: pollKey) {
            guard !group.id.isEmpty, phase == .active else { return }
            if store.groupID != group.id {
                store.reset(groupID: group.id)
                clearTransientUI(clearCreateDraft: true)
            }
            await store.load(client: workspace.client, explicit: true)
            while !Task.isCancelled {
                if store.unsupported || store.pollingPaused { return }
                try? await Task.sleep(for: .seconds(active ? 2.5 : 5.0))
                if Task.isCancelled || store.unsupported || store.pollingPaused { return }
                await store.load(client: workspace.client, explicit: false)
            }
        }
        .task(id: highlightedID) {
            guard highlightedID != nil else { return }
            try? await Task.sleep(for: .milliseconds(1600))
            if !Task.isCancelled {
                highlightedID = nil
            }
        }
        .onChange(of: revision) { _, _ in
            guard phase == .active, !store.unsupported, !store.pollingPaused else { return }
            Task { await store.load(client: workspace.client, explicit: store.currentWork != nil) }
        }
        .onChange(of: group.id) { _, nextID in
            guard store.groupID != nextID else { return }
            store.reset(groupID: nextID)
            clearTransientUI(clearCreateDraft: true)
        }
        .onChange(of: archived) { _, isArchived in
            guard isArchived else { return }
            clearTransientUI(clearCreateDraft: false)
        }
        .onChange(of: store.hasLoadedCurrentScope) { _, loaded in
            guard !loaded else { return }
            clearTransientUI(clearCreateDraft: store.missingWork || store.unsupported || !store.loadError.isEmpty)
        }
        .onChange(of: store.missingWork) { _, missing in
            guard missing else { return }
            clearTransientUI(clearCreateDraft: true)
        }
        .onChange(of: store.unsupported) { _, isUnsupported in
            guard isUnsupported else { return }
            clearTransientUI(clearCreateDraft: true)
        }
        .onChange(of: store.entries) { _, nextEntries in
            if let deleteID = confirmDeleteID, !nextEntries.contains(where: { $0.id == deleteID }) {
                confirmDeleteID = nil
            }
            if let draft = editingDraft {
                guard let latest = nextEntries.first(where: { $0.id == draft.id }), latest.isActive else {
                    editingDraft = nil
                    return
                }
            }
        }
        .onChange(of: creating) { _, isCreating in
            guard isCreating else { return }
            Task { @MainActor in createFocused = true }
        }
        .onChange(of: editingDraft?.id) { _, nextID in
            guard nextID != nil else { return }
            Task { @MainActor in editFocused = true }
        }
        .onDisappear {
            store.cancelPending()
        }
    }

    // MARK: - Controls

    private var controlsBar: some View {
        let interactiveBoard = store.hasLoadedCurrentScope && !store.missingWork
        return HStack(spacing: 6) {
            scopeControl
            if store.hasLoadedCurrentScope && store.activeCount > 0 {
                Text("\(store.activeCount)")
                    .font(Theme.font(12, weight: .semibold))
                    .monospacedDigit()
                    .foregroundStyle(Theme.muted)
                    .padding(.horizontal, 7)
                    .padding(.vertical, 2)
                    .background(Theme.inset, in: Capsule())
                    .fixedSize()
                    .accessibilityHidden(true)
            }
            Spacer(minLength: 4)
            if interactiveBoard {
                closedFilterButton
            }
            refreshButton
            if !archived && interactiveBoard {
                addButton
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
    }

    @ViewBuilder private var scopeControl: some View {
        let works = store.scopeWorks
        if works.isEmpty && store.target == .group {
            Text(copy.groupScope)
                .font(Theme.font(13, weight: .medium))
                .foregroundStyle(Theme.foreground)
                .lineLimit(1)
        } else {
            Menu {
                Toggle(copy.groupScope, isOn: scopeBinding(.group))
                if !works.isEmpty {
                    Divider()
                    Section(copy.worksSection) {
                        ForEach(works) { work in
                            Toggle(work.optionTitle(labels: copy), isOn: scopeBinding(.work(work.id)))
                        }
                    }
                }
            } label: {
                HStack(spacing: 5) {
                    Text(store.currentScopeTitle)
                        .font(Theme.font(13, weight: .medium))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                        .truncationMode(.tail)
                    Image(systemName: "chevron.down")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                }
                .padding(.horizontal, 10)
                .frame(minHeight: 32)
                .background(Theme.card, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
                        .strokeBorder(Theme.border, lineWidth: 1)
                )
                .chatHitTarget()
            }
            #if os(macOS)
            .menuStyle(.borderlessButton)
            .menuIndicator(.hidden)
            #endif
            .frame(maxWidth: 260, alignment: .leading)
            .disabled(store.isMutating)
            .accessibilityLabel(copy.scopeLabel)
            .accessibilityValue(store.currentScopeTitle)
        }
    }

    private func workControls(_ work: GroupBoardWork, status: GroupWorkStatus) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            if !work.goal.isEmpty, work.goal != work.title {
                Text(work.goal).lineLimit(2).foregroundStyle(Theme.muted)
            }
            HStack(spacing: 8) {
                if archived {
                    Text(copy.workStatus(status)).foregroundStyle(Theme.muted)
                } else {
                    Menu {
                        ForEach(GroupWorkStatus.ownerChoices, id: \.self) { next in
                            Button(copy.workStatus(next)) {
                                guard !archived, store.groupID == group.id else { return }
                                let client = workspace.client
                                Task { await store.updateWork(client: client, workID: work.id, status: next) }
                            }
                            .disabled(next == status)
                        }
                    } label: {
                        HStack(spacing: 5) {
                            Text(copy.workStatus(status))
                            if store.updatingWork {
                                ProgressView().controlSize(.mini)
                            } else {
                                Image(systemName: "chevron.down").font(.system(size: 10, weight: .semibold))
                            }
                        }
                        .foregroundStyle(Theme.brandInk)
                        .padding(.horizontal, 10).frame(minHeight: 30)
                        .background(Theme.brandSoft, in: Capsule())
                        .chatHitTarget()
                    }
                    #if os(macOS)
                    .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
                    #endif
                    .accessibilityLabel(copy.workStatusLabel)
                    .accessibilityValue(copy.workStatus(status))
                }
                Spacer(minLength: 0)
                if !archived {
                    Button { onContinueWork(work) } label: {
                        Label(copy.continueWork, systemImage: "arrow.turn.up.right")
                            .foregroundStyle(Theme.brandInk).chatHitTarget()
                    }
                    .buttonStyle(TonePressStyle(.button))
                }
            }
        }
        .font(Theme.font(13, weight: .medium))
        .padding(.horizontal, 14).padding(.bottom, 8)
        .disabled(store.isMutating || store.groupID != group.id)
    }

    private func scopeBinding(_ target: GroupBoardTarget) -> Binding<Bool> {
        Binding(
            get: { store.target == target },
            set: { selected in
                guard selected, !store.isMutating, store.target != target else { return }
                clearTransientUI(clearCreateDraft: true)
                store.selectTarget(target)
            }
        )
    }

    private var closedFilterButton: some View {
        Button {
            store.setIncludeClosed(!store.includeClosed)
        } label: {
            Text(copy.includeClosed)
                .font(Theme.font(12.5, weight: store.includeClosed ? .semibold : .medium))
                .foregroundStyle(store.includeClosed ? Theme.brandInk : Theme.muted)
                .fixedSize()
                .padding(.horizontal, 10)
                .frame(minHeight: 30)
                .background(store.includeClosed ? Theme.brandSoft : Theme.inset, in: Capsule())
                .overlay(
                    Capsule()
                        .strokeBorder(store.includeClosed ? Theme.brand.opacity(0.35) : Color.clear, lineWidth: 1)
                )
                .chatHitTarget()
        }
        .buttonStyle(TonePressStyle(.button))
        .disabled(store.isMutating)
        .accessibilityLabel(copy.includeClosed)
        .accessibilityAddTraits(store.includeClosed ? .isSelected : [])
    }

    private var refreshButton: some View {
        Button {
            manualRefresh()
        } label: {
            Group {
                if store.refreshing && store.hasLoadedCurrentScope {
                    ProgressView().controlSize(.mini)
                } else {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(Theme.muted)
                }
            }
            .frame(width: 30, height: 30)
            .chatHitTarget()
        }
        .buttonStyle(.plain)
        .disabled(store.refreshing)
        .accessibilityLabel(copy.refresh)
        .help(copy.refresh)
    }

    private var addButton: some View {
        Button {
            store.clearActionError()
            creating.toggle()
            if creating {
                editingDraft = nil
                confirmDeleteID = nil
            } else {
                createFocused = false
                store.resetMutationKey()
            }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: creating ? "xmark" : "plus")
                    .font(.system(size: 11, weight: .semibold))
                Text(creating ? copy.cancel : copy.add)
                    .font(Theme.font(12.5, weight: .semibold))
                    .fixedSize()
            }
            .foregroundStyle(creating ? Theme.foreground : Theme.primaryForeground)
            .padding(.horizontal, 11)
            .frame(minHeight: 30)
            .background(creating ? Theme.inset : Theme.primary, in: Capsule())
            .chatHitTarget()
        }
        .buttonStyle(TonePressStyle(.button))
        .accessibilityLabel(creating ? copy.cancel : copy.addEntry)
    }

    // MARK: - Banners

    private func noticeBanner(_ text: String) -> some View {
        Text(text)
            .font(Theme.font(12.5))
            .foregroundStyle(Theme.muted)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 14)
            .padding(.vertical, 8)
            .background(Theme.inset)
    }

    private func errorBanner(_ message: String, dismiss: (() -> Void)? = nil, retry: (() -> Void)? = nil) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.system(size: 12))
                .foregroundStyle(Theme.danger)
            Text(message)
                .font(Theme.font(12.5))
                .foregroundStyle(Theme.danger)
                .frame(maxWidth: .infinity, alignment: .leading)
            if let retry {
                Button(copy.retry, action: retry)
                    .font(Theme.font(12.5, weight: .semibold))
                    .foregroundStyle(Theme.brandInk)
                    .buttonStyle(.plain)
                    .disabled(store.refreshing)
            }
            if let dismiss {
                Button(action: dismiss) {
                    Image(systemName: "xmark")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                        .chatHitTarget()
                }
                .buttonStyle(.plain)
                .accessibilityLabel(copy.dismissError)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(Theme.danger.opacity(0.08))
    }

    // MARK: - Main Content

    @ViewBuilder private var mainContent: some View {
        if store.unsupported {
            emptyState(
                symbol: "exclamationmark.circle",
                message: copy.unsupported,
                primaryTitle: nil,
                primaryAction: nil,
                secondaryTitle: copy.retry,
                secondaryAction: manualRefresh
            )
        } else if !store.loadError.isEmpty && !store.hasLoadedCurrentScope {
            emptyState(
                symbol: "exclamationmark.triangle",
                message: store.loadError,
                isError: true,
                primaryTitle: store.missingWork ? copy.backToGroup : nil,
                primaryAction: store.missingWork ? { switchToGroupScope() } : nil,
                secondaryTitle: copy.retry,
                secondaryAction: manualRefresh
            )
        } else if store.loading && !store.hasLoadedCurrentScope {
            VStack(spacing: 10) {
                ProgressView()
                Text(copy.loading)
                    .font(Theme.font(13))
                    .foregroundStyle(Theme.muted)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 12) {
                        if creating && !archived && !store.unsupported && !store.missingWork {
                            createForm
                        }
                        if store.entries.isEmpty {
                            emptyBoardCard
                        } else {
                            TimelineView(.periodic(from: .now, by: 30)) { context in
                                LazyVStack(alignment: .leading, spacing: 10) {
                                    ForEach(store.entries) { entry in
                                        entryCard(entry, now: context.date, proxy: proxy)
                                            .id(entry.id)
                                    }
                                }
                            }
                        }
                    }
                    .padding(14)
                    .frame(maxWidth: 720, alignment: .leading)
                    .frame(maxWidth: .infinity)
                }
                #if os(iOS)
                .scrollDismissesKeyboard(.interactively)
                #endif
            }
        }
    }

    private func emptyState(
        symbol: String,
        message: String,
        isError: Bool = false,
        primaryTitle: String?,
        primaryAction: (() -> Void)?,
        secondaryTitle: String?,
        secondaryAction: (() -> Void)?
    ) -> some View {
        VStack(spacing: 12) {
            Image(systemName: symbol)
                .font(.system(size: 24, weight: .regular))
                .foregroundStyle(isError ? Theme.danger : Theme.muted)
                .accessibilityHidden(true)
            Text(message)
                .font(Theme.font(13.5))
                .foregroundStyle(isError ? Theme.danger : Theme.muted)
                .multilineTextAlignment(.center)
            HStack(spacing: 10) {
                if let primaryTitle, let primaryAction {
                    Button(action: primaryAction) {
                        Text(primaryTitle)
                            .font(Theme.font(13, weight: .semibold))
                            .foregroundStyle(Theme.primaryForeground)
                            .padding(.horizontal, 14)
                            .frame(minHeight: 34)
                            .background(Theme.primary, in: Capsule())
                    }
                    .buttonStyle(TonePressStyle(.button))
                }
                if let secondaryTitle, let secondaryAction {
                    Button(action: secondaryAction) {
                        Text(secondaryTitle)
                            .font(Theme.font(13, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                            .padding(.horizontal, 14)
                            .frame(minHeight: 34)
                            .background(Theme.inset, in: Capsule())
                    }
                    .buttonStyle(TonePressStyle(.button))
                    .disabled(store.refreshing)
                }
            }
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var emptyBoardCard: some View {
        let message = store.includeClosed
            ? copy.emptyAll
            : store.target.scope == .work ? copy.emptyWork : copy.emptyActive
        return VStack(spacing: 12) {
            Image(systemName: "list.bullet.clipboard")
                .font(.system(size: 24, weight: .regular))
                .foregroundStyle(Theme.muted)
                .accessibilityHidden(true)
            Text(message)
                .font(Theme.font(13.5))
                .foregroundStyle(Theme.muted)
                .multilineTextAlignment(.center)
            HStack(spacing: 10) {
                if !archived && !creating {
                    Button {
                        store.clearActionError()
                        creating = true
                    } label: {
                        Text(copy.addEntry)
                            .font(Theme.font(13, weight: .semibold))
                            .foregroundStyle(Theme.primaryForeground)
                            .padding(.horizontal, 14)
                            .frame(minHeight: 34)
                            .background(Theme.primary, in: Capsule())
                    }
                    .buttonStyle(TonePressStyle(.button))
                }
                if !store.includeClosed {
                    Button {
                        store.setIncludeClosed(true)
                    } label: {
                        Text(copy.showClosed)
                            .font(Theme.font(13, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                            .padding(.horizontal, 14)
                            .frame(minHeight: 34)
                            .background(Theme.inset, in: Capsule())
                    }
                    .buttonStyle(TonePressStyle(.button))
                    .disabled(store.isMutating)
                }
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 44)
        .padding(.horizontal, 16)
    }

    // MARK: - Create Form

    private var createForm: some View {
        let overLimit = createLength > GroupBoard.maxSummaryLength
        return VStack(alignment: .leading, spacing: 10) {
            CollaborationFlow {
                ForEach(GroupBoardKind.allCases, id: \.self) { kind in
                    let selected = createKind == kind
                    Button {
                        createKind = kind
                    } label: {
                        Text(copy.kind(kind))
                            .font(Theme.font(12.5, weight: selected ? .semibold : .medium))
                            .foregroundStyle(selected ? kindTint(kind) : Theme.muted)
                            .padding(.horizontal, 11)
                            .frame(minHeight: 30)
                            .background(selected ? kindFill(kind) : Theme.inset, in: Capsule())
                            .overlay(
                                Capsule()
                                    .strokeBorder(selected ? kindTint(kind).opacity(0.35) : Color.clear, lineWidth: 1)
                            )
                            .chatHitTarget()
                    }
                    .buttonStyle(TonePressStyle(.button))
                    .disabled(store.creatingBusy)
                    .accessibilityAddTraits(selected ? .isSelected : [])
                }
            }
            .accessibilityLabel(copy.kindLabel)

            TextField(copy.summaryPlaceholder, text: $createSummary, axis: .vertical)
                .textFieldStyle(.plain)
                .font(Theme.font(14))
                .lineLimit(2...6)
                .focused($createFocused)
                .disabled(store.creatingBusy)
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Theme.inset, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                .accessibilityLabel(copy.summaryLabel)
                .onChange(of: createSummary) { _, _ in
                    if !store.actionError.isEmpty { store.clearActionError() }
                }
                #if os(macOS)
                .onExitCommand {
                    guard !store.creatingBusy else { return }
                    creating = false
                    createFocused = false
                    store.resetMutationKey()
                }
                #endif

            HStack(spacing: 10) {
                if createLength >= Self.charCounterThreshold {
                    Text("\(createLength)/\(GroupBoard.maxSummaryLength)")
                        .font(Theme.font(12))
                        .monospacedDigit()
                        .foregroundStyle(overLimit ? Theme.danger : Theme.muted)
                }
                Spacer(minLength: 0)
                Button(copy.cancel) {
                    creating = false
                    createFocused = false
                    store.resetMutationKey()
                }
                .font(Theme.font(13, weight: .medium))
                .foregroundStyle(Theme.muted)
                .buttonStyle(.plain)
                .disabled(store.creatingBusy)

                Button {
                    submitCreate()
                } label: {
                    Text(store.creatingBusy ? copy.creating : copy.createSubmit)
                        .font(Theme.font(13, weight: .semibold))
                        .foregroundStyle(Theme.primaryForeground)
                        .padding(.horizontal, 14)
                        .frame(minHeight: 32)
                        .background(Theme.primary, in: Capsule())
                }
                .buttonStyle(TonePressStyle(.button))
                .disabled(store.isMutating || GroupBoard.validatedSummary(createSummary) == nil)
                #if os(macOS)
                .keyboardShortcut(.return, modifiers: .command)
                #endif
            }
        }
        .padding(12)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous)
                .strokeBorder(Theme.borderStrong, lineWidth: 1)
        )
    }

    // MARK: - Entry Card

    private func entryCard(_ entry: GroupBoardEntry, now: Date, proxy: ScrollViewProxy) -> some View {
        let isEditing = editingDraft?.id == entry.id
        let isBusy = store.busyEntryID == entry.id
        let isConfirmDelete = confirmDeleteID == entry.id
        let isHighlighted = highlightedID == entry.id
        let author = actorName(entry.authorId)
        let assignee = entry.assigneeId.map(actorName)
        let leaseText = entry.status == .claimed ? GroupBoard.formatLeaseRemaining(entry.leaseUntil, now: now, labels: copy) : nil
        let statusText = (entry.status == .claimed ? assignee.map(copy.claimedBy) : nil) ?? entry.statusLabel(labels: copy)
        let timeText = GroupBoard.formatTime(entry.updatedAt, now: now, labels: copy)

        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Text(entry.kindLabel(labels: copy))
                    .font(Theme.font(12, weight: .semibold))
                    .foregroundStyle(kindTint(entry.kind))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 2)
                    .background(kindFill(entry.kind), in: Capsule())

                Text(statusText)
                    .font(Theme.font(12, weight: .medium))
                    .foregroundStyle(statusTint(entry.status))
                    .lineLimit(1)

                if let leaseText {
                    Text("· \(leaseText)")
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                }

                Spacer(minLength: 4)

                if isBusy {
                    ProgressView().controlSize(.mini)
                } else if !timeText.isEmpty {
                    Text(timeText)
                        .font(Theme.font(12))
                        .monospacedDigit()
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                }
            }

            if isEditing {
                editForm(entry)
            } else {
                Text(entry.summary)
                    .font(Theme.font(14.5))
                    .foregroundStyle(entry.isClosed ? Theme.muted : Theme.foreground)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    #if os(macOS)
                    .textSelection(.enabled)
                    #endif
            }

            if !isEditing && !entry.refs.isEmpty {
                refsRow(entry.refs, proxy: proxy)
            }

            if !archived && !isEditing {
                ViewThatFits(in: .horizontal) {
                    HStack(alignment: .center, spacing: 8) {
                        Text(author)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                        Spacer(minLength: 4)
                        entryFooterTrailing(entry, isConfirmDelete: isConfirmDelete)
                    }
                    VStack(alignment: .leading, spacing: 6) {
                        Text(author)
                            .font(Theme.font(12))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                        entryFooterTrailing(entry, isConfirmDelete: isConfirmDelete)
                    }
                }
            } else {
                Text(author)
                    .font(Theme.font(12))
                    .foregroundStyle(Theme.muted)
                    .lineLimit(1)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            isHighlighted ? Theme.brandSoft.opacity(0.65) : Theme.card,
            in: RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous)
                .strokeBorder(isHighlighted ? Theme.brand.opacity(0.55) : Theme.border, lineWidth: 1)
        )
    }

    private func editForm(_ entry: GroupBoardEntry) -> some View {
        let draftSummary = editingDraft?.id == entry.id ? (editingDraft?.summary ?? entry.summary) : entry.summary
        let draftLength = GroupBoard.summaryLength(draftSummary)
        let overLimit = draftLength > GroupBoard.maxSummaryLength
        let isBusy = store.busyEntryID == entry.id
        let staleVersion = editingDraft?.id == entry.id && editingDraft?.baseVersion != entry.version

        let textBinding = Binding<String>(
            get: { editingDraft?.id == entry.id ? (editingDraft?.summary ?? entry.summary) : entry.summary },
            set: { nextValue in
                if var current = editingDraft, current.id == entry.id {
                    current.summary = nextValue
                    editingDraft = current
                }
                if !store.actionError.isEmpty { store.clearActionError() }
            }
        )

        return VStack(alignment: .leading, spacing: 8) {
            if staleVersion {
                VStack(alignment: .leading, spacing: 5) {
                    HStack(spacing: 8) {
                        Text(copy.entryUpdatedNotice)
                            .font(Theme.font(12, weight: .semibold))
                            .foregroundStyle(Theme.approval)
                        Spacer(minLength: 4)
                        Button(copy.useLatestContent) {
                            store.clearActionError()
                            store.resetMutationKey()
                            editingDraft = EditDraft(id: entry.id, baseVersion: entry.version, summary: entry.summary)
                        }
                        .font(Theme.font(12, weight: .semibold))
                        .foregroundStyle(Theme.brandInk)
                        .buttonStyle(.plain)
                    }
                    Text(entry.summary)
                        .font(Theme.font(12.5))
                        .foregroundStyle(Theme.foreground)
                        .fixedSize(horizontal: false, vertical: true)
                        #if os(macOS)
                        .textSelection(.enabled)
                        #endif
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.approval.opacity(0.10), in: RoundedRectangle(cornerRadius: ToneRadius.sm, style: .continuous))
            }

            TextField(copy.summaryPlaceholder, text: textBinding, axis: .vertical)
                .textFieldStyle(.plain)
                .font(Theme.font(14))
                .lineLimit(2...6)
                .focused($editFocused)
                .disabled(isBusy)
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Theme.inset, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                .accessibilityLabel(copy.summaryLabel)
                #if os(macOS)
                .onExitCommand {
                    guard !isBusy else { return }
                    editingDraft = nil
                    editFocused = false
                    store.resetMutationKey()
                }
                #endif

            HStack(spacing: 10) {
                if draftLength >= Self.charCounterThreshold {
                    Text("\(draftLength)/\(GroupBoard.maxSummaryLength)")
                        .font(Theme.font(12))
                        .monospacedDigit()
                        .foregroundStyle(overLimit ? Theme.danger : Theme.muted)
                }
                Spacer(minLength: 0)
                Button(copy.cancel) {
                    editingDraft = nil
                    editFocused = false
                    store.resetMutationKey()
                }
                .font(Theme.font(12.5, weight: .medium))
                .foregroundStyle(Theme.muted)
                .buttonStyle(.plain)
                .disabled(isBusy)

                Button {
                    submitEdit(entry)
                } label: {
                    Text(isBusy ? copy.saving : copy.save)
                        .font(Theme.font(12.5, weight: .semibold))
                        .foregroundStyle(Theme.primaryForeground)
                        .padding(.horizontal, 12)
                        .frame(minHeight: 30)
                        .background(Theme.primary, in: Capsule())
                }
                .buttonStyle(TonePressStyle(.button))
                .disabled(store.isMutating || staleVersion || GroupBoard.validatedSummary(draftSummary) == nil)
                #if os(macOS)
                .keyboardShortcut(.return, modifiers: .command)
                #endif
            }
        }
    }

    private func refsRow(_ refs: [GroupBoardRef], proxy: ScrollViewProxy) -> some View {
        CollaborationFlow {
            ForEach(Array(refs.enumerated()), id: \.offset) { _, ref in
                refChip(ref, proxy: proxy)
            }
        }
    }

    @ViewBuilder private func refChip(_ ref: GroupBoardRef, proxy: ScrollViewProxy) -> some View {
        let label = ref.displayLabel(labels: copy)
        switch ref.kind {
        case "message":
            Button {
                onJumpMessage(ref.id)
            } label: {
                refPillContent(symbol: "bubble.left", label: label)
            }
            .buttonStyle(.plain)
        case "entry":
            if store.entries.contains(where: { $0.id == ref.id }) {
                Button {
                    withAnimation(reduceMotion ? nil : .easeOut(duration: 0.2)) {
                        proxy.scrollTo(ref.id, anchor: .center)
                    }
                    highlightedID = ref.id
                } label: {
                    refPillContent(symbol: "number", label: label)
                }
                .buttonStyle(.plain)
            } else {
                refPillContent(symbol: "number", label: label)
            }
        case "url":
            if let url = ref.externalURL {
                Link(destination: url) {
                    refPillContent(symbol: "arrow.up.right.square", label: label)
                }
                .buttonStyle(.plain)
            }
        default:
            refPillContent(symbol: "link", label: label)
        }
    }

    private func refPillContent(symbol: String, label: String) -> some View {
        HStack(spacing: 4) {
            Image(systemName: symbol)
                .font(.system(size: 10.5, weight: .medium))
            Text(label)
                .font(Theme.font(12))
                .lineLimit(1)
        }
        .foregroundStyle(Theme.muted)
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .background(Theme.inset, in: Capsule())
    }

    @ViewBuilder private func entryFooterTrailing(_ entry: GroupBoardEntry, isConfirmDelete: Bool) -> some View {
        if isConfirmDelete {
            HStack(spacing: 10) {
                Button {
                    deleteEntry(entry)
                } label: {
                    Text(copy.confirmDelete)
                        .font(Theme.font(12.5, weight: .semibold))
                        .foregroundStyle(Theme.danger)
                        .fixedSize()
                        .chatHitTarget()
                }
                .buttonStyle(.plain)
                .disabled(store.isMutating)

                Button {
                    confirmDeleteID = nil
                } label: {
                    Text(copy.cancel)
                        .font(Theme.font(12.5, weight: .medium))
                        .foregroundStyle(Theme.muted)
                        .fixedSize()
                        .chatHitTarget()
                }
                .buttonStyle(.plain)
                .disabled(store.isMutating)
            }
        } else {
            entryActions(entry)
        }
    }

    private func entryActions(_ entry: GroupBoardEntry) -> some View {
        HStack(spacing: 10) {
            if entry.isActive {
                Button {
                    resolveEntry(entry, status: .done)
                } label: {
                    HStack(spacing: 3) {
                        Image(systemName: "checkmark").font(.system(size: 11, weight: .semibold))
                        Text(copy.complete).fixedSize()
                    }
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(Theme.success)
                    .chatHitTarget()
                }
                .buttonStyle(.plain)
                .disabled(store.isMutating)

                Button {
                    store.clearActionError()
                    confirmDeleteID = nil
                    creating = false
                    editingDraft = EditDraft(id: entry.id, baseVersion: entry.version, summary: entry.summary)
                } label: {
                    HStack(spacing: 3) {
                        Image(systemName: "pencil").font(.system(size: 11, weight: .medium))
                        Text(copy.edit).fixedSize()
                    }
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                    .chatHitTarget()
                }
                .buttonStyle(.plain)
                .disabled(store.isMutating)

                Button {
                    resolveEntry(entry, status: .dismissed)
                } label: {
                    Text(copy.dismiss)
                        .fixedSize()
                        .font(Theme.font(12.5, weight: .medium))
                        .foregroundStyle(Theme.muted)
                        .chatHitTarget()
                }
                .buttonStyle(.plain)
                .disabled(store.isMutating)
            }

            Button {
                store.clearActionError()
                confirmDeleteID = entry.id
            } label: {
                HStack(spacing: 3) {
                    Image(systemName: "trash").font(.system(size: 11, weight: .medium))
                    Text(copy.delete).fixedSize()
                }
                .font(Theme.font(12.5, weight: .medium))
                .foregroundStyle(Theme.muted)
                .chatHitTarget()
            }
            .buttonStyle(.plain)
            .disabled(store.isMutating)
            .accessibilityLabel(copy.delete)
        }
    }

    // MARK: - Actions

    private func clearTransientUI(clearCreateDraft: Bool = false) {
        creating = false
        createFocused = false
        if clearCreateDraft {
            createSummary = ""
        }
        editingDraft = nil
        editFocused = false
        confirmDeleteID = nil
        highlightedID = nil
    }

    private func manualRefresh() {
        guard !store.refreshing else { return }
        store.clearActionError()
        manualReloadTick += 1
    }

    private func switchToGroupScope() {
        clearTransientUI(clearCreateDraft: true)
        store.selectTarget(.group)
    }

    private func submitCreate() {
        guard !archived, !store.isMutating else { return }
        guard let trimmed = GroupBoard.validatedSummary(createSummary) else {
            let count = GroupBoard.summaryLength(createSummary)
            store.setValidationError(
                count > GroupBoard.maxSummaryLength ? copy.summaryTooLong(GroupBoard.maxSummaryLength) : copy.summaryRequired
            )
            return
        }
        let kind = createKind
        Task {
            let result = await store.write(
                client: workspace.client,
                action: .post(kind: kind, summary: trimmed)
            )
            if case .succeeded = result {
                createSummary = ""
                creating = false
                createFocused = false
            }
        }
    }

    private func submitEdit(_ entry: GroupBoardEntry) {
        guard let draft = editingDraft, draft.id == entry.id, draft.baseVersion == entry.version,
              !archived, !store.isMutating else { return }
        guard let trimmed = GroupBoard.validatedSummary(draft.summary) else {
            let count = GroupBoard.summaryLength(draft.summary)
            store.setValidationError(
                count > GroupBoard.maxSummaryLength ? copy.summaryTooLong(GroupBoard.maxSummaryLength) : copy.summaryRequired
            )
            return
        }
        if trimmed == entry.summary.trimmingCharacters(in: .whitespacesAndNewlines) {
            editingDraft = nil
            editFocused = false
            store.resetMutationKey()
            return
        }
        let targetID = entry.id
        let expectedVersion = draft.baseVersion
        Task {
            let result = await store.write(
                client: workspace.client,
                action: .update(entryID: targetID, expectedVersion: expectedVersion, summary: trimmed)
            )
            switch result {
            case .succeeded, .notFound, .unsupported:
                editingDraft = nil
                editFocused = false
            case .conflict:
                // Never bump `baseVersion` onto stale draft text; keep the user's draft alongside
                // the refreshed server summary until they explicitly load the latest version.
                guard let latest = store.entries.first(where: { $0.id == targetID }), latest.isActive else {
                    editingDraft = nil
                    editFocused = false
                    return
                }
            case .failed:
                break
            }
        }
    }

    private func resolveEntry(_ entry: GroupBoardEntry, status: GroupBoardResolveStatus) {
        guard !archived, !store.isMutating else { return }
        confirmDeleteID = nil
        Task {
            _ = await store.write(
                client: workspace.client,
                action: .resolve(entryID: entry.id, expectedVersion: entry.version, status: status)
            )
        }
    }

    private func deleteEntry(_ entry: GroupBoardEntry) {
        guard !archived, !store.isMutating else { return }
        Task {
            let result = await store.write(
                client: workspace.client,
                action: .delete(entryID: entry.id, expectedVersion: entry.version)
            )
            switch result {
            case .succeeded, .notFound, .unsupported:
                confirmDeleteID = nil
                if editingDraft?.id == entry.id {
                    editingDraft = nil
                    editFocused = false
                }
            case .conflict, .failed:
                confirmDeleteID = nil
            }
        }
    }

    // MARK: - Formatting & Styling

    private func actorName(_ id: String) -> String {
        if id == GroupBoard.ownerID { return copy.ownerName }
        let name = workspace.bot(id)?.name.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return name.isEmpty ? copy.unknownAuthor : name
    }

    private func kindTint(_ kind: GroupBoardKind?) -> Color {
        switch kind {
        case .task: Theme.foreground
        case .decision: Theme.brandInk
        case .finding: Theme.success
        case .blocker: Theme.danger
        case nil: Theme.muted
        }
    }

    private func kindFill(_ kind: GroupBoardKind?) -> Color {
        switch kind {
        case .task: Theme.inset
        case .decision: Theme.brandSoft
        case .finding: Theme.success.opacity(0.12)
        case .blocker: Theme.danger.opacity(0.12)
        case nil: Theme.inset
        }
    }

    private func statusTint(_ status: GroupBoardStatus?) -> Color {
        switch status {
        case .open: Theme.brandInk
        case .claimed: Theme.approval
        case .done: Theme.success
        case .dismissed, .superseded, nil: Theme.muted
        }
    }
}
