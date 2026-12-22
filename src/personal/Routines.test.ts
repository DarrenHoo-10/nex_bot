// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { RoutineOccurrenceDetail as Detail } from "./api";
const fixture = vi.hoisted(() => ({ api: vi.fn() }));
vi.mock("./api", async (original) => ({ ...await original<typeof import("./api")>(), api: fixture.api }));
import { RoutineDetail } from "./components/RoutineDetail";
import { RoutineOccurrenceDetail } from "./components/RoutineOccurrenceDetail";
import { JobChat } from "./components/JobChat";
import type { JobDetail as JobDetailData } from "./api";
let root: Root, container: HTMLDivElement;
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  fixture.api.mockReset();
  container = document.createElement("div"); document.body.append(container); root = createRoot(container);
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.useRealTimers(); vi.unstubAllGlobals(); });
describe("Assistant-managed routine detail", () => {
  const routine = { id: 'r', version: 3, name: '早间简报', prompt: '整理我的日程', schedule_kind: 'daily', local_time: '09:00', enabled: 1 };
  it('shows the plan without editable controls or manual execution', async () => {
    await act(async () => root.render(createElement(RoutineDetail, { routine, close: vi.fn(), showResult: vi.fn(), disable: vi.fn(), remove: vi.fn() })));
    expect(container.textContent).toContain('整理我的日程');
    expect(container.textContent).toContain('每天 09:00');
    expect(container.querySelector('input,select,textarea,form')).toBeNull();
    expect(container.textContent).not.toMatch(/编辑|立即执行|现在执行|保存|恢复/);
  });
  it.each(['disable', 'remove'] as const)('requires confirmation for %s and surfaces failures', async (action) => {
    const perform = vi.fn().mockRejectedValue(new Error('任务已修改，请刷新'));
    await act(async () => root.render(createElement(RoutineDetail, { routine, close: vi.fn(), showResult: vi.fn(), disable: action === 'disable' ? perform : vi.fn(), remove: action === 'remove' ? perform : vi.fn() })));
    const label = action === 'disable' ? '关闭' : '删除';
    const button = (text: string) => [...container.querySelectorAll<HTMLButtonElement>('button')].find(b => b.textContent === text)!;
    await act(async () => button(label + '任务').click());
    expect(perform).not.toHaveBeenCalled();
    await act(async () => button('取消').click()); expect(perform).not.toHaveBeenCalled();
    await act(async () => button(label + '任务').click());
    await act(async () => button('确认' + label).click());
    expect(perform).toHaveBeenCalledTimes(1);
    expect(container.querySelector('[role=alert]')?.textContent).toContain('任务已修改');
  });
});

