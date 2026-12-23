// A parser that never answers and floods stderr, for shadow.test.ts: the build stops it at its bound and
// names the last stage it marked (`shadow.ts` STAGE_MARK), which is not kept with the rest of stderr.
import { spawn } from "node:child_process";
import process from "node:process";

// A grandchild in the same group, like the compiler the real parser starts.
const grandchild = spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { env: {}, stdio: ["pipe", "pipe", "pipe"] });
process.stderr.write(`zn-check-stage 1500 read the request\n${String(grandchild.pid)}\n${"e".repeat(1024 * 1024)}`);
// Never answers: stdin is never read and the process waits on its grandchild.
grandchild.on("close", () => process.exit(0));
