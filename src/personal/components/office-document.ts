import { read, utils } from "@e965/xlsx";
import { unzipSync, zipSync, type Unzipped } from "fflate";
import { SaxesParser } from "saxes";
import { legacyOfficeText } from "./office-legacy";

export type OfficeBlock = { text: string; heading?: boolean } | { rows: string[][] } | { image: Blob };
export interface OfficePage { title: string; blocks: OfficeBlock[] }
export interface OfficeDocument { kind: "word" | "slides" | "sheets"; pages: OfficePage[]; truncated: boolean }

function invalid(): never { throw new Error("无法读取此文档"); }

// Only data parts are needed. Never unpack paths to disk, evaluate macros, or follow external relationships.
function parts(data: Uint8Array, type: string): Unzipped {
  let count = 0, left = 32 * 1024 * 1024;
  const allow = type === "xlsx"
    ? /^(?:\[Content_Types\]\.xml|_rels\/\.rels|xl\/(?:workbook\.xml|_rels\/workbook\.xml\.rels|(?:styles|sharedStrings|metadata)\.xml|worksheets\/sheet\d+\.xml))$/i
    : /^(?:word\/(?:document\.xml|_rels\/document\.xml\.rels)|ppt\/(?:presentation\.xml|_rels\/presentation\.xml\.rels|slides\/(?:slide\d+\.xml|_rels\/slide\d+\.xml\.rels))|(?:ppt|word)\/media\/[\w.-]+\.(?:png|jpe?g|gif|webp))$/i;
  return unzipSync(data, { filter(entry) {
    if (++count > 4000) invalid();
    if (!allow.test(entry.name)) return false;
    const length = Math.max(entry.size, entry.originalSize);
    if (!Number.isSafeInteger(length) || length < 0 || (left -= length) < 0 || entry.originalSize > 16 * 1024 * 1024) invalid();
    return true;
  } });
}

function xml(bytes: Uint8Array, open: (tag: string, attrs: Record<string, string>) => void, close?: (tag: string) => void, text?: (value: string) => void) {
  if (!bytes) invalid();
  let depth = 0, count = 0;
  const parser = new SaxesParser({ xmlns: false });
  parser.on("doctype", invalid);
  parser.on("opentag", tag => {
    if (++depth > 100 || ++count > 250_000) invalid();
    open(tag.name, tag.attributes);
  });
  parser.on("closetag", tag => { depth--; close?.(tag.name); });
  if (text) { parser.on("text", text); parser.on("cdata", text); }
  parser.write(new TextDecoder().decode(bytes)).close();
}

