import { CFB } from "@e965/xlsx";

function check(valid: boolean): asserts valid {
  if (!valid) throw new Error("文档已加密或格式无效");
}

function binary(bytes: Uint8Array) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return { u16: (offset: number) => view.getUint16(offset, true), u32: (offset: number) => view.getUint32(offset, true) };
}

const unicode = new TextDecoder("utf-16le"), latin = new TextDecoder("windows-1252");
type Stream = (name: string) => Uint8Array;

// MS-DOC: only the main story's active piece table; the container can also hold earlier edits.
function word(stream: Stream) {
  const data = stream("WordDocument"), fib = binary(data);
  const flags = fib.u16(10);
  check(fib.u16(0) === 0xa5ec && !(flags & 0x8100) && fib.u16(2) >= 0xc1);
  const table = stream(flags & 0x200 ? "1Table" : "0Table"), clx = binary(table);
  const length = fib.u32(76);
  let pos = fib.u32(0x1a2);
  const limit = pos + fib.u32(0x1a6);
  check(limit <= table.length && length <= 2_000_000);
  while (pos < limit && table[pos] === 1) pos += 3 + clx.u16(pos + 1);
  check(table[pos] === 2);
  const size = clx.u32(pos + 1), count = (size - 4) / 12;
  pos += 5;
  check(pos + size <= limit && Number.isInteger(count) && count > 0 && count < 100_000);
  const chunks: string[] = [];
  for (let i = 0; i < count; i++) {
    const start = clx.u32(pos + 4 * i);
    if (start >= length) break;
    const chars = Math.min(length, clx.u32(pos + 4 * (i + 1))) - start;
    const offset = clx.u32(pos + (count + 1) * 4 + 8 * i + 2);
    const compressed = !!(offset & 0x40000000);
    const from = (offset & 0x3fffffff) / (compressed ? 2 : 1);
    const end = from + chars * (compressed ? 1 : 2);
    check(chars >= 0 && end <= data.length);
    chunks.push((compressed ? latin : unicode).decode(data.subarray(from, end)));
  }
  // Word fields store both the instruction and its displayed result.
  const output: string[] = [];
  let instruction = false;
  for (const c of chunks.join("")) {
    if (c === "\x13") instruction = true;
    else if (c === "\x14" || c === "\x15") instruction = false;
    else if (!instruction && (c >= " " || c === "\t")) output.push(c);
    else if (!instruction && "\r\v\f\x07".includes(c)) output.push("\n");
  }
  return [output.join("")];
}

// MS-PPT: follow CurrentUserAtom and the edit chain, not a scan of unreferenced or deleted text.
function slides(stream: Stream) {
  const data = stream("PowerPoint Document"), { u16, u32 } = binary(data);
  let records = 100_000, remaining = 2_000_000;
  const record = (offset: number, limit = data.length) => {
    const start = offset + 8, end = start + u32(offset + 4);
    check(--records > 0 && end <= limit);
    return { start, end, type: u16(offset + 2), instance: u16(offset) >>> 4, container: (u16(offset) & 15) === 15 };
  };
  const offsets = new Map<number, number>();
  let edit = binary(stream("Current User")).u32(16), docId: number | undefined;
  while (edit) {
    const current = record(edit);
    check(current.type === 4085 && current.end - current.start === 28);
    docId ??= u32(current.start + 16);
    const directory = record(u32(current.start + 12));
    check(directory.type === 6002 || directory.type === 6001);
    for (let p = directory.start; p < directory.end;) {
      const entry = u32(p), id = entry & 0xfffff, count = entry >>> 20;
      p += 4;
      check(p + 4 * count <= directory.end && (records -= count + 1) > 0);
      for (let i = 0; i < count; i++, p += 4) if (!offsets.has(id + i)) offsets.set(id + i, u32(p));
    }
    const prior = u32(current.start + 8);
    check(prior < edit);
    edit = prior;
  }
  const doc = record(offsets.get(docId ?? 0) ?? -1);
  check(doc.type === 1000);
  const pages: { id: number; text: string[] }[] = [];
  const readText = (item: ReturnType<typeof record>, into: string[]) => {
    if (item.type !== 4000 && item.type !== 4008) return;
    check((remaining -= item.end - item.start) >= 0);
    into.push((item.type === 4000 ? unicode : latin).decode(data.subarray(item.start, item.end)));
  };
  for (let p = doc.start; p < doc.end;) {
    const list = record(p, doc.end); p = list.end;
    if (list.type !== 4080 || list.instance !== 0) continue;
    for (let j = list.start; j < list.end && pages.length < 151;) {
      const item = record(j, list.end); j = item.end;
      if (item.type === 1011) pages.push({ id: u32(item.start), text: [] });
      else if (pages.length) readText(item, pages[pages.length - 1].text);
    }
  }
  function shapes(start: number, end: number, text: string[], depth: number) {
    check(depth < 32);
    for (let p = start; p < end;) {
      const item = record(p, end); p = item.end;
      if (item.container || item.type === 0xf00d) shapes(item.start, item.end, text, depth + 1);
      else readText(item, text);
    }
  }
  return pages.map(({ id, text }) => {
    const offset = offsets.get(id);
    if (offset !== undefined) {
      const slide = record(offset);
      if (slide.type === 1006) shapes(slide.start, slide.end, text, 0);
    }
    return text.join("\n").replace(/\r/g, "\n");
  });
}

export function legacyOfficeText(data: Uint8Array, type: "doc" | "ppt"): string[] {
  const container = CFB.read(data, { type: "array" });
  const stream = (name: string) => {
    const part = CFB.find(container, `/${name}`);
    check(!!part?.content);
    return new Uint8Array(part.content);
  };
  return type === "doc" ? word(stream) : slides(stream);
}
