import { describe, expect, it } from "vitest";
import {
  formatFileSize,
  imageCopyUrl,
  imageDownloadName,
  imageMenuPosition,
  isImageFileName,
  isVideoFileName,
  messagePreview,
  parseMessageMedia,
  videoDownloadName,
} from "./message-media";

describe("parseMessageMedia", () => {
  it("keeps uploaded filenames literal in file-only and mixed user messages", () => {
    const file = "[**12月归档**.zip](/api/attachments/archive-1)";
    const archive = { name: "**12月归档**.zip", url: "/api/attachments/archive-1" };
    expect(parseMessageMedia(file, false, true)).toEqual({ text: "", images: [], files: [archive] });
    const body = "正文里的链接：[说明](/api/attachments/manual)";
    const mixed = parseMessageMedia([body, "", file, "[图.png](/api/attachments/img)", "[清单.pdf](/api/attachments/pdf)"].join("\n"), false, true);
    expect(mixed.text).toBe(body);
    expect(mixed.images.map(image => image.id)).toEqual(["img"]);
    expect(mixed.files).toEqual([archive, { name: "清单.pdf", url: "/api/attachments/pdf" }]);
    const example = "```md\n" + file;
    expect(parseMessageMedia(example, false, true)).toEqual({ text: example, images: [], files: [] });
  });

  it("extracts NexAgent image references only for its transcript and never keeps the delivery ticket", () => {
    const path = "/api/cli-agents/images/12345678-0000-4000-8000-000000000000";
    const code = `\`![示例](${path})\``;
    const text = `看看截图\n\n![截图.png](${path}?ticket=example)\n\n${code}`;
    expect(parseMessageMedia(text)).toEqual({ text, images: [] });
    expect(parseMessageMedia(text, true)).toEqual({
      text: `看看截图\n\n${code}`,
      images: [{ id: path, url: `${path}?download=1&name=${encodeURIComponent("截图.png")}`, previewUrl: path, name: "截图.png", alt: "截图.png" }],
    });
    expect(imageCopyUrl({ url: `${path}?download=1&name=${encodeURIComponent("截图.png")}`, previewUrl: path })).toBe(path);
    expect(imageCopyUrl({ url: "/api/attachments/img-1", previewUrl: "/api/attachments/img-1?preview=1&compact=1" })).toBe("/api/attachments/img-1");
    const invalid = "![假图](/api/cli-agents/images/not-a-uuid)";
    expect(parseMessageMedia(invalid, true)).toEqual({ text: invalid, images: [] });
  });

  it("uses an image tile for legacy bare URLs and signed markdown without showing the URL", () => {
    const path = "/api/cli-agents/images/12345678-0000-4000-8000-000000000000";
    const signed = "https://core.example.test" + path + "?ticket=123." + "a".repeat(64);
    expect(parseMessageMedia("看图\n\n" + signed, true)).toMatchObject({
      text: "看图",
      images: [{ id: path, previewUrl: path }],
    });
    expect(parseMessageMedia("看图\n\n![截图.png](" + signed + ")", true)).toMatchObject({
      text: "看图",
      images: [{ id: path, previewUrl: path, alt: "截图.png" }],
    });
  });

  it("moves a generated image above the message and drops its download link", () => {
    const parsed = parseMessageMedia("![生成图片](/api/attachments/image-1)\n\n[下载图片](/api/attachments/image-1)");
    expect(parsed.text).toBe("");
    expect(parsed.images).toEqual([{
      id: "image-1",
      url: "/api/attachments/image-1",
      previewUrl: "/api/attachments/image-1?preview=1&compact=1",
      name: "生成图片.png",
      alt: "生成图片",
    }]);
  });

  it("turns an uploaded image filename chip into a thumbnail and keeps the text", () => {
    const parsed = parseMessageMedia("看下这几个问题还存在吗\n\n[截图.png](/api/attachments/screenshot-1?preview=1)");
    expect(parsed.text).toBe("看下这几个问题还存在吗");
    expect(parsed.images).toEqual([{
      id: "screenshot-1",
      url: "/api/attachments/screenshot-1",
      previewUrl: "/api/attachments/screenshot-1?preview=1&compact=1",
      name: "截图.png",
      alt: "截图.png",
    }]);
  });

  it("keeps non-image attachments, remote images and ordinary links", () => {
    const source = [
      "报告：[季度报告.pdf](/api/attachments/report-1)",
      "远程图：![示例](https://example.test/image.png)",
      "普通链接：[说明](https://example.test/help)",
    ].join("\n");
    expect(parseMessageMedia(source)).toEqual({ text: source, images: [] });
  });

  it("removes a standalone download link even when no image markdown precedes it", () => {
    expect(parseMessageMedia("[下载图片](/api/attachments/image-2)")).toEqual({ text: "", images: [] });
  });

  it("does not turn examples inside fenced or inline code into thumbnails", () => {
    const inline = "示例：`![生成图片](/api/attachments/inline-1)`";
    expect(parseMessageMedia(inline)).toEqual({ text: inline, images: [] });
    const fenced = "```\n![生成图片](/api/attachments/fenced-1)\n[截图.png](/api/attachments/fenced-2)\n```";
    expect(parseMessageMedia(fenced)).toEqual({ text: fenced, images: [] });
    const indented = "    ![生成图片](/api/attachments/indented-1)";
    expect(parseMessageMedia(indented)).toEqual({ text: indented, images: [] });
  });

  it("deduplicates images repeated by an image and its links", () => {
    const parsed = parseMessageMedia([
      "![生成图片](/api/attachments/image-3)",
      "[下载图片](/api/attachments/image-3)",
      "[截图.png](/api/attachments/image-3?preview=1)",
    ].join("\n\n"));
    expect(parsed.text).toBe("");
    expect(parsed.images).toHaveLength(1);
    expect(parsed.images[0].name).toBe("生成图片.png");
  });

  it("keeps a quote while removing the image link from the quote body", () => {
    const parsed = parseMessageMedia("> 引用内容\n\n[截图.jpg](/api/attachments/screenshot-2)");
    expect(parsed.text).toBe("> 引用内容");
    expect(parsed.images[0].name).toBe("截图.jpg");
  });

  it("preserves a Markdown line break away from the removed image", () => {
    const parsed = parseMessageMedia("第一行\n第二行  \n[截图.webp](/api/attachments/screenshot-3)");
    expect(parsed.text).toBe("第一行\n第二行");
    expect(parsed.images).toHaveLength(1);
  });

  it("extracts NexBot and NexAgent video attachments with playback and download URLs", () => {
    const parsed = parseMessageMedia("看下录屏\n\n[演示.mp4](/api/attachments/video-1)\n\n[下载视频](/api/attachments/video-1)");
    expect(parsed.text).toBe("看下录屏");
    expect(parsed.images).toEqual([{
      id: "video-1",
      kind: "video",
      url: "/api/attachments/video-1",
      previewUrl: "/api/attachments/video-1?preview=1",
      name: "演示.mp4",
      alt: "演示.mp4",
    }]);

    const cliPath = "/api/cli-agents/images/12345678-0000-4000-8000-000000000001";
    const cliParsed = parseMessageMedia(`录屏结果\n\n![demo.mov](${cliPath}?ticket=example)`, true);
    expect(cliParsed.text).toBe("录屏结果");
    expect(cliParsed.images).toEqual([{
      id: cliPath,
      kind: "video",
      url: `${cliPath}?download=1&name=demo.mov`,
      previewUrl: `${cliPath}?preview=1`,
      name: "demo.mov",
      alt: "demo.mov",
    }]);
  });
});

