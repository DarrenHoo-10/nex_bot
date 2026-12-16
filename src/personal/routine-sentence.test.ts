import { describe, expect, it } from "vitest";
import { chineseNumber, parseRoutineSentence } from "./routine-sentence";

const NOW = new Date(2026, 11, 17, 10, 0, 0, 0).getTime();
const at = (day: number, hour: number, minute = 0) => new Date(2026, 11, day, hour, minute, 0, 0).getTime();

describe("routine sentence", () => {
  it("reads Chinese numbers", () => {
    expect(["3", "三", "十", "十二", "二十", "二十三", "两", ""].map(chineseNumber)).toEqual([3, 3, 10, 12, 20, 23, 2, undefined]);
  });

  it("schedules every day at a time and keeps the rest as the task", () => {
    expect(parseRoutineSentence("每天 9:00 整理昨天的待办", NOW)).toEqual({
      schedule: { kind: "daily", localTime: "09:00", label: "每天 09:00" }, span: [0, 7], action: "整理昨天的待办", taskKind: "report",
    });
    expect(parseRoutineSentence("每天下午三点半提醒我喝水", NOW).schedule).toEqual({ kind: "daily", localTime: "15:30", label: "每天 15:30" });
    expect(parseRoutineSentence("每天中午 1 点", NOW)).toMatchObject({ schedule: { localTime: "13:00" }, problem: "写上要做的事" });
  });

  it("schedules intervals, with the server's limits", () => {
    expect(parseRoutineSentence("每 2 小时检查一下发版状态", NOW)).toMatchObject({ schedule: { kind: "interval", intervalMinutes: 120, label: "每 2 小时" }, action: "检查一下发版状态", taskKind: "monitor" });
    expect(parseRoutineSentence("每隔半小时看看有没有新邮件", NOW).schedule).toMatchObject({ intervalMinutes: 30, label: "每 30 分钟" });
    expect(parseRoutineSentence("每小时同步一次", NOW).schedule).toMatchObject({ intervalMinutes: 60, label: "每小时" });
    expect(parseRoutineSentence("每 3 分钟刷新", NOW).problem).toBe("最短每 5 分钟一次");
  });

  it("schedules once, today or later, and refuses a time already past", () => {
    expect(parseRoutineSentence("明天下午 3 点提醒我交周报", NOW)).toMatchObject({ schedule: { kind: "once", runAt: at(18, 15), label: "明天 15:00" }, action: "提醒我交周报", taskKind: "reminder" });
    expect(parseRoutineSentence("提醒我开会，30 分钟后", NOW)).toMatchObject({ schedule: { kind: "once", runAt: NOW + 30 * 60_000, label: "30 分钟后 · 10:30" }, action: "提醒我开会" });
    expect(parseRoutineSentence("今天早上 8 点跑一下测试", NOW).problem).toBe("这个时间已经过了");
  });

  it("asks for the time it could not read", () => {
    expect(parseRoutineSentence("每天提醒我喝水", NOW)).toEqual({ action: "每天提醒我喝水", taskKind: "reminder", problem: "写上几点，比如 9:00 或下午 3 点" });
    expect(parseRoutineSentence("整理周报", NOW).problem).toBe("写上时间：每天 9:00、每 2 小时或明天下午 3 点");
  });
});
