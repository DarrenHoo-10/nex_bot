import SwiftUI
import NexClientKit

/// Banner shown when the device already has a local `agy-rotate-client` registration ready to import.
struct CliAgyPoolImportRow: View {
    let subtitle: String
    let busy: Bool
    let onImport: () -> Void

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 12) {
                labels
                Spacer(minLength: 8)
                importButton
            }
            VStack(alignment: .leading, spacing: 8) {
                labels
                importButton
            }
        }
        .padding(.vertical, 2)
    }

    private var labels: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text("使用这台电脑已接入的账号池")
                .font(.subheadline.weight(.medium))
                .foregroundStyle(Theme.foreground)
            Text(subtitle)
                .font(.caption)
                .foregroundStyle(Theme.muted)
                .lineLimit(1)
                .truncationMode(.middle)
        }
    }

    private var importButton: some View {
        Button("一键接入", action: onImport)
            .buttonStyle(.borderedProminent)
            .controlSize(.small)
            .disabled(busy)
            .fixedSize()
    }
}

/// Form for adding or editing an AGY account-pool connection.
struct CliAgyPoolFormView: View {
    let editing: CliAccountView?
    let supportTeam: Bool
    let poolImport: CliAgyPoolLocalImport?
    let busy: Bool
    let error: String?

    @Binding var name: String
    @Binding var poolUrl: String
    @Binding var poolCode: String
    @Binding var team: Bool
    @Binding var nameEdited: Bool

    let onSwitchToNativeAgy: () -> Void
    let onStartLocalImport: (String) -> Void
    let onSubmit: () -> Void

    @State private var syncingAutoName = false

    private var defaultNamePrompt: String {
        let host = CliAgyPool.defaultName(for: poolUrl)
        return host.isEmpty ? "默认使用地址主机名" : host
    }

    private var codePrompt: String {
        editing?.agyPool != nil && editing?.status == .ok ? "已保存，留空不改" : "粘贴一次性接入码"
    }

    private var submitLabel: String {
        if busy { return "接入中…" }
        let codeEmpty = poolCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        return editing?.agyPool != nil && editing?.status == .ok && codeEmpty ? "保存" : "接入"
    }

    var body: some View {
        Form {
            if let error {
                Text(error)
                    .font(.footnote)
                    .foregroundStyle(Theme.danger)
            }

            if editing == nil {
                Picker("账号类型", selection: Binding(
                    get: { true },
                    set: { if !$0 { onSwitchToNativeAgy() } }
                )) {
                    Text("原生登录").tag(false)
                    Text("账号池").tag(true)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
            }

            if editing == nil, poolImport?.available == true, let gatewayUrl = poolImport?.gatewayUrl {
                CliAgyPoolImportRow(subtitle: gatewayUrl, busy: busy) {
                    onStartLocalImport(gatewayUrl)
                }
            }

            TextField("名称", text: $name, prompt: Text(defaultNamePrompt))
                .onChange(of: name) { _, next in
                    if syncingAutoName {
                        syncingAutoName = false
                    } else {
                        nameEdited = !next.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    }
                }

            TextField("账号池地址", text: $poolUrl, prompt: Text("https://pool.example.test"))
                .autocorrectionDisabled()
                #if os(iOS)
                .textInputAutocapitalization(.never)
                .keyboardType(.URL)
                #endif
                .onChange(of: poolUrl) { _, next in
                    guard editing == nil && !nameEdited else { return }
                    let autoName = CliAgyPool.defaultName(for: next)
                    if name != autoName {
                        syncingAutoName = true
                        name = autoName
                    }
                }

            SecureField("接入码", text: $poolCode, prompt: Text(codePrompt))
                .autocorrectionDisabled()
                #if os(iOS)
                .textInputAutocapitalization(.never)
                #endif

            if supportTeam && editing?.isDefault != true {
                Toggle("允许协作使用", isOn: $team)
            }

            Section {
                Button(submitLabel, action: onSubmit)
                    .disabled(busy)
            }
        }
        .formStyle(.grouped)
    }
}

/// 5-step progress view for connecting or importing an AGY account pool, including inline local Google sign-in.
struct CliAgyPoolProgressView: View {
    let progress: CliAgyPoolConnectState
    let isRunning: Bool
    let authBusy: Bool
    let error: String?
    let flow: CliAuthFlowView?

    @Binding var authInput: String

