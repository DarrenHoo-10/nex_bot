import {
  ArrowDownToLine, ArrowUpRight, FolderOpen, FolderSearch, Globe,
  Laptop, MessagesSquare, Network, PanelsTopLeft, Smartphone, UsersRound, X,
} from "lucide-react";
import { useEffect, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { BrandMark } from "./components/BrandMark";
import { HomeCompanions, ShowcasePortrait } from "./components/HomeCompanions";
import assistantDemo from "./assets/home-assistant-demo.svg";
import agentDemo from "./assets/home-agent-demo.svg";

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
    name: "NexBot", title: "你的 AI 个人助理。",
    image: assistantDemo, alt: "行程示例：个人助理整理杭州行程。在出差群里点名出行助手和会议助手讨论，由个人助理汇总出发时间和会前安排。",
    features: [
      { icon: MessagesSquare, title: "一句话理清行程", text: "连接 Gmail，把车票、会议邀请和酒店确认信整理成一份行程。" },
      { icon: UsersRound, title: "把助手拉进同一个群", text: "在群里 @ 助手，或发起「讨论一轮」，指定一位助手汇总建议。" },
      { icon: FolderOpen, title: "出门也能找文件", text: "用手机让助理在电脑上找到最新版方案，提炼出会前要点。" },
    ],
  },
  {
    name: "NexAgent", title: "在手机上继续编程。",
    image: agentDemo, alt: "协作示例：在订单中心新建会话，请 Claude Code 组织协作。Codex 汇总订单，Antigravity 核对退款，主会话收到汇报后交付销售周报。",
    features: [
      { icon: FolderSearch, title: "新建或接手会话", text: "选好电脑和项目，开始新任务，或继续上次没做完的工作。" },
      { icon: Network, title: "让多个 Agent 协作", text: "在对话里提出协作，让一个 Agent 汇总订单，另一个同时核对退款。" },
      { icon: PanelsTopLeft, title: "在主会话里跟进", text: "打开协作面板看各自的进度，完成后直接预览销售周报。" },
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

function external(href: string) { return href.startsWith("http") ? { target: "_blank", rel: "noopener noreferrer" } : {}; }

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
        <ShowcasePortrait agent={mode.name === "NexAgent"}/>
        <img className="home-screen" src={mode.image} alt={mode.alt} width={640} height={392} loading="lazy"/>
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
        <nav aria-label="主导航"><a href="#features">功能</a><a href="#platforms">下载</a></nav>
        <div className="home-nav-actions">
          {signedIn ? <a className="home-button" {...webLink}>进入工作台</a> : <>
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
            <h1 lang="en">Vibe Coding <span>Any Where</span></h1>
            <div className="home-cta">
              <a className="home-button" href="#platforms"><ArrowDownToLine size="1.25em" strokeWidth={2.4} aria-hidden="true"/>下载客户端</a>
              <a className="home-link" {...webLink}>{signedIn ? "进入工作台" : "登录网页版"}</a>
            </div>
          </div>
          <HomeCompanions/>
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
