import SwiftUI
import UniformTypeIdentifiers
import NexClientKit

// 新建会话 as a page, not a sheet: Hero mark + message box with three tabs in a row above it (the folder, the CLI,
// and the session options: worktree, branch, permissions). Mirrors `NewSessionComposer.tsx`.

/// Where a new session runs; `create` asks the computer to make the folder first.
struct AgentDirChoice: Hashable {
    var path: String
    var create: Bool
}

/// What opens the page: a computer and folder to start from (a project's or computer's +), or nothing.
struct AgentNewTarget: Hashable, Identifiable {
    var deviceId: String?
    var cwd: String?
    let id = UUID()
}

extension AgentNewTarget {
    init(session: CliSession?) {
        self.init(deviceId: session?.deviceId, cwd: session.flatMap(CliSessions.projectRoot))
    }
}

private let startable: [CliEngine] = [.claude, .codex, .zcode, .agy, .pi]
func agentName(_ engine: CliEngine) -> String { engine == .claude ? "Claude Code" : engine.label }

/// Inline searchable branch picker shared by in-place branch switching, named-worktree branch switching/creation,
/// and Worktree base-branch selection.
private struct AgentBranchPicker: View {
    struct Option: Identifiable {
        let value: String
        let label: String
        let isCurrent: Bool
        var id: String { value.isEmpty ? "__head__" : value }
    }

    let label: String
    @Binding var selection: String
    let branches: [String]
    let currentBranch: String?
    @Binding var expanded: Bool
    /// what an empty value means: the base branch follows main, the in-place branch picker keeps the checkout
    var emptyLabel: String = "默认（main）"
    var allowCreate: Bool = false
    var isCreated: Bool = false
    var occupiedBy: ((String) -> String?)? = nil
    var onPick: ((String, Bool) -> Void)? = nil
    @State private var query = ""
    @State private var triggerHovered = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var ordered: [Option] {
        var out: [Option] = []
        let hasCurrent = currentBranch.map { branches.contains($0) } == true
        if !hasCurrent { out.append(Option(value: "", label: emptyLabel, isCurrent: false)) }
        var seen = Set<String>()
        func add(_ name: String) {
            guard !name.isEmpty, !seen.contains(name), branches.contains(name) else { return }
            seen.insert(name)
            out.append(Option(value: name, label: name, isCurrent: name == currentBranch))
        }
        if let currentBranch { add(currentBranch) }
        add("main")
        add("master")
        for name in branches { add(name) }
        return out
    }

    private var trimmedQuery: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var filtered: [Option] {
        let needle = trimmedQuery.lowercased()
        guard !needle.isEmpty else { return ordered }
        return ordered.filter { $0.label.lowercased().contains(needle) }
    }

    private var canCreate: Bool {
        allowCreate && !trimmedQuery.isEmpty && CliLaunches.branchProblem(trimmedQuery) == nil && !branches.contains(trimmedQuery)
    }

    private func pick(_ value: String, create: Bool) {
        if let onPick {
            onPick(value, create)
        } else {
            selection = value
        }
        expanded = false
        query = ""
    }

    var body: some View {
        let displayLabel = selection.isEmpty ? emptyLabel : selection
        let isCurrent = !isCreated && !selection.isEmpty && selection == currentBranch
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)
        VStack(alignment: .leading, spacing: 6) {
            Button {
                withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
                    expanded.toggle()
                }
                if !expanded { query = "" }
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: "arrow.triangle.branch").font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted)
                    Text(displayLabel)
                        .font(.system(size: 12.5, design: .monospaced))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(1).truncationMode(.middle)
                    Spacer(minLength: 0)
                    if isCreated && !selection.isEmpty {
                        Text("新建")
                            .font(Theme.font(10.5, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentAccent)
                            .padding(.horizontal, 6).padding(.vertical, 2)
                            .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    } else if isCurrent {
                        Text("当前")
                            .font(Theme.font(10.5, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentAccent)
                            .padding(.horizontal, 6).padding(.vertical, 2)
                            .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    }
                    Image(systemName: "chevron.down")
                        .font(.system(size: 10, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                        .rotationEffect(.degrees(expanded ? 180 : 0))
                        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: expanded)
                }
                .padding(.horizontal, 10).frame(height: 36)
                .background(expanded ? Theme.nexAgentSurface : Theme.nexAgentInset, in: shape)
                .overlay(
                    shape.strokeBorder(expanded ? Theme.nexAgentAccent : (triggerHovered ? Theme.nexAgentBorderStrong : Theme.nexAgentBorder), lineWidth: 1)
                        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: expanded || triggerHovered)
                )
                .contentShape(Rectangle())
            }
            .buttonStyle(TonePressStyle(.row))
            #if os(macOS)
            .onHover { triggerHovered = $0 }
            #endif
            .accessibilityLabel(label)

            if expanded {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 6) {
                        Image(systemName: "magnifyingglass").font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted)
                        TextField(allowCreate ? "搜索分支或输入新分支名…" : "搜索分支…", text: $query)
                            .textFieldStyle(.plain)
                            .font(Theme.font(12.5))
                            .autocorrectionDisabled()
                            #if os(iOS)
                            .textInputAutocapitalization(.never)
                            #endif
                        if !query.isEmpty {
                            Button { query = "" } label: {
                                Image(systemName: "xmark.circle.fill").font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted)
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .padding(.horizontal, 8).frame(height: 32)
                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))

                    if filtered.isEmpty && !canCreate {
                        Text("没有匹配的分支").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                            .frame(maxWidth: .infinity).padding(.vertical, 12)
                    } else {
                        ScrollView {
                            LazyVStack(spacing: 2) {
                                ForEach(filtered) { option in
                                    let busy = option.value.isEmpty ? nil : occupiedBy?(option.value)
                                    let chosen = !isCreated && option.value == selection
                                    Button {
                                        pick(option.value, create: false)
                                    } label: {
                                        HStack(spacing: 8) {
                                            Text(option.label)
                                                .font(.system(size: 12.5, weight: chosen ? .semibold : .regular, design: .monospaced))
                                                .foregroundStyle(chosen ? Theme.nexAgentAccent : Theme.nexAgentInk)
                                                .lineLimit(1).truncationMode(.middle)
                                            Spacer(minLength: 0)
                                            if option.isCurrent {
                                                Text("当前")
                                                    .font(Theme.font(10.5, weight: .semibold))
                                                    .foregroundStyle(Theme.nexAgentAccent)
                                                    .padding(.horizontal, 6).padding(.vertical, 2)
                                                    .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                            }
                                            if let busy {
                                                Text(busy)
                                                    .font(Theme.font(10.5, weight: .semibold))
                                                    .foregroundStyle(Theme.nexAgentMuted)
                                                    .lineLimit(1)
                                                    .padding(.horizontal, 6).padding(.vertical, 2)
                                                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                            }
                                            if chosen {
                                                Image(systemName: "checkmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.nexAgentAccent)
                                            }
                                        }
                                        .padding(.horizontal, 8).frame(minHeight: 32)
                                        .background(chosen ? Theme.nexAgentSoft.opacity(0.65) : Color.clear, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                        .opacity(busy == nil ? 1 : 0.56)
                                        .contentShape(Rectangle())
                                    }
                                    .buttonStyle(TonePressStyle(.row))
                                    .disabled(busy != nil)
                                    .toneGlideItem(id: option.id, suppressed: busy != nil || chosen)
                                }
                                if canCreate {
                                    Divider().overlay(Theme.nexAgentBorder).padding(.vertical, 2)
                                    Button {
                                        pick(trimmedQuery, create: true)
                                    } label: {
                                        HStack(spacing: 6) {
                                            Image(systemName: "plus").font(.system(size: 11, weight: .semibold))
                                            Text("新建并切换：\(trimmedQuery)")
                                                .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                                                .lineLimit(1).truncationMode(.middle)
                                            Spacer(minLength: 0)
                                        }
                                        .foregroundStyle(Theme.nexAgentAccent)
                                        .padding(.horizontal, 8).frame(minHeight: 32)
                                        .contentShape(Rectangle())
                                    }
                                    .buttonStyle(TonePressStyle(.row))
                                    .toneGlideItem(id: "__create__")
                                }
                            }
                            .toneGlideContainer(fill: Theme.nexAgentInset, cornerRadius: 8)
                        }
                        .scrollBounceBehavior(.basedOnSize)
                        #if os(iOS)
                        .frame(maxHeight: 240)
                        #else
                        .frame(height: min(210, CGFloat(filtered.count) * 34 + (canCreate ? 40 : 0)))
                        #endif
                    }
                }
                .padding(6)
                .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.nexAgentBorder, lineWidth: 1))
            }
        }
    }
}

private enum AgentWorktreeTab: Hashable { case named, new }

/// Subtle interactive hit target inside the New Session context bar (hover fill on macOS, active fill on touch).
private struct AgentContextBarHit<Label: View>: View {
    var active = false
    var horizontalPadding: CGFloat = 5
    var verticalPadding: CGFloat = 3
    var cornerRadius: CGFloat = 6
    @ViewBuilder let label: () -> Label
    #if os(macOS)
    @State private var hovering = false
    #endif

    var body: some View {
        #if os(macOS)
        let highlighted = active || hovering
        #else
        let highlighted = active
        #endif
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        HStack(spacing: 4) { label() }
            .padding(.horizontal, horizontalPadding)
            .padding(.vertical, verticalPadding)
            .background(highlighted ? Theme.nexAgentInk.opacity(0.07) : Color.clear, in: shape)
            .contentShape(shape)
            #if os(macOS)
            .onHover { hovering = $0 }
            #endif
    }
}

/// Anchored single-purpose permission picker popover used by New Session on macOS, iPad, and iPhone.
private struct AgentPermissionPopover: View {
    let engine: CliEngine
    let modes: [CliPermissionMode]
    let selected: CliPermissionMode
    let onSelect: @MainActor (CliPermissionMode) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("操作权限")
                    .font(Theme.font(12, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentMuted)
                Spacer(minLength: 4)
            }
            .padding(.horizontal, 12)
            .padding(.top, 10)
            .padding(.bottom, 6)

            Divider().overlay(Theme.nexAgentBorder).padding(.horizontal, 10)

            VStack(alignment: .leading, spacing: 2) {
                ForEach(modes, id: \.self) { mode in
                    let isSelected = mode == selected
                    let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
                    Button {
                        onSelect(mode)
                    } label: {
                        HStack(spacing: 8) {
                            Image(systemName: mode == .full ? "checkmark.shield" : "exclamationmark.shield")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(mode == .full ? Theme.nexAgentMuted : Theme.approval)
                            Text(CliPermissions.label(engine: engine, mode: mode))
                                .font(Theme.font(13, weight: isSelected ? .semibold : .medium))
                                .foregroundStyle(Theme.nexAgentInk)
                                .lineLimit(1)
                            Spacer(minLength: 4)
                            if isSelected {
                                Image(systemName: "checkmark")
                                    .font(.system(size: 11.5, weight: .semibold))
                                    .foregroundStyle(Theme.nexAgentAccent)
                            }
                        }
                        .padding(.horizontal, 10)
                        .frame(minHeight: 34)
                        .background(isSelected ? Theme.nexAgentSoft.opacity(0.55) : Color.clear, in: shape)
                        .contentShape(shape)
                    }
                    .buttonStyle(TonePressStyle(.row))
                    .toneGlideItem(id: mode, suppressed: isSelected)
                    .accessibilityAddTraits(isSelected ? .isSelected : [])
                }
            }
            .padding(.horizontal, 6)
            .padding(.vertical, 6)
            .toneGlideContainer(fill: Theme.nexAgentInset, cornerRadius: ToneRadius.md)
        }
        .frame(width: 224, alignment: .leading)
        .background(Theme.nexAgentSurface)
        #if os(iOS)
        .presentationCompactAdaptation(.popover)
        #else
        .focusable()
        .focusEffectDisabled()
        .onKeyPress(.escape) {
            dismiss()
            return .handled
        }
        #endif
    }
}

enum CliCatalogLoadState: Equatable {
    case unloaded
    case loadedEmpty
    case loadedNonEmpty
    case failed
}

private enum NewSessionPicker: Hashable { case directory, engine, account, options, permissions, model, skills }

struct AgentNewSessionPage: View {
    let model: CliAgentsModel
    var client: CoreClient? = nil
    let target: AgentNewTarget
    var onOpenStatsDate: ((String) -> Void)? = nil
    let started: (CliSessionKey) -> Void
    @State private var calendarDays: [CliStatsCalendarDay] = []
    @State private var streakDays = 0
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    @State private var pushedStatsDate: String? = nil
    #endif
    @State private var deviceId = ""
    @State private var engine: CliEngine = .claude
    /// The account last picked for each computer and CLI.
    @State private var accountByKey = savedCliAccounts()
    @State private var managingAccounts = false
    @State private var managingAuthAccountId: String? = nil
    @State private var dir: AgentDirChoice?
    @State private var git = false
    @State private var branchInfo: CliGitBranches?
    @State private var selectedBranch = ""
    @State private var baseBranch = ""
    @State private var worktreeOn = false
    @State private var worktreeTab: AgentWorktreeTab = .new
    @State private var newWorktreeName = ""
    @State private var newBranch = ""
    @State private var namedWorktrees: [CliNamedWorktree] = []
    @State private var selectedNamedId = ""
    @State private var worktreeBranchInfo: CliGitBranches?
    @State private var worktreeBranch = ""
    @State private var worktreeCreateBranch = false
    @State private var worktreeDirtyAction: String?
    @State private var namedQuery = ""
    @State private var editingNamedId: String?
    @State private var editingNamedText = ""
    @State private var showStaleNamed = false
    @State private var worktreeBusy = false
    @State private var worktreeActionError = ""
    @State private var branchListExpanded = false
    /// the user's choice for uncommitted changes on a blocked dirty switch
    @State private var dirtyAction: String?
    @StateObject private var dictation = DictationController()
    private var dictating: Bool { dictation.isActive }
    @State private var message = ""
    @State private var textCards: [PastedTextCard] = []
    @State private var previewingPastedCard: PastedTextCard?
    @State private var composerInput = ComposerInput()
    #if os(macOS)
    @State private var suppressPasteDetect = false
    #endif
    /// Return, the send key and a dictation send can land together; one tap starts one session.
    @State private var lastStartAt: Date?
    @State private var chosenModel = ""
    @State private var effort = ""
    private static let savedPermissionsKey = "nexagent.new-session.permissions"

    private static func loadSavedPermissions() -> [CliEngine: CliPermissionMode] {
        guard let raw = UserDefaults.standard.dictionary(forKey: savedPermissionsKey) as? [String: String] else { return [:] }
        var out: [CliEngine: CliPermissionMode] = [:]
        // Antigravity starts each new session form with full access, including after an old default was saved.
        for engine in CliEngine.allCases where engine != .agy && engine != .pi {
            if let value = raw[engine.rawValue],
               let mode = CliPermissionMode(rawValue: engine == .claude && value == "auto" ? "ask" : value),
               CliPermissions.modes(engine: engine, features: ["permissions", "permissionModes"]).contains(mode) {
                out[engine] = mode
            }
        }
        return out
    }

    private static func savePermission(_ mode: CliPermissionMode, for engine: CliEngine) {
        guard engine != .agy && engine != .pi else { return }
        var raw = (UserDefaults.standard.dictionary(forKey: savedPermissionsKey) as? [String: String]) ?? [:]
        raw[engine.rawValue] = mode.rawValue
        UserDefaults.standard.set(raw, forKey: savedPermissionsKey)
    }

    @State private var modeOf: [CliEngine: CliPermissionMode] = AgentNewSessionPage.loadSavedPermissions()
    @State private var images: [CliImageUpload] = []
    @State private var files: [CliFileUpload] = []
    @State private var imageError = ""
    #if os(iOS)
    @State private var showPhotoTray = false
    #else
    @State private var showImageImporter = false
    #endif
    #if os(iOS)
    @Environment(\.dismiss) private var dismiss
    #endif
    #if os(iOS)
    @State private var keyboardDismissBridge = IOSKeyboardDismissBridge()
    #endif
    @State private var catalog = CliModelCatalog()
    @State private var catalogScope = ""
    @State private var catalogState: CliCatalogLoadState = .unloaded
    @State private var chosenModelFromUser = false
    @State private var lastModelScope = ""
    @State private var modelLoadGeneration = 0
    @State private var loadingModels = false
    @State private var modelError = ""
    /// the user chose the CLI: a computer that can look for its CLIs again keeps it even when missing
    @State private var pickedEngine = false
    @State private var probing = false
    @State private var probeError = ""
    @State private var picker: NewSessionPicker?
    #if os(iOS)
    @State private var focused = false
    #else
    @FocusState private var focused: Bool
    #endif

    private func presenting(_ target: NewSessionPicker) -> Binding<Bool> {
        Binding(get: { picker == target }, set: { open in
            if open { picker = target }
            else if picker == target { picker = nil }
        })
    }

