import XCTest
@testable import NexClientKit

final class ModelStatusTests: XCTestCase {
    func testModelBannerForAllReasonsAndReady() {
        XCTAssertEqual(
            ToolLabels.modelBanner(for: ModelStatus(ready: false, reason: .noProvider)),
            ModelBanner(message: "连接模型后，Agent 就能开始工作。", actionLabel: "选择模型")
        )
        XCTAssertEqual(
            ToolLabels.modelBanner(for: ModelStatus(ready: false, reason: .noKey, provider: "OpenAI")),
            ModelBanner(message: "「OpenAI」还没有保存 API Key。", actionLabel: "去填写")
        )
        XCTAssertEqual(
            ToolLabels.modelBanner(for: ModelStatus(ready: false, reason: .noModel, provider: "Anthropic")),
            ModelBanner(message: "还差一步：为「Anthropic」选择默认模型。", actionLabel: "选择模型")
        )
        XCTAssertNil(ToolLabels.modelBanner(for: ModelStatus(ready: true, provider: "OpenAI")))
        XCTAssertNil(ToolLabels.modelBanner(for: ModelStatus(ready: true)))
        XCTAssertEqual(
            ToolLabels.modelBanner(for: ModelStatus(ready: false, reason: nil)),
            ModelBanner(message: "连接模型后，Agent 就能开始工作。", actionLabel: "选择模型")
        )
        XCTAssertEqual(
            ToolLabels.modelBanner(for: ModelStatus(ready: false, reason: .noKey, provider: "  ")),
            ModelBanner(message: "「当前供应商」还没有保存 API Key。", actionLabel: "去填写")
        )
    }

    func testWorkspaceStateDecodesAndResolvesModelStatus() throws {
        var raw = stateJSON(bots: ["b1", "b2", "b3"])
        raw["config"] = [
            "id": "default",
            "provider_id": "openai",
            "endpoint": "https://api.example.com/v1",
            "default_model": "",
            "configured": 1,
        ]
        raw["modelStatus"] = [
            "b1": ["ready": true, "provider": "OpenAI"],
            "b2": ["ready": false, "reason": "no_model", "provider": "OpenAI"],
            "b3": ["ready": false, "reason": "no_key", "provider": "备用供应商"],
        ]
        raw["modelStatusDefault"] = ["ready": false, "reason": "no_provider"]

        let data = try JSONSerialization.data(withJSONObject: raw)
        let state = try JSONDecoder().decode(WorkspaceState.self, from: data)

        XCTAssertTrue(state.isModelReady(forBotID: "b1"))
        XCTAssertNil(ToolLabels.modelBanner(for: state.resolvedModelStatus(forBotID: "b1")))

        XCTAssertFalse(state.isModelReady(forBotID: "b2"))
        XCTAssertEqual(
            ToolLabels.modelBanner(for: state.resolvedModelStatus(forBotID: "b2")),
            ModelBanner(message: "还差一步：为「OpenAI」选择默认模型。", actionLabel: "选择模型")
        )

        XCTAssertFalse(state.isModelReady(forBotID: "b3"))
        XCTAssertEqual(
            ToolLabels.modelBanner(for: state.resolvedModelStatus(forBotID: "b3")),
            ModelBanner(message: "「备用供应商」还没有保存 API Key。", actionLabel: "去填写")
        )

        // No bot (nil) or unknown bot falls back to modelStatusDefault.
        XCTAssertFalse(state.isModelReady(forBotID: nil))
        XCTAssertEqual(
            ToolLabels.modelBanner(for: state.resolvedModelStatus(forBotID: nil)),
            ModelBanner(message: "连接模型后，Agent 就能开始工作。", actionLabel: "选择模型")
        )
        XCTAssertEqual(
            state.resolvedModelStatus(forBotID: "missing"),
            ModelStatus(ready: false, reason: .noProvider)
        )
    }

    func testWorkspaceStateFallsBackToLegacyConfigOnOlderCores() throws {
        let withoutConfig = try JSONDecoder().decode(
            WorkspaceState.self,
            from: JSONSerialization.data(withJSONObject: stateJSON(bots: ["b1"]))
        )
        XCTAssertNil(withoutConfig.modelStatus)
        XCTAssertNil(withoutConfig.modelStatusDefault)
        XCTAssertFalse(withoutConfig.isModelReady(forBotID: "b1"))
        XCTAssertEqual(
            withoutConfig.resolvedModelStatus(forBotID: "b1"),
            ModelStatus(ready: false, reason: .noProvider)
        )

        var withConfigRaw = stateJSON(bots: ["b1"])
        withConfigRaw["config"] = [
            "id": "default",
            "provider_id": "openai",
            "endpoint": "https://api.example.com/v1",
            "default_model": "gpt-4o",
            "configured": 1,
        ]
        let withConfig = try JSONDecoder().decode(
            WorkspaceState.self,
            from: JSONSerialization.data(withJSONObject: withConfigRaw)
        )
        XCTAssertTrue(withConfig.isModelReady(forBotID: "b1"))
        XCTAssertNil(ToolLabels.modelBanner(for: withConfig.resolvedModelStatus(forBotID: "b1")))
    }
}
