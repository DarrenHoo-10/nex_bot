import SwiftUI
import NexClientKit

@MainActor @Observable
final class JobManagement {
    var busy = false
    var notice: String?
    var undoBatch: String?
    var revision = 0

    func run(_ operation: @escaping @MainActor () async throws -> String) {
        guard !busy else { return }
        busy = true
        undoBatch = nil
        Task {
            defer { busy = false }
            do {
                let message = try await operation()
                notice = message
                revision += 1
            } catch {
                notice = CoreError.wrap(error).message
            }
        }
    }

    func change(_ workspace: WorkspaceStore, _ botID: String, _ jobs: [Job], restore: Bool = false, undo: String? = nil) {
        run {
            let result = try await workspace.changeJobArchive(botID: botID, jobs: jobs, restore: restore, undoBatch: undo)
            self.undoBatch = restore || result.changed.isEmpty ? nil : result.batchId
            let skipped = result.skipped.first.map { "，跳过 \(result.skipped.count) 项（\($0.reason)）" } ?? ""
            return (restore ? "已移回 " : "已归档 ") + "\(result.changed.count) 项" + skipped
        }
    }
}

struct JobManagementNotice: View {
    let workspace: WorkspaceStore
    let botID: String
    let manager: JobManagement

    var body: some View {
        if let notice = manager.notice {
            HStack {
                Text(notice).frame(maxWidth: .infinity, alignment: .leading)
                if let batch = manager.undoBatch {
                    Button("撤销") { manager.change(workspace, botID, [], restore: true, undo: batch) }
                }
                Button { manager.notice = nil; manager.undoBatch = nil } label: { Image(systemName: "xmark") }
                    .accessibilityLabel("关闭提示")
            }
            .disabled(manager.busy)
            .font(.caption)
            .padding(8)
            .background(Theme.wash, in: RoundedRectangle(cornerRadius: 10))
        }
    }
}

struct JobManagementMenu: View {
    let workspace: WorkspaceStore
    let job: Job
    let manager: JobManagement
    let reply: () -> Void
    @State private var confirmStop = false
    @State private var revising = false
    @State private var feedback = ""