    let onStartLocalLogin: () -> Void
    let onOpenLoginUrl: (URL) -> Void
    let onSubmitAuth: (String) -> Void
    let onRetryLogin: () -> Void
    let onDone: () -> Void
    let onBackToForm: () -> Void
    let onCancel: () -> Void
    let onRetry: () -> Void

    var body: some View {
        Form {
            if let error {
                Text(error)
                    .font(.footnote)
                    .foregroundStyle(Theme.danger)
            }

            Section {
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 6) {
                        Text(progress.accountName)
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(Theme.foreground)
                        Text("账号池")
                            .font(.caption2)
                            .padding(.horizontal, 5)
                            .padding(.vertical, 1)
                            .background(Theme.wash, in: Capsule())
                            .fixedSize()
                    }
                    Text(CliAgyPool.displayHost(for: progress.gatewayUrl))
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
                .padding(.vertical, 2)
            }

            Section {
                ForEach(Array(progress.steps.enumerated()), id: \.element.id) { index, step in
                    stepRow(index: index, step: step)
                }
            }

            if progress.needsLogin {
                Section {
                    inlineLoginBody
                }
            }

            if progress.done {
                Section {
                    let connectedLabel = progress.modelCount.map { "已连接 · \($0) 个模型" } ?? "已连接"
                    Label(connectedLabel, systemImage: "checkmark.circle.fill")
                        .foregroundStyle(Theme.success)
                    Button("完成", action: onDone)
                }
            }

            if progress.failedStep != nil {
                Section {
                    if progress.canRetry {
                        Button("重试", action: onRetry)
                            .disabled(isRunning)
                    }
                    if progress.canBackToForm {
                        Button("返回修改", action: onBackToForm)
                            .disabled(isRunning)
                    }
                    Button("取消", role: .cancel, action: onCancel)
                        .disabled(isRunning)
                }
            }
        }
        .formStyle(.grouped)
    }

    private func stepRow(index: Int, step: CliAgyPoolStepState) -> some View {
        HStack(alignment: .top, spacing: 10) {
            stepIcon(for: step.status)
                .frame(width: 18, height: 18, alignment: .center)
                .padding(.top, 1)
                .accessibilityHidden(true)

            VStack(alignment: .leading, spacing: 2) {
                Text(step.label)
                    .font(.subheadline)
                    .foregroundStyle(step.status == .pending ? Theme.muted : Theme.foreground)
                if let detail = step.detail, !detail.isEmpty {
                    Text(detail)
                        .font(.caption)
                        .foregroundStyle(step.status == .error ? Theme.danger : Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(.vertical, 2)
        .accessibilityElement(children: .combine)
        .accessibilityLabel(progress.stepAccessibilityLabel(at: index))
    }

    @ViewBuilder
    private func stepIcon(for status: CliAgyPoolStepStatus) -> some View {
        switch status {
        case .running:
            ProgressView().controlSize(.small)
        case .done:
            Image(systemName: "checkmark.circle.fill")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(Theme.success)
        case .error:
            Image(systemName: "exclamationmark.circle.fill")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(Theme.danger)
        case .pending:
            Image(systemName: "circle")
                .font(.system(size: 12))
                .foregroundStyle(Theme.muted.opacity(0.55))
        }
    }

    @ViewBuilder
    private var inlineLoginBody: some View {
        if flow == nil {
            Button("使用 Google 登录", action: onStartLocalLogin)
                .disabled(authBusy)
        }
        if let flow {
            if flow.phase == .starting {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("正在连接电脑…")
                        .font(.footnote)
                        .foregroundStyle(Theme.muted)
                }
            }
            if let urlStr = flow.url, let url = URL(string: urlStr) {
                Button {
                    onOpenLoginUrl(url)
                } label: {
                    Label("打开登录页面", systemImage: "safari")
                }
            }
            if flow.phase == .codeInput {
                TextField("授权码或回调链接", text: $authInput, prompt: Text("粘贴到此处"))
                    .autocorrectionDisabled()
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    #endif
                Button(authBusy ? "验证中…" : "提交") {
                    onSubmitAuth(flow.flowId)
                }
                .disabled(authBusy || authInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            } else if flow.phase == .submitting {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("正在完成授权…")
                        .font(.footnote)
                        .foregroundStyle(Theme.muted)
                }
            } else if flow.phase == .failed || flow.phase == .cancelled {
                if let msg = flow.error, !msg.isEmpty {
                    Text(msg)
                        .font(.footnote)
                        .foregroundStyle(Theme.danger)
                }
                Button("重试登录", action: onRetryLogin)
            }
        }
    }
}