    private var device: CliDevice? { model.device(deviceId) }
    private var activeAccount: CliAccountView? {
        guard supportsAccounts else { return nil }
        return resolveCliAccount(device?.accounts, engine: engine, preferredId: accountByKey["\(deviceId)\n\(engine.rawValue)"])
    }
    private var accountUnauth: Bool {
        guard let st = activeAccount?.status else { return false }
        return st == .unauth || st == .missing || st == .conflict
    }
    private var accountError: String? {
        guard accountUnauth, let acc = activeAccount else { return nil }
        if acc.api != nil { return "\(agentName(engine))「\(acc.name)」\(acc.statusDetail ?? "配置不可用")" }
        let suffix = acc.status == .unauth ? "未登录" : acc.status == .missing ? "目录缺失" : "配置冲突"
        return "\(agentName(engine))「\(acc.name)」\(suffix)"
    }
    private var supportsAccounts: Bool {
        device?.cliAgents?.features.contains("accounts") == true
    }
    private var engines: [CliEngine] {
        let known = startable.filter { device?.cliAgents?.engines.contains($0) == true }
        if device?.online == false && device?.wakeable == true { return known.isEmpty ? startable : known }
        return known.filter { CliSessions.deviceBlocker(device, engine: $0) == nil }
    }
    private var blocker: String? { CliSessions.deviceBlocker(device, engine: engine) }
    private var missingPickable: Bool { device?.online == true && device?.cliAgents?.features.contains("probe") == true }
    private func isReprobable(status: String?) -> Bool {
        status != nil && status == blocker && CliSessions.canReprobe(device, engine: engine)
    }
    private var permissionModes: [CliPermissionMode] { CliPermissions.modes(engine: engine, features: device?.cliAgents?.features ?? []) }
    private var selectedPermissions: CliPermissionMode {
        let preferred = modeOf[engine] ?? .full
        if permissionModes.contains(preferred) { return preferred }
        return permissionModes.contains(.full) ? .full : permissionModes.first ?? .full
    }
    private var canPickBranch: Bool { device?.cliAgents?.features.contains("gitBranch") == true }
    private var activeNamed: [CliNamedWorktree] { CliWorktrees.sortByRecency(namedWorktrees.filter { !$0.stale }) }
    private var staleNamed: [CliNamedWorktree] { CliWorktrees.sortByRecency(namedWorktrees.filter(\.stale)) }
    private var selectedNamed: CliNamedWorktree? {
        guard worktreeOn, worktreeTab == .named else { return nil }
        return activeNamed.first { $0.id == selectedNamedId }
    }
    private var gitRoot: String? { branchInfo?.repoRoot ?? branchInfo?.worktrees.first?.path }
    private var repoRoot: String { gitRoot ?? dir?.path ?? "" }
    private var rawWorktrees: [CliGitWorktree] {
        let live = worktreeBranchInfo?.worktrees ?? []
        return live.isEmpty ? (branchInfo?.worktrees ?? []) : live
    }
    private var canUseNamedWorktrees: Bool { canPickBranch }
    private var customNewWorktreeName: String { newWorktreeName.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var launchCwd: String {
        if creatingNewWorktree { return repoRoot.isEmpty ? (dir?.path ?? "") : repoRoot }
        return selectedNamed?.path ?? dir?.path ?? ""
    }
    private var switchingInPlace: Bool { !worktreeOn && !selectedBranch.isEmpty && selectedBranch != branchInfo?.current }
    private var dirtySwitchError: String? {
        guard switchingInPlace, branchInfo?.dirty == true, dirtyAction == nil else { return nil }
        return "当前目录有未提交改动"
    }
    private var worktreeCurrentBranch: String? { worktreeBranchInfo?.current ?? selectedNamed?.branch }
    private var worktreeBranches: [String] {
        let live = worktreeBranchInfo?.branches ?? []
        return live.isEmpty ? (branchInfo?.branches ?? []) : live
    }
    private var worktreeDirty: Bool { worktreeBranchInfo?.dirty == true }
    private var effectiveWorktreeBranch: String { worktreeBranch.isEmpty ? (worktreeCurrentBranch ?? "") : worktreeBranch }
    private var worktreeSwitching: Bool {
        selectedNamed != nil && !effectiveWorktreeBranch.isEmpty && (worktreeCreateBranch || effectiveWorktreeBranch != worktreeCurrentBranch)
    }
    private var worktreeDirtySwitch: Bool { worktreeSwitching && worktreeDirty }
    private var worktreeDirtyError: String? {
        guard worktreeDirtySwitch, worktreeDirtyAction == nil else { return nil }
        return "该工作树有未提交改动"
    }
    private var creatingNewWorktree: Bool { worktreeOn && worktreeTab == .new }
    private var branchError: String? {
        if creatingNewWorktree { return CliLaunches.branchProblem(newBranch) }
        if worktreeOn && worktreeTab == .named {
            if selectedNamed == nil { return "请选择一个常用工作树" }
            if worktreeCreateBranch, let p = CliLaunches.branchProblem(worktreeBranch) { return p }
            return worktreeDirtyError
        }
        return dirtySwitchError
    }
    private var optionsHelp: String {
        if let named = selectedNamed {
            return "\(named.name) · \(effectiveWorktreeBranch.isEmpty ? "分离 HEAD" : effectiveWorktreeBranch)"
        }
        if worktreeOn && worktreeTab == .named { return "常用工作树" }
        if worktreeOn {
            let head = customNewWorktreeName.isEmpty ? "Worktree" : customNewWorktreeName
            let parts = [head, baseBranch.isEmpty ? "" : "基于 \(baseBranch)", newBranch].filter { !$0.isEmpty }
            return parts.joined(separator: " · ")
        }
        return selectedBranch.isEmpty ? "分支与 Worktree" : "分支 · \(selectedBranch)"
    }
    private struct NewSessionDraftState {
        let isCompact: Bool
        let tooLong: Bool
    }

    private func evaluateDraftState() -> NewSessionDraftState {
        let hasDraft = PastedTextCard.hasNonWhitespace(message)
        let tooLong = PastedTextCard.exceedsUTF8Limit(
            draft: message,
            hasDraft: hasDraft,
            cards: textCards,
            limit: CoreClient.cliMaxSendBytes
        )
        let isCompact = hasDraft && CliCompact.instructions(in: message, engine: engine) != nil
        return NewSessionDraftState(isCompact: isCompact, tooLong: tooLong)
    }

    private var fullMessage: String {
        textCards.isEmpty ? message.trimmingCharacters(in: .whitespacesAndNewlines) : PastedTextCard.combine(draft: message, cards: textCards)
    }
    private var canChoose: Bool { device?.cliAgents?.features.contains("launchOptions") == true }
    private var deviceOnline: Bool { device?.online == true }
    private var canListModels: Bool { device?.cliAgents?.features.contains("models") == true }
    private var catalogInvalidationGen: Int {
        deviceId.isEmpty ? 0 : model.catalogInvalidationGeneration(deviceId: deviceId, engine: engine)
    }
    private var modelPickerNote: String {
        if canChoose { return "" }
        if device == nil { return "等待电脑连接" }
        if !deviceOnline { return "电脑当前离线" }
        if device?.cliAgents == nil { return "正在同步电脑能力…" }
        return "电脑端版本过旧，升级后可用"
    }
    private var canChoosePermissions: Bool { !permissionModes.isEmpty }
    private var currentCatalogScope: String { "\(deviceId)\n\(engine.rawValue)\n\(activeAccount?.id ?? "")" }
    private var activeCatalog: CliModelCatalog {
        if catalogScope == currentCatalogScope { return catalog }
        return deviceId.isEmpty ? CliModelCatalog() : (model.cachedModels(deviceId: deviceId, engine: engine, accountId: activeAccount?.id) ?? CliModelCatalog())
    }
    private var activeCatalogState: CliCatalogLoadState {
        if catalogScope == currentCatalogScope { return catalogState }
        if !deviceId.isEmpty,
           let cached = model.cachedModels(deviceId: deviceId, engine: engine, accountId: activeAccount?.id),
           !cached.models.isEmpty {
            return .loadedNonEmpty
        }
        return .unloaded
    }
    private var isDynamicCatalogEngine: Bool { engine == .pi || engine == .agy || engine == .zcode }
    private var isDynamicChosenModelOmitted: Bool {
        guard isDynamicCatalogEngine, !chosenModel.isEmpty else { return false }
        switch activeCatalogState {
        case .loadedNonEmpty:
            return !activeCatalog.models.contains(where: { $0.id == chosenModel })
        case .loadedEmpty:
            return true
        case .unloaded, .failed:
            return !chosenModelFromUser
        }
    }
    private var outboundChosenModel: String {
        isDynamicChosenModelOmitted ? "" : chosenModel
    }
    private var outboundEffort: String {
        guard !effort.isEmpty else { return "" }
        let targetModel = outboundChosenModel
        let validEfforts = offeredEfforts(for: targetModel)
        if isDynamicCatalogEngine {
            switch activeCatalogState {
            case .loadedNonEmpty:
                guard !validEfforts.isEmpty, validEfforts.contains(effort) else { return "" }
            case .loadedEmpty:
                return ""
            case .unloaded, .failed:
                if !chosenModelFromUser { return "" }
            }
        }
        return CliLaunches.resolveEffort(engine: engine, offered: validEfforts, preferred: effort) ?? ""
    }
    private var fallbackModel: String { activeCatalog.current ?? "" }
    private func offeredEfforts(for modelId: String) -> [String] {
        let m = modelId.isEmpty ? fallbackModel : modelId
        let explicit = activeCatalog.models.first { $0.id == m }?.efforts
        if engine == .pi || engine == .agy || engine == .zcode {
            return explicit ?? []
        }
        if let explicit, !explicit.isEmpty { return explicit }
        return CliLaunches.efforts[engine] ?? []
    }
    private var offered: [String] { offeredEfforts(for: chosenModel) }
    private func selectModel(_ nextModel: String) {
        chosenModel = nextModel
        chosenModelFromUser = true
        let nextOffered = offeredEfforts(for: nextModel)
        if nextOffered.isEmpty {
            effort = ""
        } else if engine == .pi || engine == .agy || engine == .zcode {
            if !nextModel.isEmpty {
                let catalogDefault = activeCatalog.currentEffort?.isEmpty == false ? activeCatalog.currentEffort : nil
                let preferred = effort.isEmpty ? (catalogDefault ?? "high") : effort
                effort = CliLaunches.resolveEffort(engine: engine, offered: nextOffered, preferred: preferred) ?? nextOffered.first ?? ""
            } else if !effort.isEmpty && !nextOffered.contains(effort) {
                effort = ""
            }
        } else if !effort.isEmpty && !nextOffered.contains(effort) {
            effort = CliLaunches.resolveEffort(engine: engine, offered: nextOffered, preferred: effort) ?? ""
        }
    }
    private var effortLevels: [String] {
        engine == .pi || engine == .agy || engine == .zcode ? offered : CliLaunches.reasoningLevels
    }
    private var selectedEffort: String {
        let preferred = effort.isEmpty ? activeCatalog.currentEffort : effort
        if engine == .pi || engine == .agy || engine == .zcode {
            return CliLaunches.resolveEffort(engine: engine, offered: offered, preferred: preferred ?? "high") ?? ""
        }
        return CliLaunches.reasoningChoice(preferred)
    }
    private var resolvedEffort: String? {
        CliLaunches.resolveEffort(engine: engine, offered: offered, preferred: selectedEffort)
    }
    private func isReady(for draftState: NewSessionDraftState) -> Bool {
        blocker == nil && !accountUnauth && device != nil && engines.contains(engine)
            && dir != nil && branchError == nil && !draftState.tooLong && !draftState.isCompact
    }

    private func statusLine(for draftState: NewSessionDraftState) -> String? {
        if deviceId.isEmpty { return "等待电脑连接" }
        if draftState.isCompact { return "仅可在已有会话中压缩上下文" }
        return blocker ?? accountError ?? branchError ?? (draftState.tooLong ? "内容太长" : nil) ?? (dir == nil ? "先选择工作目录" : nil)
    }

    private func markProgrammaticMessageInsert() {
        composerInput.finishComposing()
        #if os(macOS)
        suppressPasteDetect = true
        #endif
    }

    private func expandPastedCardToInput(_ card: PastedTextCard) {
        guard textCards.contains(where: { $0.id == card.id }) else {
            if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
            return
        }
        markProgrammaticMessageInsert()
        message = PastedTextCard.appendToDraft(message, cardText: card.text)
        textCards.removeAll { $0.id == card.id }
        if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
        focused = true
    }

    private func removePastedCard(_ card: PastedTextCard) {
        textCards.removeAll { $0.id == card.id }
        if previewingPastedCard?.id == card.id { previewingPastedCard = nil }
    }

    var body: some View {
        #if os(macOS)
        HStack(spacing: 0) {
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    Text("新建会话").font(Theme.font(15, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                    Spacer()
                }
                .workspaceHeaderRow()
                .background(Theme.nexAgentCanvas)
                Divider().overlay(Theme.nexAgentBorder)

                ScrollView {
                    VStack(spacing: 20) {
                        VStack(spacing: 14) {
                            brandHeader
                            if !calendarDays.isEmpty {
                                AgentTokenCalendarView(days: calendarDays, streak: streakDays, compact: true, onSelectDate: onOpenStatsDate)
                                    .frame(maxWidth: 780)
                                    .padding(.horizontal, 20)
                            }
                        }
                        composerStage
                        Spacer(minLength: 24)
                    }
                    .padding(.top, 28)
                    .frame(maxWidth: .infinity)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)

            if let card = previewingPastedCard {
                Rectangle().fill(Theme.nexAgentBorder).frame(width: 1)
                PastedTextPreviewPane(
                    card: card,
                    surface: .nexAgent,
                    onShowInInput: { expandPastedCardToInput(card) },
                    onRemove: { removePastedCard(card) },
                    onClose: { previewingPastedCard = nil }
                )
                .frame(width: 360)
            }
        }
        .background(Theme.nexAgentCanvas)
        .modifier(newSessionLifecycle)
        .onChange(of: message) { oldText, newText in
            if suppressPasteDetect {
                suppressPasteDetect = false
            } else if !dictating, let pasted = PastedTextCard.detectInsertedPaste(old: oldText, new: newText) {
                suppressPasteDetect = true
                message = oldText
                textCards.append(PastedTextCard(text: pasted))
            }
        }
        .task(id: client?.statsCache.generation) {
            calendarDays = []
            streakDays = 0
            guard let client else { return }
            if let ov = try? await client.cachedStatsOverview(), ov.configured, !Task.isCancelled {
                calendarDays = ov.calendar
                streakDays = ov.summary?.currentStreakDays ?? 0
            }
        }
        #else
        VStack(spacing: 0) {
            GeometryReader { area in
                ScrollView {
                    VStack(spacing: 12) {
                        brandHeader
                        if !calendarDays.isEmpty {
                            AgentTokenCalendarView(days: calendarDays, streak: streakDays, compact: true) { date in
                                if let onOpenStatsDate {
                                    onOpenStatsDate(date)
                                } else {
                                    pushedStatsDate = date
                                }
                            }
                            .frame(maxWidth: 780)
                            .padding(.horizontal, 12)
                        }
                    }
                    .padding(.top, 16)
                    .padding(.bottom, 14)
                    .frame(maxWidth: .infinity, minHeight: area.size.height, alignment: .top)
                    .contentShape(Rectangle())
                }
                .scrollDismissesKeyboard(.interactively)
                .iosDismissKeyboardOnTapAndSwipeDown(
                    bridge: keyboardDismissBridge,
                    enabled: picker == nil && !managingAccounts && previewingPastedCard == nil
                )
            }

            composerStage
                .iosKeyboardDismissScope(bridge: keyboardDismissBridge)
                .padding(.top, 8)
                .padding(.bottom, 10)
        }
        .onAppear {
            keyboardDismissBridge.register(owner: composerInput, input: composerInput) {
                composerInput.cancelPendingFocus()
                focused = false
            }
        }
        .onDisappear {
            keyboardDismissBridge.unregister(owner: composerInput)
        }
        .navigationDestination(item: $pushedStatsDate) { date in
            if let client {
                AgentStatsView(client: client, devices: model.devices, focusDate: date)
                    .toolbar(.visible, for: .navigationBar)
            }
        }
        .task(id: client?.statsCache.generation) {
            calendarDays = []
            streakDays = 0
            guard let client else { return }
            if let ov = try? await client.cachedStatsOverview(), ov.configured, !Task.isCancelled {
                calendarDays = ov.calendar
                streakDays = ov.summary?.currentStreakDays ?? 0
            }
        }
        .background(Theme.nexAgentCanvas)
        .navigationTitle("新建会话")
        .navigationBarTitleDisplayMode(.inline)
        .navigationBarBackButtonHidden()
        .toolbar {
            ToolbarItem(placement: .topBarLeading) {
                Button { dismiss() } label: { Image(systemName: "sidebar.left") }
                    .accessibilityLabel("打开会话目录")
            }
        }
        .sheet(isPresented: presenting(.directory)) {
            AgentDirectoryBrowser(model: model, deviceId: $deviceId, start: dir) { choice in
                dir = choice; picker = nil
            }
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
        }
        .sheet(isPresented: presenting(.options)) {
            NavigationStack {
                ScrollView {
                    sessionOptions
                        .padding(16)
                }
                .background(Theme.nexAgentCanvas)
                .navigationTitle("分支与 Worktree")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .topBarTrailing) {
                        Button("完成") { picker = nil }
                    }
                }
            }
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
        }
        .sheet(item: $previewingPastedCard) { card in
            PastedTextPreviewPane(
                card: card,
                surface: .nexAgent,
                onShowInInput: { expandPastedCardToInput(card) },
                onRemove: { removePastedCard(card) },
                onClose: { previewingPastedCard = nil }
            )
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
        }
        .modifier(newSessionLifecycle)
        #endif
    }

    private var brandHeader: some View {
        HStack(spacing: 9) {
            BrandMark(size: 32, agent: true)
            Text("NexAgent")
                .font(Theme.font(20, weight: .semibold))
                .foregroundStyle(Theme.nexAgentInk)
        }
        .frame(maxWidth: .infinity, alignment: .center)
    }

    private var composerStage: some View {
        let draftState = evaluateDraftState()
        let currentStatus = statusLine(for: draftState)
        let canStart = isReady(for: draftState)
        return VStack(alignment: .leading, spacing: 8) {
            if !usesIntegratedTopCap {
                mobileContextCard
            }
            if let line = probeError.isEmpty ? currentStatus : probeError {
                HStack(spacing: 8) {
                    Text(line).font(.caption).foregroundStyle(Theme.danger).lineLimit(1)
                    if isReprobable(status: currentStatus) {
                        Button(probing ? "正在检测…" : "重新检测") { Task { await reprobe() } }
                            .font(.caption).buttonStyle(.bordered).controlSize(.small).disabled(probing)
                    } else if accountUnauth, let acc = activeAccount, supportsAccounts {
                        Button(acc.api != nil ? "编辑配置" : "前往登录") {
                            managingAuthAccountId = acc.id
                            managingAccounts = true
                        }
                        .font(.caption).buttonStyle(.bordered).controlSize(.small)
                    }
                }
                .padding(.horizontal, 4)
            }
            box(canStart: canStart)
        }
        .sheet(isPresented: $managingAccounts) {
            if let dev = device {
                CliAccountManagerSheet(
                    client: client ?? model.currentClient,
                    deviceId: dev.id,
                    deviceName: dev.name,
                    model: model,
                    initialAuthAccountId: managingAuthAccountId
                )
            }
        }
        .onChange(of: showsAccountControl) { _, shown in
            if !shown && picker == .account { picker = nil }
        }
        .onChange(of: canChoosePermissions) { _, shown in
            if !shown && picker == .permissions { picker = nil }
        }
        .frame(maxWidth: 780)
        #if os(iOS)
        .padding(.horizontal, 12)
        #else
        .padding(.horizontal, 20)
        #endif
    }

