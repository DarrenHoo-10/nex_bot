import SwiftUI
import NexClientKit

// The shared searchable model picker (web `ModelPicker.tsx`): a popover with a search field and a lazy list.
// Used for model settings, including memory and backup models (设置 › 模型 › 常用模型), and the chat model.
// `ModelListView` is also the multi-select list of the 显示的模型 editor.

// MARK: - Catalog loading

/// Where a picker gets its provider catalog. `cacheKey` is per connection; the catalog is fetched once and reused until 刷新列表.
struct ModelSource {
    var cacheKey: String
    var fetch: () async throws -> ModelCatalog
}

extension WorkspaceStore {
    /// The saved connection's catalog (Core reuses the saved key; the key never reaches the client).
    @MainActor func savedModelSource() -> ModelSource? {
        guard let config = state?.config else { return nil }
        let provider = config.providerID, endpoint = config.endpoint
        return ModelSource(cacheKey: ModelCatalogCache.key(self, provider: provider, endpoint: endpoint, secret: ""),
                           fetch: { [self] in try await listModels(provider: provider, endpoint: endpoint) })
    }
    /// Catalog of the connection currently typed into the settings form (a typed key is used once and not stored).
    @MainActor func formModelSource(provider: String, endpoint: String, apiKey: String) -> ModelSource {
        ModelSource(cacheKey: ModelCatalogCache.key(self, provider: provider, endpoint: endpoint, secret: apiKey),
                    fetch: { [self] in try await listModels(provider: provider, endpoint: endpoint, apiKey: apiKey) })
    }
}

/// Catalogs already fetched for a connection, shared by every picker of the signed-in workspace.
@MainActor
final class ModelCatalogCache {
    static let shared = ModelCatalogCache()
    private var entries: [String: ModelCatalog] = [:]
    static func key(_ workspace: WorkspaceStore, provider: String, endpoint: String, secret: String) -> String {
        "\(ObjectIdentifier(workspace).hashValue)|\(provider)|\(endpoint)|\(secret.isEmpty ? "" : String(secret.hashValue))"
    }
    func catalog(for key: String) -> ModelCatalog? { entries[key] }
    func store(_ catalog: ModelCatalog, for key: String) { entries[key] = catalog }
}

/// One picker's fetch state. A newer request supersedes an older one, so a slow answer never overwrites a fresher list.
@MainActor @Observable
final class ModelCatalogLoader {
    var catalog: ModelCatalog?
    var loading = false
    var error: String?
    @ObservationIgnored private var generation = 0

    func load(_ source: ModelSource, force: Bool = false) async {
        if !force, let cached = ModelCatalogCache.shared.catalog(for: source.cacheKey) { catalog = cached; error = nil; return }
        generation += 1
        let mine = generation
        loading = true; error = nil
        defer { if mine == generation { loading = false } }
        do {
            let result = try await source.fetch()
            guard mine == generation else { return }
            ModelCatalogCache.shared.store(result, for: source.cacheKey)
            catalog = result
        } catch {
            guard mine == generation else { return }
            self.error = mbFallbackMessage(error)
        }
    }
}

// MARK: - Searchable list

private struct ModelRowItem: Identifiable, Equatable {
    let model: String
    let custom: Bool
    var id: String { custom ? "custom:\(model)" : "model:\(model)" }
}

/// Search field plus a lazy list. ↑ ↓ move the highlight, Home / End jump (with ⌃, or while the field is empty), Return picks it,
/// Escape calls `onEscape`. With `selected` the rows are check boxes (multi-select); otherwise the row equal to `value` is checked.
/// With `emptyLabel` the first row is the empty id (follow the default). With `allowCustom` a typed id that is not listed is offered.
struct ModelListView: View {
    let models: [String]
    var value: String? = ""
    var selected: Set<String>?
    var emptyLabel: String?
    var allowCustom = false
    var maxHeight: CGFloat = 264
    var debugPrefix = ""
    /// Provider-reported display names; rows show and search them, selection still returns the id.
    var names: [String: String] = [:]
    /// Per-model capability options (e.g. `imageInput` renders a "视觉" tag).
    var options: [String: ModelOptions] = [:]
    let onSelect: (String) -> Void
    var onEscape: (() -> Void)?

    static let rowHeight: CGFloat = 34

