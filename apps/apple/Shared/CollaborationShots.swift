import SwiftUI
import NexClientKit

/// What the work looked like before and after, on its card.
struct CollaborationShots: View {
    let shots: [BotCollaboration.Shots]
    let workspace: WorkspaceStore
    @State private var all = false
    @State private var opened: Opened?
    @ScaledMetric private var scale: CGFloat = 1

    private struct Opened: Identifiable {
        let id: String
        let data: Data
        let thumbnail: CGImage
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            ForEach(all ? shots : Array(shots.prefix(1))) { place in
                VStack(alignment: .leading, spacing: 8) {
                    Text(place.name).font(Theme.font(14 * scale, weight: .semibold)).foregroundStyle(Theme.foreground)
                        .accessibilityAddTraits(.isHeader)
                    let stacked = AgentSessionLayout.isPhone && place.ratio > 1
                    let layout = stacked ? AnyLayout(VStackLayout(spacing: 12)) : AnyLayout(HStackLayout(alignment: .top, spacing: 12))
                    layout {
                        ForEach(place.sides, id: \.shot.id) { side in
                            VStack(spacing: 7) {
                                CollaborationShotTile(shot: side.shot, name: "\(place.name)，\(side.label)", ratio: place.ratio, load: load) { data, thumbnail in
                                    opened = Opened(id: side.shot.id, data: data, thumbnail: thumbnail)
                                }
                                Text(side.label).font(Theme.font(13 * scale)).foregroundStyle(Theme.muted)
                            }
                            .frame(maxWidth: stacked ? .infinity : 360 * place.ratio)
                        }
                    }
                }
            }
            if !all, shots.count > 1 {
                Button { all = true } label: {
                    Text("还有 \(shots.count - 1) 处").font(Theme.font(14 * scale)).foregroundStyle(Theme.muted)
                        .frame(minHeight: AgentSessionLayout.isPhone ? 44 : 32).contentShape(Rectangle())
                }
                .buttonStyle(.plain).padding(.vertical, -8)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .sheet(item: $opened) { opened in
            let items = gallery(opened)
            AgentImageViewer(items: items, initialIndex: items.firstIndex { $0.id == opened.id } ?? 0)
        }
    }

    private func load(_ path: String) async throws -> Data {
        try await workspace.client.cliDownloadImage(path, workspaceID: workspace.agentWorkspaceScope)
    }

    /// Built from the current shots, so an open picture is relabelled when a rework starts.
    private func gallery(_ opened: Opened) -> [AgentGalleryImage] {
        let client = workspace.client
        return shots.flatMap { place in
            place.sides.map { side in
                let name = "\(place.name) · \(side.label)", clicked = side.shot.id == opened.id
                return AgentGalleryImage(id: side.shot.id, name: name, path: side.shot.path, caption: name,
                                         initialData: clicked ? opened.data : nil, initialThumbnail: clicked ? opened.thumbnail : nil,
                                         load: load, loadOriginal: { try await client.cliDownloadOriginalImage($0) })
            }
        }
    }
}

private struct CollaborationShotTile: View {
    let shot: BotCollaboration.Shot
    let name: String
    let ratio: Double
    let load: (String) async throws -> Data
    let open: (Data, CGImage) -> Void
    @State private var picture: (id: String, data: Data, thumbnail: CGImage)?
    @State private var failed = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 12, style: .continuous)
        Button { if let picture { open(picture.data, picture.thumbnail) } } label: {
            Theme.card
                .aspectRatio(ratio, contentMode: .fit)
                .overlay(alignment: .top) {
                    if let picture {
                        Image(picture.thumbnail, scale: 1, label: Text(name)).resizable().scaledToFill()
                    } else if failed {
                        Text("图片打不开").font(Theme.font(13)).foregroundStyle(Theme.muted).frame(maxHeight: .infinity)
                    }
                }
                .clipShape(shape).contentShape(shape)
                .shadow(color: Theme.shadowInk.opacity(0.08), radius: 6, y: 2)
        }
        .plainActionFeedback()
        .disabled(picture == nil)
        .accessibilityLabel("\(name)，看大图")
        .task(id: shot.id) {
            guard picture?.id != shot.id else { return }
            picture = nil
            failed = false
            do {
                let bytes = try await load(shot.path)
                let thumbnail = await Task.detached { agentPreview(bytes, pixels: 1200) }.value
                guard !Task.isCancelled else { return }
                if let thumbnail { picture = (shot.id, bytes, thumbnail) } else { failed = true }
            } catch {
                if !Task.isCancelled { failed = true }
            }
        }
    }
}