    private var newSessionLifecycle: some ViewModifier {
        NewSessionLifecycleModifier(
            presentingSkills: presenting(.skills),
            deviceId: deviceId,
            engine: engine,
            accountId: activeAccount?.id ?? "",
            deviceOnline: deviceOnline,
            canListModels: canListModels,
            catalogInvalidationGen: catalogInvalidationGen,
            dir: dir,
            launchCwd: launchCwd,
            canPickBranch: canPickBranch,
            model: model,
            engines: engines,
            picker: picker,
            onPickSkill: { skill in markProgrammaticMessageInsert(); message = skill.adding(to: message, engine: engine); focused = true },
            onPickerChange: { next in
                if next == .model {
                    retryModelsIfNeeded()
                }
                if next != .options {
                    branchListExpanded = false
                    editingNamedId = nil
                    worktreeActionError = ""
                }
            },
            onAppear: { setUp(); focused = true },
            onDevicesChange: { setUp() },
            onDeviceChange: { prev in if !prev.isEmpty { dir = nil } },
            onEnginesChange: { available in if !available.contains(engine), let first = available.first, !(pickedEngine && missingPickable) { engine = first } },
            onLoadModels: {
                let scope = deviceId.isEmpty ? "" : currentCatalogScope
                let scopeChanged = scope != lastModelScope
                lastModelScope = scope
                if scopeChanged {
                    chosenModel = ""; chosenModelFromUser = false; effort = ""; probeError = ""
                    let cached = deviceId.isEmpty ? nil : model.cachedModels(deviceId: deviceId, engine: engine, accountId: activeAccount?.id)
                    catalog = cached ?? CliModelCatalog()
                    catalogScope = scope
                    catalogState = (cached?.models.isEmpty == false) ? .loadedNonEmpty : .unloaded
                    modelError = ""
                }
                await reloadModels()
            },
            onCheckGit: { await checkGit() },
            selectedWorktreeKey: "\(deviceId)\n\(selectedNamed?.id ?? "")\n\(selectedNamed?.path ?? "")",
            onCheckWorktreeGit: { await checkSelectedWorktreeGit() }
        )
    }

    private func reloadModels() async {
        modelLoadGeneration &+= 1
        let generation = modelLoadGeneration
        guard !deviceId.isEmpty else {
            loadingModels = false
            modelError = ""
            return
        }
        let targetDevice = deviceId
        let targetEngine = engine
        let targetAccount = activeAccount?.id
        let scope = "\(targetDevice)\n\(targetEngine.rawValue)\n\(targetAccount ?? "")"
        if catalogScope != scope {
            let cached = model.cachedModels(deviceId: targetDevice, engine: targetEngine, accountId: targetAccount)
            catalog = cached ?? CliModelCatalog()
            catalogScope = scope
            catalogState = (cached?.models.isEmpty == false) ? .loadedNonEmpty : .unloaded
        }
        let previousError = modelError
        loadingModels = true
        modelError = ""
        defer {
            if modelLoadGeneration == generation && deviceId == targetDevice && engine == targetEngine && activeAccount?.id == targetAccount {
                loadingModels = false
            }
        }
        do {
            let options = try await model.loadModels(deviceId: targetDevice, engine: targetEngine, accountId: targetAccount)
            guard !Task.isCancelled, modelLoadGeneration == generation,
                  deviceId == targetDevice, engine == targetEngine, activeAccount?.id == targetAccount else { return }
            catalog = options
            catalogScope = scope
            catalogState = options.models.isEmpty ? .loadedEmpty : .loadedNonEmpty
            modelError = ""
            if isDynamicCatalogEngine && !chosenModel.isEmpty
                && (options.models.isEmpty || !options.models.contains(where: { $0.id == chosenModel })) {
                chosenModelFromUser = false
            }
        } catch {
            if error is CancellationError || CoreError.wrap(error).kind == .cancelled || Task.isCancelled {
                if modelLoadGeneration == generation && deviceId == targetDevice && engine == targetEngine && activeAccount?.id == targetAccount && modelError.isEmpty {
                    modelError = previousError
                }
                return
            }
            guard modelLoadGeneration == generation,
                  deviceId == targetDevice, engine == targetEngine, activeAccount?.id == targetAccount else { return }
            if catalogScope != scope || catalog.models.isEmpty {
                catalog = CliModelCatalog(models: CliLaunches.fallbackModels[targetEngine] ?? [])
                catalogScope = scope
            }
            catalogState = .failed
            modelError = CliErrorText.text(for: error, fallback: "获取模型失败")
        }
    }

    private func retryModelsIfNeeded() {
        guard !loadingModels, !deviceId.isEmpty, canListModels,
              !modelError.isEmpty || activeCatalog.models.isEmpty || activeCatalogState == .loadedEmpty || activeCatalogState == .failed else { return }
        loadingModels = true
        Task { await reloadModels() }
    }

    /// The computer looks for its CLIs again; its new row arrives with the device list, and the message, folder and options stay.
    private func reprobe() async {
        guard !deviceId.isEmpty, !probing else { return }
        probing = true; probeError = ""
        defer { probing = false }
        do { try await model.probe(deviceId: deviceId) } catch { probeError = CliErrorText.text(for: error, fallback: "检测失败") }
    }

    private func selectNamed(_ item: CliNamedWorktree?) {
        selectedNamedId = item?.id ?? ""
        worktreeBranch = item?.branch ?? ""
        worktreeCreateBranch = false
        worktreeDirtyAction = nil
        branchListExpanded = false
    }

    private func checkSelectedWorktreeGit() async {
        worktreeBranchInfo = nil
        guard let selected = selectedNamed, canPickBranch, !deviceId.isEmpty else { return }
        if let info = await model.branches(deviceId: deviceId, cwd: selected.path) {
            guard !Task.isCancelled else { return }
            worktreeBranchInfo = info
            if let current = info.current, !current.isEmpty {
                if worktreeBranch.isEmpty { worktreeBranch = current }
                if let idx = namedWorktrees.firstIndex(where: { $0.id == selected.id }) {
                    namedWorktrees[idx].branch = current
                }
            }
        }
    }

    private func setUp() {
        guard deviceId.isEmpty else { return }
        let initial = target.deviceId.flatMap { model.device($0) }
        let usable = model.devices.filter { $0.online && CliSessions.deviceBlocker($0) == nil }
        let preferred = usable.first { $0.id == target.deviceId } ?? usable.first
            ?? initial.flatMap { $0.wakeable ? $0 : nil }
            ?? model.devices.first { $0.wakeable }
            ?? model.devices.first { $0.online }
            ?? model.devices.first
        guard let preferred else { return }
        deviceId = preferred.id
        if let first = engines.first, !engines.contains(engine) { engine = first }
        let matchingCwd = target.deviceId == nil || target.deviceId == deviceId ? target.cwd : nil
        let start = matchingCwd ?? CliSessions.recentCwds(model.sessions, deviceId: deviceId).first
        dir = start.map { AgentDirChoice(path: $0, create: false) }
    }

    private func checkGit() async {
        worktreeOn = false
        worktreeTab = .new
        newWorktreeName = ""
        newBranch = ""
        namedWorktrees = []
        selectedNamedId = ""
        worktreeBranchInfo = nil
        worktreeBranch = ""
        worktreeCreateBranch = false
        worktreeDirtyAction = nil
        editingNamedId = nil
        worktreeActionError = ""
        git = false
        branchInfo = nil
        selectedBranch = ""
        baseBranch = ""
        dirtyAction = nil
        guard deviceOnline, let dir, !dir.create else { return }
        let listing = try? await model.dirs(deviceId: deviceId, path: dir.path)
        guard !Task.isCancelled else { return }
        if listing?.git == true { git = true }
        else if !canPickBranch { git = false; worktreeOn = false }
        guard canPickBranch else { return }
        if let info = await model.branches(deviceId: deviceId, cwd: dir.path) {
            guard !Task.isCancelled else { return }
            branchInfo = info
            namedWorktrees = info.namedWorktrees
            if info.git {
                git = true
                // Prefer main or master when it can be checked out in the project directory.
                let fallback = info.current.flatMap { info.branches.contains($0) ? $0 : nil } ?? ""
                let preferred = info.branches.contains("main") ? "main" : info.branches.contains("master") ? "master" : fallback
                let occupied = CliWorktrees.occupiedBranchLabel(branch: preferred, activePath: dir.path,
                    worktrees: info.worktrees, repoRoot: info.repoRoot, namedWorktrees: info.namedWorktrees) != nil
                selectedBranch = info.dirty || occupied ? fallback : preferred
                baseBranch = ""
            } else {
                git = false
                worktreeOn = false
            }
        } else if !Task.isCancelled, listing?.git != true {
            git = false
            worktreeOn = false
        }
    }

    private var usesIntegratedTopCap: Bool {
        #if os(macOS)
        true
        #else
        horizontalSizeClass == .regular
        #endif
    }

    private var engineAccounts: [CliAccountView] {
        model.accounts(for: deviceId, engine: engine)
    }

    private var showsAccountControl: Bool {
        supportsAccounts && activeAccount != nil && (engineAccounts.count > 1 || accountUnauth)
    }

    private var accountStatusColor: Color? {
        activeAccount.flatMap { cliAccountStatusLabel($0)?.color }
    }

    private var desktopBranchLabel: String {
        if let named = selectedNamed {
            return worktreeSwitching ? "\(named.name) · \(effectiveWorktreeBranch)" : named.name
        }
        if worktreeOn && worktreeTab == .named { return "常用工作树" }
        if worktreeOn { return customNewWorktreeName.isEmpty ? "Worktree" : customNewWorktreeName }
        return selectedBranch
    }

    private var mobileBranchText: String {
        if let named = selectedNamed {
            return effectiveWorktreeBranch.isEmpty ? named.name : effectiveWorktreeBranch
        }
        if worktreeOn && worktreeTab == .named { return "常用工作树" }
        if worktreeOn {
            let trimmed = newBranch.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? "Worktree" : trimmed
        }
        return selectedBranch
    }

    private var mobileWorktreeBadge: String? {
        guard worktreeOn else { return nil }
        if let named = selectedNamed { return named.name }
        return customNewWorktreeName.isEmpty ? "Worktree" : customNewWorktreeName
    }

    @ViewBuilder
    private func harnessPickerPopover(width: CGFloat) -> some View {
        AgentHarnessPicker(
            startable: startable,
            installedEngines: engines,
            selectedEngine: engine,
            accountsForEngine: { model.accounts(for: deviceId, engine: $0) },
            preferredAccountId: { e in
                e == engine ? activeAccount?.id : accountByKey["\(deviceId)\n\(e.rawValue)"]
            },
            agyNeedsUpdate: device?.cliAgents?.agyNeedsUpdate == true,
            missingPickable: missingPickable,
            supportsAccounts: supportsAccounts,
            popoverWidth: width,
            onSelectEngine: { e in
                if engine != e {
                    chosenModel = ""; chosenModelFromUser = false; effort = ""; probeError = ""
                }
                engine = e
                pickedEngine = true
                picker = nil
            },
            onManageAccounts: {
                managingAuthAccountId = nil
                managingAccounts = true
            }
        )
    }

    @ViewBuilder
    private func accountPickerPopover(width: CGFloat) -> some View {
        CliAccountSwitchPopover(
            engine: engine,
            accounts: engineAccounts,
            activeAccountId: activeAccount?.id,
            title: "\(agentName(engine)) 账号",
            popoverWidth: width,
            onSelect: { acc in
                if accountByKey["\(deviceId)\n\(engine.rawValue)"] != acc.id {
                    chosenModel = ""; chosenModelFromUser = false; effort = ""; probeError = ""
                }
                accountByKey["\(deviceId)\n\(engine.rawValue)"] = acc.id
                // The default is not a pick: a later change of default should reach the next form too.
                saveCliAccount(acc.isDefault ? nil : acc.id, deviceId: deviceId, engine: engine)
                picker = nil
            },
            onManageAccounts: {
                managingAuthAccountId = nil
                managingAccounts = true
            }
        )
    }

    @ViewBuilder
    private var permissionPickerPopover: some View {
        AgentPermissionPopover(
            engine: engine,
            modes: permissionModes,
            selected: selectedPermissions,
            onSelect: { mode in
                modeOf[engine] = mode
                Self.savePermission(mode, for: engine)
                picker = nil
            }
        )
    }