    @State private var query = ""
    @State private var rows: [ModelRowItem] = []
    @State private var listedCount = 0
    /// Non-nil during keyboard/initial selection; nil while pure pointer hover drives `glide` without re-rendering the list.
    @State private var keyboardActiveID: String?
    /// Tracks whether the user explicitly moved keyboard focus (distinguishes auto-selected custom rows from user choices).
    @State private var userNavigated = false
    @State private var glide = ToneHoverGlideState()
    @State private var scrollNonce = 0
    @State private var resetScrollNonce = 0
    @FocusState private var searchFocused: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    /// Navigation anchor for ↑ / ↓ stepping (retains offscreen keyboard targets in the lazy list).
    private var navigationIndex: Int? {
        if let keyboardActiveID, let idx = rows.firstIndex(where: { $0.id == keyboardActiveID }) { return idx }
        if let id = glide.visibleActiveValue(as: String.self), let idx = rows.firstIndex(where: { $0.id == id }) { return idx }
        return nil
    }

    /// Directly committable row only while its highlight is mounted and visibly active.
    private var commitIndex: Int? {
        if let keyboardActiveID {
            guard glide.isVisiblyActive(id: keyboardActiveID) else { return nil }
            return rows.firstIndex(where: { $0.id == keyboardActiveID })
        }
        if let id = glide.visibleActiveValue(as: String.self) {
            return rows.firstIndex(where: { $0.id == id })
        }
        return nil
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass").font(.system(size: 12)).foregroundStyle(Theme.muted)
                TextField("", text: $query, prompt: Text("搜索模型名称…").foregroundStyle(Theme.muted.opacity(0.7)))
                    .textFieldStyle(.plain).font(Theme.font(13)).autocorrectionDisabled()
                    .focused($searchFocused)
                    .toneFieldArrowMonitor(active: searchFocused) { up in
                        guard !rows.isEmpty else { return false }
                        step(up ? -1 : 1)
                        return true
                    }
                    .onSubmit { chooseActive() }
                    .onKeyPress(.home) { jump(to: 0) }
                    .onKeyPress(.end) { jump(to: rows.count - 1) }
                    .onKeyPress(.escape) { if let onEscape { onEscape(); return .handled }; return .ignored }
                    .accessibilityLabel("搜索模型")
                if !query.isEmpty {
                    Button { query = "" } label: { Image(systemName: "xmark.circle.fill").font(.system(size: 12)).foregroundStyle(Theme.muted) }
                        .buttonStyle(.plain).accessibilityLabel("清除搜索")
                }
            }
            .padding(.horizontal, 12).frame(height: 38)
            Hairline()
            HStack {
                let displayCount = rows.isEmpty && query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? models.count : listedCount
                Text("\(displayCount) 个模型" + (selected.map { " · 已选 \($0.count)" } ?? "")).font(Theme.font(11)).foregroundStyle(Theme.muted)
                Spacer()
            }
            .padding(.horizontal, 12).padding(.top, 8).padding(.bottom, 4)
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(rows) { row in
                            rowView(row).id(row.id)
                        }
                    }
                    .padding(.horizontal, 6)
                    .toneGlideContainer(fill: Theme.wash, cornerRadius: 7, clearsOnExit: false, state: glide)
                }
                .scrollBounceBehavior(.basedOnSize)
                .frame(height: listHeight)
                .overlay { if rows.isEmpty { Text("没有匹配的模型").font(Theme.font(12)).foregroundStyle(Theme.muted) } }
                .onChange(of: scrollNonce) { _, _ in
                    if let target = keyboardActiveID, rows.contains(where: { $0.id == target }) {
                        withAnimation(reduceMotion ? nil : .easeOut(duration: 0.12)) {
                            proxy.scrollTo(target, anchor: nil)
                        }
                    }
                }
                .onChange(of: resetScrollNonce) { _, _ in
                    if let first = rows.first?.id {
                        proxy.scrollTo(first, anchor: .top)
                    }
                }
            }
            .accessibilityLabel("可用模型")
        }
        .onAppear { refilter(resetToTop: true) }
        .task {
            try? await Task.sleep(for: .milliseconds(60))
            guard !Task.isCancelled else { return }
            if !searchFocused { searchFocused = true }
        }
        .onChange(of: query) { refilter(resetToTop: true) }
        .onChange(of: models) { refilter(resetToTop: false) }
        .onChange(of: emptyLabel) { refilter(resetToTop: false) }
        #if DEBUG
        .onReceive(NotificationCenter.default.publisher(for: .mbDebug)) { note in
            guard !debugPrefix.isEmpty, let cmd = note.mbCommand, cmd.prefix == debugPrefix else { return }
            switch cmd.verb {
            case "search": query = cmd.arg
            case "down": step(1)
            case "up": step(-1)
            case "home": _ = jump(to: 0, force: true)
            case "end": _ = jump(to: rows.count - 1, force: true)
            case "return": chooseActive()
            case "pick": onSelect(cmd.arg)
            case "state":
                let current = navigationIndex
                let modelText = current.flatMap { rows.indices.contains($0) ? rows[$0].model : nil } ?? "-"
                mbLog("\(debugPrefix) rows=\(rows.count) active=\(current.map(String.init) ?? "-")=\(modelText) query=\(query) selected=\(selected?.sorted().joined(separator: ",") ?? "-")")
            default: break
            }
        }
        #endif
    }

    private var listHeight: CGFloat {
        // Reserve the real list height before `.onAppear` populates `rows` so macOS NSPopover
        // positions above the bottom composer instead of growing downward after presentation.
        let count: Int
        if rows.isEmpty && query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            count = models.count + (emptyLabel != nil ? 1 : 0)
        } else {
            count = rows.count
        }
        return min(maxHeight, max(Self.rowHeight + 10, CGFloat(count) * Self.rowHeight + 8))
    }

    private func rowView(_ row: ModelRowItem) -> some View {
        let checked = selected.map { $0.contains(row.model) } ?? (!row.custom && row.model == value)
        let title = row.custom ? "使用「\(row.model)」" : (row.model.isEmpty ? (emptyLabel ?? "") : names[row.model] ?? row.model)
        return Button { onSelect(row.model) } label: {
            HStack(spacing: 9) {
                if selected != nil {
                    Image(systemName: checked ? "checkmark.square.fill" : "square").font(.system(size: 14))
                        .foregroundStyle(checked ? Theme.brand : Theme.muted)
                }
                Text(title).font(Theme.font(13)).lineLimit(1).truncationMode(.middle)
                    .foregroundStyle(checked && selected == nil ? Theme.brand : Theme.foreground)
                if !row.custom && options[row.model]?.imageInput == true {
                    Text("视觉").font(Theme.font(9.5, weight: .medium)).foregroundStyle(Theme.muted)
                        .padding(.horizontal, 5).padding(.vertical, 1)
                        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 4, style: .continuous))
                }
                Spacer(minLength: 6)
                if selected == nil && checked { Image(systemName: "checkmark").font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.brand) }
            }
            .padding(.horizontal, 10).frame(height: Self.rowHeight).frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(TonePressStyle(.row))
        .help(title)
        .toneGlideItem(id: row.id, isActive: keyboardActiveID.map { $0 == row.id }, clearsOnLeave: false) { inside in
            if inside && keyboardActiveID != nil { keyboardActiveID = nil }
        }
        .accessibilityLabel(title).accessibilityAddTraits(checked ? .isSelected : [])
    }

    private func refilter(resetToTop: Bool) {
        let previousFirstID = rows.first?.id
        let previousKeyboardIndex = keyboardActiveID.flatMap { id in rows.firstIndex(where: { $0.id == id }) }
        var seen = Set<String>()
        var all = (emptyLabel != nil ? [""] : []) + models
        all = all.filter { seen.insert($0).inserted }
        let terms = query.lowercased().split(whereSeparator: \.isWhitespace)
        var next = all.filter { model in
            let haystack = (model.isEmpty ? emptyLabel ?? "" : model + " " + (names[model] ?? "")).lowercased()
            return terms.allSatisfy { haystack.contains($0) }
        }.map { ModelRowItem(model: $0, custom: false) }
        let typed = query.trimmingCharacters(in: .whitespaces)
        if allowCustom, !typed.isEmpty, typed.count <= 200, !next.contains(where: { $0.model == typed }) { next.append(ModelRowItem(model: typed, custom: true)) }
        rows = next
        listedCount = next.reduce(into: 0) { if !$1.custom { $0 += 1 } }
        if resetToTop {
            userNavigated = false
            glide.suppressHoverUntilPointerMoves()
            keyboardActiveID = next.first?.id
            if next.isEmpty { glide.clearImmediately() }
            resetScrollNonce &+= 1
            return
        }
        if next.isEmpty {
            userNavigated = false
            keyboardActiveID = nil
            glide.clearImmediately()
            return
        }
        // When an auto-selected custom row gets pushed down by real async catalog matches, reset to the first real match.
        if !userNavigated,
           let k = keyboardActiveID,
           let current = next.first(where: { $0.id == k }),
           current.custom,
           let first = next.first, !first.custom {
            glide.suppressHoverUntilPointerMoves()
            keyboardActiveID = first.id
            resetScrollNonce &+= 1
            return
        }
        if let k = keyboardActiveID {
            if let newIndex = next.firstIndex(where: { $0.id == k }) {
                if previousKeyboardIndex != newIndex {
                    scrollNonce &+= 1
                }
            } else {
                userNavigated = false
                glide.suppressHoverUntilPointerMoves()
                keyboardActiveID = next.first?.id
                resetScrollNonce &+= 1
            }
        } else if let hovered = glide.activeValue(as: String.self) {
            if !next.contains(where: { $0.id == hovered }) {
                glide.clearImmediately()
                userNavigated = false
                glide.suppressHoverUntilPointerMoves()
                keyboardActiveID = next.first?.id
                resetScrollNonce &+= 1
            }
        } else if previousFirstID == nil {
            userNavigated = false
            glide.suppressHoverUntilPointerMoves()
            keyboardActiveID = next.first?.id
            resetScrollNonce &+= 1
        }
    }

    private func step(_ delta: Int) {
        guard !rows.isEmpty else {
            userNavigated = false
            keyboardActiveID = nil
            glide.clearImmediately()
            return
        }
        let target: Int
        if let current = navigationIndex {
            target = current + delta
        } else {
            target = delta > 0 ? 0 : rows.count - 1
        }
        move(target)
    }

    private func move(_ index: Int) {
        guard !rows.isEmpty else {
            userNavigated = false
            keyboardActiveID = nil
            glide.clearImmediately()
            return
        }
        userNavigated = true
        glide.suppressHoverUntilPointerMoves()
        let clamped = max(0, min(rows.count - 1, index))
        keyboardActiveID = rows[clamped].id
        scrollNonce &+= 1
    }

    private func jump(to index: Int, force: Bool = false) -> KeyPress.Result {
        guard force || query.isEmpty || NSEvent.modifierFlags.contains(.control) else { return .ignored }
        move(index); return .handled
    }

    private func chooseActive() {
        if let index = commitIndex, rows.indices.contains(index) {
            onSelect(rows[index].model)
            return
        }
        if let target = keyboardActiveID, rows.contains(where: { $0.id == target }) {
            // Keyboard target scrolled offscreen: reveal and restore its highlight first before committing.
            glide.suppressHoverUntilPointerMoves()
            scrollNonce &+= 1
            return
        }
        if let first = rows.first {
            // No row is currently highlighted (e.g. hovered row scrolled offscreen): reveal the first match first.
            userNavigated = false
            glide.suppressHoverUntilPointerMoves()
            keyboardActiveID = first.id
            resetScrollNonce &+= 1
        }
    }
}

