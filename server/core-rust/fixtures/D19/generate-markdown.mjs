// Run from server/core-rust with the legacy checkout's dependencies installed.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { stripTypeScriptTypes } from "node:module";
import { writeFileSync } from "node:fs";

const dev = "a71917ef03820296670c4e28f6ac3dafa4946abe";
const original = execFileSync("git", ["show", dev + ":server/personal-os/feishu/chat-content.ts"], {encoding:"utf8"});
const js = stripTypeScriptTypes(original).replace(/from "([^"]+)"/g, (_, name) => 'from "' + import.meta.resolve(name) + '"');
const { chatFormat, chatPayload, markdownParts } = await import("data:text/javascript;base64," + Buffer.from(js).toString("base64"));
const samples = [];
function add(...recipe) {
  const source = recipe.map(piece => typeof piece === "string" ? piece : piece[0].repeat(piece[1])).join("");
  const payloads = markdownParts(source).map(s => chatPayload(s, "post").content);
  const digest = createHash("sha256").update(JSON.stringify(payloads)).digest("hex");
  samples.push({recipe, format:chatFormat(source), parts:payloads.length, digest});
}
const tick = String.fromCharCode(96);
const cases = [
  "", "hi", "file_name_a", "1 * 2 = 2", "# title", "#no", "h\n===", "h\n---", "    # title", "####### no",
  ">hello", "<em>html</em>", "<div>\n*foo*\n</div>", "*em*", "**粗体**", "a_b_c", "1) one", "1.none", "- item", "a\n b",
  "笑😄", "~~strike~~", "~one~", "~~~two~~~", "- [x] check", "\\*escaped\\*", "a  \nb", "a\\\nb", "---", "___",
  "[ref][r]\n\n[r]: /local", "[bad](x", "![pic](/pic)", "[name](path)", "<at user_id=\"ou_a\">A</at>", "~~", "a|b\n-| -\n1|2",
  "a\nb", "&amp; &lt;", "**bold\nmore**", "____", "    indented", tick+"inline"+tick, tick.repeat(3)+"js\n1", "5. item",
  "www.example.invalid", "a\n\n# title", "[^note]\n\n[^note]: a", "你好，*世界*。", "  # space", "   ~~~js", "text\r\n---", "a\u2028**hi**"
];
for (const s of cases) {
  add(s);
  add("prefix 😄 ", s, " 后缀");
  add("第一段\r\n\r\n", s, "\n\n尾");
}
for (const n of [3499,3500,3798,3799,3800,9300,17499,17500,17501]) {
  add(["字",n],"😄\n",["图",12000]);
  add(["\\",n],["\t\n\"",4100]);
}
for (const marker of [tick.repeat(3), "~~~~", "  ~~~", "    ~~~", "\t~~~", tick.repeat(64), tick.repeat(65)]) {
  add(marker, "ts\r\n", ["图",4200], "\n",marker, "  \n",["字",12000]);
  add("a\r",marker,"\n", ["🐟",5100],"\n",marker);
}
writeFileSync(new URL("./markdown.json",import.meta.url), "[\n"+samples.map(s=>JSON.stringify(s)).join(",\n")+"\n]\n");
console.log(samples.length);