    /// Style 2 (Desktop & iPad regular): single-line context bar fused into the top of the composer card.
    private var desktopContextCap: some View {
        HStack(spacing: 10) {
            HStack(spacing: 4) {
                Button { picker = picker == .engine ? nil : .engine } label: {
                    AgentContextBarHit(active: picker == .engine, horizontalPadding: 5, verticalPadding: 3) {
                        AgentEngineIcon(engine: engine, tone: .idle, size: 18, showStatusDot: false)
                        Text(agentName(engine))
                            .font(Theme.font(12.5, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(1)
                            .fixedSize()
                    }
                }
                .buttonStyle(.plain)
                .disabled(device?.wakeable != true && (device?.online != true || device?.cliAgents == nil))
                .accessibilityLabel("运行工具")
                .popover(isPresented: presenting(.engine), arrowEdge: .bottom) {
                    harnessPickerPopover(width: 296)
                }

                if showsAccountControl, let acc = activeAccount {
                    MaxWidthCap(maxWidth: 136) {
                        Button { picker = picker == .account ? nil : .account } label: {
                            AgentContextBarHit(active: picker == .account, horizontalPadding: 4, verticalPadding: 3) {
                                Text("· \(acc.name)")
                                    .font(Theme.font(12, weight: .medium))
                                    .foregroundStyle(accountStatusColor ?? Theme.nexAgentMuted)
                                    .lineLimit(1)
                                    .truncationMode(.tail)
                            }
                        }
                        .buttonStyle(.plain)
                        .help("账号 · \(acc.name)")
                        .accessibilityLabel("账号")
                        .accessibilityValue(acc.name)
                        .popover(isPresented: presenting(.account), arrowEdge: .bottom) {
                            accountPickerPopover(width: 316)
                        }
                    }
                }
            }
            .layoutPriority(1)

            Spacer(minLength: 8)

            HStack(spacing: 4) {
                MaxWidthCap(maxWidth: 156) {
                    Button { picker = picker == .directory ? nil : .directory } label: {
                        if let dir {
                            AgentContextBarHit(active: picker == .directory, horizontalPadding: 5, verticalPadding: 3) {
                                Text(CliPaths.name(dir.path))
                                    .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                    .lineLimit(1)
                                    .truncationMode(.tail)
                                if dir.create {
                                    Text("新建")
                                        .font(Theme.font(10, weight: .semibold))
                                        .foregroundStyle(Theme.success)
                                        .padding(.horizontal, 4.5)
                                        .padding(.vertical, 1)
                                        .background(Theme.successSoft, in: Capsule())
                                        .fixedSize()
                                }
                            }
                        } else {
                            HStack(spacing: 4) {
                                Image(systemName: "folder")
                                    .font(.system(size: 11, weight: .medium))
                                Text("选择目录")
                                    .font(Theme.font(11.5, weight: .medium))
                                    .lineLimit(1)
                            }
                            .foregroundStyle(Theme.nexAgentAccent)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 3)
                            .background(picker == .directory ? Theme.nexAgentSoft : Theme.nexAgentSurface.opacity(0.8), in: Capsule())
                            .overlay(Capsule().strokeBorder(Theme.nexAgentAccent.opacity(0.45), style: StrokeStyle(lineWidth: 1, dash: [3, 2])))
                        }
                    }
                    .buttonStyle(.plain)
                    .disabled(deviceId.isEmpty)
                    .help(dir.map { ($0.create ? "将新建 " : "") + $0.path } ?? "选择工作目录")
                    .accessibilityLabel("工作目录")
                    #if os(macOS)
                    .popover(isPresented: presenting(.directory), arrowEdge: .bottom) {
                        AgentDirectoryBrowser(model: model, deviceId: $deviceId, start: dir) { choice in
                            dir = choice; picker = nil
                        }
                    }
                    #endif
                }

                if dir != nil && (!desktopBranchLabel.isEmpty || worktreeOn) {
                    Text("/")
                        .font(.system(size: 11))
                        .foregroundStyle(Theme.nexAgentMuted.opacity(0.55))
                }

                MaxWidthCap(maxWidth: 192) {
                    Button { picker = picker == .options ? nil : .options } label: {
                        if worktreeOn {
                            Text(Self.chipText(desktopBranchLabel, limit: 24))
                                .font(.system(size: 11, weight: .semibold, design: .monospaced))
                                .foregroundStyle(branchError != nil ? Theme.danger : Theme.success)
                                .lineLimit(1)
                                .padding(.horizontal, 7)
                                .frame(height: 20)
                                .background(branchError != nil ? Theme.danger.opacity(0.12) : Theme.successSoft, in: Capsule())
                                .overlay(
                                    Capsule().strokeBorder(
                                        picker == .options ? Theme.success.opacity(0.5) : (branchError != nil ? Theme.danger.opacity(0.45) : .clear),
                                        lineWidth: 1
                                    )
                                )
                        } else if !desktopBranchLabel.isEmpty {
                            AgentContextBarHit(active: picker == .options, horizontalPadding: 5, verticalPadding: 3) {
                                Text(Self.chipText(desktopBranchLabel, limit: 24))
                                    .font(.system(size: 11.5, weight: switchingInPlace ? .semibold : .medium, design: .monospaced))
                                    .foregroundStyle(branchError != nil ? Theme.danger : (switchingInPlace ? Theme.nexAgentAccent : Theme.nexAgentMuted))
                                    .lineLimit(1)
                            }
                        } else {
                            AgentContextBarHit(active: picker == .options, horizontalPadding: 5, verticalPadding: 4) {
                                Image(systemName: "arrow.triangle.branch")
                                    .font(.system(size: 11.5, weight: .medium))
                                    .foregroundStyle(branchError != nil ? Theme.danger : Theme.nexAgentMuted.opacity(0.72))
                            }
                        }
                    }
                    .buttonStyle(.plain)
                    .help(optionsHelp)
                    .accessibilityLabel("会话选项")
                    #if os(macOS)
                    .popover(isPresented: presenting(.options), arrowEdge: .bottom) {
                        AgentFittedPopover(width: 376, estimatedHeight: estimatedOptionsHeight, maxHeight: 540) {
                            sessionOptions
                                .padding(14)
                        }
                    }
                    #endif
                }

                if canChoosePermissions {
                    let currentPermission = CliPermissions.label(engine: engine, mode: selectedPermissions)
                    let restricted = selectedPermissions != .full
                    Button { picker = picker == .permissions ? nil : .permissions } label: {
                        if restricted {
                            let shape = RoundedRectangle(cornerRadius: 7, style: .continuous)
                            HStack(spacing: 4) {
                                Image(systemName: "exclamationmark.shield")
                                    .font(.system(size: 11.5, weight: .medium))
                                Text(currentPermission)
                                    .font(Theme.font(11.5, weight: .medium))
                                    .lineLimit(1)
                            }
                            .foregroundStyle(Theme.approval)
                            .padding(.horizontal, 7)
                            .frame(height: 22)
                            .background(Theme.approvalSoft, in: shape)
                            .contentShape(shape)
                        } else {
                            AgentContextBarHit(active: picker == .permissions, horizontalPadding: 6, verticalPadding: 3, cornerRadius: 7) {
                                Image(systemName: "checkmark.shield")
                                    .font(.system(size: 11.5, weight: .medium))
                                Text(currentPermission)
                                    .font(Theme.font(11.5, weight: .medium))
                                    .lineLimit(1)
                            }
                            .foregroundStyle(Theme.nexAgentMuted)
                        }
                    }
                    .buttonStyle(.plain)
                    .fixedSize()
                    .help("权限 · \(currentPermission)")
                    .accessibilityLabel("权限")
                    .accessibilityValue(currentPermission)
                    .popover(isPresented: presenting(.permissions), arrowEdge: .bottom) {
                        permissionPickerPopover
                    }
                }
            }
        }
    }

    /// Style 1 (iPhone compact): quiet 2-line brand context card above the composer with strict per-line truncation.
    private var mobileContextCard: some View {
        let shape = RoundedRectangle(cornerRadius: 15, style: .continuous)
        let cardOpen = picker == .engine || picker == .account || picker == .directory || picker == .options || picker == .permissions
        return HStack(alignment: .center, spacing: 10) {
            Button { picker = picker == .engine ? nil : .engine } label: {
                AgentEngineIcon(engine: engine, tone: .idle, size: 28, showStatusDot: false)
            }
            .buttonStyle(.plain)
            .disabled(device?.wakeable != true && (device?.online != true || device?.cliAgents == nil))
            .accessibilityLabel("切换运行工具")

            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 5) {
                    Button { picker = picker == .engine ? nil : .engine } label: {
                        AgentContextBarHit(active: picker == .engine, horizontalPadding: 3, verticalPadding: 1.5) {
                            Text(agentName(engine))
                                .font(Theme.font(13, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentInk)
                                .lineLimit(1)
                                .truncationMode(.tail)
                        }
                    }
                    .buttonStyle(.plain)
                    .disabled(device?.wakeable != true && (device?.online != true || device?.cliAgents == nil))
                    .layoutPriority(2)
                    .accessibilityLabel("运行工具")
                    .popover(isPresented: presenting(.engine), arrowEdge: .bottom) {
                        harnessPickerPopover(width: 288)
                    }

                    if showsAccountControl, let acc = activeAccount {
                        MaxWidthCap(maxWidth: 118) {
                            Button { picker = picker == .account ? nil : .account } label: {
                                AgentContextBarHit(active: picker == .account, horizontalPadding: 3, verticalPadding: 1.5) {
                                    Text("· \(acc.name)")
                                        .font(Theme.font(12, weight: .medium))
                                        .foregroundStyle(accountStatusColor ?? Theme.nexAgentMuted)
                                        .lineLimit(1)
                                        .truncationMode(.tail)
                                }
                            }
                            .buttonStyle(.plain)
                            .accessibilityLabel("账号")
                            .accessibilityValue(acc.name)
                            .popover(isPresented: presenting(.account), arrowEdge: .bottom) {
                                accountPickerPopover(width: 300)
                            }
                        }
                    }

                    Spacer(minLength: 4)

                    if canChoosePermissions {
                        let currentPermission = CliPermissions.label(engine: engine, mode: selectedPermissions)
                        let restricted = selectedPermissions != .full
                        Button { picker = picker == .permissions ? nil : .permissions } label: {
                            let btnShape = RoundedRectangle(cornerRadius: 7, style: .continuous)
                            Image(systemName: restricted ? "exclamationmark.shield" : "checkmark.shield")
                                .font(.system(size: 12.5, weight: .medium))
                                .foregroundStyle(restricted ? Theme.approval : Theme.nexAgentMuted)
                                .frame(width: 24, height: 22).hitSlop()
                                .background(
                                    restricted ? Theme.approvalSoft : (picker == .permissions ? Theme.nexAgentInk.opacity(0.07) : Color.clear),
                                    in: btnShape
                                )
                                .contentShape(btnShape)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("权限")
                        .accessibilityValue(currentPermission)
                        .popover(isPresented: presenting(.permissions), arrowEdge: .bottom) {
                            permissionPickerPopover
                        }
                    }
                }

                HStack(spacing: 4) {
                    MaxWidthCap(maxWidth: 138) {
                        Button { picker = picker == .directory ? nil : .directory } label: {
                            if let dir {
                                AgentContextBarHit(active: picker == .directory, horizontalPadding: 3, verticalPadding: 1.5) {
                                    Text(CliPaths.name(dir.path))
                                        .font(.system(size: 11.5, design: .monospaced))
                                        .foregroundStyle(Theme.nexAgentMuted)
                                        .lineLimit(1)
                                        .truncationMode(.tail)
                                    if dir.create {
                                        Text("新建")
                                            .font(Theme.font(9.5, weight: .semibold))
                                            .foregroundStyle(Theme.success)
                                            .padding(.horizontal, 4)
                                            .padding(.vertical, 0.5)
                                            .background(Theme.successSoft, in: Capsule())
                                            .fixedSize()
                                    }
                                }
                            } else {
                                HStack(spacing: 3) {
                                    Image(systemName: "folder")
                                        .font(.system(size: 10.5, weight: .medium))
                                    Text("选择目录")
                                        .font(Theme.font(11.5, weight: .medium))
                                        .lineLimit(1)
                                }
                                .foregroundStyle(Theme.nexAgentAccent)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 1.5)
                                .background(Theme.nexAgentSoft.opacity(0.5), in: Capsule())
                                .overlay(Capsule().strokeBorder(Theme.nexAgentAccent.opacity(0.45), style: StrokeStyle(lineWidth: 1, dash: [3, 2])))
                            }
                        }
                        .buttonStyle(.plain)
                        .disabled(deviceId.isEmpty)
                        .accessibilityLabel("工作目录")
                    }

                    if dir != nil && (!mobileBranchText.isEmpty || worktreeOn) {
                        Text("/")
                            .font(.system(size: 11))
                            .foregroundStyle(Theme.nexAgentMuted.opacity(0.55))
                    }

                    Button { picker = picker == .options ? nil : .options } label: {
                        HStack(spacing: 6) {
                            if !mobileBranchText.isEmpty {
                                Text(Self.chipText(mobileBranchText, limit: 22))
                                    .font(.system(size: 11.5, weight: switchingInPlace ? .semibold : .regular, design: .monospaced))
                                    .foregroundStyle(branchError != nil ? Theme.danger : (switchingInPlace ? Theme.nexAgentAccent : Theme.nexAgentMuted))
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            } else {
                                Image(systemName: "arrow.triangle.branch")
                                    .font(.system(size: 11, weight: .medium))
                                    .foregroundStyle(branchError != nil ? Theme.danger : Theme.nexAgentMuted.opacity(0.7))
                            }
                            Spacer(minLength: 0)
                            if let badge = mobileWorktreeBadge {
                                MaxWidthCap(maxWidth: 78) {
                                    Text(badge)
                                        .font(Theme.font(10, weight: .semibold))
                                        .foregroundStyle(branchError != nil ? Theme.danger : Theme.success)
                                        .lineLimit(1)
                                        .truncationMode(.tail)
                                        .padding(.horizontal, 6)
                                        .frame(height: 17)
                                        .background(branchError != nil ? Theme.danger.opacity(0.12) : Theme.successSoft, in: Capsule())
                                }
                            }
                        }
                        .padding(.horizontal, 3)
                        .padding(.vertical, 1.5)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(picker == .options ? Theme.nexAgentInk.opacity(0.07) : Color.clear, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("会话选项")
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(cardOpen ? Theme.nexAgentInset.opacity(0.35) : Theme.nexAgentSurface, in: shape)
        .overlay(shape.strokeBorder(cardOpen ? Theme.nexAgentBorderStrong : Theme.nexAgentBorder, lineWidth: 1))
        .shadow(color: Theme.shadowInk.opacity(0.05), radius: 6, y: 2)
    }

    private var sessionOptions: some View {
        let branches = branchInfo?.branches ?? []
        let current = branchInfo?.current
        let showCurrentAlert = branchError != nil && !(worktreeOn && worktreeTab == .named && selectedNamed != nil && worktreeDirtyError != nil)
        let worktreeBinding = Binding<Bool>(get: { worktreeOn }, set: { on in
            branchListExpanded = false
            worktreeOn = on
            if on {
                if newBranch.isEmpty { newBranch = CliLaunches.randomBranch() }
                if !selectedBranch.isEmpty && selectedBranch != branchInfo?.current { baseBranch = selectedBranch }
                if !activeNamed.isEmpty {
                    worktreeTab = .named
                    let pick = activeNamed.first { $0.id == selectedNamedId } ?? activeNamed[0]
                    selectNamed(pick)
                } else {
                    worktreeTab = .new
                }
            }
        })
        return VStack(alignment: .leading, spacing: 14) {
            #if os(macOS)
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 1) {
                    Text("Worktree").font(Theme.font(13, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                    if !git { Text("不是 Git 仓库").font(.caption).foregroundStyle(Theme.nexAgentMuted) }
                }
                Spacer(minLength: 8)
                Toggle("Worktree", isOn: worktreeBinding)
                    .labelsHidden()
                    .toggleStyle(.switch)
                    .controlSize(.small)
                    .tint(Theme.nexAgentAccent)
                    .disabled(!git)
            }
            #else
            Toggle(isOn: worktreeBinding) {
                VStack(alignment: .leading, spacing: 1) {
                    Text("Worktree").font(Theme.font(13, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                    if !git { Text("不是 Git 仓库").font(.caption).foregroundStyle(Theme.nexAgentMuted) }
                }
            }
            .toggleStyle(.switch).tint(Theme.nexAgentAccent).disabled(!git)
            #endif

            if git && !worktreeOn && !branches.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 6) {
                        Text("分支").font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentMuted)
                        Spacer(minLength: 0)
                        if branchInfo?.dirty == true {
                            Text("有未提交改动")
                                .font(Theme.font(11, weight: .semibold))
                                .foregroundStyle(Theme.approval)
                                .padding(.horizontal, 7).padding(.vertical, 2)
                                .background(Theme.approvalSoft, in: Capsule())
                        }
                    }
                    AgentBranchPicker(
                        label: "选择分支",
                        selection: $selectedBranch,
                        branches: branches,
                        currentBranch: current,
                        expanded: $branchListExpanded,
                        emptyLabel: "不切换（保持当前分支）",
                        occupiedBy: { b in
                            CliWorktrees.occupiedBranchLabel(branch: b, activePath: dir?.path ?? repoRoot, worktrees: rawWorktrees, repoRoot: repoRoot, namedWorktrees: namedWorktrees)
                        }
                    )
                    .onChange(of: selectedBranch) { _, _ in dirtyAction = nil }
                }
            }

            if worktreeOn && canUseNamedWorktrees {
                HStack(spacing: 3) {
                    worktreeModeTab(title: "常用工作树", count: activeNamed.count, active: worktreeTab == .named) {
                        worktreeTab = .named
                        branchListExpanded = false
                        if selectedNamed == nil, let first = activeNamed.first { selectNamed(first) }
                    }
                    worktreeModeTab(title: "新建工作树", count: 0, active: worktreeTab == .new) {
                        worktreeTab = .new
                        branchListExpanded = false
                        if newBranch.isEmpty { newBranch = CliLaunches.randomBranch() }
                    }
                }
                .padding(3)
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }

            if worktreeOn && worktreeTab == .named {
                namedWorktreeSection
            }

            if worktreeOn && worktreeTab == .new {
                VStack(alignment: .leading, spacing: 6) {
                    Text("工作树名称").font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentMuted)
                    TextField("留空将随机命名", text: $newWorktreeName)
                        .textFieldStyle(.roundedBorder).font(Theme.font(13))
                        .onChange(of: newWorktreeName) { _, next in
                            if next.count > CliWorktrees.nameMaxLength {
                                newWorktreeName = String(next.prefix(CliWorktrees.nameMaxLength))
                            }
                        }
                        .onSubmit { picker = nil }
                }
                if !branches.isEmpty {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("基准分支").font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentMuted)
                        AgentBranchPicker(label: "基准分支", selection: $baseBranch, branches: branches, currentBranch: current, expanded: $branchListExpanded)
                    }
                }
                VStack(alignment: .leading, spacing: 6) {
                    Text("新分支").font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentMuted)
                    TextField("新分支名称", text: $newBranch)
                        .textFieldStyle(.roundedBorder).font(.system(size: 13, design: .monospaced)).autocorrectionDisabled()
                        #if os(iOS)
                        .textInputAutocapitalization(.never)
                        #endif
                        .onSubmit { picker = nil }
                }
            }

            if showCurrentAlert, let branchError {
                VStack(alignment: .leading, spacing: 8) {
                    Text(branchError).font(.caption).foregroundStyle(Theme.danger)
                    if dirtySwitchError != nil {
                        HStack(spacing: 8) {
                            Button("丢弃变更切换") { dirtyAction = "discard" }
                                .font(.caption.weight(.semibold)).foregroundStyle(Theme.danger).buttonStyle(.plain)
                            Button("带着变更切换") { dirtyAction = "keep" }
                                .font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentAccent).buttonStyle(.plain)
                            Button("改用 Worktree") {
                                branchListExpanded = false
                                worktreeOn = true
                                worktreeTab = .new
                                newBranch = CliLaunches.randomBranch()
                                if !selectedBranch.isEmpty && selectedBranch != branchInfo?.current { baseBranch = selectedBranch }
                            }
                            .font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentAccent).buttonStyle(.plain)
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 10).padding(.vertical, 8)
                .background(Theme.danger.opacity(0.08), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
        }
    }

    private func worktreeModeTab(title: String, count: Int, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Text(title)
                    .font(Theme.font(12.5, weight: active ? .semibold : .medium))
                    .foregroundStyle(active ? Theme.nexAgentInk : Theme.nexAgentMuted)
                if count > 0 {
                    Text("\(count)")
                        .font(Theme.font(10.5, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.horizontal, 5).padding(.vertical, 1)
                        .background(Theme.nexAgentSoft, in: Capsule())
                }
            }
            .frame(maxWidth: .infinity).frame(height: 30)
            .background(active ? Theme.nexAgentSurface : Color.clear, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    private func namedWorktreeRows(_ visible: [CliNamedWorktree]) -> some View {
        VStack(spacing: 2) {
            ForEach(visible) { item in
                let isSelected = item.id == selectedNamed?.id
                if editingNamedId == item.id {
                    HStack(spacing: 6) {
                        TextField("显示名称", text: $editingNamedText)
                            .textFieldStyle(.roundedBorder).font(Theme.font(12.5))
                            .onSubmit { Task { await saveRename(item) } }
                        Button("保存") { Task { await saveRename(item) } }
                            .font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentAccent)
                            .buttonStyle(.plain).disabled(worktreeBusy || editingNamedText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        Button("取消") { editingNamedId = nil }
                            .font(.caption).foregroundStyle(Theme.nexAgentMuted).buttonStyle(.plain)
                    }
                    .padding(.horizontal, 6).padding(.vertical, 4)
                    .background(Theme.nexAgentSoft.opacity(0.4), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                } else {
                    let liveBranch = isSelected ? (worktreeCurrentBranch ?? item.branch) : item.branch
                    HStack(spacing: 4) {
                        Button {
                            worktreeActionError = ""
                            selectNamed(item)
                        } label: {
                            HStack(spacing: 6) {
                                Text(item.name)
                                    .font(Theme.font(13, weight: isSelected ? .semibold : .medium))
                                    .foregroundStyle(isSelected ? Theme.nexAgentAccent : Theme.nexAgentInk)
                                    .lineLimit(1).truncationMode(.tail)
                                    .layoutPriority(1)
                                if isSelected && worktreeDirty {
                                    Circle().fill(Theme.approval).frame(width: 6, height: 6)
                                }
                                Spacer(minLength: 4)
                                Text(liveBranch ?? "分离 HEAD")
                                    .font(.system(size: 11, design: .monospaced))
                                    .foregroundStyle(isSelected ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                                    .lineLimit(1).truncationMode(.middle)
                                    .padding(.horizontal, 6).padding(.vertical, 2)
                                    .frame(minWidth: 44)
                                    .background(isSelected ? Theme.nexAgentSurface : Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                Group {
                                    if isSelected {
                                        Image(systemName: "checkmark").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.nexAgentAccent)
                                    }
                                }
                                .frame(width: 14)
                            }
                            .padding(.vertical, 6).padding(.leading, 8).padding(.trailing, 2)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .help(item.path)

                        Button {
                            worktreeActionError = ""
                            editingNamedId = item.id
                            editingNamedText = item.name
                        } label: {
                            Image(systemName: "pencil").font(.system(size: 11)).foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 24, height: 24).contentShape(Rectangle()).hitSlop()
                        }
                        .buttonStyle(.plain).help("重命名")

                        Button { Task { await removeNamed(item) } } label: {
                            Image(systemName: "xmark").font(.system(size: 11)).foregroundStyle(Theme.nexAgentMuted)
                                .frame(width: 24, height: 24).contentShape(Rectangle()).hitSlop()
                        }
                        .buttonStyle(.plain).help("移除记录（不删目录）").disabled(worktreeBusy)
                    }
                    .padding(.trailing, 4)
                    .background(isSelected ? Theme.nexAgentSoft.opacity(0.6) : Color.clear, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
            }
            if visible.isEmpty {
                Text("没有匹配的常用工作树").font(.caption).foregroundStyle(Theme.nexAgentMuted).padding(.vertical, 10)
            }
        }
    }

    #if os(macOS)
    private var estimatedOptionsHeight: CGFloat {
        let base: CGFloat = 28 + 24
        if !git { return base + 14 }
        if !worktreeOn {
            let branches = branchInfo?.branches ?? []
            var h = base
            if !branches.isEmpty {
                h += 14 + 58
                if branchListExpanded {
                    h += 6 + 12 + 38 + min(210, CGFloat(branches.count) * 34)
                }
            }
            return min(540, h)
        }
        var h = base
        if canUseNamedWorktrees { h += 14 + 36 }
        if worktreeTab == .named {
            if activeNamed.isEmpty {
                h += 14 + 82
            } else {
                let search: CGFloat = activeNamed.count >= 4 ? 36 : 0
                let list: CGFloat = activeNamed.count > 6 ? 214 : CGFloat(activeNamed.count) * 32
                h += 14 + 10 + search + list
            }
            if selectedNamed != nil && !worktreeBranches.isEmpty {
                h += 10 + 58
                if branchListExpanded {
                    h += 6 + 12 + 38 + min(210, CGFloat(worktreeBranches.count) * 34)
                }
            }
        } else {
            let branches = branchInfo?.branches ?? []
            h += 14 + 50 + (branches.isEmpty ? 0 : 14 + 58) + 14 + 50
            if !branches.isEmpty && branchListExpanded {
                h += 6 + 12 + 38 + min(210, CGFloat(branches.count) * 34)
            }
        }
        return min(540, h)
    }
    #endif

    private var namedWorktreeSection: some View {
        let q = namedQuery.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let visible = activeNamed.filter { item in
            q.isEmpty || item.name.lowercased().contains(q) || (item.branch ?? "").lowercased().contains(q)
        }
        return VStack(alignment: .leading, spacing: 10) {
            if activeNamed.isEmpty {
                VStack(spacing: 8) {
                    Text("还没有常用工作树").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                    Button {
                        worktreeActionError = ""
                        worktreeTab = .new
                        if newBranch.isEmpty { newBranch = CliLaunches.randomBranch() }
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "plus").font(.system(size: 12, weight: .semibold))
                            Text("去新建工作树").font(Theme.font(12.5, weight: .semibold))
                        }
                        .foregroundStyle(Theme.nexAgentAccent)
                        .frame(maxWidth: .infinity).frame(height: 32)
                        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.nexAgentBorderStrong, style: StrokeStyle(lineWidth: 1, dash: [4, 3])))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
                .frame(maxWidth: .infinity)
                .padding(12)
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            } else {
                VStack(spacing: 4) {
                    if activeNamed.count >= 4 {
                        HStack(spacing: 6) {
                            Image(systemName: "magnifyingglass").font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted)
                            TextField("搜索常用工作树…", text: $namedQuery)
                                .textFieldStyle(.plain).font(Theme.font(12.5)).autocorrectionDisabled()
                            if !namedQuery.isEmpty {
                                Button { namedQuery = "" } label: {
                                    Image(systemName: "xmark.circle.fill").font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted)
                                }.buttonStyle(.plain)
                            }
                        }
                        .padding(.horizontal, 8).frame(height: 32)
                        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    #if os(macOS)
                    if visible.count > 6 {
                        ScrollView { namedWorktreeRows(visible) }
                            .frame(height: 214)
                    } else {
                        namedWorktreeRows(visible)
                    }
                    #else
                    namedWorktreeRows(visible)
                    #endif
                }
                .padding(5)
                .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 11, style: .continuous).strokeBorder(Theme.nexAgentBorder))
            }

            if !staleNamed.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    Button { showStaleNamed.toggle() } label: {
                        HStack(spacing: 4) {
                            Image(systemName: showStaleNamed ? "chevron.down" : "chevron.right").font(.system(size: 10))
                            Text("已失效映射 (\(staleNamed.count))").font(.caption.weight(.semibold))
                            Spacer()
                        }
                        .foregroundStyle(Theme.nexAgentMuted)
                    }
                    .buttonStyle(.plain)
                    if showStaleNamed {
                        ForEach(staleNamed) { item in
                            HStack {
                                Text(item.name).font(.caption).strikethrough().foregroundStyle(Theme.nexAgentMuted).lineLimit(1)
                                Spacer()
                                Button { Task { await removeNamed(item) } } label: {
                                    Image(systemName: "xmark").font(.system(size: 11)).foregroundStyle(Theme.nexAgentMuted)
                                }.buttonStyle(.plain).disabled(worktreeBusy)
                            }
                            .padding(.horizontal, 8).padding(.vertical, 3)
                        }
                    }
                }
            }

            if !worktreeActionError.isEmpty {
                Text(worktreeActionError).font(.caption).foregroundStyle(Theme.danger)
            }

            if let selected = selectedNamed, !worktreeBranches.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 6) {
                        Text("工作树内分支").font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentMuted)
                        Spacer(minLength: 0)
                        if worktreeDirty {
                            Text("有未提交改动")
                                .font(Theme.font(11, weight: .semibold))
                                .foregroundStyle(Theme.approval)
                                .padding(.horizontal, 7).padding(.vertical, 2)
                                .background(Theme.approvalSoft, in: Capsule())
                        }
                    }
                    AgentBranchPicker(
                        label: "工作树内分支",
                        selection: Binding(get: { effectiveWorktreeBranch }, set: { worktreeBranch = $0 }),
                        branches: worktreeBranches,
                        currentBranch: worktreeCurrentBranch,
                        expanded: $branchListExpanded,
                        emptyLabel: "保持当前分支",
                        allowCreate: true,
                        isCreated: worktreeCreateBranch,
                        occupiedBy: { b in
                            CliWorktrees.occupiedBranchLabel(branch: b, activePath: selected.path, worktrees: rawWorktrees, repoRoot: repoRoot, namedWorktrees: namedWorktrees)
                        },
                        onPick: { next, create in
                            worktreeBranch = next
                            worktreeCreateBranch = create
                            worktreeDirtyAction = nil
                        }
                    )
                }

                if worktreeDirtyError != nil {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("该工作树有未提交改动").font(.caption).foregroundStyle(Theme.danger)
                        HStack(spacing: 10) {
                            Button("丢弃变更切换") { worktreeDirtyAction = "discard" }
                                .font(.caption.weight(.semibold)).foregroundStyle(Theme.danger).buttonStyle(.plain)
                            Button("带着变更切换") { worktreeDirtyAction = "keep" }
                                .font(.caption.weight(.semibold)).foregroundStyle(Theme.nexAgentAccent).buttonStyle(.plain)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 10).padding(.vertical, 8)
                    .background(Theme.danger.opacity(0.08), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                }
            }
        }
    }

    private func saveRename(_ item: CliNamedWorktree) async {
        let trimmed = editingNamedText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !worktreeBusy else { return }
        worktreeBusy = true
        worktreeActionError = ""
        defer { worktreeBusy = false }
        do {
            var updated = try await model.renameWorktree(id: item.id, name: String(trimmed.prefix(CliWorktrees.nameMaxLength)))
            updated.branch = item.branch
            updated.stale = item.stale
            if let idx = namedWorktrees.firstIndex(where: { $0.id == item.id }) {
                namedWorktrees[idx] = updated
            }
            editingNamedId = nil
        } catch {
            worktreeActionError = CliErrorText.text(for: error, fallback: "重命名失败")
        }
    }

    private func removeNamed(_ item: CliNamedWorktree) async {
        guard !worktreeBusy else { return }
        worktreeBusy = true
        worktreeActionError = ""
        defer { worktreeBusy = false }
        do {
            try await model.deleteWorktree(id: item.id)
            namedWorktrees.removeAll { $0.id == item.id }
            if selectedNamedId == item.id {
                selectNamed(activeNamed.first)
            }
            if editingNamedId == item.id { editingNamedId = nil }
        } catch {
            worktreeActionError = CliErrorText.text(for: error, fallback: "移除失败")
        }
    }

    /// Long branch names keep their start and end, like the web chip's ellipsis.
    static func chipText(_ name: String, limit: Int = 24) -> String {
        guard name.count > limit else { return name }
        let head = (limit - 1) / 2, tail = limit - 1 - head
        return String(name.prefix(head)) + "…" + String(name.suffix(tail))
    }

    private var currentModelLabel: String {
        chosenModel.isEmpty ? (fallbackModel.isEmpty ? "默认模型" : label(fallbackModel)) : label(chosenModel)
    }

    private var pastedCardStyle: PastedTextCardStyle {
        .compact
    }

    private func box(canStart: Bool) -> some View {
        #if os(iOS)
        let capRadius = ToneRadius.xl
        #else
        let capRadius: CGFloat = 18
        #endif
        return VStack(alignment: .leading, spacing: 0) {
        VStack(alignment: .leading, spacing: 0) {
            if usesIntegratedTopCap {
                desktopContextCap
                    .padding(.horizontal, 12)
                    .frame(height: 40)
                    .background(
                        Theme.nexAgentInset.opacity(0.45),
                        in: UnevenRoundedRectangle(
                            topLeadingRadius: capRadius,
                            bottomLeadingRadius: 0,
                            bottomTrailingRadius: 0,
                            topTrailingRadius: capRadius,
                            style: .continuous
                        )
                    )
                Rectangle()
                    .fill(Theme.nexAgentBorder)
                    .frame(height: 1)
            }
            DictationComposerMorph(controller: dictation, accent: Theme.nexAgentAccent, canSend: canStart) {
                VStack(alignment: .leading, spacing: 10) {
                PastedTextCardStrip(
                    cards: textCards,
                    surface: .nexAgent,
                    style: pastedCardStyle,
                    selectedID: previewingPastedCard?.id,
                    disabled: blocker != nil,
                    onPreview: { previewingPastedCard = $0 },
                    onShowInInput: expandPastedCardToInput,
                    onRemove: removePastedCard
                )
                // attachments sit above the text, as in every other composer
                AgentImageDrafts(images: $images)
                if !files.isEmpty {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 6) {
                            ForEach(files) { file in
                                HStack(spacing: 5) {
                                    Image(systemName: "paperclip").font(.system(size: 11)).foregroundStyle(Theme.nexAgentMuted)
                                    Text(file.name).font(Theme.font(11.5)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                                    Button { files.removeAll { $0.id == file.id } } label: {
                                        Image(systemName: "xmark").font(.system(size: 9.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                                    }
                                    .buttonStyle(.plain)
                                    .accessibilityLabel("移除附件")
                                }
                                .padding(.horizontal, 8).padding(.vertical, 5)
                                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.nexAgentBorder))
                            }
                        }
                    }
                }
                #if os(iOS)
                IOSComposerTextView(
                    prompt: "要做什么？",
                    text: $message,
                    isFocused: $focused,
                    input: composerInput,
                    fontSize: 15,
                    lineLimitRange: 3...8,
                    minimumHeight: 0,
                    disabled: blocker != nil,
                    onSubmit: {
                        if !dictating && !composerInput.composing { start() }
                    },
                    onPasteLongText: { longText in
                        guard blocker == nil else { return false }
                        textCards.append(PastedTextCard(text: longText))
                        return true
                    },
                    onPasteImage: { data, name in
                        guard blocker == nil else { return }
                        AgentComposerAdd.append(name: name, bytes: data, to: &images, error: &imageError)
                    }
                )
                    .dictationHoldField(
                        controller: dictation,
                        client: client,
                        draft: $message,
                        focused: focused,
                        disabled: blocker != nil,
                        onTapToType: { focused = true },
                        onSend: start,
                        onInsert: markProgrammaticMessageInsert,
                        onError: { imageError = $0 }
                    )
                #else
                TextField("要做什么？", text: $message, axis: .vertical)
                    .lineLimit(3...8).textFieldStyle(.plain).font(Theme.font(15))
                    .focused($focused)
                    .disabled(blocker != nil)
                    .onSubmit(start)
                    .dictationHoldField(
                        controller: dictation,
                        client: client,
                        draft: $message,
                        focused: focused,
                        disabled: blocker != nil,
                        onTapToType: { focused = true },
                        onSend: start,
                        onInsert: markProgrammaticMessageInsert,
                        onError: { imageError = $0 }
                    )
                    .agentImagePaste(active: focused && blocker == nil, images: $images, error: $imageError) { longText in
                        textCards.append(PastedTextCard(text: longText))
                    }
                #endif
                if !imageError.isEmpty { Text(imageError).font(.caption).foregroundStyle(Theme.danger) }
                #if os(macOS)
                let barSpacing: CGFloat = 2
                #else
                let barSpacing: CGFloat = 8
                #endif
                HStack(spacing: barSpacing) {
                    AgentComposerAdd(images: $images, files: $files, error: $imageError, openSkills: engine == .claude || engine == .codex || engine == .pi || engine == .zcode ? { picker = .skills } : nil)
                    #if os(macOS)
                    // one menu for model and effort beside the add button, as on the web
                    if canChoose {
                        let effortText = (effortLevels.isEmpty || selectedEffort.isEmpty) ? nil : CliLaunches.effortLabel(selectedEffort)
                        MaxWidthCap(maxWidth: 320) {
                            Button { picker = picker == .model ? nil : .model } label: {
                                ComposerModelTriggerLabel(title: currentModelLabel, effort: effortText, open: picker == .model)
                            }
                            .buttonStyle(.plain)
                            .popover(isPresented: presenting(.model), arrowEdge: .bottom) {
                                AgentMacModelPopover(catalog: activeCatalog, selection: Binding(get: { chosenModel }, set: { selectModel($0) }), fallback: fallbackModel,
                                                     levels: effortLevels, selectedEffort: selectedEffort,
                                                     chooseEffort: { effort = $0 }, onDismiss: { picker = nil },
                                                     loading: loadingModels, error: modelError,
                                                     onRetry: { Task { await reloadModels() } })
                            }
                        }
                        .help(effortText.map { "\(currentModelLabel) · \($0)" } ?? currentModelLabel)
                        .accessibilityLabel("模型设置")
                        .accessibilityValue(effortText.map { "\(currentModelLabel) \($0)" } ?? currentModelLabel)
                    } else if !deviceId.isEmpty {
                        MaxWidthCap(maxWidth: 260) {
                            ComposerModelTriggerLabel(title: currentModelLabel, interactive: false)
                        }
                        .help(modelPickerNote)
                        .accessibilityLabel("模型设置")
                        .accessibilityValue(modelPickerNote)
                    }
                    #else
                    // model and effort beside the add button, as on Web, Windows, Android and Mac
                    let regular = horizontalSizeClass == .regular
                    Button { picker = .model } label: {
                        HStack(spacing: 4) {
                            Text(currentModelLabel).lineLimit(1).truncationMode(.tail)
                                .foregroundStyle(canChoose ? Theme.nexAgentInk : Theme.nexAgentInk.opacity(0.45))
                            if canChoose && !effortLevels.isEmpty && !selectedEffort.isEmpty {
                                Text(CliLaunches.effortLabel(selectedEffort))
                                    .font(Theme.font(12.5))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                    .fixedSize(horizontal: true, vertical: false)
                                    .layoutPriority(1)
                            }
                            if canChoose {
                                Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted).fixedSize()
                            }
                        }
                        .font(Theme.font(13))
                        .padding(.horizontal, 8).frame(height: 30)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .frame(maxWidth: regular ? 260 : 170, alignment: .leading)
                    // anchored to the chip like Web's menu: a popover on iPad, a sheet on iPhone
                    .popover(isPresented: presenting(.model), arrowEdge: .bottom) {
                        AgentComposerModelOptions(
                            catalog: activeCatalog,
                            model: Binding(get: { chosenModel }, set: { selectModel($0) }),
                            fallback: fallbackModel,
                            hasRunningModel: false,
                            dynamicCatalog: isDynamicCatalogEngine,
                            catalogState: activeCatalogState,
                            levels: effortLevels,
                            selection: selectedEffort,
                            chooseEffort: { effort = $0 },
                            isPopover: regular,
                            loading: loadingModels,
                            error: modelError,
                            disabled: !canChoose,
                            note: modelPickerNote,
                            onRetry: { Task { await reloadModels() } }
                        )
                    }
                    .accessibilityLabel("模型设置")
                    .accessibilityValue(!canChoose ? modelPickerNote : (effortLevels.isEmpty ? currentModelLabel : "\(currentModelLabel) \(CliLaunches.effortLabel(selectedEffort))"))
                    #endif
                    Spacer(minLength: 0)
                    Button {
                        #if os(iOS)
                        picker = nil
                        if !showPhotoTray { focused = false }
                        withAnimation(.easeOut(duration: 0.16)) { showPhotoTray.toggle() }
                        #else
                        showImageImporter = true
                        #endif
                    } label: {
                        #if os(iOS)
                        Image(systemName: "photo")
                            .font(.system(size: 16, weight: .medium))
                            .foregroundStyle(showPhotoTray ? Theme.brand : Theme.nexAgentMuted)
                            .frame(width: 34, height: 34).hitSlop()
                            .background(
                                showPhotoTray ? Theme.brand.opacity(0.12) : Color.clear,
                                in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
                            )
                            .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                        #else
                        Image(systemName: "photo")
                            .font(.system(size: 15, weight: .medium))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .frame(width: 32, height: 32)
                            .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
                        #endif
                    }
                    .chatPress(.icon)
                    .disabled(blocker != nil)
                    .help("选择图片")
                    .accessibilityLabel("选择图片")
                    if let client {
                        DictationButton(controller: dictation, client: client, draft: $message, disabled: blocker != nil, onSend: start,
                                        onInsert: markProgrammaticMessageInsert) { imageError = $0 }
                    }
                    ComposerSendButton(
                        mode: canStart && !dictating ? .ready : .disabled,
                        helpText: "开始会话 (Return)",
                        accessibilityLabelText: "开始会话",
                        action: start
                    )
                    .fixedSize()
                    #if os(macOS)
                    .padding(.leading, 4)
                    #endif
                }
            }
            }
            .padding(14)
        }
        .messageComposerSurface(focused: focused, dictation: dictation)
        #if os(iOS)
        .onChange(of: focused) { _, isFocused in
            if isFocused { showPhotoTray = false }
        }
        #else
        .fileImporter(
            isPresented: $showImageImporter,
            allowedContentTypes: [.image],
            allowsMultipleSelection: true
        ) { result in
            switch result {
            case .failure(let cause):
                imageError = cause.localizedDescription
            case .success(let urls):
                AgentComposerAdd.importImages(urls, to: &images, error: &imageError)
            }
        }
        #endif
        #if os(iOS)
        if showPhotoTray {
            InlinePhotoTray(
                maxCount: max(0, ChatAttachment.maxCount - images.count),
                disabled: blocker != nil,
                onConfirm: { picked in
                    for photo in picked {
                        guard images.count < ChatAttachment.maxCount else {
                            imageError = "最多添加 5 张图片"
                            break
                        }
                        images.append(.init(name: photo.name, data: photo.data))
                    }
                },
                onError: { imageError = $0 },
                onClose: { showPhotoTray = false }
            )
            .padding(.top, 6)
            .transition(.move(edge: .bottom).combined(with: .opacity))
        }
        #endif
        }
    }

    private func label(_ id: String) -> String { CliLaunches.modelDisplayLabel(activeCatalog.models, id: id) }

    private func start() {
        let draftState = evaluateDraftState()
        guard !dictating, isReady(for: draftState), let dir else { return }
        if let last = lastStartAt, Date().timeIntervalSince(last) < 1.5 { return }
        let payload = fullMessage
        guard payload.utf8.count <= CoreClient.cliMaxSendBytes else {
            imageError = "内容太长"
            return
        }
        let wtBranch = creatingNewWorktree ? newBranch.trimmingCharacters(in: .whitespacesAndNewlines) : nil
        let wtName = wtBranch != nil && !customNewWorktreeName.isEmpty ? customNewWorktreeName : nil
        let targetSwitchBranch: String? = selectedNamed != nil
            ? (worktreeSwitching ? effectiveWorktreeBranch : nil)
            : (wtBranch == nil && switchingInPlace ? selectedBranch : nil)
        let targetSwitchDirty: String? = selectedNamed != nil
            ? (worktreeDirtySwitch ? worktreeDirtyAction : nil)
            : (wtBranch == nil && switchingInPlace ? dirtyAction : nil)
        let targetSwitchCreate = selectedNamed != nil && worktreeSwitching && worktreeCreateBranch
        // Without `/attach` on the computer, only small text files can ride inside the message (same rule as a session).
        if !files.isEmpty, device?.cliAgents?.features.contains("attach") != true,
           files.contains(where: { CliLaunches.inlineText($0.data) == nil }) {
            imageError = "这台电脑目前只能附加小型文本文件"
            return
        }
        let chosenPermissions = canChoosePermissions ? selectedPermissions : nil
        if let chosenPermissions { Self.savePermission(chosenPermissions, for: engine) }
        lastStartAt = Date()
        let launchModel = canChoose ? outboundChosenModel : ""
        let launchEffort = canChoose ? outboundEffort : ""
        let key = model.launch(CliLaunchRequest(deviceId: deviceId, engine: engine, cwd: launchCwd,
                                                repoRoot: selectedNamed?.repoRoot ?? gitRoot, branch: wtBranch,
                                                message: payload, model: launchModel, effort: launchEffort, createDir: dir.create && selectedNamed == nil && !creatingNewWorktree,
                                                permissions: chosenPermissions, accountId: activeAccount?.id, images: images,
                                                baseBranch: wtBranch != nil && !baseBranch.isEmpty ? baseBranch : nil,
                                                worktreeName: wtName,
                                                switchBranch: targetSwitchBranch,
                                                switchDirty: targetSwitchDirty,
                                                switchCreate: targetSwitchCreate,
                                                files: files.map { CliLaunchFile(name: $0.name, data: $0.data) },
                                                preserveWhitespace: !textCards.isEmpty,
                                                pasteRanges: PastedTextCard.ranges(after: PastedTextCard.hasNonWhitespace(message) ? [message] : [], cards: textCards)))
        AgentDrafts.recordLaunch(key: key, model: launchModel, effort: launchEffort)
        if let chosenPermissions {
            AgentDrafts.permissions[key] = (chosenPermissions, false)
        }
        started(key)
    }
}

