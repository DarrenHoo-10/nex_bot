import XCTest
@testable import NexClientKit

final class CredentialShapesTests: XCTestCase {
    private let appID = "cli_testonlyapp1"
    private let secret = "TestOnlyNotARealAppSecret0000000"

    func testFeishuKindByShape() {
        XCTAssertEqual(CredentialShapes.feishuKind(" \(appID) "), .appId)
        XCTAssertEqual(CredentialShapes.feishuKind(secret), .appSecret)
        XCTAssertNil(CredentialShapes.feishuKind("我的应用"))
        XCTAssertNil(CredentialShapes.feishuKind("short"))
    }

    func testFeishuProblemMessages() {
        XCTAssertEqual(CredentialShapes.feishuProblem(.appId, ""), "请粘贴 App ID")
        XCTAssertEqual(CredentialShapes.feishuProblem(.appId, secret), "这像是 App Secret；App ID 以 cli_ 开头")
        XCTAssertEqual(CredentialShapes.feishuProblem(.appId, "abc"), "App ID 以 cli_ 开头")
        XCTAssertEqual(CredentialShapes.feishuProblem(.appId, "cli_a1"), "App ID 不完整，请完整复制")
        XCTAssertNil(CredentialShapes.feishuProblem(.appId, appID))
        XCTAssertEqual(CredentialShapes.feishuProblem(.appSecret, ""), "请粘贴 App Secret")
        XCTAssertEqual(CredentialShapes.feishuProblem(.appSecret, appID), "这是 App ID，请粘贴它下方的 App Secret")
        XCTAssertEqual(CredentialShapes.feishuProblem(.appSecret, "Q8wErTy0"), "App Secret 不完整，请完整复制")
        XCTAssertNil(CredentialShapes.feishuProblem(.appSecret, secret))
        XCTAssertEqual(CredentialShapes.feishuErrorField("该 App ID 已添加"), .appId)
        XCTAssertNil(CredentialShapes.feishuErrorField("网络错误"))
    }

    func testProviderKindByShape() {
        XCTAssertEqual(CredentialShapes.providerKind("https://api.example.test/v1"), .endpoint)
        XCTAssertEqual(CredentialShapes.providerKind("api.example.test/v1"), .endpoint)
        XCTAssertEqual(CredentialShapes.providerKind("sk-synthetic-0123456789abcdef"), .apiKey)
        XCTAssertEqual(CredentialShapes.providerKind("0123456789abcdef0123456789abcdef.AbCdEfGhIjKlMnOp"), .apiKey)
        XCTAssertNil(CredentialShapes.providerKind("公司 API"))
    }

    func testCredentialScopeUsesTheNormalizedBaseAddress() {
        let address = "https://api.example.test/v1"
        XCTAssertTrue(CredentialShapes.sameEndpoint(address + "/", address + "/chat/completions", provider: "openai"))
        XCTAssertFalse(CredentialShapes.sameEndpoint(address, "https://other.example.test/v1", provider: "openai"))
        XCTAssertFalse(CredentialShapes.sameEndpoint(address, address + "/other", provider: "openai"))
    }

    func testTidyEndpointDropsPathAndFollowsFormat() {
        XCTAssertEqual(
            CredentialShapes.tidyEndpoint("https://api.example.test/v1", provider: "openai"),
            EndpointTidyResult(endpoint: "https://api.example.test/v1", provider: "openai")
        )
        XCTAssertEqual(
            CredentialShapes.tidyEndpoint("https://api.example.test/v1/chat/completions/", provider: "openai"),
            EndpointTidyResult(endpoint: "https://api.example.test/v1", provider: "openai", note: "已去掉末尾的 /chat/completions")
        )
        XCTAssertEqual(
            CredentialShapes.tidyEndpoint("https://api.example.test/v1/messages", provider: "openai"),
            EndpointTidyResult(endpoint: "https://api.example.test/v1", provider: "anthropic", note: "已去掉末尾的 /messages，API 格式改为 Anthropic")
        )
        XCTAssertEqual(
            CredentialShapes.tidyEndpoint("https://api.example.test/v1/chat/completions", provider: "anthropic"),
            EndpointTidyResult(endpoint: "https://api.example.test/v1", provider: "openai", note: "已去掉末尾的 /chat/completions，API 格式改为 OpenAI 兼容")
        )
        XCTAssertEqual(
            CredentialShapes.tidyEndpoint("api.example.test/v1/models", provider: "anthropic"),
            EndpointTidyResult(endpoint: "https://api.example.test/v1", provider: "anthropic", note: "已补上 https://，已去掉末尾的 /models")
        )
        // A host that happens to be called "messages" is not a path.
        XCTAssertEqual(
            CredentialShapes.tidyEndpoint("https://messages", provider: "openai"),
            EndpointTidyResult(endpoint: "https://messages", provider: "openai")
        )
    }

    func testProviderProblemAndServerErrorMapping() {
        XCTAssertEqual(CredentialShapes.providerProblem(.name, " "), "请填写名称")
        XCTAssertEqual(CredentialShapes.providerProblem(.endpoint, "api"), "地址不完整，应以 https:// 开头")
        XCTAssertEqual(CredentialShapes.providerProblem(.endpoint, "http://api.example.test"), "须为 HTTPS；本地模型可用 http://localhost")
        XCTAssertNil(CredentialShapes.providerProblem(.endpoint, "http://localhost:11434/v1"))
        XCTAssertEqual(CredentialShapes.providerProblem(.endpoint, "https://api.example.test/v1?key=1"), "地址里不能带账号、? 参数或 #")
        XCTAssertEqual(CredentialShapes.providerProblem(.apiKey, ""), "请粘贴 API Key")
        XCTAssertNil(CredentialShapes.providerProblem(.apiKey, "", keySaved: true))
        XCTAssertEqual(CredentialShapes.providerProblem(.apiKey, "https://api.example.test"), "这是地址，请填到 Base URL")
        XCTAssertEqual(CredentialShapes.providerErrorField("请填写供应商名称"), .name)
        XCTAssertEqual(CredentialShapes.providerErrorField("API 地址须为 HTTPS；本地模型可使用 HTTP localhost"), .endpoint)
        XCTAssertEqual(CredentialShapes.providerErrorField("「智谱」已使用相同的 API 格式和地址"), .endpoint)
        XCTAssertEqual(CredentialShapes.providerErrorField("请配置 API Key"), .apiKey)
        XCTAssertNil(CredentialShapes.providerErrorField("供应商已在其他设备修改，请刷新后再试"))
    }

    func testPasteLikeDetection() {
        XCTAssertTrue(CredentialShapes.isPasteLikeChange(old: "", new: appID))
        XCTAssertTrue(CredentialShapes.isPasteLikeChange(old: "https://old.example.com/v1", new: "sk-synthetic-0123456789abcdef"))
        XCTAssertFalse(CredentialShapes.isPasteLikeChange(old: "https://api.example.co", new: "https://api.example.com"))
        XCTAssertFalse(CredentialShapes.isPasteLikeChange(old: "https://api.example.com", new: "https://api.example.co"))
    }
}
