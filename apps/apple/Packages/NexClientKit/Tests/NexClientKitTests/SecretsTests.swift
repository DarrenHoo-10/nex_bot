import XCTest
@testable import NexClientKit

@MainActor
final class SecretsTests: XCTestCase {
    func testAgentMessageDecodesSecretCardAndBreaksGrouping() throws {
        let nowMs = 1_700_000_000_000
        let msg = AgentMessage(row: [
            "id": "m-secret",
            "bot_id": "b1",
            "seq": 10,
            "role": "assistant",
            "kind": "message",
            "source_key": "secret:req-1",
            "content": "请填写 GitHub Token",
            "created_at": .number(Double(nowMs)),
            "secret": .object([
                "requestId": "req-1",
                "kind": "fill",
                "scene": "GitHub API",
                "form": .object([
                    "fields": .array([
                        .object(["key": "token", "label": "Token", "type": "password", "required": true]),
                    ]),
                ]),
                "status": "pending",
                "update": false,
                "expiresAt": .number(Double(nowMs + 600_000)),
            ]),
        ])

        let card = try XCTUnwrap(msg.secretCard)
        XCTAssertEqual(card.requestId, "req-1")
        XCTAssertEqual(card.kind, .fill)
        XCTAssertEqual(card.scene, "GitHub API")
        XCTAssertEqual(card.form.fields.count, 1)
        XCTAssertEqual(card.form.fields[0].type, .password)
        XCTAssertEqual(card.status, .pending)

        let prev = AgentMessage(row: [
            "id": "m-prev",
            "bot_id": "b1",
            "seq": 9,
            "role": "assistant",
            "content": "请填一下",
            "created_at": .number(Double(nowMs - 1_000)),
        ])
        XCTAssertFalse(MessageGrouping.joins(prev, msg))
    }

    func testApprovalRespectsRememberDisabledAndDisplayArguments() {
        let restricted = Approval(row: [
            "id": "a-sec",
            "bot_id": "b1",
            "tool_name": "web.fetch",
            "argument_hash": "h1",
            "remember_label": "允许访问 api.other.com",
            "remember_disabled": true,
            "arguments_json": #"{"url":"https://api.other.com","secretHeaders":{"Authorization":"{{secret:id.token}}"}}"#,
            "display_arguments_json": #"{"url":"https://api.other.com","secretHeaders":{"Authorization":"🔑 GitHub API · Token"}}"#,
        ])
        XCTAssertTrue(restricted.rememberDisabled)
        XCTAssertFalse(restricted.canRemember)
        XCTAssertTrue(restricted.argumentsText.contains("🔑 GitHub API · Token"))
        XCTAssertFalse(restricted.argumentsText.contains("{{secret:"))

        let normal = Approval(row: [
            "id": "a-normal",
            "bot_id": "b1",
            "tool_name": "device.exec",
            "argument_hash": "h2",
            "remember_label": "执行终端命令",
        ])
        XCTAssertFalse(normal.rememberDisabled)
        XCTAssertTrue(normal.canRemember)

        let plan = Approval(row: [
            "id": "a-plan",
            "bot_id": "b1",
            "tool_name": "plan.propose",
            "argument_hash": "h3",
            "remember_label": "plan.propose",
            "remember_disabled": true,
        ])
        XCTAssertTrue(plan.isPlanProposal)
        XCTAssertTrue(plan.rememberDisabled)
        XCTAssertFalse(plan.canRemember)

        let legacyPlan = Approval(row: [
            "id": "a-plan-legacy",
            "bot_id": "b1",
            "tool_name": "plan.propose",
            "argument_hash": "h4",
            "remember_label": "plan.propose",
        ])
        XCTAssertFalse(legacyPlan.canRemember)
    }