private struct NewSessionLifecycleModifier: ViewModifier {
    let presentingSkills: Binding<Bool>
    let deviceId: String
    let engine: CliEngine
    let accountId: String
    let deviceOnline: Bool
    let canListModels: Bool
    let catalogInvalidationGen: Int
    let dir: AgentDirChoice?
    let launchCwd: String
    let canPickBranch: Bool
    let model: CliAgentsModel
    let engines: [CliEngine]
    let picker: NewSessionPicker?
    let onPickSkill: (ChatSkill) -> Void
    let onPickerChange: (NewSessionPicker?) -> Void
    let onAppear: () -> Void
    let onDevicesChange: () -> Void
    let onDeviceChange: (String) -> Void
    let onEnginesChange: ([CliEngine]) -> Void
    let onLoadModels: () async -> Void
    let onCheckGit: () async -> Void
    let selectedWorktreeKey: String
    let onCheckWorktreeGit: () async -> Void

    func body(content: Content) -> some View {
        content
            .sheet(isPresented: presentingSkills) {
                ChatSkillPicker(load: { try await model.skills(deviceId: deviceId, engine: engine, cwd: launchCwd) }, select: onPickSkill)
            }
            .onChange(of: picker) { _, next in onPickerChange(next) }
            .onAppear(perform: onAppear)
            .onChange(of: model.devices.map(\.id)) { _, _ in onDevicesChange() }
            .onChange(of: deviceId) { previous, _ in onDeviceChange(previous) }
            .onChange(of: engines) { _, available in onEnginesChange(available) }
            // a CLI found by 重新检测, a switched account, or newly synced device capabilities gets its own model list
            .task(id: "\(deviceId)\n\(engine.rawValue)\n\(accountId)\n\(engines.contains(engine))\n\(deviceOnline)\n\(canListModels)\n\(catalogInvalidationGen)") { await onLoadModels() }
            .task(id: "\(deviceId)\n\(dir?.path ?? "")\n\(dir?.create ?? false)\n\(canPickBranch)") { await onCheckGit() }
            .task(id: selectedWorktreeKey) { await onCheckWorktreeGit() }
    }
}

