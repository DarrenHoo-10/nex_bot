// HTTP timeouts include the device operation, Core's grace period and transit time.
// Some routes run several operations sequentially before returning a receipt.
export function cliRequestTimeoutMs(path) {
  const route = path.split("?", 1)[0];
  switch (route) {
    case "/harnesses/install":
    case "/harnesses/upgrade": return 330_000; // 5 min installer
    case "/uploads/complete": return 210_000; // prefix, legacy full read and device dispatch
    case "/sessions/switch-account": return 180_000; // up to eight history pages + stop
    case "/send": return 150_000; // stop / start or resume / send
    case "/sessions/delete":
    case "/sessions/archive":
    case "/sessions/restore":
    case "/file/raw":
    case "/attach":
    case "/images": return 120_000;
    case "/regenerate":
    case "/steer-waiting":
    case "/queue/steer":
    case "/sessions/materialize-handoff":
    case "/dirs": // includes waking a sleeping computer (up to 60s) and waiting for its initial sync
    case "/start":
    case "/continue": return 90_000;
    case "/translate": return 60_000;
    case "/accounts/probe":
    case "/models":
    case "/file":
    case "/file/site": return 45_000;
    case "/interrupt":
    case "/answer": return 25_000;
    case "/queue": return 15_000;
    case "/send-receipt": return 5_000;
    default: return 30_000;
  }
}
