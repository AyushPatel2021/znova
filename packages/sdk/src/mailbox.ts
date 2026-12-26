// `mailboxes.ts`: the module's inbound handlers (decisions 4 "Mail definitions"). An alias an administrator
// binds to a mailbox turns each accepted message into a record of the mailbox's model, and later replies
// on that record's thread into updates:
//
//   export const Support = mailbox("desk:support", {
//     label: "Support inbox", help: "Turns mail into tickets.",
//     model: "desk:ticket", role: "intake", accept: "anyone",
//     create: "ticketFromMail", reply: "ticketReply", acknowledge: "desk:ticket_received",
//     writes: ["title", "description", "contact"],
//   });
//
// The functions are exports of a model or lib file, run once per message in the sandbox as `role` (a
// role run, never a user's rights), with an `InboundMail` that is data only; what they write is limited to
// `writes` and applied through the write path. They cannot send mail: `acknowledge` is sent by the
// framework, at most once a day per sender and never to an automatic message.

import { BLANK, CODES, DefinitionError, FUNCTION_NAME, MODEL_ID, SNAKE } from "./errors.ts";
import { requireMailId, roleId } from "./mail.ts";
import type { MailAccept, MailboxJson } from "./manifest.ts";
import { plainCopy, sealed } from "./snapshot.ts";

export interface MailboxDef {
  readonly label: string;
  /** What the mailbox is for, for administrators, docs and AI tools. */
  readonly help: string;
  /** The model the mailbox creates records of. */
  readonly model: string;
  /** The role its functions run as (`intake` is this module's, `desk:intake` another's). */
  readonly role: string;
  /** Which senders an alias bound to it accepts by default: `anyone`, `known` or `aligned`. */
  readonly accept?: MailAccept;
  /** The exported function for a new conversation. */
  readonly create: string;
  /** The exported function for a reply on one of the model's threads. */
  readonly reply?: string;
  /** A transactional mail on `model` sent to the sender once a day at most. */
  readonly acknowledge?: string;
  /** The fields of `model` the functions may set. */
  readonly writes: readonly string[];
}

export interface Mailbox {
  readonly kind: "mailbox";
  readonly json: MailboxJson;
}

/** What a mailbox function receives: the message, data only. Text fields are written by outsiders. */
export interface InboundMail {
  readonly subject: string;
  /** The plain text body. */
  readonly text: string;
  /** The HTML body after sanitising; empty when the message had none. */
  readonly html: string;
  readonly author: {
    readonly address: string;
    readonly name: string;
    /** The contact the sender matched, as an id; absent when none did. */
    readonly contact?: string;
  };
  readonly to: readonly string[];
  readonly cc: readonly string[];
  /** The `+tag` of the alias address it arrived on, without the `+`; empty when there was none. */
  readonly tag: string;
  /** The message's date, epoch milliseconds (UTC). */
  readonly date: number;
  readonly files: readonly { readonly file: string; readonly name: string; readonly mime: string; readonly size: number; readonly inline: boolean }[];
  readonly auth: { readonly aligned: boolean };
  /** An auto-reply, a list or a bounce: never answered, never creates a record. */
  readonly automatic: boolean;
}

/** What a mailbox function may do: create the record (`create`) or update the thread's record (`reply`). */
export interface MailboxCtx {
  /** Epoch milliseconds (UTC) when the message is routed. */
  readonly now: number;
  /** Create the record of the mailbox's model; `values` only of fields in `writes`. */
  create(model: string, values: Readonly<Record<string, unknown>>): void;
  /** In `reply`: update the thread's record; `values` only of fields in `writes`. */
  update(values: Readonly<Record<string, unknown>>): void;
}

const KEYS = new Set(["label", "help", "model", "role", "accept", "create", "reply", "acknowledge", "writes"]);
const ACCEPT: readonly MailAccept[] = ["anyone", "known", "aligned"];

function bad(what: string, why: string, fix?: string): never {
  throw new DefinitionError(`${what}: ${why}`, fix, CODES.mailbox);
}

/** An inbound handler of the module; `mailboxes.ts` exports each one. */
export function mailbox(id: string, input: MailboxDef): Mailbox {
  const def = plainCopy(input, `mailbox ${String(id)}`) as MailboxDef;
  requireMailId("mailbox", id, CODES.mailbox);
  const what = `mailbox ${id}`;
  const module = id.slice(0, id.indexOf(":"));
  for (const key of Object.keys(def)) if (!KEYS.has(key)) bad(what, `unknown option ${JSON.stringify(key)}`, `use only ${[...KEYS].join(", ")}`);
  for (const key of ["label", "help"] as const) {
    if (typeof def[key] !== "string" || BLANK.test(def[key])) bad(what, `${key} must be a non-empty string`);
  }
  if (typeof def.model !== "string" || !MODEL_ID.test(def.model)) bad(what, `model ${JSON.stringify(def.model)} is not a model id`, 'write it as "<module>:<entity>"');
  const role = roleId(module, def.role, `${what}: role`, CODES.mailbox);
  if (def.accept !== undefined && !ACCEPT.includes(def.accept)) bad(what, `accept ${JSON.stringify(def.accept)}`, `use one of ${ACCEPT.join(", ")}`);
  for (const key of ["create", "reply"] as const) {
    const name = def[key];
    if ((key === "create" || name !== undefined) && (typeof name !== "string" || !FUNCTION_NAME.test(name))) {
      bad(what, `${key} ${JSON.stringify(name)} is not a function name`, "name an exported function of a model or lib file");
    }
  }
  if (def.acknowledge !== undefined && (typeof def.acknowledge !== "string" || !MODEL_ID.test(def.acknowledge))) {
    bad(what, `acknowledge ${JSON.stringify(def.acknowledge)} is not a mail id`, 'name a transactional mail, e.g. "desk:ticket_received"');
  }
  if (!Array.isArray(def.writes) || def.writes.length === 0) bad(what, "writes must list the fields its functions set", "list the fields of the model it writes; nothing else can be set");
  const writes = [...new Set(def.writes)].sort();
  for (const name of writes) if (typeof name !== "string" || !SNAKE.test(name)) bad(what, `writes names ${JSON.stringify(name)}, which is not a field name`);
  return sealed(
    {
      kind: "mailbox",
      json: {
        id,
        label: def.label,
        help: def.help,
        model: def.model,
        role,
        ...(def.accept === undefined || def.accept === "anyone" ? {} : { accept: def.accept }),
        create: def.create,
        ...(def.reply === undefined ? {} : { reply: def.reply }),
        ...(def.acknowledge === undefined ? {} : { acknowledge: def.acknowledge }),
        writes,
      },
    },
    what,
  );
}
