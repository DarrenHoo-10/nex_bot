import { useEffect, useId, useRef, useState } from "react";
import { ChevronUp, LogOut, Moon, Settings, Sun } from "lucide-react";

interface WorkspaceAccountProps {
  userName: string;
  connected: boolean;
  dark: boolean;
  settingsSelected: boolean;
  onSettings(): void;
  onTheme(): void;
  onLogout(): void;
}

export function WorkspaceAccount(props: WorkspaceAccountProps) {
  const [accountOpen, setAccountOpen] = useState(false);
  const accountRoot = useRef<HTMLElement>(null);
  const accountButton = useRef<HTMLButtonElement>(null);
  const menuId = useId();
  const dismissAccount = () => { setAccountOpen(false); accountButton.current?.focus(); };
  const accountAction = (action: () => void) => { dismissAccount(); action(); };
  useEffect(() => {
    if (!accountOpen) return;
    accountRoot.current?.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus();
    const outside = (event: PointerEvent) => { if (!accountRoot.current?.contains(event.target as Node)) setAccountOpen(false); };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [accountOpen]);
  return (
    <footer className="workspace-account" ref={accountRoot} onBlur={(event) => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setAccountOpen(false); }} onKeyDown={(event) => {
      if (event.key === "Escape" && accountOpen) { event.preventDefault(); event.stopPropagation(); dismissAccount(); }
    }}>
      {accountOpen && <div className="account-menu" id={menuId} role="menu" aria-label="账号菜单" onKeyDown={(event) => {
        if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
        event.preventDefault();
        const items = [...event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
        const current = items.indexOf(document.activeElement as HTMLButtonElement);
        const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1 : (current + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
        items[next]?.focus();
      }}>
        <button type="button" role="menuitem" className={props.settingsSelected ? "is-selected" : ""} onClick={() => accountAction(props.onSettings)}><Settings size={18}/><span>设置</span></button>
        <button type="button" role="menuitem" onClick={() => accountAction(props.onTheme)}>{props.dark ? <Sun size={18}/> : <Moon size={18}/>}<span>{props.dark ? "切换浅色模式" : "切换深色模式"}</span></button>
        <div className="account-menu-divider" role="separator"/>
        <button type="button" role="menuitem" onClick={() => accountAction(props.onLogout)}><LogOut size={18}/><span>退出当前账号</span></button>
      </div>}
      <button type="button" ref={accountButton} className="workspace-account-name" aria-label={`${props.userName}，账号菜单`} aria-haspopup="menu" aria-expanded={accountOpen} aria-controls={accountOpen ? menuId : undefined} onClick={() => setAccountOpen((value) => !value)} onKeyDown={(event) => { if (event.key === "ArrowDown" || event.key === "ArrowUp") { event.preventDefault(); setAccountOpen(true); } }}><span className="account-avatar" aria-hidden="true">{Array.from(props.userName.trim())[0] || "?"}<i className={props.connected ? "online" : "offline"}/></span><span className="workspace-account-copy"><strong>{props.userName}</strong>{!props.connected && <small>正在重新连接…</small>}</span><ChevronUp className="account-menu-chevron" size={16}/></button>
    </footer>
  );
}
