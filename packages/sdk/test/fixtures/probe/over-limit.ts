// A report one character over PROBE_OUTPUT_BYTES: refused.
import { answer, PROBE_OUTPUT_BYTES, report } from "./report.ts";

answer(report(PROBE_OUTPUT_BYTES + 1));