#if os(macOS)
/// Sizes a macOS popover around its scroll content (clamped to `maxHeight`) so `NSPopover`
/// does not collapse on a bare `ScrollView` and resizes cleanly when toggling Worktree or tabs.
private struct AgentFittedPopover<Content: View>: View {
    let width: CGFloat
    let estimatedHeight: CGFloat
    let maxHeight: CGFloat
    @ViewBuilder let content: () -> Content
    @State private var measuredHeight: CGFloat?

    private var height: CGFloat {
        min(maxHeight, max(1, measuredHeight ?? estimatedHeight))
    }

    var body: some View {
        ScrollView {
            content()
                .frame(width: width, alignment: .topLeading)
                .fixedSize(horizontal: false, vertical: true)
                .onGeometryChange(for: CGFloat.self) { ceil($0.size.height) } action: { next in
                    guard next > 0 else { return }
                    let clamped = min(maxHeight, next)
                    if let current = measuredHeight, abs(current - clamped) <= 0.5 { return }
                    measuredHeight = clamped
                }
        }
        .scrollBounceBehavior(.basedOnSize)
        .frame(width: width, height: height)
    }
}

/// Model menu content shared by New Session and Session Detail on macOS: cascades by plan/provider when grouped.
struct AgentMacModelMenuContent: View {
    let catalog: CliModelCatalog
    @Binding var selection: String
    var fallback: String = ""
    var loading: Bool = false
    var error: String = ""
    var onRetry: (() -> Void)? = nil

    private var groups: [CliModelProviderGroup] { CliLaunches.providerGroups(catalog.models) }

    var body: some View {
        let defaultTitle = fallback.isEmpty ? "默认" : "默认（\(CliLaunches.modelDisplayLabel(catalog.models, id: fallback))）"
        Button { selection = "" } label: { itemLabel(defaultTitle, on: selection.isEmpty) }
        if loading {
            Text("正在获取模型…")
        } else if !error.isEmpty {
            Text(error)
            if let onRetry {
                Button("重试") { onRetry() }
            }
        }
        if groups.count > 1 {
            let plans = groups.filter(\.isPlan)
            let apis = groups.filter { !$0.isPlan }
            if !plans.isEmpty {
                Section("套餐") {
                    ForEach(plans) { group in providerSubmenu(group) }
                }
            }
            if !apis.isEmpty {
                Section("API") {
                    ForEach(apis) { group in providerSubmenu(group) }
                }
            }
        } else if let only = groups.first {
            Section(only.displayTitle) {
                ForEach(only.models) { row in
                    Button { selection = row.id } label: { itemLabel(row.label, on: selection == row.id) }
                }
            }
        } else {
            ForEach(catalog.models) { row in
                Button { selection = row.id } label: { itemLabel(row.label, on: selection == row.id) }
            }
        }
    }

    private func providerSubmenu(_ group: CliModelProviderGroup) -> some View {
        Menu {
            ForEach(group.models) { row in
                Button { selection = row.id } label: { itemLabel(row.label, on: selection == row.id) }
            }
        } label: {
            let active = group.models.contains { $0.id == selection }
            itemLabel(group.displayTitle, on: active)
        }
    }

    @ViewBuilder private func itemLabel(_ text: String, on: Bool) -> some View {
        if on { Label(text, systemImage: "checkmark") } else { Text(text) }
    }
}

/// Unified model + effort popover for macOS (shows search when a CLI exposes > 8 models).
struct AgentMacModelPopover: View {
    let catalog: CliModelCatalog
    @Binding var selection: String
    var fallback: String = ""
    let levels: [String]
    let selectedEffort: String
    let chooseEffort: (String) -> Void
    let onDismiss: () -> Void
    var loading: Bool = false
    var error: String = ""
    var disabled: Bool = false
    var note: String = ""
    var onRetry: (() -> Void)? = nil
    var accounts: [CliAccountView] = []
    var activeAccount: CliAccountView? = nil
    var onSwitchAccount: (@MainActor (CliAccountView) -> Void)? = nil
    var onManageAccounts: (@MainActor () -> Void)? = nil
    @State private var query = ""
    @State private var pickingAccount = false
    @State private var hoveringAccountBar = false
    @State private var activeRowID: String?
    @State private var glide = ToneHoverGlideState()
    @State private var scrollNonce = 0
    @State private var resetScrollNonce = 0
    @FocusState private var searchFocused: Bool
    @FocusState private var listFocused: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var showAccountSwitcher: Bool { accounts.count > 1 && onSwitchAccount != nil }

    private var searchable: Bool { catalog.models.count > 8 }

    private var filtered: [CliModelOption] {
        guard searchable else { return catalog.models }
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !q.isEmpty else { return catalog.models }
        let terms = q.split(whereSeparator: \.isWhitespace).map(String.init)
        return catalog.models.filter { row in
            let hay = "\(row.id) \(row.label) \(row.description ?? "") \(row.providerLabel ?? "")".lowercased()
            return terms.allSatisfy { hay.contains($0) }
        }
    }

    private func selectableIDs(trimmed: String, filtered: [CliModelOption]) -> [String] {
        var seen = Set<String>()
        var out: [String] = []
        if trimmed.isEmpty {
            seen.insert("")
            out.append("")
        }
        for row in filtered where seen.insert(row.id).inserted {
            out.append(row.id)
        }
        return out
    }

    private func navigationActiveID(in ids: [String]) -> String? {
        if let activeRowID, ids.contains(activeRowID) { return activeRowID }
        if let hovered = glide.visibleActiveValue(as: String.self), ids.contains(hovered) { return hovered }
        return nil
    }

    private func committableActiveID(in ids: [String]) -> String? {
        if let activeRowID {
            guard ids.contains(activeRowID), glide.isVisiblyActive(id: activeRowID) else { return nil }
            return activeRowID
        }
        if let hovered = glide.visibleActiveValue(as: String.self), ids.contains(hovered) { return hovered }
        return nil
    }

    private func moveActive(_ delta: Int, ids: [String]) {
        guard !ids.isEmpty else {
            activeRowID = nil
            glide.clearImmediately()
            return
        }
        let current = navigationActiveID(in: ids).flatMap { ids.firstIndex(of: $0) }
            ?? ids.firstIndex(of: selection)
            ?? (delta > 0 ? -1 : 0)
        let next = (current + delta + ids.count) % ids.count
        glide.suppressHoverUntilPointerMoves()
        activeRowID = ids[next]
        scrollNonce &+= 1
    }

    private func commitActive(ids: [String], trimmed: String) -> Bool {
        if let id = committableActiveID(in: ids) {
            chooseRow(id)
            return true
        }
        if let target = activeRowID, ids.contains(target) {
            // Keyboard target scrolled offscreen: reveal and restore its highlight first before committing.
            glide.suppressHoverUntilPointerMoves()
            scrollNonce &+= 1
            return true
        }
        if !trimmed.isEmpty, let first = ids.first {
            // No row is currently highlighted (e.g. hovered row scrolled offscreen): reveal the first match first.
            glide.suppressHoverUntilPointerMoves()
            activeRowID = first
            resetScrollNonce &+= 1
            return true
        }
        return false
    }

    private func chooseRow(_ id: String) {
        guard !disabled else { return }
        selection = id
        onDismiss()
    }

