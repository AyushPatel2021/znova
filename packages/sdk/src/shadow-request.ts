// How the check's parser (`shadow-parse.ts`) takes its request from the build (`shadow.ts`), and how it ends with it.
// The build writes one line of JSON (JSON writes no raw line break, so the first one ends the request) and keeps the
// parser's stdin open until it has its answer. So the end of stdin after the line means the build is gone, however it
// went: a SIGKILL runs no handler in the build, but the system closes its pipes. A file of its own, since the tests'
// stand-in parsers (`test/fixtures/shadow/`) read their request the same way.

import process from "node:process";

/**
 * The request: stdin up to its first line break, or all of it when it ends without one. The second is for the parser
 * run alone, by hand or by a test: such an input must not end in a line break, or its end stops the parser before it
 * answers. A build killed while it writes leaves half a request, which does not parse and starts no compiler; when only
 * the last line break is missing the request still parses, and that parser runs on to its answer or its own deadlines.
 *
 * After the line stdin is only watched, and its end or an error of it stops this process and what it started
 * ({@link stopGroup}). The watch never keeps the process alive, and it is an event like any other: a long synchronous
 * step (parsing one large file, say) ends first.
 */
export function readRequest(): Promise<string> {
  const { stdin } = process;
  const pieces: string[] = [];
  let whole = false;
  return new Promise((resolve, reject) => {
    stdin.setEncoding("utf8");
    // Listeners, never `for await`: leaving that loop destroys stdin, and its end would not be seen.
    stdin.on("data", (piece) => {
      if (whole) return;
      // Only the new piece is searched, so a request of many pieces is read in time linear in its size.
      const end = piece.indexOf("\n");
      pieces.push(end < 0 ? piece : piece.slice(0, end));
      if (end < 0) return;
      whole = true;
      stdin.unref?.();
      resolve(pieces.join(""));
    });
    stdin.on("end", () => {
      if (whole) stopGroup();
      else resolve(pieces.join(""));
    });
    stdin.on("error", (error) => {
      if (whole) stopGroup();
      else reject(error);
    });
  });
}

/**
 * Stop this process and every process of its group: the build starts the parser as the leader of one, which the
 * compiler it starts joins. A process that leads no group has none of its number to stop (a group never has the number
 * of a living process that does not lead it), so it only exits.
 */
function stopGroup(): void {
  try {
    process.kill(-process.pid, "SIGKILL");
  } catch {
    process.exit(1);
  }
}
