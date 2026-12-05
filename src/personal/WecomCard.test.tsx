// @vitest-environment happy-dom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { wecomApi, type WecomAppView } from './api';
import { WecomCard } from './WecomCard';

it('preserves a stale draft and submits its original version until explicitly reloaded', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const host = document.createElement('div'), root = createRoot(host);
  const app: WecomAppView = { id: 'connector', wecomBotId: 'provider', name: '初始', botId: 'bot', botName: '助手', enabled: true,
    version: 1, connection: 'connected', error: null, ownerBound: true, bindCode: null, bindExpiresAt: null };
  const render = (current: WecomAppView) => act(async () => root.render(<WecomCard state={{ bots: [{ id: 'bot', name: '助手' }], wecom: { apps: [current] } }} refresh={async () => {}}/>));
  const click = (label: string) => act(async () => { [...host.querySelectorAll('button')].find(button => button.textContent === label)!.click(); });
  const field = (name: string) => host.querySelector<HTMLInputElement>(`input[name="${name}"]`)!;
  const type = (name: string, value: string) => act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(field(name), value);
    field(name).dispatchEvent(new Event('input', { bubbles: true }));
  });
  const save = vi.spyOn(wecomApi, 'save').mockRejectedValue(new Error('连接器已变化'));
  try {
    await render(app); await click('编辑');
    await type('name', '我的草稿'); await type('secret', '草稿密钥');
    await render({ ...app, version: 2, name: '远端修改' });
    expect(host.textContent).toContain('配置已在其他位置更新');
    expect(field('name').value).toBe('我的草稿'); expect(field('secret').value).toBe('草稿密钥');
    const submit = () => act(async () => { host.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); });
    await submit(); expect(save).toHaveBeenLastCalledWith(expect.objectContaining({ version: 1, name: '我的草稿', secret: '草稿密钥' }));
    expect(field('name').value).toBe('我的草稿'); await click('重新加载');
    expect(field('name').value).toBe('远端修改'); expect(field('secret').value).toBe('');
    await submit(); expect(save).toHaveBeenLastCalledWith(expect.objectContaining({ version: 2, name: '远端修改' }));
  } finally { await act(async () => root.unmount()); vi.restoreAllMocks(); vi.unstubAllGlobals(); }
});