    var body: some View {
        let trimmed = searchable ? query.trimmingCharacters(in: .whitespacesAndNewlines) : ""
        let matches = filtered
        let ids = selectableIDs(trimmed: trimmed, filtered: matches)
        let defaultSubtitle = fallback.isEmpty ? nil : CliLaunches.modelDisplayLabel(catalog.models, id: fallback)
        let hasSubtitle = matches.contains { row in
            [row.providerLabel, row.providerBadge, row.description].contains { $0?.isEmpty == false }
        }
        let defaultHeight: CGFloat = trimmed.isEmpty ? (defaultSubtitle == nil ? 38 : 48) + (matches.isEmpty ? 0 : 13) : 0
        let statusHeight: CGFloat = (loading || !error.isEmpty || matches.isEmpty) ? 38 : 0
        let rowHeight: CGFloat = hasSubtitle ? 48 : 38
        let rowsHeight: CGFloat = matches.isEmpty ? 0 : CGFloat(matches.count) * rowHeight + CGFloat(matches.count - 1) * 2
        let listHeight = min(300, max(38, defaultHeight + rowsHeight + statusHeight + (statusHeight > 0 && rowsHeight > 0 ? 2 : 0)))
        VStack(alignment: .leading, spacing: 0) {
            if showAccountSwitcher {
                Button {
                    withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
                        pickingAccount.toggle()
                    }
                    if pickingAccount { listFocused = true }
                } label: {
                    HStack(spacing: 6) {
                        Image(systemName: "key")
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(Theme.nexAgentMuted)
                        Text(activeAccount?.name ?? "默认账号")
                            .font(Theme.font(12.5, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(1)
                            .truncationMode(.tail)
                        Text("账号")
                            .font(Theme.font(10, weight: .medium))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .padding(.horizontal, 5.5)
                            .padding(.vertical, 1.5)
                            .background(Theme.nexAgentInset, in: Capsule())
                        Spacer(minLength: 4)
                        Image(systemName: "chevron.right")
                            .font(.system(size: 10.5, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .rotationEffect(.degrees(pickingAccount ? 90 : 0))
                    }
                    .padding(.horizontal, 8)
                    .frame(height: 30)
                    .background(
                        (pickingAccount || hoveringAccountBar) ? Theme.nexAgentInset : .clear,
                        in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                    )
                    .contentShape(Rectangle())
                }
                .buttonStyle(TonePressStyle(.row))
                .onHover { hoveringAccountBar = $0 }
                .padding(.horizontal, 2)
                .padding(.top, 2)
                .padding(.bottom, 4)
                .accessibilityLabel("切换账号")

                Divider()
                    .overlay(Theme.nexAgentBorder)
                    .padding(.horizontal, 6)
                    .padding(.bottom, 4)
            }

            if pickingAccount && showAccountSwitcher {
                PopoverAdaptiveScroll(maxHeight: 280) {
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(accounts) { acc in
                            CliAccountOptionRow(account: acc, selected: activeAccount?.id == acc.id) {
                                pickingAccount = false
                                onDismiss()
                                onSwitchAccount?(acc)
                            }
                        }
                    }
                    .padding(.horizontal, 2)
                    .toneGlideContainer(fill: Theme.nexAgentInset, cornerRadius: ToneRadius.md)
                }

                if let onManageAccounts {
                    Divider()
                        .overlay(Theme.nexAgentBorder)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 4)
                    Button {
                        onDismiss()
                        Task { @MainActor in onManageAccounts() }
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "key")
                                .font(.system(size: 12, weight: .medium))
                            Text("管理账号与 API…")
                                .font(Theme.font(12.5, weight: .medium))
                            Spacer(minLength: 0)
                        }
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 10)
                        .frame(height: 32)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(TonePressStyle(.row))
                }
            } else {
                Text("模型")
                    .font(Theme.font(12, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .padding(.horizontal, 10)
                    .padding(.top, showAccountSwitcher ? 4 : 8)
                    .padding(.bottom, 6)
                if !levels.isEmpty {
                    ChatEffortChoices(levels: levels, selection: selectedEffort, label: CliLaunches.effortLabel, tint: Theme.nexAgentAccent, choose: chooseEffort)
                        .disabled(disabled)
                        .padding(.horizontal, 9)
                        .padding(.top, 4)
                        .padding(.bottom, 6)
                }
                if searchable {
                    HStack(spacing: 6) {
                        Image(systemName: "magnifyingglass").font(.system(size: 13)).foregroundStyle(Theme.nexAgentMuted)
                        TextField("搜索模型", text: $query).textFieldStyle(.plain).font(Theme.font(13)).focused($searchFocused)
                            .toneFieldArrowMonitor(active: searchFocused) { up in
                                guard !ids.isEmpty else { return false }
                                moveActive(up ? -1 : 1, ids: ids)
                                return true
                            }
                            .onSubmit { _ = commitActive(ids: ids, trimmed: trimmed) }
                            .onKeyPress(.escape) { onDismiss(); return .handled }
                        if !query.isEmpty {
                            Button {
                                query = ""
                                searchFocused = true
                            } label: { Image(systemName: "xmark.circle.fill").font(.system(size: 12)).foregroundStyle(Theme.nexAgentMuted) }.buttonStyle(.plain)
                        }
                    }
                    .padding(.horizontal, 9)
                    .frame(height: 32)
                    .background(searchFocused ? Theme.nexAgentSurface : Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(searchFocused ? Theme.nexAgentBorderStrong : Theme.nexAgentBorder, lineWidth: 1))
                    .padding(.horizontal, 4)
                    .padding(.bottom, 6)
                }

                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 2) {
                            if trimmed.isEmpty {
                                modelRow("", title: "默认", subtitle: defaultSubtitle, clearsOnLeave: true)
                                    .id("")
                                if !matches.isEmpty {
                                    Divider()
                                        .overlay(Theme.nexAgentBorder)
                                        .padding(.vertical, 4)
                                        .padding(.horizontal, 8)
                                }
                            }
                            ForEach(matches) { row in
                                let sub = [row.providerLabel, row.providerBadge, row.description].compactMap { $0?.isEmpty == false ? $0 : nil }.joined(separator: " · ")
                                modelRow(row.id, title: row.label, subtitle: sub.isEmpty ? nil : sub, clearsOnLeave: trimmed.isEmpty)
                                    .id(row.id)
                            }
                            if loading {
                                Text("正在获取模型…").font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted).padding(10)
                            } else if !error.isEmpty {
                                HStack(spacing: 8) {
                                    Text(error).font(Theme.font(12)).foregroundStyle(Theme.danger)
                                    if let onRetry {
                                        Button("重试") { onRetry() }.font(Theme.font(12, weight: .medium)).buttonStyle(.plain).foregroundStyle(Theme.nexAgentAccent)
                                    }
                                }
                                .padding(10)
                            } else if matches.isEmpty && trimmed.isEmpty {
                                Text("暂无可用模型").font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted).padding(10)
                            } else if matches.isEmpty {
                                Text("没有匹配的模型").font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted).padding(10)
                            }
                        }
                        .padding(.horizontal, 2)
                        .toneGlideContainer(fill: Theme.nexAgentInset, cornerRadius: 9, clearsOnExit: trimmed.isEmpty && activeRowID == nil, state: glide)
                    }
                    .scrollBounceBehavior(.basedOnSize)
                    .frame(height: listHeight)
                    .onChange(of: scrollNonce) { _, _ in
                        guard let id = activeRowID else { return }
                        withAnimation(reduceMotion ? nil : .easeOut(duration: 0.12)) {
                            proxy.scrollTo(id, anchor: nil)
                        }
                    }
                    .onChange(of: resetScrollNonce) { _, _ in
                        if let first = ids.first {
                            proxy.scrollTo(first, anchor: .top)
                        }
                    }
                }
                if !note.isEmpty {
                    Divider()
                        .overlay(Theme.nexAgentBorder)
                        .padding(.horizontal, 6)
                        .padding(.top, 4)
                    Text(note)
                        .font(Theme.font(11.5))
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                }
            }
        }
        .padding(6)
        .frame(width: 320)
        .background(Theme.nexAgentSurface)
        .focusable(!searchable || pickingAccount)
        .focusEffectDisabled()
        .focused($listFocused)
        .task(id: searchable) {
            try? await Task.sleep(for: .milliseconds(60))
            guard !Task.isCancelled else { return }
            if searchable {
                if !searchFocused { searchFocused = true }
            } else {
                if !listFocused { listFocused = true }
            }
        }
        .onChange(of: query) { _, _ in
            glide.suppressHoverUntilPointerMoves()
            let nextTrimmed = searchable ? query.trimmingCharacters(in: .whitespacesAndNewlines) : ""
            let nextIDs = selectableIDs(trimmed: nextTrimmed, filtered: filtered)
            if nextTrimmed.isEmpty {
                activeRowID = nil
                glide.clearImmediately()
            } else {
                activeRowID = nextIDs.first
                if activeRowID == nil { glide.clearImmediately() }
            }
            resetScrollNonce &+= 1
        }
        .onChange(of: ids) { oldIDs, nextIDs in
            let nextTrimmed = searchable ? query.trimmingCharacters(in: .whitespacesAndNewlines) : ""
            var resetToFirst = false
            if let current = activeRowID {
                if let newIndex = nextIDs.firstIndex(of: current) {
                    if oldIDs.firstIndex(of: current) != newIndex {
                        scrollNonce &+= 1
                    }
                } else if nextTrimmed.isEmpty {
                    activeRowID = nil
                    glide.clearImmediately()
                } else {
                    resetToFirst = true
                }
            }
            if let hovered = glide.activeValue(as: String.self), !nextIDs.contains(hovered) {
                glide.clearImmediately()
                if !nextTrimmed.isEmpty && activeRowID == nil {
                    resetToFirst = true
                }
            }
            if !nextTrimmed.isEmpty && oldIDs.isEmpty && !nextIDs.isEmpty && activeRowID == nil {
                resetToFirst = true
            }
            if resetToFirst {
                glide.suppressHoverUntilPointerMoves()
                activeRowID = nextIDs.first
                if activeRowID == nil {
                    glide.clearImmediately()
                } else {
                    resetScrollNonce &+= 1
                }
            }
        }
        .onKeyPress(.downArrow) {
            guard !pickingAccount, !disabled, listFocused, !searchFocused else { return .ignored }
            moveActive(1, ids: ids)
            return .handled
        }
        .onKeyPress(.upArrow) {
            guard !pickingAccount, !disabled, listFocused, !searchFocused else { return .ignored }
            moveActive(-1, ids: ids)
            return .handled
        }
        .onKeyPress(.return) {
            guard !pickingAccount, !disabled, listFocused, !searchFocused else { return .ignored }
            return commitActive(ids: ids, trimmed: trimmed) ? .handled : .ignored
        }
        .onKeyPress(.escape) {
            if pickingAccount {
                withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) {
                    pickingAccount = false
                }
                return .handled
            }
            onDismiss()
            return .handled
        }
    }

    private func modelRow(_ id: String, title: String, subtitle: String?, clearsOnLeave: Bool) -> some View {
        let on = selection == id
        let controlled: Bool? = activeRowID.map { $0 == id }
        return Button {
            chooseRow(id)
        } label: {
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(Theme.font(13, weight: on ? .semibold : .medium))
                        .foregroundStyle(Theme.nexAgentInk)
                        .lineLimit(1)
                    if let subtitle {
                        Text(subtitle)
                            .font(Theme.font(11.5))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 4)
                if on {
                    Image(systemName: "checkmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentAccent)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .frame(minHeight: 38)
            .background(
                on ? Theme.nexAgentSoft.opacity(0.55) : .clear,
                in: RoundedRectangle(cornerRadius: 9, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(TonePressStyle(.row))
        .disabled(disabled)
        .opacity(disabled ? 0.5 : 1)
        .toneGlideItem(id: id, isActive: controlled, suppressed: disabled, clearsOnLeave: clearsOnLeave) { inside in
            if inside && activeRowID != nil {
                activeRowID = nil
            }
        }
    }
}
#endif

#if os(iOS)
struct AgentComposerModelOptions: View {
    let catalog: CliModelCatalog
    @Binding var model: String
    var fallback: String = ""
    var hasRunningModel: Bool = false
    var dynamicCatalog: Bool = false
    var catalogState: CliCatalogLoadState = .unloaded
    let levels: [String]
    let selection: String?
    let chooseEffort: (String) -> Void
    /// Passed from the presenting view because iPadOS overrides `horizontalSizeClass` to `.compact` inside `.popover`.
    var isPopover: Bool = false
    var loading: Bool = false
    var error: String = ""
    var disabled: Bool = false
    var note: String = ""
    var onRetry: (() -> Void)? = nil
    var accounts: [CliAccountView] = []
    var activeAccount: CliAccountView? = nil
    var onSwitchAccount: (@MainActor (CliAccountView) -> Void)? = nil
    var onManageAccounts: (@MainActor () -> Void)? = nil
    @Environment(\.dismiss) private var dismiss
    @State private var pickedProvider = ""
    @State private var pickingProvider = false
    @State private var pickingAccount = false
    @State private var openManageOnDisappear = false
    @State private var query = ""
    private var showAccountSwitcher: Bool { accounts.count > 1 && onSwitchAccount != nil }
    private var groups: [CliModelProviderGroup] { CliLaunches.providerGroups(catalog.models) }
    private var resolvedFallback: String {
        let trimmed = fallback.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? (catalog.current ?? "") : trimmed
    }
    private var activeModelId: String {
        model.isEmpty ? resolvedFallback : model
    }
    private var hideDefaultRowForRunningDynamic: Bool {
        dynamicCatalog && hasRunningModel && !resolvedFallback.isEmpty
    }
    private var defaultProviderId: String {
        let target = resolvedFallback
        if !target.isEmpty,
           let found = catalog.models.first(where: { $0.id == target })?.provider?.trimmingCharacters(in: .whitespaces),
           !found.isEmpty {
            return found
        }
        return groups.first?.id ?? ""
    }
    private var activeProviderId: String {
        if !pickedProvider.isEmpty && groups.contains(where: { $0.id == pickedProvider }) { return pickedProvider }
        if !activeModelId.isEmpty,
           let found = catalog.models.first(where: { $0.id == activeModelId })?.provider?.trimmingCharacters(in: .whitespaces),
           groups.contains(where: { $0.id == found }) {
            return found
        }
        return defaultProviderId
    }
    private var activeGroup: CliModelProviderGroup? { groups.first { $0.id == activeProviderId } ?? groups.first }
    private var trimmedQuery: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var showDefaultRow: Bool {
        trimmedQuery.isEmpty && !hideDefaultRowForRunningDynamic && (activeGroup == nil || activeGroup?.id == defaultProviderId)
    }
    private struct OutOfCatalogStatus {
        let title: String
        let subtitle: String
    }
    private var outOfCatalogStatus: OutOfCatalogStatus? {
        guard trimmedQuery.isEmpty else { return nil }
        let catalogConfirmed = catalogState == .loadedNonEmpty || catalogState == .loadedEmpty
        if !model.isEmpty {
            guard !catalog.models.contains(where: { $0.id == model }) else { return nil }
            let title = CliLaunches.modelDisplayLabel(catalog.models, id: model)
            let subtitle = catalogConfirmed ? "已选模型（当前不可用，发送将自动切换）" : "已选模型"
            return OutOfCatalogStatus(title: title, subtitle: subtitle)
        }
        if hideDefaultRowForRunningDynamic && !resolvedFallback.isEmpty {
            guard !catalog.models.contains(where: { $0.id == resolvedFallback }) else { return nil }
            let title = CliLaunches.modelDisplayLabel(catalog.models, id: resolvedFallback)
            let subtitle = catalogConfirmed ? "当前会话模型（当前不可用，发送将自动切换）" : "当前会话模型"
            return OutOfCatalogStatus(title: title, subtitle: subtitle)
        }
        return nil
    }
    private var visibleModels: [CliModelOption] {
        if !trimmedQuery.isEmpty {
            let terms = trimmedQuery.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
            return catalog.models.filter { option in
                let hay = "\(option.id) \(option.label) \(option.description ?? "") \(option.providerLabel ?? "") \(option.providerBadge ?? "")".lowercased()
                return terms.allSatisfy { hay.contains($0) }
            }
        }
        return activeGroup?.models ?? catalog.models
    }

    private func modelSubtitle(_ option: CliModelOption) -> String? {
        if !trimmedQuery.isEmpty, let p = option.providerLabel {
            if let badge = option.providerBadge, !badge.isEmpty { return "\(p) · \(badge)" }
            return p
        }
        if let activeGroup, let desc = option.description, desc == activeGroup.label { return nil }
        return option.description
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if showAccountSwitcher {
                accountBar
                    .padding(.horizontal, 8)
                    .padding(.top, isPopover ? 8 : 16)
                    .padding(.bottom, 4)
                Divider().overlay(Theme.hairline).padding(.horizontal, 10)
            }

            if pickingAccount && showAccountSwitcher {
                adaptiveList(accountRows)
                    .padding(.vertical, 6)
                if onManageAccounts != nil {
                    Divider().overlay(Theme.hairline).padding(.horizontal, 10)
                    Button {
                        openManageOnDisappear = true
                        dismiss()
                    } label: {
                        HStack(spacing: 7) {
                            Image(systemName: "key")
                                .font(.system(size: 12.5, weight: .medium))
                            Text("管理账号与 API…")
                                .font(Theme.font(13, weight: .medium))
                            Spacer(minLength: 0)
                        }
                        .foregroundStyle(Theme.nexAgentMuted)
                        .padding(.horizontal, 10)
                        .frame(minHeight: isPopover ? 36 : 44)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(TonePressStyle(.row))
                    .padding(.horizontal, 6)
                    .padding(.vertical, 4)
                }
            } else {
                headerBar
                    .padding(.horizontal, 8)
                    .padding(.top, showAccountSwitcher ? 6 : (isPopover ? 8 : 16))
                    .padding(.bottom, 6)

                if pickingProvider && groups.count > 1 {
                    Divider().overlay(Theme.hairline).padding(.horizontal, 10)
                    adaptiveList(providerRows)
                        .padding(.vertical, 6)
                } else {
                    if !levels.isEmpty {
                        ChatEffortChoices(
                            levels: levels,
                            selection: selection,
                            label: CliLaunches.effortLabel,
                            tint: Theme.brand,
                            choose: chooseEffort
                        )
                        .disabled(disabled)
                        .padding(.horizontal, 12)
                        .padding(.top, 2)
                        .padding(.bottom, 10)
                        Divider().overlay(Theme.hairline).padding(.horizontal, 10)
                    }

                    if catalog.models.count > 8 || !trimmedQuery.isEmpty {
                        searchBar
                            .padding(.horizontal, 10)
                            .padding(.top, 8)
                            .padding(.bottom, 4)
                    }

                    adaptiveList(modelRows)
                        .padding(.vertical, 6)
                }

                if !note.isEmpty {
                    Divider().overlay(Theme.hairline).padding(.horizontal, 10)
                    Text(note)
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.muted)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                }
            }
        }
        .frame(width: isPopover ? 316 : nil, alignment: .leading)
        .frame(maxWidth: isPopover ? 316 : .infinity, maxHeight: isPopover ? nil : .infinity, alignment: .topLeading)
        .background(Theme.nexAgentSurface)
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .presentationContentInteraction(.scrolls)
        .presentationCornerRadius(ToneRadius.xl)
        .animation(.easeOut(duration: 0.14), value: pickingProvider)
        .animation(.easeOut(duration: 0.14), value: pickingAccount)
        .onDisappear {
            guard openManageOnDisappear, let open = onManageAccounts else { return }
            openManageOnDisappear = false
            Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(80))
                open()
            }
        }
    }

    private var accountBar: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        return Button {
            pickingAccount.toggle()
            if pickingAccount { pickingProvider = false }
        } label: {
            HStack(spacing: 6) {
                Image(systemName: "key")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(Theme.muted)
                Text(activeAccount?.name ?? "默认账号")
                    .font(Theme.font(13, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                    .truncationMode(.tail)
                Text("账号")
                    .font(Theme.font(11, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .padding(.horizontal, 6)
                    .frame(height: 19)
                    .background(Theme.nexAgentInset, in: Capsule())
                Spacer(minLength: 4)
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(Theme.muted)
                    .rotationEffect(.degrees(pickingAccount ? 90 : 0))
            }
            .padding(.horizontal, 8)
            .frame(minHeight: 32)
            .background(pickingAccount ? Theme.wash : .clear, in: shape)
            .contentShape(shape)
        }
        .buttonStyle(TonePressStyle(.button))
        .accessibilityLabel("切换账号")
    }

    @ViewBuilder private var accountRows: some View {
        ForEach(accounts) { acc in
            CliAccountOptionRow(account: acc, selected: activeAccount?.id == acc.id) {
                pickingAccount = false
                dismiss()
                onSwitchAccount?(acc)
            }
        }
    }

    @ViewBuilder private var headerBar: some View {
        if let activeGroup {
            if groups.count > 1 {
                let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
                Button {
                    pickingProvider.toggle()
                } label: {
                    HStack(spacing: 6) {
                        Text(activeGroup.label)
                            .font(Theme.font(13, weight: .semibold))
                            .foregroundStyle(Theme.foreground)
                            .lineLimit(1)
                        if let badge = activeGroup.badge, !badge.isEmpty {
                            Text(badge)
                                .font(Theme.font(11, weight: .medium))
                                .foregroundStyle(Theme.muted)
                                .padding(.horizontal, 6)
                                .frame(height: 19)
                                .background(Theme.nexAgentInset, in: Capsule())
                        }
                        Spacer(minLength: 4)
                        Image(systemName: "chevron.right")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(Theme.muted)
                            .rotationEffect(.degrees(pickingProvider ? 90 : 0))
                    }
                    .padding(.horizontal, 8)
                    .frame(minHeight: 32)
                    .background(pickingProvider ? Theme.wash : .clear, in: shape)
                    .contentShape(shape)
                }
                .buttonStyle(TonePressStyle(.button))
                .accessibilityLabel("套餐与供应商")
            } else {
                HStack(spacing: 6) {
                    Text(activeGroup.label)
                        .font(Theme.font(12, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                    if let badge = activeGroup.badge, !badge.isEmpty {
                        Text(badge)
                            .font(Theme.font(10.5, weight: .medium))
                            .foregroundStyle(Theme.muted)
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 2)
            }
        } else {
            Text("模型")
                .font(Theme.font(12, weight: .semibold))
                .foregroundStyle(Theme.muted)
                .padding(.horizontal, 8)
                .padding(.vertical, 2)
        }
    }

    private var searchBar: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass")
                .font(.system(size: 13))
                .foregroundStyle(Theme.muted)
            TextField("搜索模型", text: $query)
                .textFieldStyle(.plain)
                .font(Theme.font(13.5))
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            if !query.isEmpty {
                Button { query = "" } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.muted)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("清空搜索")
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 34)
        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
    }

    @ViewBuilder private func adaptiveList<Content: View>(_ content: Content) -> some View {
        if isPopover {
            PopoverAdaptiveScroll(maxHeight: 320) {
                VStack(alignment: .leading, spacing: 2) { content }
                    .padding(.horizontal, 6)
            }
        } else {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 2) { content }
                    .padding(.horizontal, 6)
            }
            .scrollBounceBehavior(.basedOnSize)
            .frame(maxHeight: .infinity)
        }
    }

    @ViewBuilder private var providerRows: some View {
        let plans = groups.filter(\.isPlan)
        let apis = groups.filter { !$0.isPlan }
        ForEach(plans) { group in providerRow(group) }
        if !plans.isEmpty && !apis.isEmpty {
            Divider().overlay(Theme.hairline).padding(.horizontal, 10).padding(.vertical, 4)
        }
        ForEach(apis) { group in providerRow(group) }
    }

    private func providerRow(_ group: CliModelProviderGroup) -> some View {
        let selected = group.id == activeGroup?.id
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        return Button {
            pickedProvider = group.id
            pickingProvider = false
            query = ""
        } label: {
            HStack(spacing: 8) {
                Text(group.label)
                    .font(Theme.font(14, weight: selected ? .semibold : .medium))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                if let badge = group.badge, !badge.isEmpty {
                    Text(badge)
                        .font(Theme.font(11))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                }
                Spacer(minLength: 8)
                if selected {
                    Image(systemName: "checkmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.brand)
                }
            }
            .padding(.horizontal, 10)
            .frame(minHeight: 38)
            .background(selected ? Theme.wash : .clear, in: shape)
            .contentShape(shape)
        }
        .buttonStyle(TonePressStyle(.button))
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    @ViewBuilder private var modelRows: some View {
        if let status = outOfCatalogStatus {
            readOnlyStatusRow(title: status.title, subtitle: status.subtitle)
            if showDefaultRow || !visibleModels.isEmpty {
                Divider().overlay(Theme.hairline).padding(.horizontal, 10).padding(.vertical, 3)
            }
        }
        if showDefaultRow {
            row("", title: "默认模型", subtitle: resolvedFallback.isEmpty ? nil : CliLaunches.modelDisplayLabel(catalog.models, id: resolvedFallback))
            if !visibleModels.isEmpty {
                Divider().overlay(Theme.hairline).padding(.horizontal, 10).padding(.vertical, 3)
            }
        }
        ForEach(visibleModels) { option in
            row(option.id, title: option.label, subtitle: modelSubtitle(option))
        }
        if loading {
            Text("正在获取模型…")
                .font(Theme.font(12.5))
                .foregroundStyle(Theme.muted)
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
        } else if !error.isEmpty {
            HStack(spacing: 8) {
                Text(error)
                    .font(Theme.font(12.5))
                    .foregroundStyle(Theme.danger)
                Spacer(minLength: 4)
                if let onRetry {
                    Button("重试") { onRetry() }
                        .font(Theme.font(12.5, weight: .medium))
                        .buttonStyle(.plain)
                        .foregroundStyle(Theme.brand)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
        } else if visibleModels.isEmpty {
            Text(trimmedQuery.isEmpty ? "暂无可用模型" : "没有匹配的模型")
                .font(Theme.font(12.5))
                .foregroundStyle(Theme.muted)
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
        }
    }

    private func readOnlyStatusRow(title: String, subtitle: String) -> some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        return HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 1) {
                Text(title)
                    .font(Theme.font(14, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                Text(subtitle)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.muted)
                    .lineLimit(2)
            }
            Spacer(minLength: 8)
            Image(systemName: "checkmark")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(Theme.muted)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .frame(minHeight: 38)
        .background(Theme.wash.opacity(0.75), in: shape)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isSelected)
    }

    private func row(_ id: String, title: String, subtitle: String? = nil) -> some View {
        let selected = hideDefaultRowForRunningDynamic ? (activeModelId == id) : (model == id)
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        return Button {
            if let provider = catalog.models.first(where: { $0.id == id })?.provider?.trimmingCharacters(in: .whitespaces), !provider.isEmpty {
                pickedProvider = provider
            } else if id.isEmpty {
                pickedProvider = ""
            }
            model = id
            dismiss()
        } label: {
            HStack(spacing: 8) {
                VStack(alignment: .leading, spacing: 1) {
                    Text(title)
                        .font(Theme.font(14, weight: selected ? .semibold : .medium))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                    if let subtitle, !subtitle.isEmpty {
                        Text(subtitle)
                            .font(Theme.font(11.5))
                            .foregroundStyle(Theme.muted)
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 8)
                if selected {
                    Image(systemName: "checkmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.brand)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .frame(minHeight: 38)
            .background(selected ? Theme.wash : .clear, in: shape)
            .contentShape(shape)
        }
        .buttonStyle(TonePressStyle(.button))
        .disabled(disabled)
        .opacity(disabled ? 0.5 : 1)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}
#endif

/// Browse a computer's folders: up, breadcrumbs, into a folder, search, a typed path or a new folder name.
struct AgentDirectoryBrowser: View {
    let model: CliAgentsModel
    @Binding var deviceId: String
    let start: AgentDirChoice?
    let choose: (AgentDirChoice) -> Void
    @State private var current = ""
    @State private var listing: CliDirListing?
    @State private var loading = false
    @State private var query = ""
    @State private var known: [String: Bool] = [:]
    @State private var began = false
    #if os(iOS)
    @Environment(\.dismiss) private var dismiss
    #endif

    private var recents: [String] { CliSessions.recentCwds(model.sessions, deviceId: deviceId) }
    private var parsed: CliPaths.Query { CliPaths.read(query, current: current) }
    private var missing: Bool { !current.isEmpty && listing?.path == current && listing?.exists == false }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 10) {
                #if os(iOS)
                HStack(spacing: 8) {
                    Text("选择目录").font(Theme.font(16, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                    if model.devices.count == 1, let d = model.device(deviceId) {
                        Label(d.name, systemImage: "desktopcomputer")
                            .font(Theme.font(11.5, weight: .medium))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                            .padding(.horizontal, 8).padding(.vertical, 3)
                            .background(Theme.nexAgentInset, in: Capsule())
                    }
                    Spacer(minLength: 4)
                    Button { dismiss() } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .frame(width: 28, height: 28).hitSlop()
                            .background(Theme.nexAgentInset, in: Circle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("关闭")
                }
                #endif
                devices
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass").font(.system(size: 13)).foregroundStyle(Theme.nexAgentMuted)
                    TextField(current.isEmpty ? "搜索最近目录或输入路径" : "搜索、新建文件夹或输入路径", text: $query)
                        .textFieldStyle(.plain)
                        .font(Theme.font(13.5))
                        .autocorrectionDisabled()
                        #if os(iOS)
                        .textInputAutocapitalization(.never)
                        #endif
                        .onSubmit(submit)
                    if !query.isEmpty {
                        Button { query = "" } label: {
                            Image(systemName: "xmark.circle.fill").font(.system(size: 14)).foregroundStyle(Theme.nexAgentMuted)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("清空搜索")
                    }
                }
                .padding(.horizontal, 11)
                #if os(iOS)
                .frame(height: 40)
                #else
                .frame(height: 36)
                #endif
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))

                HStack(spacing: 6) {
                    Button { if let up = CliPaths.parent(current) { go(up) } else { go("") } } label: {
                        Image(systemName: "arrow.up")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(current.isEmpty ? Theme.nexAgentMuted.opacity(0.45) : Theme.nexAgentInk)
                            .frame(width: 28, height: 28).hitSlop()
                            .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    .buttonStyle(.plain).disabled(current.isEmpty).accessibilityLabel("上一级")
                    ScrollViewReader { proxy in
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 3) {
                                Button("全部") { go("") }.buttonStyle(.plain)
                                    .font(Theme.font(12.5, weight: current.isEmpty ? .semibold : .medium))
                                    .foregroundStyle(current.isEmpty ? Theme.nexAgentInk : Theme.nexAgentMuted)
                                ForEach(Array(CliPaths.crumbs(current).enumerated()), id: \.offset) { index, crumb in
                                    Image(systemName: "chevron.right").font(.system(size: 8.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted.opacity(0.5))
                                    Button(crumb.label) { go(crumb.path) }.buttonStyle(.plain)
                                        .font(Theme.font(12.5, weight: index == CliPaths.crumbs(current).count - 1 ? .semibold : .medium))
                                        .foregroundStyle(index == CliPaths.crumbs(current).count - 1 ? Theme.nexAgentInk : Theme.nexAgentMuted)
                                        .id(index)
                                }
                            }
                        }
                        .onChange(of: current) { _, _ in
                            let last = CliPaths.crumbs(current).count - 1
                            if last >= 0 { proxy.scrollTo(last, anchor: .trailing) }
                        }
                    }
                }
            }
            .padding(.horizontal, 14)
            .padding(.top, 14)
            .padding(.bottom, 10)
            Divider().overlay(Theme.nexAgentBorder)
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 2) {
                    if loading && rows.isEmpty { ProgressView().frame(maxWidth: .infinity).padding(.top, 24) }
                    if missing && query.isEmpty {
                        Text("这个文件夹还不存在，开始会话时会新建")
                            .font(.caption).foregroundStyle(Theme.nexAgentMuted)
                            .frame(maxWidth: .infinity).padding(.vertical, 20)
                    }
                    ForEach(rows) { row in
                        if let heading = row.sectionTitle {
                            Text(heading)
                                .font(Theme.font(11, weight: .semibold))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .padding(.horizontal, 8).padding(.top, 8).padding(.bottom, 2)
                        }
                        rowView(row)
                    }
                    if !loading, rows.isEmpty, !current.isEmpty, !missing {
                        Text(query.isEmpty ? "没有子文件夹" : "没有匹配的文件夹")
                            .font(.caption).foregroundStyle(Theme.nexAgentMuted)
                            .frame(maxWidth: .infinity).padding(.vertical, 24)
                    }
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .toneGlideContainer(fill: Theme.nexAgentInset, cornerRadius: 10)
            }
            .scrollBounceBehavior(.basedOnSize)
            .frame(minHeight: 160)
            Divider().overlay(Theme.nexAgentBorder)
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    if current.isEmpty {
                        Text("选择一个文件夹").font(Theme.font(12.5)).foregroundStyle(Theme.nexAgentMuted)
                    } else {
                        Text(CliPaths.name(current))
                            .font(Theme.font(13, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(1)
                        if let parent = CliPaths.parent(current) {
                            Text(parent)
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(Theme.nexAgentMuted)
                                .lineLimit(1)
                                .truncationMode(.middle)
                        }
                    }
                }
                Spacer(minLength: 4)
                Button(missing ? "新建并使用" : "使用此目录") { choose(AgentDirChoice(path: current, create: missing)) }
                    .primaryProminentButton().disabled(current.isEmpty)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 12)
        }
        .background(Theme.nexAgentSurface)
        #if os(macOS)
        .frame(width: 440, height: 460)
        #endif
        .onAppear {
            guard !began else { return }
            began = true
            if let start { current = start.create ? (CliPaths.parent(start.path) ?? "") : start.path }
        }
        .task(id: "\(deviceId)\n\(current)") { await load() }
        .task(id: { if case .path(let p) = parsed { return p } else { return "" } }()) { await lookUp() }
    }

    @ViewBuilder private var devices: some View {
        if model.devices.count > 1 {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    ForEach(model.devices) { d in
                        Button { deviceId = d.id; go("") } label: {
                            Label(d.name + (d.online ? "" : (d.wakeable ? "（休眠）" : "（离线）")), systemImage: "desktopcomputer").font(Theme.font(12, weight: d.id == deviceId ? .semibold : .medium))
                                .foregroundStyle(d.id == deviceId ? Theme.nexAgentAccent : Theme.nexAgentInk)
                                .padding(.horizontal, 10).padding(.vertical, 5)
                                .background(d.id == deviceId ? Theme.nexAgentSoft : .clear, in: Capsule())
                                .overlay(Capsule().strokeBorder(d.id == deviceId ? Theme.nexAgentAccent : Theme.nexAgentBorder))
                        }
                        .buttonStyle(.plain).disabled(!d.online && !d.wakeable)
                    }
                }
            }
        } else {
            #if os(macOS)
            if let d = model.device(deviceId) {
                Label(d.name, systemImage: "desktopcomputer").font(.caption).foregroundStyle(Theme.nexAgentMuted)
            }
            #endif
        }
    }

    private struct Row: Identifiable {
        enum Kind { case folder(git: Bool, recent: Bool, drive: Bool), go, create }
        let kind: Kind
        let path: String
        let name: String
        var sectionTitle: String? = nil
        var id: String { "\(name)|\(path)" }
    }

    private func isDriveRoot(_ path: String) -> Bool {
        if path == "/" { return true }
        return path.range(of: #"^[A-Za-z]:[\\/]?$"#, options: .regularExpression) != nil
    }

    private var rows: [Row] {
        if case .path(let path) = parsed {
            return [Row(kind: known[path] == false ? .create : .go, path: path, name: path)]
        }
        guard case .filter(let raw) = parsed else { return [] }
        let text = raw.lowercased()
        let matches: (String) -> Bool = { text.isEmpty || $0.lowercased().contains(text) }
        var out: [Row] = []
        if current.isEmpty || !text.isEmpty {
            let recentRows = recents.filter { matches(CliPaths.name($0)) }.prefix(current.isEmpty ? 6 : 3).enumerated().map { idx, path in
                Row(kind: .folder(git: false, recent: true, drive: false), path: path, name: CliPaths.name(path), sectionTitle: idx == 0 ? "最近" : nil)
            }
            out += recentRows
        }
        if listing?.path == current {
            let locationRows = (listing?.entries ?? [])
                .filter { (!$0.name.hasPrefix(".") || text.hasPrefix(".")) && matches($0.name) }
                .enumerated()
                .map { idx, entry in
                    Row(
                        kind: .folder(git: entry.git, recent: false, drive: current.isEmpty && isDriveRoot(entry.path)),
                        path: entry.path,
                        name: entry.name,
                        sectionTitle: idx == 0 && current.isEmpty ? "位置" : nil
                    )
                }
            out += locationRows
        }
        if !current.isEmpty, !raw.isEmpty, CliPaths.validName(raw), !(listing?.entries ?? []).contains(where: { $0.name.lowercased() == text }) {
            out.append(Row(kind: .create, path: CliPaths.join(current, raw), name: raw))
        }
        return out
    }

    private func iconSymbol(_ kind: Row.Kind) -> (name: String, accent: Bool) {
        switch kind {
        case .create: return ("folder.badge.plus", true)
        case .go: return ("arrow.right", false)
        case .folder(let git, let recent, let drive):
            if recent { return ("clock", false) }
            if drive { return ("internaldrive", false) }
            return (git ? "folder.fill.badge.gearshape" : "folder", git)
        }
    }

    @ViewBuilder private func rowView(_ row: Row) -> some View {
        let icon = iconSymbol(row.kind)
        Button { act(row) } label: {
            HStack(spacing: 10) {
                Image(systemName: icon.name)
                    .font(.system(size: 13))
                    .foregroundStyle(icon.accent ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                    #if os(iOS)
                    .frame(width: 32, height: 32).hitSlop()
                    #else
                    .frame(width: 28, height: 28)
                    #endif
                    .background(icon.accent ? Theme.nexAgentSoft : Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                switch row.kind {
                case .create:
                    (Text("新建文件夹 ") + Text(row.name).bold().foregroundStyle(Theme.nexAgentAccent))
                        .foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                    Spacer(minLength: 4)
                case .go:
                    (Text("前往 ") + Text(row.path).bold()).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                    Spacer(minLength: 4)
                case .folder(let git, let recent, _):
                    VStack(alignment: .leading, spacing: 1) {
                        Text(row.name).font(Theme.font(13.5, weight: .medium)).foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                        if recent, let parent = CliPaths.parent(row.path) {
                            Text(parent).font(.system(size: 12, design: .monospaced)).foregroundStyle(Theme.nexAgentMuted).lineLimit(1).truncationMode(.middle)
                        }
                    }
                    Spacer(minLength: 4)
                    if git {
                        Text("Git")
                            .font(Theme.font(10.5, weight: .semibold))
                            .foregroundStyle(Theme.nexAgentAccent)
                            .padding(.horizontal, 6).padding(.vertical, 2)
                            .background(Theme.nexAgentSoft, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                    }
                    Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted.opacity(0.45))
                }
            }
            .font(Theme.font(13.5))
            #if os(iOS)
            .padding(.horizontal, 8).padding(.vertical, 7)
            #else
            .padding(.horizontal, 8).padding(.vertical, 5)
            #endif
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(TonePressStyle(.row))
        .toneGlideItem(id: row.id)
    }

    private func act(_ row: Row) {
        switch row.kind {
        case .folder, .go: go(row.path)
        case .create: choose(AgentDirChoice(path: row.path, create: true))
        }
    }

    private func go(_ path: String) { current = path; query = "" }

    private func submit() {
        if let first = rows.first { act(first) } else if !current.isEmpty { choose(AgentDirChoice(path: current, create: missing)) }
    }

    private func load() async {
        loading = true
        let path = current
        let next = (try? await model.dirs(deviceId: deviceId, path: path)) ?? CliDirListing(path: path, parent: CliPaths.parent(path), exists: false)
        if path == current { listing = next; loading = false }
    }

    private func lookUp() async {
        guard case .path(let path) = parsed, known[path] == nil else { return }
        if let found = try? await model.dirs(deviceId: deviceId, path: path) { known[path] = found.exists }
    }
}
