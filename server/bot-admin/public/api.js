// Both sections use the user center cookie. Never persist credentials or data.
export async function adminRequest(path, { choice, signal } = {}) {
  const controller = new AbortController();
  const abort = () => controller.abort();
  if (signal?.aborted) abort();
  signal?.addEventListener("abort", abort, {once:true});
  const timer = setTimeout(abort, 15_000);
  try {
    const response = await fetch("/api/" + path, {
      method: choice ? "PUT" : "GET",
      credentials: "same-origin",
      cache: "no-store",
      redirect: "error",
      signal: controller.signal,
      headers: choice ? { "Content-Type": "application/json", "X-NexBot-Admin": "memory" } : {},
      body: choice ? JSON.stringify(choice) : undefined,
    });
    if (response.status === 401 || response.status === 403) {
      window.dispatchEvent(new Event("admin-access-ended"));
      window.location.replace("/");
      throw new Error("请重新登录");
    }
    if (!response.ok) {
      const error = new Error("请求失败");
      error.status = response.status;
      throw error;
    }
    if (choice) {
      if (response.status !== 204) throw new Error("未确认保存结果");
      return;
    }
    return await response.json();
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener("abort", abort);
  }
}