    var body: some View {
        if job.canArchive || job.canRestore || job.isStoppable || job.stage == "review" {
            Menu {
                if job.stage == "failed" {
                    Button("重试") { manager.run { try await workspace.retryJob(job); return "已提交重试" } }
                }
                if job.stage == "question" || (job.stage == "blocked" && (job.canArchive || job.canRestore)) {
                    Button(job.stage == "question" ? "回复" : "继续", action: reply)
                }
                if job.stage == "review" {
                    Button("验收") { manager.run { try await workspace.acceptJob(job); return "已验收" } }
                    Button("修改") { revising = true }
                }
                if job.canArchive { Button("归档") { manager.change(workspace, job.botID, [job]) } }
                if job.canRestore { Button("移回工作") { manager.change(workspace, job.botID, [job], restore: true) } }
                if job.isStoppable { Button("停止", role: .destructive) { confirmStop = true } }
            } label: {
                Image(systemName: "ellipsis").frame(minWidth: 32, minHeight: 36).contentShape(Rectangle())
            }
            .menuStyle(.borderlessButton)
            #if os(macOS)
            .menuIndicator(.hidden)
            #endif
            .fixedSize()
            .accessibilityLabel("更多操作：\(job.title)")
            .disabled(manager.busy)
            .confirmationDialog("停止后无法继续此任务。", isPresented: $confirmStop, titleVisibility: .visible) {
                Button("确认停止", role: .destructive) { manager.run { try await workspace.stopJob(job); return "已停止" } }
                Button("取消", role: .cancel) {}
            }
            .alert("继续修改", isPresented: $revising) {
                TextField("修改要求", text: $feedback)
                Button("取消", role: .cancel) {}
                Button("提交") {
                    let note = feedback
                    manager.run { try await workspace.reviseJob(job, feedback: note); return "已提交修改" }
                    feedback = ""
                }.disabled(feedback.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
    }
}

struct JobWorkPanel: View {
    let workspace: WorkspaceStore
    let botID: String
    let open: (String) -> Void
    @State private var manager = JobManagement()
    @State private var offset: Int?
    @State private var page: JobHistoryPage?
    @State private var failed = false
    @State private var selection: [Job]?

    private var jobs: [Job] { workspace.state?.openJobs(botID: botID) ?? [] }
    private var history: Bool { offset != nil }
    private var hasHistory: Bool { workspace.state?.jobHistoryBotIDs.contains(botID) == true }
    private var visible: [Job] { history ? (page?.jobs ?? []) : jobs }

    var body: some View {
        if !jobs.isEmpty || hasHistory || history || manager.notice != nil {
            VStack(alignment: .leading, spacing: 6) {
                heading
                JobManagementNotice(workspace: workspace, botID: botID, manager: manager)
                if let picked = selection {
                    Button("归档所选（\(picked.count)）") { manager.change(workspace, botID, picked) }
                        .disabled(manager.busy || picked.isEmpty)
                }
                if history {
                    if failed { Button("重新加载") { manager.revision += 1 } }
                    else if page == nil { ProgressView().controlSize(.small) }
                    else if visible.isEmpty { Text("暂无历史任务").font(.caption) }
                }
                VStack(spacing: 0) {
                    ForEach(visible) { job in
                        if job.id != visible.first?.id { Divider().padding(.leading, 14) }
                        entry(job)
                    }
                }
                .background(Theme.wash, in: RoundedRectangle(cornerRadius: 14))
                .accessibilityLabel(history ? "任务历史" : "后台任务列表")
                if let offset, let page {
                    HStack {
                        if offset > 0 { Button("上一页") { self.offset = max(0, offset - 25) } }
                        Spacer()
                        if let next = page.nextOffset { Button("下一页") { self.offset = next } }
                    }.font(.caption)
                }
            }
            .padding(.bottom, 6)
            .onChange(of: manager.revision) { _, _ in selection = nil }
            .task(id: "\(offset ?? -1):\(manager.revision)") { await load() }
        }
    }

    private var heading: some View {
        HStack {
            Text(history ? "任务历史" : "后台任务").fontWeight(.semibold).foregroundStyle(Theme.muted)
            Spacer()
            if selection != nil {
                Button("取消") { selection = nil }
            } else {
                if !history && jobs.contains(where: { $0.canArchive }) {
                    Button("批量归档") { selection = Array(jobs.filter { $0.canArchive && $0.stage != "question" }.prefix(100)) }
                }
                if history || hasHistory {
                    Button(history ? "返回" : "历史") { page = nil; offset = history ? nil : 0 }
                }
            }
        }
        .font(.caption)
        .disabled(manager.busy)
    }

    private func entry(_ job: Job) -> some View {
        HStack(spacing: 0) {
            if let picked = selection {
                let checked = picked.contains { $0.id == job.id }
                Button {
                    selection = checked ? picked.filter { $0.id != job.id } : picked + [job]
                } label: {
                    Image(systemName: checked ? "checkmark.circle.fill" : "circle").frame(width: 34, height: 40)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("选择\(job.title)")
                .accessibilityValue(checked ? "已选择" : "未选择")
                .disabled(manager.busy || (!checked && (!job.canArchive || picked.count >= 100)))
            }
            JobListEntry(job: job, history: history) { open(job.id) }
            if selection == nil {
                JobManagementMenu(workspace: workspace, job: job, manager: manager) { open(job.id) }.id(job)
            }
        }
    }

    private func load() async {
        guard let offset else { return }
        page = nil
        failed = false
        do {
            let next = try await workspace.jobHistory(botID: botID, offset: offset)
            guard !Task.isCancelled else { return }
            if offset > 0 && next.jobs.isEmpty { self.offset = max(0, offset - 25) }
            else { page = next }
        } catch {
            if !Task.isCancelled { failed = true }
        }
    }
}
