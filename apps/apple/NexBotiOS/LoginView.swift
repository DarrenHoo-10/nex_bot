import SwiftUI
import NexClientKit

struct LoginView: View {
    @Bindable var model: AppModel
    @State private var editingOrigin = false
    @State private var originDraft = ""
    @State private var originError: String?

    private var originLabel: String {
        let trimmed = model.origin.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? CoreOrigin.defaultString : trimmed
    }

    private var privacyURL: URL { CoreOrigin.privacyPolicyURL(for: originLabel) }

    var body: some View {
        ZStack {
            Theme.canvas.ignoresSafeArea()
            form
        }
        .foregroundStyle(Theme.foreground)
        .alert("服务器地址", isPresented: $editingOrigin) {
            TextField(CoreOrigin.defaultString, text: $originDraft)
                .textInputAutocapitalization(.never).autocorrectionDisabled()
            Button("保存") {
                let candidate = originDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                if candidate.isEmpty {
                    model.origin = CoreOrigin.defaultString
                    originError = nil
                } else {
                    do {
                        model.origin = try CoreOrigin(candidate).string
                        originError = nil
                    } catch {
                        originError = CoreError.wrap(error).message
                    }
                }
            }
            Button("恢复默认") {
                model.origin = CoreOrigin.defaultString
                originError = nil
            }
            Button("取消", role: .cancel) {}
        } message: {
            Text("填写自托管 Core 根地址（HTTPS 或私有网络 / Tailscale HTTP）")
        }
    }

    private var form: some View {
        ScrollView {
            VStack(spacing: 14) {
                LoginForm(model: model, originError: originError)
                    .padding(24)
                    .cardStyle(radius: IOSToneRadius.xl)
                    .frame(maxWidth: 420)

                HStack(spacing: 10) {
                    Button {
                        originDraft = originLabel
                        editingOrigin = true
                    } label: {
                        HStack(spacing: 4) {
                            Text("服务器：\(originLabel)")
                            Image(systemName: "pencil").font(.caption2)
                        }
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .padding(.horizontal, 8).padding(.vertical, 6)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(model.accountChoice != nil || model.isLoggingIn || model.isSendingCode)

                    Text("·").font(.caption).foregroundStyle(Theme.muted)

                    Link("隐私政策", destination: privacyURL)
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .padding(.horizontal, 4).padding(.vertical, 6)
                }
            }
            .frame(maxWidth: .infinity)
            .padding(.horizontal, 20).padding(.vertical, 40)
        }
        .scrollDismissesKeyboard(.interactively)
        .defaultScrollAnchor(.center)
    }
}