describe("message previews and names", () => {
  it("uses 图片 or 视频 for media-only conversation previews", () => {
    expect(messagePreview("![生成图片](/api/attachments/image-4)")).toBe("图片");
    expect(messagePreview("[截图.png](/api/attachments/image-4)\n\n[下载图片](/api/attachments/image-4)")).toBe("图片");
    expect(messagePreview("[录屏.mp4](/api/attachments/video-4)\n\n[下载视频](/api/attachments/video-4)")).toBe("视频");
    expect(messagePreview("普通消息\n\n[截图.png](/api/attachments/image-4)")).toBe("普通消息");
  });

  it("strips Markdown headings, emphasis, code and links from sidebar previews", () => {
    expect(messagePreview("# 📈 大盘复盘\n## 今日总结\n- **主板**走强")).toBe("📈 大盘复盘 今日总结 主板走强");
    expect(messagePreview("查到了。**NexBot** `config.json` [查看详情](https://example.test)")).toBe("查到了。NexBot config.json 查看详情");
    expect(messagePreview("> 引用一段话\n```ts\nconst x = 1;\n```")).toBe("引用一段话 const x = 1;");
  });

  it("normalizes download names without losing the real extension", () => {
    expect(imageDownloadName("截图.PNG")).toBe("截图.PNG");
    expect(imageDownloadName("生成图片")).toBe("生成图片.png");
    expect(imageDownloadName('bad/name:*?"<>|')).toBe("bad_name_______.png");
    expect(imageDownloadName("")).toBe("图片.png");
  });

  it("recognizes only the bitmap and video types the attachment route previews", () => {
    expect(isImageFileName("截图.png")).toBe(true);
    expect(isImageFileName("截图.JPEG")).toBe(true);
    expect(isImageFileName("动图.gif")).toBe(true);
    expect(parseMessageMedia("[动图.gif](/api/attachments/gif-1)").images[0]).toMatchObject({
      name: "动图.gif",
      previewUrl: "/api/attachments/gif-1?preview=1&compact=1",
    });
    expect(isImageFileName("报告.pdf")).toBe(false);
    expect(isVideoFileName("演示.mp4")).toBe(true);
    expect(isVideoFileName("录屏.MOV")).toBe(true);
    expect(isVideoFileName("clip.webm")).toBe(true);
    expect(isVideoFileName("报告.pdf")).toBe(false);
    expect(videoDownloadName("录屏")).toBe("录屏.mp4");
    expect(videoDownloadName("demo.MOV")).toBe("demo.MOV");
  });

  it("formats file sizes compactly", () => {
    expect(formatFileSize(900)).toBe("900 B");
    expect(formatFileSize(12 * 1024)).toBe("12 KB");
    expect(formatFileSize(2 * 1024 * 1024)).toBe("2.0 MB");
    expect(formatFileSize(0)).toBe("");
  });
});

describe("imageMenuPosition", () => {
  it("keeps the menu inside the viewport and flips above the pointer", () => {
    expect(imageMenuPosition(40, 40, 176, 92, 800, 600)).toEqual({ left: 40, top: 40 });
    expect(imageMenuPosition(780, 560, 176, 92, 800, 600)).toEqual({ left: 616, top: 460 });
    expect(imageMenuPosition(-20, -10, 176, 92, 800, 600)).toEqual({ left: 8, top: 8 });
  });
});