    func testCliRequestSecretDecodingAndRevealRetentionWindow() throws {
        let payload: [String: Any] = [
            "id": "req-reveal-1",
            "key": "d1:claude:s1",
            "kind": "secret-reveal",
            "tool": "secret.reveal",
            "summary": "查看密钥：生产数据库",
            "createdAt": 1_000,
            "expiresAt": 601_000,
            "secret": [
                "requestId": "req-reveal-1",
                "kind": "reveal",
                "itemId": "sec-1",
                "scene": "生产数据库",
                "form": [
                    "fields": [
                        ["key": "password", "label": "密码", "type": "password"],
                    ],
                ],
                "status": "pending",
                "update": false,
                "expiresAt": 601_000,
            ],
        ]
        let req = try JSONDecoder().decode(CliRequest.self, from: JSONSerialization.data(withJSONObject: payload))
        XCTAssertEqual(req.kind, .secretReveal)
        XCTAssertEqual(req.secret?.scene, "生产数据库")

        var store = CliRequestStore()
        store.setPending("d1:claude:s1", [req])
        // Core resolves the reveal request right after the user clicks 查看.
        store.resolve("d1:claude:s1", "req-reveal-1", by: .nexbot)
        let closedAt = try XCTUnwrap(store.records["d1:claude:s1"]?.first?.closedAt)
        // Normal requests disappear after 4s; secret-reveal stays mounted for 35s so the 30s countdown completes.
        XCTAssertEqual(store.shown("d1:claude:s1", now: closedAt + 10_000).count, 1)
        XCTAssertEqual(store.shown("d1:claude:s1", now: closedAt + 34_000).count, 1)
        XCTAssertEqual(store.shown("d1:claude:s1", now: closedAt + 36_000).count, 0)
    }

    func testSecretEndpointsAndReplayConflict() async throws {
        let core = StubCore()
        core.handle { request in
            switch (request.method, request.path) {
            case ("GET", "/api/secrets"):
                return .json([
                    "items": [[
                        "id": "sec-1",
                        "scene": "OpenAI API",
                        "form": ["fields": [["key": "api_key", "label": "API Key", "type": "password", "required": true]]],
                        "createdBy": "user:me",
                        "version": 1,
                        "createdAt": 100,
                        "updatedAt": 100,
                    ]],
                    "deleted": [],
                ])
            case ("GET", "/api/secrets/sec-1"):
                return .json([
                    "id": "sec-1",
                    "scene": "OpenAI API",
                    "form": ["fields": [["key": "api_key", "label": "API Key", "type": "password", "required": true]]],
                    "createdBy": "user:me",
                    "version": 1,
                    "createdAt": 100,
                    "updatedAt": 100,
                    "events": [[
                        "id": "ev-1",
                        "itemId": "sec-1",
                        "actor": "bot:b1",
                        "action": "use",
                        "sink": "fetch",
                        "createdAt": 200,
                    ]],
                ])
            case ("PATCH", "/api/secrets/sec-1"):
                return .json([
                    "id": "sec-1",
                    "scene": "OpenAI 生产",
                    "form": ["fields": [["key": "api_key", "label": "API Key", "type": "password", "required": true]]],
                    "createdBy": "user:me",
                    "version": 2,
                    "createdAt": 100,
                    "updatedAt": 300,
                ])
            case ("POST", "/api/secrets/sec-1/reveal-ticket"):
                return .json([
                    "requestId": "req-r1",
                    "card": [
                        "requestId": "req-r1",
                        "kind": "reveal",
                        "itemId": "sec-1",
                        "scene": "OpenAI 生产",
                        "form": ["fields": [["key": "api_key", "label": "API Key", "type": "password"]]],
                        "status": "pending",
                        "update": false,
                        "expiresAt": 999_999,
                    ],
                ])
            case ("POST", "/api/secret-requests/req-r1/reveal"):
                if core.recorded("/api/secret-requests/req-r1/reveal").count > 1 {
                    return .json(["error": "已在 MacBook 查看"], status: 409)
                }
                return .json([
                    "itemId": "sec-1",
                    "scene": "OpenAI 生产",
                    "form": ["fields": [["key": "api_key", "label": "API Key", "type": "password"]]],
                    "values": ["api_key": "sk-test-123"],
                    "revealedAt": 400,
                    "ttlMs": 30_000,
                ])
            case ("DELETE", "/api/secrets/sec-1"):
                return .json([
                    "id": "sec-1",
                    "scene": "OpenAI 生产",
                    "form": ["fields": [["key": "api_key", "label": "API Key", "type": "password"]]],
                    "createdBy": "user:me",
                    "version": 3,
                    "createdAt": 100,
                    "updatedAt": 500,
                    "deletedAt": 500,
                ])
            case ("POST", "/api/secrets/sec-1/restore"):
                let body = (try? JSONSerialization.jsonObject(with: request.body ?? Data())) as? [String: Any]
                let expected = body?["expectedVersion"] as? Int
                if expected != 3 {
                    return .json(["error": "密钥版本已变化，请刷新后重试"], status: 409)
                }
                return .json([
                    "id": "sec-1",
                    "scene": "OpenAI 生产",
                    "form": ["fields": [["key": "api_key", "label": "API Key", "type": "password"]]],
                    "createdBy": "user:me",
                    "version": 4,
                    "createdAt": 100,
                    "updatedAt": 600,
                ])
            case ("POST", "/api/secret-requests/req-f1/submit"):
                return .json(["ok": true, "requestId": "req-f1", "itemId": "sec-1", "scene": "OpenAI API", "version": 1])
            case ("POST", "/api/secret-requests/req-f2/dismiss"):
                return .json(["ok": true, "requestId": "req-f2"])
            case ("GET", "/api/state"):
                return .json(stateJSON())
            default:
                return .json(["error": "not found"], status: 404)
            }
        }

        let store = WorkspaceStore(client: core.client())
        let list = try await store.listSecrets(query: "OpenAI")
        XCTAssertEqual(list.items.count, 1)
        XCTAssertEqual(list.items[0].scene, "OpenAI API")

        let detail = try await store.getSecret(id: "sec-1")
        XCTAssertEqual(detail.events.count, 1)
        XCTAssertEqual(detail.events[0].sink, "fetch")

        let patched = try await store.patchSecret(id: "sec-1", expectedVersion: 1, scene: "OpenAI 生产")
        XCTAssertEqual(patched.version, 2)
        XCTAssertEqual(patched.scene, "OpenAI 生产")

        let ticket = try await store.createRevealTicket(id: "sec-1")
        XCTAssertEqual(ticket.requestId, "req-r1")

        let revealed = try await store.revealSecretRequest(requestId: "req-r1")
        XCTAssertEqual(revealed.values["api_key"], "sk-test-123")
        XCTAssertEqual(revealed.ttlMs, 30_000)

        do {
            _ = try await store.revealSecretRequest(requestId: "req-r1")
            XCTFail("Second reveal must fail with 409")
        } catch {
            let err = CoreError.wrap(error)
            XCTAssertEqual(err.status, 409)
            XCTAssertEqual(err.message, "已在 MacBook 查看")
        }

        let deleted = try await store.deleteSecret(id: "sec-1", expectedVersion: 2)
        XCTAssertNotNil(deleted.deletedAt)

        // P1-12: stale restore version fails with 409; current version succeeds
        do {
            _ = try await store.restoreSecret(id: "sec-1", expectedVersion: 1)
            XCTFail("Stale restore must fail with 409")
        } catch {
            XCTAssertEqual(CoreError.wrap(error).status, 409)
        }
        let restored = try await store.restoreSecret(id: "sec-1", expectedVersion: deleted.version)
        XCTAssertNil(restored.deletedAt)

        let submitted = try await store.submitSecretRequest(requestId: "req-f1", values: ["api_key": "sk-new"])
        XCTAssertEqual(submitted.itemId, "sec-1")
        try await store.dismissSecretRequest(requestId: "req-f2")
    }

