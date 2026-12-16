// A 定时任务 written as one sentence (docs/plans/2026-12-16-tone-ui-redesign.md §11.10): the time is
// recognised and marked, the rest is what to do. Only what /api/routines can schedule is recognised —
// every day at a time, every N minutes / hours / days, or once (today / tomorrow / the day after, or
// N minutes / hours from now).

export type RoutineSchedule =
  | { kind: "daily"; localTime: string; label: string }
  | { kind: "interval"; intervalMinutes: number; label: string }
  | { kind: "once"; runAt: number; label: string };
export type RoutineTaskKind = "reminder" | "monitor" | "report";

export interface ParsedRoutine {
  schedule?: RoutineSchedule;
  /** Where the time was written, [start, end) in the sentence. */
  span?: [number, number];
  action: string;
  taskKind?: RoutineTaskKind;
  /** Why it cannot be saved yet. */
  problem?: string;
}

export const TASK_KIND_LABEL: Record<RoutineTaskKind, string> = { reminder: "提醒", monitor: "检查", report: "汇总" };

const DIGIT: Record<string, number> = { 零: 0, 一: 1, 二: 2, 两: 2, 三: 3, 四: 4, 五: 5, 六: 6, 七: 7, 八: 8, 九: 9 };
const NUM = "\\d{1,3}|[零一二两三四五六七八九十]{1,3}";

/** 3, 十二, 二十, 两 → number. */
export function chineseNumber(raw: string): number | undefined {
  if (/^\d+$/.test(raw)) return Number(raw);
  const match = /^([一二两三四五六七八九])?(十)?([一二三四五六七八九])?$/.exec(raw);
  if (!match || !raw) return undefined;
  const [, tens, ten, ones] = match;
  if (!ten) return ones ? undefined : tens ? DIGIT[tens] : undefined;
  return (tens ? DIGIT[tens]! : 1) * 10 + (ones ? DIGIT[ones]! : 0);
}

const PERIOD = "(早上|早晨|上午|中午|下午|傍晚|晚上|夜里|凌晨)?";
const CLOCK = `(?:(\\d{1,2})\\s*[:：]\\s*(\\d{2})|(${NUM})\\s*点(?:\\s*(半|${NUM})\\s*分?)?)`;
const pad = (value: number) => String(value).padStart(2, "0");

/** The hour and minute a period word and clock face mean, or undefined when it is not a time of day. */
function clockTime(period: string | undefined, groups: (string | undefined)[]): { hour: number; minute: number } | undefined {
  const [h24, m24, hCn, mCn] = groups;
  let hour = h24 !== undefined ? Number(h24) : chineseNumber(hCn ?? "");
  const minute = h24 !== undefined ? Number(m24) : mCn === "半" ? 30 : mCn ? chineseNumber(mCn) : 0;
  if (hour === undefined || minute === undefined || hour > 24 || minute > 59) return undefined;
  if ((period === "下午" || period === "傍晚" || period === "晚上" || period === "夜里") && hour < 12) hour += 12;
  else if (period === "中午" && hour < 11) hour += 12;
  else if (period === "凌晨" && hour === 12) hour = 0;
  if (hour === 24) hour = 0;
  return { hour, minute };
}

function intervalLabel(minutes: number) {
  if (minutes % 1440 === 0) return minutes === 1440 ? "每天一次" : `每 ${minutes / 1440} 天`;
  if (minutes % 60 === 0) return minutes === 60 ? "每小时" : `每 ${minutes / 60} 小时`;
  return `每 ${minutes} 分钟`;
}

function taskKindOf(action: string): RoutineTaskKind | undefined {
  if (/提醒|叫我|别忘/.test(action)) return "reminder";
  if (/整理|汇总|总结|日报|周报|报告|复盘|简报/.test(action)) return "report";
  if (/检查|监控|盯着?|关注|留意|有没有|是否/.test(action)) return "monitor";
  return undefined;
}

const DAYS = ["今天", "明天", "后天"];

export function parseRoutineSentence(sentence: string, now: number): ParsedRoutine {
  let schedule: RoutineSchedule | undefined, span: [number, number] | undefined, problem: string | undefined;
  const take = (match: RegExpExecArray) => { span = [match.index, match.index + match[0].length]; };
  const daily = new RegExp(`(每天|每日|天天)\\s*${PERIOD}\\s*${CLOCK}`).exec(sentence);
  const day = new RegExp(`(今天|明天|后天)\\s*${PERIOD}\\s*${CLOCK}`).exec(sentence);
  const later = new RegExp(`(${NUM}|半)\\s*(分钟|个小时|小时)\\s*(?:以)?后`).exec(sentence);
  const every = new RegExp(`每(?:隔)?\\s*(?:(${NUM}|半)\\s*)?(?:个)?(分钟|小时|天)`).exec(sentence);
  if (daily) {
    const time = clockTime(daily[2], daily.slice(3, 7));
    if (time) { take(daily); schedule = { kind: "daily", localTime: `${pad(time.hour)}:${pad(time.minute)}`, label: `每天 ${pad(time.hour)}:${pad(time.minute)}` }; }
  } else if (day) {
    const time = clockTime(day[2], day.slice(3, 7));
    if (time) {
      take(day);
      const at = new Date(now);
      at.setDate(at.getDate() + DAYS.indexOf(day[1]!));
      at.setHours(time.hour, time.minute, 0, 0);
      schedule = { kind: "once", runAt: at.getTime(), label: `${day[1]} ${pad(time.hour)}:${pad(time.minute)}` };
      if (at.getTime() <= now) problem = "这个时间已经过了";
    }
  } else if (later) {
    const count = later[1] === "半" ? 0.5 : chineseNumber(later[1]!);
    if (count) {
      take(later);
      const at = new Date(now + count * (later[2] === "分钟" ? 60_000 : 3_600_000));
      schedule = { kind: "once", runAt: at.getTime(), label: `${later[1]} ${later[2] === "分钟" ? "分钟" : "小时"}后 · ${pad(at.getHours())}:${pad(at.getMinutes())}` };
    }
  } else if (every && !(every[2] === "天" && !every[1])) {
    // 每天 without a time is not an interval: it asks for the time (below).
    const count = every[1] === undefined ? 1 : every[1] === "半" ? 0.5 : chineseNumber(every[1]);
    if (count) {
      take(every);
      const minutes = Math.round(count * (every[2] === "分钟" ? 1 : every[2] === "小时" ? 60 : 1440));
      schedule = { kind: "interval", intervalMinutes: minutes, label: intervalLabel(minutes) };
      if (minutes < 5) problem = "最短每 5 分钟一次";
      else if (minutes > 365 * 1440) problem = "最长每 365 天一次";
    }
  }
  const action = (span ? sentence.slice(0, span[0]) + " " + sentence.slice(span[1]) : sentence).replace(/\s+/g, " ").replace(/^[\s，,。.、；;：:]+|[\s，,。.、；;：:]+$/g, "");
  if (!schedule) problem = /每天|每日|天天|今天|明天|后天/.test(sentence) ? "写上几点，比如 9:00 或下午 3 点" : "写上时间：每天 9:00、每 2 小时或明天下午 3 点";
  else if (!problem && !action) problem = "写上要做的事";
  const taskKind = taskKindOf(action);
  return { ...(schedule ? { schedule } : {}), ...(span ? { span } : {}), action, ...(taskKind ? { taskKind } : {}), ...(problem ? { problem } : {}) };
}
