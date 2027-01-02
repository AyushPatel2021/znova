// Privacy declarations (decisions 7.11 part 1): `.pii({ sensitive, lookup, erase, ai })`, `.subject()`,
// `person` and `retention` record what `zn check` reads, and refuse at build what it would refuse
// (ZN-E260 to ZN-E268), as ZN-M047. The manifests the examples build carry every key
// (`crates/zn-engine/tests/contract.rs` reads them back).

import assert from "node:assert/strict";
import { test } from "node:test";

import { f, model } from "../src/index.ts";

const HEAD = { label: "Contact", help: "A person" } as const;
const NAME = f.string("Name").help("Full name").pii({ ai: true });

test("pii options record sealing, the hash, the erase value and AI use", () => {
  const m = model("t:contact", {
    ...HEAD,
    person: true,
    fields: {
      name: NAME,
      tax: f.string("Tax number").help("National tax number").pii({ sensitive: true, lookup: true }).max(40),
      born: f.date("Born").help("Birthday").pii({ sensitive: true, erase: "1900-01-01" }),
      phone: f.phone("Phone").help("Main phone").pii({ erase: "+10000000000" }),
      plain: f.text("Plain").help("Was personal").pii({ ai: true }).pii(false),
      referrer: f.ref("t:contact", "Referrer").help("Another contact").subject("retain", "The referrer keeps their record"),
      manager: f.ref("t:contact", "Manager").help("Their manager").subject("anonymise"),
      closed: f.date("Closed").help("When the contact ended").pii(false),
    },
    retention: { field: "closed", after: 365, action: "anonymise", min: 30 },
  });
  assert.deepEqual(
    { pii: m.fields["tax"]?.pii, sensitive: m.fields["tax"]?.sensitive, lookup: m.fields["tax"]?.lookup, ai: m.fields["tax"]?.ai },
    { pii: true, sensitive: true, lookup: true, ai: undefined },
  );
  assert.equal(m.fields["name"]?.ai, true);
  assert.equal(m.fields["born"]?.erase, "1900-01-01");
  assert.equal(m.fields["born"]?.lookup, undefined);
  assert.equal(m.fields["phone"]?.erase, "+10000000000");
  assert.deepEqual([m.fields["plain"]?.pii, m.fields["plain"]?.ai], [false, undefined], "a later pii(false) clears the options");
  assert.deepEqual(m.fields["referrer"]?.subject, { retain: "The referrer keeps their record" });
  assert.equal(m.fields["manager"]?.subject, "anonymise");
  assert.equal(m.options.person, true);
  assert.deepEqual(m.options.retention, { field: "closed", after: 365, action: "anonymise", min: 30 });
});