const detail = (status = "running"): Detail => ({ occurrence: { id: "o", name: "测试巡检", prompt: "检查状态", task_kind: "monitor", status: "running", task_status: status, reason: "", scheduled_at: 1000 }, task: { result_summary: "" }, messages: [], steps: [], streaming: "正在检查" });
async function mountDetail() { await act(async () => root.render(createElement(RoutineOccurrenceDetail, { id: "o", close: vi.fn(), renderContent: (text: string) => text }))); }
describe("Routine occurrence detail", () => {
  it("puts the final result first and keeps intermediate work collapsed", async () => {
    const data = detail("succeeded"); data.streaming = ""; data.task = { result_summary: "今天有两项待办" };
    data.messages = [{ id: "m", role: "assistant", content: "正在读取日程" }];
    fixture.api.mockResolvedValue(data); await mountDetail();
    const result = container.querySelector('[aria-label="本次结果"]')!;
    expect(result.textContent).toContain("今天有两项待办");
    expect(result.textContent).not.toContain("正在读取日程");
    const process = container.querySelector<HTMLDetailsElement>('.routine-process')!;
    expect(process.open).toBe(false); expect(process.textContent).toContain("正在读取日程");
    await act(async () => process.querySelector('summary')!.click());
    expect(process.open).toBe(true);
  });
  it.each(["queued", "running", "awaiting_approval", "paused", "needs_reconciliation"])("polls %s only while open and aborts pending requests on close", async (status) => {
    vi.useFakeTimers(); fixture.api.mockResolvedValue(detail(status));
    await mountDetail(); expect(container.textContent).toContain("检查状态"); expect(container.textContent).toContain("正在检查");
    await act(async () => { await vi.advanceTimersByTimeAsync(3000); }); expect(fixture.api).toHaveBeenCalledTimes(2);
    const signal = fixture.api.mock.calls[0][2] as AbortSignal;
    await act(async () => root.render(null)); expect(signal.aborted).toBe(true);
    await act(async () => { await vi.advanceTimersByTimeAsync(9000); }); expect(fixture.api).toHaveBeenCalledTimes(2);
  });
  it("shows skipped reasons without creating a task or continuous terminal polling", async () => {
    vi.useFakeTimers(); const data = detail(); data.occurrence.status = "skipped"; data.occurrence.task_status = null; data.occurrence.reason = "已合并到最新一次执行"; data.task = null; data.streaming = "";
    fixture.api.mockResolvedValue(data); await mountDetail();
    expect(container.textContent).toContain("已跳过"); expect(container.textContent).toContain("已合并到最新一次执行"); expect(container.querySelector('.routine-process')?.hasAttribute('open')).toBe(false);
    await act(async () => { await vi.advanceTimersByTimeAsync(9000); }); expect(fixture.api).toHaveBeenCalledTimes(1);
  });
  it("renders failure summaries even alongside messages and opens the tool preview API", async () => {
    const data = detail("failed"); data.streaming = ""; data.task = { result_summary: "设备连接失败" }; data.messages = [{ id: "m", role: "assistant", content: "部分输出" }]; data.steps = [{ id: "call", tool_name: "device.exec", status: "failed", summary: "", preview: "", created_at: 1 }];
    fixture.api.mockImplementation(async (route: string) => route.startsWith("preview?") ? { kind: "tool", title: "device.exec", arguments: '{"command":"test"}', content: "详细错误" } : data);
    await mountDetail(); expect(container.textContent).toContain("设备连接失败"); expect(container.textContent).toContain("部分输出");
    await act(async () => container.querySelector<HTMLButtonElement>(".step-row")!.click());
    expect(fixture.api).toHaveBeenCalledWith("preview?callId=call", undefined, expect.any(AbortSignal));
    expect(container.textContent).toContain("详细错误");
    expect(container.textContent).toContain("执行命令"); expect(container.textContent).toContain("执行输出");
    expect(container.textContent).not.toContain('"command":"test"');
  });
  it("shows retrying status over a failed attempt and keeps polling until settled", async () => {
    vi.useFakeTimers();
    const data = detail("failed");
    data.occurrence.status = "retrying";
    data.occurrence.reason = "模型连接异常";
    data.occurrence.attempt = 1;
    data.occurrence.max_attempts = 5;
    data.occurrence.retry_at = 16_000;
    data.task = { result_summary: "模型连接异常" };
    data.streaming = "";
    fixture.api.mockResolvedValue(data);
    await mountDetail();
    expect(container.querySelector('[role="status"]')?.textContent).toBe("等待重试");
    expect(container.textContent).toContain("模型连接异常");
    expect(container.textContent).toContain("第 1/5 次未完成");
    expect(container.textContent).toContain("1 / 5");
    await act(async () => { await vi.advanceTimersByTimeAsync(3000); });
    expect(fixture.api).toHaveBeenCalledTimes(2);
  });
});

