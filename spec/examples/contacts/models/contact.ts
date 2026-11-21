import { check, cond, defineModel, f, or } from "@znova/sdk";

export const Contact = defineModel(
  "contacts:contact",
  {
    label: "Contact",
    help: "A person or an organisation",
    fields: {
      name: f.string({ help: "Full name or company name", pii: true, required: true, max: 200 }),
      kind: f.enum({ help: "Whether this is a person or an organisation", values: { person: "Person", organisation: "Organisation" }, default: "person" }),
      email: f.email({ help: "Main email address", pii: true, index: true }),
      phone: f.phone({ help: "Main phone number", pii: true }),
      website: f.url({ help: "Public website", pii: false }),
      notes: f.richText({ help: "Internal notes", pii: true }),
      birthday: f.date({ help: "Date of birth, for people", pii: true }),
      photo: f.file({ help: "Portrait or logo", pii: true, maxBytes: 5_000_000, mime: ["image/png", "image/jpeg"] }),
      company: f.ref({ help: "Company that owns the contact", target: "base:company" }),
      owner: f.ref({ help: "User responsible for the contact", target: "base:user", onDelete: "set_null" }),
      parent: f.ref({ label: "Works for", help: "Organisation this person works for", target: "contacts:contact", onDelete: "set_null" }),
      people: f.children({ help: "People who work for this organisation", target: "contacts:contact", inverse: "parent" }),
      tags: f.refMany({ help: "Labels for grouping contacts", target: "contacts:tag" }),
      extra: f.json({ help: "Data imported from other systems, kept as is", pii: true }),
    },
  },
  {
    display: "name",
    order: [{ field: "name" }],
    capabilities: { history: true, timeline: true, search: ["name", "email"], embed: ["name", "notes", "parent.name"], files: true },
    constraints: [check("person_birthday", or(cond("kind", "=", "person"), cond("birthday", "=", null)), "Only people have a birthday")],
  },
);
