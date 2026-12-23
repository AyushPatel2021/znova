// A parser whose answer has exactly as many bytes as asked, mostly two-byte characters: each folder's one
// file holds the number. Alone the whole answer has that size; in a batch, each folder's part of it.
import process from "node:process";

type Files = readonly (readonly [string, string])[];

function sized(files: Files): { readonly found: readonly unknown[]; readonly pad: string } {
  const found = files.map(([name]) => [name, null]);
  const room = Number(files[0]?.[1]) - new TextEncoder().encode(JSON.stringify({ found, pad: "" })).length;
  return { found, pad: "é".repeat(Math.floor(room / 2)) + "a".repeat(room % 2) };
}

process.stdin.setEncoding("utf8");
let input = "";
for await (const chunk of process.stdin) input += chunk;
const request = JSON.parse(input) as { readonly files?: Files; readonly groups?: readonly Files[] };
process.stdout.write(JSON.stringify(request.groups === undefined ? sized(request.files ?? []) : { groups: request.groups.map(sized) }));
