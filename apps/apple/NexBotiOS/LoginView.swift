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

    private var serverEditDisabled: Bool {
        model.accountChoice != nil
            || model.isWaitingForBrowser
            || model.isLoggingIn
            || model.isSendingCode
            || model.isContinuingEmail
            || model.isRegisteringEmail
    }

    var body: some View {
        AuthSheet {
            LoginForm(model: model, originError: originError)
        }
        .overlay(alignment: .topTrailing) {
            if model.emailLoginAddress == nil, model.registration == nil,
               model.accountChoice == nil, !model.isWaitingForBrowser {
                serverButton
            }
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

    private var serverButton: some View {
        Button {
            originDraft = originLabel
            editingOrigin = true
        } label: {
            Label("服务器", systemImage: "globe")
                .font(.caption.weight(.medium))
                .foregroundStyle(Theme.foreground)
                .padding(.horizontal, 11).padding(.vertical, 6)
                .background(Theme.canvas.opacity(0.72), in: Capsule())
                .frame(minHeight: 44)
                .contentShape(Rectangle())
        }
        .accessibilityLabel("服务器：\(originLabel)")
        .buttonStyle(.plain)
        .disabled(serverEditDisabled)
        .padding(.trailing, 16)
    }
}