// MARK: - Popover content

/// The picker body: list, loading / error / partial-catalog status and 刷新列表 / 重试. `models` is the saved shortlist
/// (`modelVisibility.models`); when nil the provider catalog from `source` is used. The current `value` is always listed.
struct ModelPickerPopover: View {
    let label: String
    let value: String?
    var emptyLabel: String?
    var models: [String]?
    var source: ModelSource?
    var debugPrefix = "mp"
    var allowCustom = true
    var names: [String: String] = [:]
    let onSelect: (String) -> Void
    let close: () -> Void

    @State private var loader = ModelCatalogLoader()

    private var mergedNames: [String: String] {
        var out = loader.catalog?.names ?? [:]
        for (k, v) in names { out[k] = v }
        return out
    }

    private var options: [String] {
        var out: [String] = []
        if let value, !value.isEmpty { out.append(value) }
        out += models ?? loader.catalog?.models ?? []
        return out
    }

    var body: some View {
        VStack(spacing: 0) {
            ModelListView(models: options, value: value, emptyLabel: emptyLabel, allowCustom: allowCustom, debugPrefix: debugPrefix,
                          names: mergedNames, onSelect: { onSelect($0) }, onEscape: close)
            if loader.loading { status("正在获取模型…") }
            if let error = loader.error { status(error, danger: true) }
            if allowCustom, models == nil, loader.catalog?.hasMore == true { status("服务仍有未返回的模型，可输入完整 ID。") }
            if source != nil, models == nil {
                Hairline()
                Button { reload(force: true) } label: {
                    Text(loader.error != nil ? "重试" : "刷新列表").font(Theme.font(12)).foregroundStyle(Theme.muted)
                        .frame(maxWidth: .infinity).frame(height: 34).contentShape(Rectangle())
                }
                .buttonStyle(.plain).disabled(loader.loading)
            }
        }
        .frame(width: 340)
        .padding(.vertical, 2)
        .accessibilityElement(children: .contain).accessibilityLabel(label)
        .task { if models == nil { reload(force: false) } }
    }