function relationships(files: Unzipped, part: string) {
  const map = new Map<string, string>();
  const base = part.slice(0, part.lastIndexOf("/") + 1);
  const bytes = files[`${base}_rels/${part.slice(base.length)}.rels`];
  if (bytes) xml(bytes, (tag, attrs) => {
    if (tag !== "Relationship" || !attrs.Id || !attrs.Target || attrs.TargetMode === "External") return;
    const path = attrs.Target.startsWith("/") ? attrs.Target.slice(1) : (base + attrs.Target).replace(/^ppt\/slides\/\.\.\//, "ppt/");
    if (Object.hasOwn(files, path)) map.set(attrs.Id, path);
  });
  return map;
}

function richDocument(files: Unzipped, slides: boolean): OfficeDocument {
  const doc: OfficeDocument = { kind: slides ? "slides" : "word", pages: [], truncated: false };
  let paths = ["word/document.xml"];
  if (slides) {
    const links = relationships(files, "ppt/presentation.xml");
    paths = [];
    xml(files["ppt/presentation.xml"], (tag, attrs) => {
      if (tag !== "p:sldId") return;
      const file = links.get(attrs["r:id"]);
      if (file && /^ppt\/slides\/slide\d+\.xml$/.test(file)) paths.push(file);
    });
  }
  if (!paths.length) invalid();
  const seen = new Set<string>(), pictures = new Map<string, Blob>();
  let images = 0, cells = 0, blocksLeft = 6000;
  for (const path of paths) {
    if (doc.pages.length === 150 || blocksLeft <= 0) { doc.truncated = true; break; }
    if (seen.has(path)) continue;
    seen.add(path);
    const links = relationships(files, path);
    const blocks: OfficeBlock[] = [];
    const add = (block: OfficeBlock) => {
      if (blocksLeft-- > 0) blocks.push(block); else doc.truncated = true;
    };
    let text = "", reading = false, heading = false, bullet = false, rows: string[][] | undefined, row: string[] | undefined, cell: string[] | undefined;
    xml(files[path], (tag, attrs) => {
      switch (tag) {
        case "w:t": case "a:t": reading = true; break;
        case "w:tab": text += "\t"; break;
        case "w:br": case "a:br": text += "\n"; break;
        case "w:pStyle": heading = /^(?:heading|title|标题)/i.test(attrs["w:val"]); break;
        case "p:ph": heading = /^(title|ctrTitle)$/.test(attrs.type); break;
        case "w:numPr": case "a:buChar": bullet = true; break;
        case "w:tbl": case "a:tbl": rows = []; break;
        case "w:tr": case "a:tr": row = []; break;
        case "w:tc": case "a:tc": cell = []; break;
        case "a:blip": {
          const name = links.get(attrs["r:embed"]);
          if (!name || !/^(?:word|ppt)\/media\//.test(name)) break;
          if (++images > 64) { doc.truncated = true; break; }
          let image = pictures.get(name);
          if (!image) {
            const ext = name.split(".").pop()!.toLowerCase();
            image = new Blob([files[name].slice()], { type: `image/${ext === "jpg" ? "jpeg" : ext}` });
            pictures.set(name, image);
          }
          add({ image });
        }
      }
    }, tag => {
      switch (tag) {
        case "w:t": case "a:t": reading = false; break;
        case "w:p": case "a:p":
          if (cell) cell.push(text);
          else if (text.trim()) add({ text: (bullet ? "• " : "") + text, heading });
          text = ""; bullet = heading = false; break;
        case "w:tc": case "a:tc":
          if (++cells < 20_000) row?.push(cell?.join("\n") ?? ""); else doc.truncated = true;
          cell = undefined; break;
        case "w:tr": case "a:tr": if (row?.length) rows?.push(row); row = undefined; break;
        case "w:tbl": case "a:tbl": if (rows?.length) add({ rows }); rows = undefined; break;
      }
    }, value => { if (reading) text += value; });
    doc.pages.push({ title: slides ? `第 ${doc.pages.length + 1} 张` : "正文", blocks });
  }
  if (!doc.pages.some(page => page.blocks.length)) invalid();
  return doc;
}

function spreadsheet(data: Uint8Array): OfficeDocument {
  const book = read(data, { type: "array", sheetRows: 501, sheets: Array.from({ length: 32 }, (_, index) => index), cellHTML: false, cellFormula: false, cellText: true });
  const doc: OfficeDocument = { kind: "sheets", pages: [], truncated: book.SheetNames.length > 32 };
  let left = 60_000, chars = 2_000_000;
  for (const title of book.SheetNames.slice(0, 32)) {
    if (left <= 0 || chars <= 0) { doc.truncated = true; break; }
    const sheet = book.Sheets[title];
    if (!sheet) continue;
    const rows: string[][] = [];
    if (sheet["!ref"]) {
      const { e } = utils.decode_range(sheet["!ref"]);
      const columns = Math.min(64, e.c + 1);
      if (columns <= 0 || e.r < 0) invalid();
      if (e.r >= 500 || e.c >= 64 || sheet["!fullref"]) doc.truncated = true;
      rows.push(["", ...Array.from({ length: columns }, (_, col) => utils.encode_col(col))]);
      for (let r = 0; r <= Math.min(e.r, 499); r++) {
        if ((left -= columns) < 0 || chars <= 0) { doc.truncated = true; break; }
        const row: string[] = [String(r + 1)];
        for (let c = 0; c < columns; c++) {
          const cell = sheet[utils.encode_cell({ r, c })];
          const value = cell ? utils.format_cell(cell) : "";
          if (value.length > 4096) doc.truncated = true;
          row.push(value.slice(0, 4096));
          chars -= Math.min(value.length, 4096);
        }
        rows.push(row);
      }
    }
    doc.pages.push({ title, blocks: rows.length ? [{ rows }] : [] });
  }
  if (!doc.pages.length) invalid();
  return doc;
}

export function parseOffice(data: Uint8Array, type: string): OfficeDocument {
  if (!data.length || data.length > 8 * 1024 * 1024) invalid();
  if (data[0] === 0x50 && data[1] === 0x4b) {
    const files = parts(data, type);
    if (type !== "xlsx") return richDocument(files, type === "pptx");
    if (!files["xl/workbook.xml"]) invalid();
    // Pass only bounded, already expanded parts to the spreadsheet parser.
    return spreadsheet(zipSync(files, { level: 0 }));
  }
  if (![0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1].every((value, index) => data[index] === value)) invalid();
  if (type === "xls") return spreadsheet(data);
  if (type !== "doc" && type !== "ppt") invalid();
  const pages = legacyOfficeText(data, type);
  if (!pages.some(text => text.trim())) invalid();
  return {
    kind: type === "doc" ? "word" : "slides",
    pages: pages.slice(0, 150).map((text, index) => ({ title: `第 ${index + 1} 张`, blocks: [{ text }] })),
    truncated: pages.length > 150,
  };
}
