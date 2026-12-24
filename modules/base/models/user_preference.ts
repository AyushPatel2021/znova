import { f, model } from "@znova/sdk";

import { layoutProblem } from "../lib/layout.ts";

// What users change about themselves, kept apart from base:user: a self-service rule on the principal
// model would let a user give themselves roles (decisions 7.1).
export const UserPreference = model("base:user_preference", {
  label: "User preference",
  help: "How one user arranged their workspace",

  fields: {
    user: f.ref("base:user", "User").help("User the preferences belong to; the creating user when left empty").required().onDelete("cascade"),
    language: f.ref("base:language", "Language").help("Language the interface is shown in for this user; English when empty"),
    dock: f.json("Dock").help("Apps pinned to the dock, in order").pii(false),
    widgets: f.json("Widgets").help("Widgets on the home screen and where they sit").pii(false),
    windows: f.json("Windows").help("Open windows and tabs, with their size and position; tab titles may name records").pii(),
    panes: f.json("Panes").help("Layout of each screen: list columns with their widths, sort, folded board columns, card rows or table per device; may name the records shown").pii(),
  },

  defaults: {
    /** New preferences belong to the user who creates them; a run as a role (a job) has no user to give. */
    user: {
      get(ctx) {
        if (ctx.user === null) throw new Error("preferences belong to a user: give user when a job creates them");
        return ctx.user;
      },
    },
  },

  checks: {
    user_unique: { unique: ["user"], message: "This user already has preferences" },
    /**
     * The layouts keep the layout store contract (`lib/layout.ts`, decisions 4.2 part 8): at most
     * DEVICES_PER_SCREEN device entries per screen, device keys within their bound, every entry in its
     * shape. Refused whole (ZN-H422), never cut.
     */
    panes_layout: { uses: (p) => [p.panes], test: (p) => layoutProblem(p.panes), field: "panes", message: "The layouts keep the layout store contract" },
  },

  access: {
    can: { user: "all" },
    rules: {
      /** Users see and change only their own preferences. */
      own_preferences: { roles: ["user"], ops: "all", where: (p, me) => p.user.is(me.user) },
    },
  },
});
