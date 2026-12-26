// Supervisor fault injection. No model, network or inherited credentials.
import { spawn } from "node:child_process";
import { Pipe } from "../protocol.ts";

const mode = process.argv[2];
if (process.env.CORE_RUST_TEST_DATABASE_URL || process.env.PATH || process.env.USERPROFILE !== process.cwd()) process.exit(2);
const pipe = new Pipe();
pipe.onStart = () => {
  if (mode === "gap") {
    const bad = Buffer.from(JSON.stringify({ v: 1, run: pipe.run, generation: pipe.generation, seq: 3, type: "Failure", payload: { code: "internal" } }));
    const header = Buffer.alloc(4);
    header.writeUInt32BE(bad.length);
    process.stdout.write(Buffer.concat([header, bad]));
  } else if (mode === "hang") {
    process.stderr.write("x".repeat(128 * 1024));
    const child = spawn(process.execPath, ["-e", "setInterval(()=>{}, 1000)"], { stdio: "ignore" });
    pipe.send("TextDelta", { offset: 0, text: String(child.pid) });
    setInterval(() => {}, 1000);
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5000);
  } else if (mode === "exit") {
    process.exit(3);
  } else if (mode === "hold") {
    pipe.send("TextDelta", { offset: 0, text: "ready" });
    setInterval(() => {}, 1000);
  }
};
await pipe.listen("fixture");
