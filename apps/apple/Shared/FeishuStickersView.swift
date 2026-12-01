import SwiftUI
import UniformTypeIdentifiers
import NexClientKit

/// Global shared Feishu sticker library (macOS & iOS).
struct FeishuStickersView: View {
    let workspace: WorkspaceStore
    @State private var stickers: [FeishuSticker]?
    @State private var adding = false
    @State private var pickingImage = false
    @State private var draftName = ""
    @State private var draftTags = ""
    @State private var draftUsage = ""
    @State private var draftData: Data?
    @State private var editingID: String?
    @State private var editName = ""
    @State private var editTags = ""
    @State private var editUsage = ""
    @State private var busy = false
    @State private var errorText: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline) {
                Text("全局表情包库").font(.subheadline.weight(.semibold))
                Spacer()
                if let stickers { Text("\(stickers.count) 张").font(.caption).foregroundStyle(Theme.muted) }
                Button(adding ? "收起" : "添加") { adding.toggle(); errorText = nil }
                    .font(.caption.weight(.medium)).disabled(busy)
            }
            if let errorText {
                Text(errorText).font(.caption).foregroundStyle(Theme.danger).textSelection(.enabled)
            }
            if adding { addForm }
            if let stickers {
                if stickers.isEmpty {
                    Text("暂无表情包").font(.caption).foregroundStyle(Theme.muted).frame(maxWidth: .infinity).padding(.vertical, 16)
                } else {
                    VStack(spacing: 0) {
                        ForEach(Array(stickers.enumerated()), id: \.element.id) { index, sticker in
                            if index > 0 { Divider().overlay(Theme.border) }
                            stickerRow(sticker)
                        }
                    }
                    .background(Theme.card, in: RoundedRectangle(cornerRadius: 12))
                    .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(Theme.border).allowsHitTesting(false))
                }
            } else {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("正在读取表情包…").font(.caption).foregroundStyle(Theme.muted)
                }.padding(.vertical, 8)
            }
        }
        .task { await load() }
        .fileImporter(isPresented: $pickingImage, allowedContentTypes: [.image]) { result in
            switch result {
            case .success(let url):
                let accessed = url.startAccessingSecurityScopedResource()
                defer { if accessed { url.stopAccessingSecurityScopedResource() } }
                do {
                    let data = try Data(contentsOf: url)
                    if data.count > 10 * 1024 * 1024 { errorText = "图片不能超过 10 MB"; return }
                    draftData = data
                    if draftName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        draftName = String(url.deletingPathExtension().lastPathComponent.prefix(80))
                    }
                    errorText = nil
                } catch { errorText = error.localizedDescription }
            case .failure(let error):
                errorText = error.localizedDescription
            }
        }
    }

    private var addForm: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                Button { pickingImage = true } label: {
                    Group {
                        if let draftData, let img = platformImage(draftData) {
                            img.resizable().scaledToFill()
                        } else {
                            VStack(spacing: 4) {
                                Image(systemName: "photo.badge.plus").font(.system(size: 16))
                                Text("选图").font(.caption2)
                            }.foregroundStyle(Theme.muted)
                        }
                    }
                    .frame(width: 64, height: 64)
                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10))
                    .clipShape(RoundedRectangle(cornerRadius: 10))
                }
                .buttonStyle(.plain).disabled(busy)
                VStack(spacing: 6) {
                    TextField("名称，例如：小土豆叹气", text: $draftName).font(.subheadline).textFieldStyle(.roundedBorder).disabled(busy)
                    TextField("标签（逗号分隔）", text: $draftTags).font(.caption).textFieldStyle(.roundedBorder).disabled(busy)
                    TextField("适用场景", text: $draftUsage).font(.caption).textFieldStyle(.roundedBorder).disabled(busy)
                }
            }
            HStack(spacing: 8) {
                Spacer()
                Button("取消") { adding = false; resetDraft() }.disabled(busy)
                Button(busy ? "保存中…" : "保存") { Task { await create() } }
                    .buttonStyle(.borderedProminent).tint(Theme.brand)
                    .disabled(busy || draftData == nil || draftName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(10)
        .background(Theme.secondary.opacity(0.5), in: RoundedRectangle(cornerRadius: 10))
    }

    @ViewBuilder private func stickerRow(_ sticker: FeishuSticker) -> some View {
        HStack(spacing: 10) {
            StickerThumb(workspace: workspace, path: sticker.imageUrl)
            if editingID == sticker.id {
                VStack(spacing: 6) {
                    TextField("名称", text: $editName).font(.subheadline).textFieldStyle(.roundedBorder).disabled(busy)
                    TextField("标签（逗号分隔）", text: $editTags).font(.caption).textFieldStyle(.roundedBorder).disabled(busy)
                    TextField("适用场景", text: $editUsage).font(.caption).textFieldStyle(.roundedBorder).disabled(busy)
                    HStack(spacing: 8) {
                        Spacer()
                        Button("取消") { editingID = nil }.font(.caption).disabled(busy)
                        Button("保存") { Task { await saveEdit(sticker.id) } }
                            .font(.caption.weight(.medium)).disabled(busy || editName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }
            } else {
                VStack(alignment: .leading, spacing: 2) {
                    Text(sticker.name).font(.subheadline.weight(.medium)).lineLimit(1)
                    let subtitle = [sticker.tags.joined(separator: " · "), sticker.usageHint].filter { !$0.isEmpty }.joined(separator: " — ")
                    Text(subtitle.isEmpty ? "未设标签" : subtitle).font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
                }
                Spacer(minLength: 4)
                Text("\(sticker.useCount)").font(.caption2).foregroundStyle(Theme.muted)
                Button { startEdit(sticker) } label: { Image(systemName: "pencil").font(.caption) }
                    .buttonStyle(.plain).foregroundStyle(Theme.muted).disabled(busy)
                    .accessibilityLabel("编辑 \(sticker.name)")
                Button { Task { await delete(sticker.id) } } label: { Image(systemName: "trash").font(.caption) }
                    .buttonStyle(.plain).foregroundStyle(Theme.muted).disabled(busy)
                    .accessibilityLabel("删除 \(sticker.name)")
            }
        }
        .padding(.horizontal, 12).padding(.vertical, 8)
    }

    private func splitTags(_ raw: String) -> [String] {
        raw.components(separatedBy: CharacterSet(charactersIn: ",，、\n\r"))
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
    }

    private func resetDraft() { draftName = ""; draftTags = ""; draftUsage = ""; draftData = nil }

    private func startEdit(_ sticker: FeishuSticker) {
        editingID = sticker.id
        editName = sticker.name
        editTags = sticker.tags.joined(separator: ", ")
        editUsage = sticker.usageHint
        errorText = nil
    }

    private func load() async {
        do { stickers = try await workspace.feishuStickers(); errorText = nil }
        catch { errorText = error.localizedDescription; if stickers == nil { stickers = [] } }
    }

    private func create() async {
        guard let data = draftData else { return }
        let name = draftName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        busy = true; errorText = nil
        defer { busy = false }
        do {
            _ = try await workspace.createFeishuSticker(name: name, tags: splitTags(draftTags), usageHint: draftUsage.trimmingCharacters(in: .whitespacesAndNewlines), data: data)
            resetDraft(); adding = false
            await load()
        } catch { errorText = error.localizedDescription }
    }

    private func saveEdit(_ id: String) async {
        let name = editName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        busy = true; errorText = nil
        defer { busy = false }
        do {
            _ = try await workspace.updateFeishuSticker(id: id, name: name, tags: splitTags(editTags), usageHint: editUsage.trimmingCharacters(in: .whitespacesAndNewlines))
            editingID = nil
            await load()
        } catch { errorText = error.localizedDescription }
    }

    private func delete(_ id: String) async {
        busy = true; errorText = nil
        defer { busy = false }
        do {
            try await workspace.deleteFeishuSticker(id: id)
            if editingID == id { editingID = nil }
            await load()
        } catch { errorText = error.localizedDescription }
    }

    private func platformImage(_ data: Data) -> Image? {
#if os(macOS)
        NSImage(data: data).map(Image.init(nsImage:))
#else
        UIImage(data: data).map(Image.init(uiImage:))
#endif
    }
}

private struct StickerThumb: View {
    let workspace: WorkspaceStore
    let path: String?
    @State private var image: Image?

    var body: some View {
        Group {
            if let image { image.resizable().scaledToFill() }
            else { Image(systemName: "face.smiling").font(.system(size: 16)).foregroundStyle(Theme.muted) }
        }
        .frame(width: 40, height: 40)
        .background(Theme.secondary)
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .task(id: path) {
            image = nil
            guard let path, let data = try? await workspace.feishuStickerImage(path: path), !Task.isCancelled else { return }
#if os(macOS)
            if let img = NSImage(data: data) { image = Image(nsImage: img) }
#else
            if let img = UIImage(data: data) { image = Image(uiImage: img) }
#endif
        }
    }
}
