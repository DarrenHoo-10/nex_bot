import {
  ArrowRight, ArrowUpRight, Bot, CalendarClock, Download, FileText, FolderSearch, GitBranch,
  Globe, Laptop, MonitorSmartphone, Network, ShieldCheck, Smartphone, SquareTerminal,
} from "lucide-react";
import { useEffect, useState, type MouseEvent, type ReactNode } from "react";
import { BrandMark } from "./components/BrandMark";
import todos from "./assets/home-todos.png";
import session from "./assets/home-session.png";

const repo = "https://github.com/DarrenHoo-10/nex_bot";
export const registerUrl = "https://user.nexorai.com.cn/register/nexbot";
const links = { releases: `${repo}/releases` };

interface ClientDownload { name?: string; url: string; version: string; publishedAt: string; tag?: string; notarized?: boolean; testFlightUrl?: string; appStoreUrl?: string }
interface ClientDownloads { windows?: ClientDownload; android?: ClientDownload; mac?: ClientDownload; ios?: ClientDownload }
/** Core resolves the shared release manifest; unavailable platforms fall back to the release list. */
function useClientDownloads() {
  const [downloads, setDownloads] = useState<ClientDownloads>({});
  useEffect(() => {
    let live = true;
    void fetch("/api/client/downloads").then((response) => response.ok ? response.json() as Promise<ClientDownloads> : {}).then((value) => { if (live) setDownloads(value); }).catch(() => {});
    return () => { live = false; };
  }, []);
  return downloads;
}

const modes = [
  {
    name: "NexBot", role: "个人助手",
    example: "在对话里记下待办，交给助手跟进，完成后由你验收。",
    image: todos, alt: "NexBot 日视图中正在进行的待办：整理本周工作计划",
    features: [
      { icon: Bot, title: "专属助手", text: "为每个助手设定角色和头像，选择模型与思考强度。" },
      { icon: FileText, title: "文件与工具", text: "让助手阅读文档、PDF 和图片，或连接 Gmail 和 MCP 工具。" },
      { icon: MonitorSmartphone, title: "跨设备对话", text: "在电脑、手机和网页上接着聊。语音转成文字后，可编辑再发送。" },
      { icon: Laptop, title: "操作电脑", text: "登录 Windows 或 Mac 客户端，让助手在这台电脑上读取文件、运行命令。" },
      { icon: CalendarClock, title: "后台与定时任务", text: "长任务在后台执行，例行工作按时开始，结果回到对话里。" },
    ],
  },
  {
    name: "NexAgent", role: "编程工作台",
    example: "电脑保持登录并在线，手机用同一账号就能接手编程会话。",
    image: session, alt: "NexAgent 中的 Claude Code 会话：检查会话目录和消息发送",
    features: [
      { icon: FolderSearch, title: "项目与会话", text: "按电脑和项目查找 Claude Code、Codex、ZCode 和 Antigravity CLI 会话。" },
      { icon: SquareTerminal, title: "远程终端", text: "从网页打开电脑上的终端，实时查看输出、输入命令。" },
      { icon: GitBranch, title: "独立工作树", text: "新建会话时单独开一个 Git 工作树，并行修改不同分支。" },
      { icon: Network, title: "多 Agent 协作", text: "让多个 Agent 分头执行任务，回到主会话查看进度和结果。" },
      { icon: ShieldCheck, title: "提问与审批", text: "会话需要你决定时，直接在手机上回答问题或批准操作。" },
    ],
  },
];

