import { reason } from "./failure.ts";
import { Pipe } from "./protocol.ts";
import { Bridge } from "./bridge.ts";
import { cancel, run, steer } from "./engine.ts";

const pipe = new Pipe();
let exiting = false;
function exit(code: number) {
  if (exiting) return;
  exiting = true;
  pipe.close();
  process.exitCode = code;
  process.stdin.destroy();
  process.stdout.end();
}

function fail() {
  if (exiting) return;
  try { pipe.fail("invalid_frame"); } finally { exit(1); }
}

pipe.onCancel = cancel;
pipe.onStart = (start, snapshot) => {
  const bridge = new Bridge(pipe, start, snapshot);
  const loaded = bridge.load(start);
  let queue = loaded.then(() => undefined, fail);
  pipe.onInput = input => {
    queue = queue.then(async () => {
      const value = await bridge.input(input);
      if (value) steer(value);
    }).catch(fail);
  };
  void loaded.then(async active => {
    if (active) await run(bridge);
    exit(0);
  }).catch(error => {
    try { pipe.fail(reason(error)); } finally { exit(1); }
  });
};
void pipe.listen("pi").then(() => exit(0), fail);
// Static imports (including the SDK) have completed. Keep stdout exclusively
// runner/v1 and wait for Core's Hello before creating any per-run state.
if (process.env.CORE_PI_PRELOAD === "1") {
  delete process.env.CORE_PI_PRELOAD;
  process.stderr.write("\x1ePI_LOADED\x1e");
}
