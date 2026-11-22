import { defineModel, f, unique } from "@znova/sdk";

// What users change about themselves, kept apart from base:user: a self-service rule on the principal
// model would let a user give themselves roles (decisions 7.1).
export const UserPreference = defineModel(
  "base:user_preference",
  {
    label: "User preference",
    help: "How one user arranged their workspace",
    fields: {
      user: f.ref({
        help: "User the preferences belong to; the creating user when left empty",
        target: "base:user",
        required: true,
        onDelete: "cascade",
        defaultFunction: "currentUser",
      }),
      language: f.ref({ help: "Language the interface is shown in for this user; English when empty", target: "base:language" }),
      dock: f.json({ help: "Apps pinned to the dock, in order", pii: false }),
      widgets: f.json({ help: "Widgets on the home screen and where they sit", pii: false }),
      windows: f.json({ help: "Open windows and tabs, with their size and position; tab titles may name records", pii: true }),
      panes: f.json({ help: "Docked pane layouts per view, which may name the records shown", pii: true }),
    },
  },
  { constraints: [unique("user_unique", ["user"], "This user already has preferences")] },
);