    private func reload(force: Bool) {
        guard let source else { return }
        Task { await loader.load(source, force: force) }
    }

    private func status(_ text: String, danger: Bool = false) -> some View {
        Text(text).font(Theme.font(12)).foregroundStyle(danger ? Theme.danger : Theme.muted)
            .frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 12).padding(.vertical, 8).textSelection(.enabled)
            .accessibilityAddTraits(.updatesFrequently)
    }
}

// MARK: - Settings trigger

/// A labelled field that opens ``ModelPickerPopover`` (the default-model and memory-model pickers of the settings panes).
struct ModelPickerField: View {
    let label: String
    var title: String?
    let value: String?
    var emptyLabel: String?
    var models: [String]?
    var source: ModelSource?
    var disabled = false
    var identifier: String?
    var debugPrefix = "mp"
    var allowCustom = true
    var names: [String: String] = [:]
    @Binding var isOpen: Bool
    let onChange: (String) -> Void
    @FocusState private var triggerFocused: Bool
    @State private var hovering = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var displayValue: String {
        guard let value else { return "选择模型" }
        return value.isEmpty ? (emptyLabel ?? "选择模型") : (names[value] ?? value)
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let activeBorder = !disabled && (hovering || isOpen)
        VStack(alignment: .leading, spacing: 8) {
            if let title { Text(title).font(Theme.font(12, weight: .medium)) }
            Button { isOpen.toggle() } label: {
                HStack(spacing: 8) {
                    Text(displayValue).font(Theme.font(12.5)).lineLimit(1).truncationMode(.middle)
                        .foregroundStyle(value == nil || (value == "" && emptyLabel == nil) ? Theme.muted : Theme.foreground)
                    Spacer(minLength: 6)
                    Image(systemName: "chevron.down")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                        .rotationEffect(.degrees(isOpen ? 180 : 0))
                        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: isOpen)
                }
                .padding(.horizontal, 12).frame(height: 38).frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.card, in: shape)
                .overlay(
                    shape.strokeBorder(activeBorder ? Theme.borderStrong : Theme.border, lineWidth: 1)
                        .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: activeBorder)
                )
                .opacity(disabled ? 0.5 : 1)
                .contentShape(shape)
            }
            .buttonStyle(TonePressStyle(.row)).disabled(disabled).focused($triggerFocused)
            .onHover { hovering = $0 }
            .help(value == nil || (value == "" && emptyLabel == nil) ? label : displayValue)
            .accessibilityLabel(label).accessibilityValue(displayValue)
            .accessibilityIdentifier(identifier ?? label)
            .popover(isPresented: $isOpen, arrowEdge: .bottom) {
                ModelPickerPopover(label: label, value: value, emptyLabel: emptyLabel, models: models, source: source, debugPrefix: debugPrefix, allowCustom: allowCustom, names: names,
                                   onSelect: { choice in
                                       if !disabled { onChange(choice) }
                                       isOpen = false
                                   },
                                   close: { isOpen = false })
            }
            .onChange(of: isOpen) { _, open in if !open { triggerFocused = true } }
        }
    }
}