const jobDetail = (stage = "running"): JobDetailData => ({
  job: { id: "j", botId: "b", title: "整理下载文件夹", stage: stage as JobDetailData["job"]["stage"], taskId: "t2", originTaskId: "o", todoId: null, todoVersion: null, todoStatus: null, progress: "已整理一半", latestReport: null, createdAt: 1000, endedAt: stage === "done" ? 2000 : null },
  task: { id: "t2", status: "running" }, tasks: [{ id: "t1" }, { id: "t2" }],
  messages: [{ id: "brief", role: "user", content: "后台任务「整理下载文件夹」。以用户原话为准" }, { id: "m", role: "assistant", content: "正在分类文件" }],
  steps: [{ id: "call", tool_name: "device.list", status: "succeeded", summary: "", preview: "", created_at: 1 }], reports: [], streaming: "",
});
const back = vi.fn();
async function mountJob() { await act(async () => root.render(createElement(JobChat, { id: "j", botName: "开发专家", avatar: null, back, renderContent: (text: string) => text }))); }
const bubbles = () => [...container.querySelectorAll("article.message")].map(item => [item.classList.contains("user") ? "user" : "assistant", item.querySelector(".bubble")?.textContent ?? ""]);
describe("Background job conversation", () => {
  it("reads as a chat with the sub-agent: brief folded, replies and reports as bubbles, tool calls as one line, no stop", async () => {
    const data = jobDetail("question");
    data.messages = [{ id: "brief", role: "user", content: "后台任务「整理下载文件夹」。以用户原话为准", created_at: 1000 }, { id: "m", role: "assistant", content: "正在分类文件", created_at: 1100 }];
    data.steps = [{ id: "c1", tool_name: "device.list", status: "succeeded", summary: "", preview: "", created_at: 1150 }, { id: "c2", tool_name: "device.list", status: "succeeded", summary: "", preview: "", created_at: 1160 }];
    data.messages.push({ id: "final", role: "assistant", content: "截图已保留", created_at: 1300 });
    data.reports = [{ id: "r1", state: "question", summary: "已整理 12 个文件", question: "要保留截图吗？", created_at: 1200 }, { id: "r2", state: "ready", summary: "截图已保留", automatic: 1, created_at: 1301 }];
    fixture.api.mockResolvedValue(data);
    await mountJob();
    expect(fixture.api).toHaveBeenCalledWith("jobs/detail?id=j", undefined, expect.any(AbortSignal));
    expect(container.querySelector(".job-chat-bar")!.textContent).toBe("开发专家整理下载文件夹等待你回答");
    expect(container.querySelector<HTMLDetailsElement>(".job-chat-brief")!.open).toBe(false);
    expect(bubbles()).toEqual([["assistant", "正在分类文件"], ["assistant", "已整理 12 个文件要保留截图吗？"], ["assistant", "截图已保留"]]);
    expect(container.querySelector(".job-chat-steps")!.textContent).toBe("2 项操作");
    expect([...container.querySelectorAll("button")].map(b => b.textContent)).not.toContain("停止");
    await act(async () => container.querySelector<HTMLButtonElement>(".job-chat-back")!.click());
    expect(back).toHaveBeenCalled();
  });
  it("deduplicates same-task explicit reports vs post-report replies, cleans relayed user framing and hides internal job steps", async () => {
    const data = jobDetail("question");
    data.messages = [
      { id: "brief", task_id: "t1", role: "user", content: "后台任务「核查版本」。以用户原话为准", created_at: 1000 },
      { id: "a1", task_id: "t1", role: "assistant", source_key: "answer:r1", content: "换种说法再复述一遍的结尾回复", stream_progress: "先检查了工具", created_at: 1250 },
      { id: "u2", task_id: "t2", role: "user", content: "用户在主对话中说（message:004a3d7d、message:c96ebe69）：\nhttps://github.com/DarrenHoo-10/nex_bot\n\n0.2.52版本\n主对话备注：核查，不是新的修改请求。", created_at: 1400 },
      { id: "a2", task_id: "t2", role: "assistant", source_key: "answer:r2", content: "自动兜底时的完整长回复内容", created_at: 1600 },
    ];
    data.reports = [
      { id: "rep1", task_id: "t1", state: "question", summary: "结构化回报摘要", question: "请确认版本号？", automatic: 0, created_at: 1200 },
      { id: "rep2", task_id: "t2", state: "ready", summary: "自动截断的摘要", automatic: 1, created_at: 1601 },
    ];
    data.steps = [
      { id: "s1", tool_name: "web.fetch", status: "succeeded", summary: "", preview: "", created_at: 1100 },
      { id: "s2", tool_name: "job.report", status: "succeeded", summary: "", preview: "", created_at: 1190 },
    ];
    fixture.api.mockResolvedValue(data);
    await mountJob();
    expect(bubbles()).toEqual([
      ["assistant", "结构化回报摘要请确认版本号？"],
      ["user", "https://github.com/DarrenHoo-10/nex_bot\n\n0.2.52版本"],
      ["assistant", "自动兜底时的完整长回复内容"],
    ]);
    expect(container.textContent).not.toContain("用户在主对话中说");
    expect(container.textContent).not.toContain("message:004a3d7d");
    expect(container.textContent).not.toContain("主对话备注");
    expect(container.textContent).not.toContain("换种说法再复述一遍");
    expect(container.querySelector(".job-chat-steps")!.textContent).toBe("1 项操作");
  });
  it("keeps one safe failure notice after a partial answer and a failed job report", async () => {
    const data = jobDetail("question");
    const failure = '{"type":"error","error":{"type":"service_unavailable_error","message":"private detail"}}';
    data.messages = [
      { id: "brief", task_id: "t1", role: "user", content: "检查任务", created_at: 1000 },
      { id: "partial", task_id: "t1", role: "assistant", content: "已完成第一步", created_at: 1100 },
      { id: "failure", task_id: "t1", role: "system", content: failure, stream_progress: "正在读取", created_at: 1200 },
    ];
    data.reports = [{ id: "report", task_id: "t1", state: "failed", summary: failure, automatic: 1, created_at: 1201 }];
    fixture.api.mockResolvedValue(data);
    await mountJob();
    expect(container.textContent).toContain("已完成第一步");
    expect(container.querySelectorAll(".failure-notice")).toHaveLength(1);
    expect(container.textContent).toContain("模型服务暂时繁忙");
    expect(container.innerHTML).not.toMatch(/private detail|service_unavailable_error/);
  });
  it("sends a message to the job as input and shows it at once", async () => {
    fixture.api.mockImplementation(async (route: string) => route === "jobs/input" ? { jobId: "j" } : jobDetail("question"));
    await mountJob();
    const input = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="发送给子代理的消息"]')!;
    await act(async () => { Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, "保留截图"); input.dispatchEvent(new Event("input", { bubbles: true })); });
    await act(async () => container.querySelector<HTMLButtonElement>('button[aria-label="发送消息"]')!.click());
    expect(fixture.api).toHaveBeenCalledWith("jobs/input", { jobId: "j", text: "保留截图", clientId: expect.any(String) });
    expect(bubbles()).toContainEqual(["user", "保留截图"]);
  });
  it("shows the sub-agent working while it runs and polls until the job ends", async () => {
    vi.useFakeTimers(); fixture.api.mockResolvedValue(jobDetail("running"));
    await mountJob();
    expect(container.querySelector('[aria-label="子代理正在工作"]')).not.toBeNull();
    expect(container.textContent).toContain("已整理一半");
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); }); expect(fixture.api).toHaveBeenCalledTimes(2);
    fixture.api.mockResolvedValue(jobDetail("done"));
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); }); expect(fixture.api).toHaveBeenCalledTimes(3);
    expect(container.querySelector('[aria-label="子代理正在工作"]')).toBeNull();
    await act(async () => { await vi.advanceTimersByTimeAsync(9000); }); expect(fixture.api).toHaveBeenCalledTimes(3);
  });
});
