import { summarizeUserMessage } from "../../../shared/cli-agents.ts";

const platforms: Record<string, string> = {
  web: "Web", ios: "iOS", android: "Android", macos: "macOS", windows: "Windows", ipad: "iPad", iphone: "iPhone",
};

// Only fold adjacent platform names. Keep the object (e.g. “iOS 页面布局”) when there is just one.
const pair = /\b(web|ios|android|macos|windows|ipad|iphone)\b(?:\s*(?:的\s*)?(?:页面|端|版|app\b))?[\s、和与]+(web|ios|android|macos|windows|ipad|iphone)\b(?:\s*(?:的\s*)?(?:端|版|app\b))?/gi;
const opener = /^(?:(?:我(?:现在)?(?:想请|希望|想让|需要)你|麻烦你?|请(?!求)你?|能不能|能否|可以|帮我|给我|认真|仔细|现在)\s*)+/;
const courtesy = /^(?:(?:could|can|would) you\s+|please\s+|help me\s+)+/i;
const action = /^(?:排查|修复|检查|实现|重构|优化|分析|整理|设计|调研|改进|更新|添加|解决|编写|对比|审查|看一?下|(?:fix|review|implement|update|add|refactor|investigate)\b)/i;

/** A display hint for prompt-derived titles. Keep the source for search, expansion and identity.
 * The device often reports just the first 60 characters, including the conversational preamble. */
export function promptTitle(raw: string): string | undefined {
  if (raw.length <= 24) return;
  const text = summarizeUserMessage(raw).trim();
  if (!text || /^(?:[<#{/]|~~~)/.test(text)) return;
  const chinese = /\p{Script=Han}/u.test(text);
  const limit = chinese ? 24 : 48;
  if (text.length <= limit) return;

  const request = text.replace(opener, "").replace(courtesy, "");
  if (request === text && !action.test(request)) return;
  // Use the first clause as-is except for conversational fillers. Avoid dropping “下” from 下载/下拉.
  const first = request.split(/[\n。！？；，,;!?]|\.\s|\s+(?:作为|然后|接下来|请你|帮我|我给你)/, 1)[0].trim();
  let subject = first.replace(/^(检查|分析|优化|修复|排查|审查|整理|对比)(?:一下|下(?=现在|目前|\s))?\s*(?:现在的?|目前的?)?/, "$1")
    .replace(/^看一?下\s*/, "查看")
    .replace(pair, (_, a: string, b: string) => platforms[a.toLowerCase()] + " 与 " + platforms[b.toLowerCase()])
    .replace(/\s+一些(?=\p{Script=Han})/gu, " ")
    .replace(/(\p{Script=Han})(?=[a-zA-Z])|([a-zA-Z])(?=\p{Script=Han})/gu, "$& ")
    .replace(/\s+/g, " ").trim();
  if (!chinese) subject = subject.charAt(0).toUpperCase() + subject.slice(1);
  const chars = Array.from(subject);
  if (chars.length < 4) return;
  if (chars.length <= limit) return subject.length < text.length ? subject : undefined;
  const prefix = chars.slice(0, limit - 1).join("");
  const clipped = /[\w-]/.test(chars[limit - 1]) ? prefix.replace(/[\w-]+$/, "") : prefix;
  return clipped.trim().length >= 5 ? clipped.trim() + "…" : undefined;
}
