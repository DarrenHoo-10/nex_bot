import { CFB, utils, write } from "@e965/xlsx";
import { strToU8, zipSync } from "fflate";
import { expect, it } from "vitest";
import { parseOffice } from "./office-document";

it("keeps Word text, headings and tables without embedding document markup or remote content", () => {
  const data = zipSync({
    "word/document.xml": strToU8(`<w:document><w:body>
      <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>报告</w:t></w:r></w:p>
      <w:tbl><w:tr><w:tc><w:p><w:r><w:t>&lt;tag&gt;</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
      <a:blip r:embed="external"/></w:body></w:document>`),
    "word/_rels/document.xml.rels": strToU8('<Relationships><Relationship Id="external" TargetMode="External" Target="https://example.org/a.png"/></Relationships>'),
  });
  expect(parseOffice(data, "docx").pages[0].blocks).toEqual([{ text: "报告", heading: true }, { rows: [["<tag>"]] }]);
});

it("uses PowerPoint's slide order and leaves out deleted slides", () => {
  const data = zipSync({
    "ppt/presentation.xml": strToU8('<p:presentation><p:sldId r:id="b"/><p:sldId r:id="a"/></p:presentation>'),
    "ppt/_rels/presentation.xml.rels": strToU8('<Relationships><Relationship Id="a" Target="slides/slide1.xml"/><Relationship Id="b" Target="slides/slide2.xml"/></Relationships>'),
    "ppt/slides/slide1.xml": strToU8("<a:p><a:t>第二张</a:t></a:p>"),
    "ppt/slides/slide2.xml": strToU8("<a:p><a:t>第一张</a:t></a:p>"),
    "ppt/slides/slide3.xml": strToU8("<a:p><a:t>不可见</a:t></a:p>"),
  });
  const doc = parseOffice(data, "pptx");
  expect(doc.pages.map(page => page.blocks[0])).toEqual([{ text: "第一张", heading: false }, { text: "第二张", heading: false }]);
});

it.each(["xlsx", "xls"] as const)("renders named %s sheets with sparse cells and display values", type => {
  const book = utils.book_new();
  utils.book_append_sheet(book, utils.aoa_to_sheet([["项目", "金额"], [undefined, 42]]), "清单");
  utils.book_append_sheet(book, utils.aoa_to_sheet([["合计"]]), "汇总");
  const doc = parseOffice(new Uint8Array(write(book, { type: "array", bookType: type })), type);
  expect(doc.pages.map(page => page.title)).toEqual(["清单", "汇总"]);
  expect(doc.pages[0].blocks[0]).toEqual({ rows: [["", "A", "B"], ["1", "项目", "金额"], ["2", "", "42"]] });
});

it("only reads text referenced by the Word piece table", () => {
  const word = Buffer.alloc(1024), table = Buffer.alloc(21);
  word.writeUInt16LE(0xa5ec); word.writeUInt16LE(0xc1, 2); word.writeUInt32LE(2, 76); word.writeUInt32LE(21, 0x1a6);
  word.write("你好旧版", 512, "utf16le");
  table[0] = 2; table.writeUInt32LE(16, 1); table.writeUInt32LE(2, 9); table.writeUInt32LE(512, 15);
  const file = CFB.utils.cfb_new();
  CFB.utils.cfb_add(file, "WordDocument", word); CFB.utils.cfb_add(file, "0Table", table);
  const bytes = new Uint8Array(CFB.write(file, { type: "array" }));
  expect(parseOffice(bytes, "doc").pages[0].blocks).toEqual([{ text: "你好" }]);
});

it("rejects malformed documents, DTDs and oversized parts", () => {
  expect(() => parseOffice(strToU8("not a workbook"), "xls")).toThrow();
  expect(() => parseOffice(zipSync({ "word/document.xml": strToU8("<!DOCTYPE doc><doc/>") }), "docx")).toThrow();
  const oversized = zipSync({ "word/document.xml": strToU8("<w:document/>") });
  const directory = new DataView(oversized.buffer).getUint32(oversized.length - 6, true);
  new DataView(oversized.buffer).setUint32(directory + 24, 100_000_000, true);
  expect(() => parseOffice(oversized, "docx")).toThrow();
});