test("pii options refuse what zn check would", () => {
  const field = (chain: unknown): unknown => model("t:contact", { ...HEAD, fields: { name: NAME, other: chain as never } });
  const refused: [() => unknown, RegExp][] = [
    [() => field(f.file("Photo").help("Portrait").pii({ sensitive: true } as never)), /ZN-M047: a file field cannot be sensitive \(zn check ZN-E260\)/],
    [() => field(f.string("Key").help("A key").pii({ sensitive: true }).secret()), /ZN-M047: a secret field cannot also be sensitive \(zn check ZN-E260\)/],
    [() => field(f.string("Key").help("A key").pii({ sensitive: true }).index()), /ZN-M047: a sensitive field cannot be indexed \(zn check ZN-E262\)/],
    [() => field(f.date("Day").help("A day").pii({ sensitive: true, lookup: true } as never)), /ZN-M047: a date field cannot have lookup[^]*ZN-E261/],
    [() => field(f.email("Mail").help("Mail").pii({ lookup: true } as never)), /ZN-M047: lookup is for sensitive fields \(zn check ZN-E261\)/],
    [() => field(f.text("Note").help("A note").pii({ sensitive: true, ai: true } as never)), /ZN-M047: a sensitive or secret field never reaches an AI path \(zn check ZN-E268\)/],
    [() => field(f.int("Count").help("How many").pii({ erase: "x" } as never)), /ZN-M047: erase value "x" does not fit a field of kind int \(zn check ZN-E266\)/],
    [() => field(f.ref("t:contact", "Referrer").help("A referrer").pii({ erase: 1 } as never)), /ZN-M047: a ref field has no erase value[^]*ZN-E266/],
    [() => field(f.ref("t:contact", "Parent").help("A parent").onDelete("cascade").subject("retain", "Kept")), /ZN-M047: a cascade ref's records are deleted with the record it points at[^]*ZN-E264/],
    [() => field(f.ref("t:contact", "Parent").help("A parent").subject("anonymise").onDelete("cascade")), /ZN-M047: a cascade ref's records[^]*ZN-E264/],
  ];
  for (const [define, message] of refused) assert.throws(define, message);
});

test("subject is for refs, takes a reason only to retain, and one of three fates", () => {
  const field = (chain: unknown): unknown => model("t:contact", { ...HEAD, fields: { name: NAME, other: chain as never } });
  const text = f.string("Name").help("A name").pii(false) as unknown as { subject(fate: string): unknown };
  assert.throws(() => field(text.subject("delete")), /ZN-M047: \.subject\(\) is for ref fields, not string/);
  assert.throws(() => field(f.ref("t:contact", "Referrer").help("A referrer").subject("retain", " ")), /the reason a retained record is kept must be a non-empty string/);
  assert.throws(() => field(f.ref("t:contact", "Referrer").help("A referrer").subject("keep" as never)), /ZN-M047: \.subject\("keep"\) is not a subject/);
  const bound = f.ref("t:contact", "Referrer").help("A referrer");
  assert.throws(() => (bound.subject as (fate: string, reason?: string) => unknown).call(bound, "delete", "why"), /ZN-M047: \.subject\("delete"\) takes no reason/);
});

test("person and retention refuse what zn check would", () => {
  const fields = { name: NAME, closed: f.date("Closed").help("When it ended").pii(false) };
  const retention = (r: unknown): unknown => model("t:contact", { ...HEAD, fields, retention: r as never });
  const refused: [() => unknown, RegExp][] = [
    [() => retention({ field: "name", after: 30, action: "delete" }), /retention of t:contact counts from "name", which is not a date or datetime field \(zn check ZN-E267\)/],
    [() => retention({ field: "closed", after: 0, action: "delete" }), /retention after of t:contact must be a whole number of days from 1 to 1000000, got 0/],
    [() => retention({ field: "closed", after: 1_000_001, action: "delete" }), /retention after of t:contact must be a whole number of days from 1 to 1000000, got 1000001 \(zn check ZN-E267\)/],
    [() => retention({ field: "closed", after: 1_000_000, action: "delete", min: 1_000_001 }), /retention min of t:contact must be a whole number of days from 1 to 1000000/],
    [() => retention({ field: "closed", after: 30, action: "delete", min: 31 }), /retention min of t:contact \(31 days\) is longer than after \(30 days\)/],
    [() => retention({ field: "closed", after: 30, action: "keep" }), /retention action of t:contact is "keep"/],
    [() => retention({ field: "closed", after: 30, action: "delete", days: 1 }), /ZN-M295: model t:contact\.retention has an unknown option "days"/],
    [() => model("t:contact", { ...HEAD, fields, person: "yes" as never }), /person of t:contact must be true or false/],
  ];
  for (const [define, message] of refused) assert.throws(define, message);
  const longest = model("t:contact", { ...HEAD, fields, retention: { field: "closed", after: 1_000_000, action: "delete", min: 1_000_000 } });
  assert.deepEqual(longest.options.retention, { field: "closed", after: 1_000_000, action: "delete", min: 1_000_000 });
  const cascade = model("t:contact", {
    ...HEAD,
    fields: {
      name: NAME,
      parent: f.ref("t:contact", "Parent").help("A parent").onDelete("cascade").subject("delete"),
      group: f.ref("t:contact", "Group").help("A group").onDelete("cascade"),
    },
  });
  assert.equal(cascade.fields["parent"]?.subject, "delete");
  assert.equal(cascade.fields["group"]?.subject, undefined);
  const sealed = { name: NAME, closed: f.date("Closed").help("When it ended").pii({ sensitive: true }) };
  assert.throws(() => model("t:contact", { ...HEAD, fields: sealed, retention: { field: "closed", after: 30, action: "delete" } }), /which is sensitive or not stored \(zn check ZN-E267\)/);
});