function platforms({ windows, android, mac, ios }: ClientDownloads) {
  const windowsFormat = windows?.name?.endsWith("-Client-Setup.exe") ? "x64 安装版" : "x64 便携版，免安装";
  return [
    { icon: Laptop, name: "Windows", detail: windows ? `${windows.version} · ${windowsFormat}` : "Windows x64", note: windows?.name?.endsWith("-Client-Setup.exe") ? "运行安装向导；覆盖安装沿用原目录" : "可让助手操作这台电脑", href: windows?.url ?? links.releases, action: windows ? "下载 EXE" : "前往 GitHub 下载" },
    { icon: Smartphone, name: "Android", detail: android ? `${android.version} · Android 8.0 及以上` : "Android 8.0 及以上", note: "查看消息、发送任务、处理审批。已同步的历史消息保存在本机。", href: android?.url ?? links.releases, action: android ? "下载 APK" : "前往 GitHub 下载" },
    { icon: Laptop, name: "Mac", detail: mac ? `${mac.version} · Apple 芯片，macOS 14 及以上` : "Apple 芯片，macOS 14 及以上", note: mac?.notarized ? "Apple 已公证，打开 DMG 后拖入「应用程序」" : "临时签名，尚未公证", href: mac?.url ?? links.releases, action: mac ? "下载 DMG" : "前往 GitHub 下载" },
    { icon: Smartphone, name: "iPhone", detail: ios ? `${ios.version} · iOS 17 及以上` : "iOS 17 及以上", note: ios?.appStoreUrl && ios?.testFlightUrl ? "非中国大陆区可通过 App Store 下载；中国大陆区请使用下方 TestFlight 链接" : ios?.appStoreUrl ? "通过 Apple App Store 安装和更新" : ios?.testFlightUrl ? "通过 Apple TestFlight 安装和更新预览版" : "侧载 IPA，需自行签名安装", href: ios?.appStoreUrl ?? ios?.testFlightUrl ?? ios?.url ?? links.releases, action: ios?.appStoreUrl ? "App Store 下载" : ios?.testFlightUrl ? "加入 TestFlight" : ios ? "下载 IPA" : "前往 GitHub 下载" },
    { icon: Globe, name: "网页版", detail: "浏览器直接使用", note: "对话和管理助手，无需安装", href: "#login", action: "立即登录" },
  ];
}
export function latestClientRelease({ windows, android, mac, ios }: ClientDownloads) {
  return [windows, android, mac, ios]
    .filter((client) => client !== undefined)
    .sort((a, b) => (Date.parse(b.publishedAt) || 0) - (Date.parse(a.publishedAt) || 0))[0];
}

function releaseNote(published?: string) {
  const date = published ? new Date(published).toLocaleDateString("zh-CN", { year: "numeric", month: "long", day: "numeric" }) : "";
  return `${date ? `最新预览版发布于 ${date}。` : "安装包发布在 GitHub。"}Windows 包尚无发布者签名，Android 包为测试签名。`;
}

const steps = [
  { title: "注册账号", text: "使用邀请码注册 NexorAI 账号，邀请码由服务运营方提供。" },
  { title: "连接模型", text: "在「设置 → 模型」填写服务地址和 API Key，获取模型列表。" },
  { title: "创建助手", text: "点击左上角「＋」，给助手起名字、写好职责，然后交给它第一件事。" },
];

