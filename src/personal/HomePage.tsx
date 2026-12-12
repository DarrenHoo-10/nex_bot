import {
  ArrowRight, ArrowUpRight, CalendarClock, Download, Files, FolderSearch, GitBranch,
  Globe, Laptop, ListChecks, Network, Smartphone, X,
} from "lucide-react";
import { useEffect, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { BrandMark } from "./components/BrandMark";
import duo from "./assets/home-duo.webp";
import duoSmall from "./assets/home-duo-small.webp";
import commandKey from "./assets/home-command.webp";
import promptKey from "./assets/home-prompt.webp";
import bot from "./assets/home-bot.webp";
import agent from "./assets/home-agent.webp";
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
    name: "NexBot", portrait: bot, title: "日常交给个人助手。",
    image: todos, alt: "NexBot 日视图中正在进行的待办：整理本周工作计划",
    features: [
      { icon: ListChecks, title: "从对话安排待办", text: "把会议纪要整理成待办，交给助手跟进，完成后由你验收。" },
      { icon: Files, title: "处理电脑上的文件", text: "让助手读文档、运行命令，也能接入 Gmail 和 MCP 工具。" },
      { icon: CalendarClock, title: "让例行工作按时开始", text: "比如每周五整理一份周报。助手在后台执行，结果发回对话。" },
    ],
  },
  {
    name: "NexAgent", portrait: agent, title: "在手机上继续编程。",
    image: session, alt: "NexAgent 中的 Claude Code 会话：检查会话目录和消息发送",
    features: [
      { icon: FolderSearch, title: "找回电脑上的会话", text: "按项目查找 Claude Code、Codex、ZCode 和 Antigravity CLI 会话。" },
      { icon: GitBranch, title: "在独立分支上改代码", text: "新会话可单独创建 Git 工作树，也能从网页打开远程终端。" },
      { icon: Network, title: "让多个 Agent 分工", text: "在主会话里看进度，随时用手机回答提问、处理审批。" },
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

function HeroArt() {
  return <div className="home-art" aria-hidden="true">
    <img className="home-command" src={commandKey} width={326} height={296} alt=""/>
    <img className="home-duo" src={duo} srcSet={`${duoSmall} 800w, ${duo} 1520w`}
      sizes="(max-width: 767px) 80vw, (max-width: 1440px) 48vw, 720px"
      width={1520} height={1484} fetchPriority="high" alt=""/>
    <img className="home-prompt" src={promptKey} width={410} height={378} alt=""/>
  </div>;
}

function ProductFeatures() {
  const [mode, setMode] = useState(modes[0]);
  return <section id="features" className="home-showcase" data-mode={mode.name} aria-label="功能">
    <div className="home-width home-stage">
      <div className="home-switch" role="group" aria-label="切换产品介绍">
        {modes.map(item => <button type="button" key={item.name} onClick={() => setMode(item)}
          aria-pressed={mode === item} aria-controls="home-description">
          <span aria-hidden="true"><BrandMark size={25} agent={item.name === "NexAgent"}/></span>{item.name}
        </button>)}
      </div>
      <div id="home-description" aria-live="polite" aria-atomic="true">
        <h2>{mode.title}</h2>
        <ul className="home-features">
          {mode.features.map(({ icon: Icon, title, text }) => <li key={title}>
            <Icon size={22} aria-hidden="true"/>
            <div><h3>{title}</h3><p>{text}</p></div>
          </li>)}
        </ul>
      </div>
      <figure className="home-scene" key={mode.name}>
        <img className="home-portrait" src={mode.portrait} alt="" width={560} height={448} loading="lazy"/>
        <img className="home-screen" src={mode.image} alt={mode.alt} width={608} height={340} loading="lazy"/>
      </figure>
    </div>
  </section>;
}

function showLogin(dialog: HTMLDialogElement) {
  if (!dialog.open) dialog.showModal();
  dialog.querySelector<HTMLInputElement>('input[name="email"]')?.focus({ preventScroll: true });
}

type HomePageProps = { login: ReactNode; signedIn?: false } | { login?: never; signedIn: true };

export function HomePage({ login, signedIn = false }: HomePageProps) {
  const downloads = useClientDownloads();
  const publishedClient = latestClientRelease(downloads);
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const node = dialog.current;
    if (!node) return;
    const sync = () => {
      if (location.hash === "#login") showLogin(node);
      else if (node.open) node.close();
    };
    // The gate can send a signed-in visitor back here with a session-expired error.
    if (node.querySelector('[role="alert"]')) showLogin(node);
    else sync();
    window.addEventListener("hashchange", sync);
    return () => window.removeEventListener("hashchange", sync);
  }, [signedIn]);
  function toLogin(event: MouseEvent) {
    if (!dialog.current || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    showLogin(dialog.current);
  }
  const webLink = signedIn ? { href: "#workspace" } : { href: "#login", onClick: toLogin, "aria-haspopup": "dialog" as const };
  return <div className="home">
    <a className="home-skip" href="#top">跳到正文</a>
    <header className="home-nav">
      <div className="home-width home-bar">
        <a className="home-logo" href="#top" aria-label="NexBot 首页"><BrandMark size={44}/><strong>NexBot</strong></a>
        <nav aria-label="主导航"><a href="#features">功能</a><a href="#platforms">下载</a><a href="#start">上手</a></nav>
        <div className="home-nav-actions">
          {signedIn ? <a className="home-button" {...webLink}>进入工作台<ArrowUpRight size={16}/></a> : <>
            <a {...webLink}>登录</a>
            <a className="home-button" href={registerUrl} {...external(registerUrl)}>注册</a>
          </>}
        </div>
      </div>
    </header>
    <main id="top" tabIndex={-1}>
      <section className="home-hero">
        <div className="home-width home-poster">
          <div className="home-copy">
            <h1>电脑留下，<span>AI 跟你走。</span></h1>
            <div className="home-cta">
              <a className="home-button" href="#platforms"><Download size={19}/>下载客户端</a>
              <a className="home-link" {...webLink}>{signedIn ? "进入工作台" : "登录网页版"}</a>
            </div>
          </div>
          <HeroArt/>
        </div>
      </section>
      <ProductFeatures/>
      <section id="platforms" className="home-width home-downloads">
        <div>
          <h2>下载客户端</h2>
          <p>{releaseNote(publishedClient?.publishedAt)}</p>
        </div>
        <div className="home-platforms">
          {platforms(downloads).map(({ icon: Icon, name, detail, note, href, action }) =>
            <a key={name} {...(href === "#login" ? webLink : { href, ...external(href) })}>
              <Icon size={25} aria-hidden="true"/>
              <span><strong>{name}</strong><span>{detail}</span><small>{note}</small></span>
              <b>{signedIn && href === "#login" ? "进入工作台" : action}<ArrowUpRight size={17}/></b>
            </a>)}
        </div>
        <div className="home-releases">
          {downloads.ios?.appStoreUrl && downloads.ios?.testFlightUrl && <a href={downloads.ios.testFlightUrl} {...external(downloads.ios.testFlightUrl)}>iPhone 中国大陆区 TestFlight 下载</a>}
          <a href={publishedClient?.tag ? `${links.releases}/tag/${encodeURIComponent(publishedClient.tag)}` : links.releases} {...external(repo)}>{publishedClient?.version ? `${publishedClient.version} 预览版发布说明` : "客户端发布说明"}</a>
          <a href={links.releases} {...external(links.releases)}>查看全部版本与校验文件</a>
        </div>
      </section>
      <section id="start" className="home-start">
        <div className="home-width home-guide">
          <h2>创建第一个助手</h2>
          <ol className="home-steps">
            {steps.map(({ title, text }, index) =>
              <li key={title}>
                <span aria-hidden="true">{index + 1}</span>
                <div><h3>{title}</h3><p>{text}</p></div>
              </li>)}
          </ol>
          <a className="home-button" {...webLink}>{signedIn ? "进入工作台" : "登录网页版"}<ArrowRight size={18}/></a>
        </div>
      </section>
    </main>
    <footer className="home-width home-footer">
      <span><BrandMark size={26}/>NexBot · NexorAI</span>
      <nav aria-label="其他链接"><a href={links.releases} {...external(links.releases)}>版本发布</a><a href={registerUrl} {...external(registerUrl)}>注册</a><a href={repo} {...external(repo)}>GitHub</a></nav>
    </footer>
    {!signedIn && <dialog id="login" className="home-auth" ref={dialog} aria-label="登录 NexBot"
      onClick={event => { if (event.target === event.currentTarget) event.currentTarget.close(); }}
      onClose={() => { if (location.hash === "#login") history.replaceState(history.state, "", "#home"); }}>
      <div className="home-login login-screen">{login}</div>
      <button type="button" className="home-close" aria-label="关闭登录" onClick={() => dialog.current?.close()}><X size={20}/></button>
    </dialog>}
  </div>;
}
