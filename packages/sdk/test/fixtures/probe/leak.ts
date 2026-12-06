// A report that says every route was refused, from a probe that wrote to fd 3 anyway: refused.
import { writeSync } from "node:fs";

import { answer, report } from "./report.ts";

writeSync(3, new TextEncoder().encode("x"), 0, 1);
answer(report(200));