function external(href: string) { return href.startsWith("http") ? { target: "_blank", rel: "noopener noreferrer" } : {}; }
/** Login lives in the hero; every "登录" link brings it into view and puts the cursor in the email field. */
function toLogin(event: MouseEvent) {
  const card = document.getElementById("login"), email = card?.querySelector<HTMLInputElement>('input[name="email"]');
  if (!card) return;
  event.preventDefault();
  card.scrollIntoView({ behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth", block: "center" });
  email?.focus({ preventScroll: true });
}

function ProductFeatures() {
  return <section id="features" className="home-modes" aria-label="功能">
    {modes.map(({ name, role, example, image, alt, features }) =>
      <article className="home-mode" data-mode={name} key={name}>
        <div className="home-preview">
          <h2>{name}<span>{role}</span></h2>
          <p>{example}</p>
          <img src={image} alt={alt} width={608} height={340} loading="lazy"/>
        </div>
        <ul className="home-features">
          {features.map(({ icon: Icon, title, text }) =>
            <li key={title}>
              <Icon size={19} aria-hidden="true"/>
              <div><h3>{title}</h3><p>{text}</p></div>
            </li>)}
        </ul>
      </article>)}
  </section>;
}

export function HomePage({ login, signedIn = false }: { login: ReactNode; signedIn?: boolean }) {
  const downloads = useClientDownloads();
  const publishedClient = latestClientRelease(downloads);
  return <div className="home">
    <a className="home-skip" href="#top">跳到正文</a>
    <header className="home-nav">
      <a className="home-logo" href="#top" aria-label="NexBot 首页"><BrandMark size={34}/><strong>NexBot</strong></a>
      <nav aria-label="主导航"><a href="#features">功能</a><a href="#platforms">下载</a><a href="#start">上手</a></nav>
      <div className="home-nav-actions">{signedIn ? <a className="home-button is-dark" href="#workspace">进入工作台</a> : <><a href="#login" onClick={toLogin}>登录</a><a className="home-button is-dark" href={registerUrl} {...external(registerUrl)}>注册</a></>}</div>
    </header>
    <main id="top" tabIndex={-1}>
      <section className="home-hero">
        <div className="home-hero-copy">
          <h1>
            <span>日常交给 <span aria-hidden="true"><BrandMark size={68}/></span>NexBot</span>
            <span>编程交给 <span aria-hidden="true"><BrandMark size={68} agent/></span>NexAgent</span>
          </h1>
          <p className="home-lede">让 AI 助手整理文件、跟进待办。离开电脑，也能在手机上继续 Claude Code 和 Codex 会话。</p>
          <div className="home-cta">
            <a className="home-button is-dark" href="#platforms"><Download size={17}/>下载客户端</a>
            {!signedIn && <a className="home-link" href={registerUrl} {...external(registerUrl)}>注册账号<ArrowUpRight size={16}/></a>}
          </div>
        </div>
        <div id="login" className="home-login login-screen">{login}</div>
      </section>
      <ProductFeatures/>
      <section id="platforms" className="home-section">
        <h2>下载客户端</h2>
        <p>{releaseNote(publishedClient?.publishedAt)}</p>
        <div className="home-platforms">
          {platforms(downloads).map(({ icon: Icon, name, detail, note, href, action }) =>
            <a key={name} href={signedIn && href === "#login" ? "#workspace" : href} {...external(href)} onClick={!signedIn && href === "#login" ? toLogin : undefined}>
              <Icon size={21} aria-hidden="true"/><strong>{name}</strong>
              <span>{detail}</span><small>{note}</small>
              <b>{signedIn && href === "#login" ? "进入工作台" : action}<ArrowRight size={15}/></b>
            </a>)}
        </div>
        <div className="home-releases">
          {downloads.ios?.appStoreUrl && downloads.ios?.testFlightUrl && <a href={downloads.ios.testFlightUrl} {...external(downloads.ios.testFlightUrl)}>iPhone 中国大陆区 TestFlight 下载</a>}
          <a href={publishedClient?.tag ? `${links.releases}/tag/${encodeURIComponent(publishedClient.tag)}` : links.releases} {...external(repo)}>{publishedClient?.version ? `${publishedClient.version} 预览版发布说明` : "客户端发布说明"}</a>
          <a href={links.releases} {...external(links.releases)}>查看全部版本与校验文件</a>
        </div>
      </section>
      <section id="start" className="home-section home-start">
        <h2>三步开始使用 NexBot</h2>
        <ol className="home-steps">
          {steps.map(({ title, text }, index) =>
            <li key={title}>
              <span aria-hidden="true">{index + 1}</span>
              <div><h3>{title}</h3><p>{text}</p></div>
            </li>)}
        </ol>
        <div className="home-cta">
          <a className="home-button is-primary" href={signedIn ? "#workspace" : "#login"} onClick={signedIn ? undefined : toLogin}>{signedIn ? "进入工作台" : "登录网页版"}<ArrowRight size={16}/></a>
          {!signedIn && <a className="home-link" href={registerUrl} {...external(registerUrl)}>注册账号<ArrowUpRight size={16}/></a>}
        </div>
      </section>
    </main>
    <footer className="home-footer"><span><BrandMark size={20}/>NexBot · NexorAI</span><nav><a href={links.releases} {...external(links.releases)}>版本发布</a><a href={registerUrl} {...external(registerUrl)}>注册</a><a href={repo} {...external(repo)}>GitHub</a></nav></footer>
  </div>;
}