    func testRevealGuardInvalidatesInFlightRequestWhenLeavingForeground() throws {
        var guardState = SecretRevealGuard()
        // Cannot begin reveal while already in background
        XCTAssertNil(guardState.begin(isForeground: false))

        // Begin in foreground, then resign active / enter background before response arrives
        let token = try XCTUnwrap(guardState.begin(isForeground: true))
        XCTAssertTrue(guardState.canDisplay(token: token, isForeground: true))
        guardState.invalidate()
        // Even if app later returns to foreground, the invalidated in-flight response must not render
        XCTAssertFalse(guardState.canDisplay(token: token, isForeground: true))
        XCTAssertFalse(guardState.canDisplay(token: token, isForeground: false))

        // Fresh foreground request still fails if app is not foreground when response arrives
        let token2 = try XCTUnwrap(guardState.begin(isForeground: true))
        XCTAssertFalse(guardState.canDisplay(token: token2, isForeground: false))
        XCTAssertTrue(guardState.canDisplay(token: token2, isForeground: true))
    }

    func testMultilineMaskPreservesLineBreaksWithoutLeakingCharacters() {
        let pem = "-----BEGIN PRIVATE KEY-----\nLINE2\n-----END PRIVATE KEY-----"
        let masked = SecretMultilineMask.mask(pem)
        XCTAssertFalse(masked.contains("BEGIN"))
        XCTAssertFalse(masked.contains("LINE2"))
        let lines = masked.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
        XCTAssertEqual(lines.count, 3)
        XCTAssertEqual(lines[1], "•••••")
        XCTAssertEqual(SecretForm.maxFields, 8)
    }
}
