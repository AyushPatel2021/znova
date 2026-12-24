# Design direction

What the client should be, and what the framework must provide for it. The screens themselves are designed and
tried out in the owner's design prototype (plain HTML, CSS and JavaScript, desktop and phone), a private folder
next to this repository and not part of it. This file is not a spec: it keeps the direction, the parts of the
prototype the backend depends on, and the needs that still wait for a decision. Decisions go to `decisions.md`
(section 4 for views and the client, 4.1 for screen parts and load priority); the client is built after the
backend milestone (`status.md`).

## The client today (as prototyped)

- **Home:** a wallpaper under translucent glass surfaces, a greeting with a clock, and a dock of pinned apps
  (pin, unpin, reorder per user). The top bar is the same everywhere: company, navigation, search, theme,
  notifications, the user.
- **Apps page:** every app in a paged grid with folders (groups) the user arranges; one search box finds apps,
  menus, records and actions, one section per app, keyboard first.
- **App windows and tabs:** each open app carries its own menus as tabs inside its window, never in the top bar.
  Any list, record or view can stay open in its own tab, with an overview of open tabs to jump between them.
- **Records:** a record screen is a main view plus parts beside it (timeline, assistant, related lists, insights,
  preview) that the user opens, docks, resizes or folds to a strip on an edge. Link counters in the header show a
  count of linked records and preview the latest few on hover. Previous and next walk the list the record was
  opened from.
- **Lists:** inline editing with the same field kit as forms, a filter panel (filters, group by, saved views), a
  custom filter dialog with nested groups (each matching all or any), and group by on dates by year, quarter,
  month, week or day.
- **Phone:** the same app as one column: the record as a sheet whose header scrolls away, swiping sideways
  between records, pickers as bottom sheets above the keyboard, and the list loaded before the side parts.
- **Feel:** fast first (decisions 4.1, rule 20), our own components, motion and tokens, light and dark, keyboard
  shortcuts everywhere and rebindable per user.

## Workspace: movable panes

- The parts of a record screen are panes the user rearranges: dragged, resized, docked on any side, or folded to
  a strip that takes no room until opened.
- This applies to the record timeline, the AI assistant, related lists and other parts, so a form is not one
  fixed layout and each user shapes their own.
- Layouts are saved per user and can be shared as defaults. A layout names parts by their stable ids, so it
  survives module upgrades (decisions 4.1).

## What the framework must provide

Already designed (see the decision named):

- Views are `.vue` files on our components (decisions 4 "Views are Vue single files"); every element has a stable id, explicit or
  automatic, so user layouts and patches name sections and panes by id.
- Screen parts with their own views, their own reads and a load priority (decisions 4.1).
- Per-user layout, dock, tabs and wallpaper in the user preference record in `base` (decisions 4.1).
- The record timeline, the AI assistant and related lists are independent parts fed by their own reads, never
  part of one form answer.
- The launcher's **search-provider API**: one query fans out to every app that opts in (the `commands` registry
  plus the `search` capability), each returning its best menus, records and actions with a total count, within a
  time budget, permission-checked like every other read (decisions 7.21).

Needed by the prototype, not decided yet (each gets its design in `decisions.md` when the client work starts):

- **Saved views:** filters, group by, sort and columns saved per user, starred, and shared with the company by
  their owner; a shared view is read-only for others.
- **Filters as data:** the custom filter's nested groups and its rules per field type (between, is in, is set,
  contains) map onto the query model's filter; date group by intervals map onto the read's grouping.
- **Link counters:** a capped count per linked model in the record's read, and the latest few linked records on
  demand, through the one access path.
- **Record pager:** previous and next in the order of the list the record came from, as keyset reads, never by
  loading the whole list.
- **Key bindings:** module defaults per action, a user's own bindings stored in their preferences, conflicts
  refused.
- **Tenant settings over user preferences:** an admin can lock a preference for everyone (the wallpaper first);
  a locked preference is not offered to members at all.
- **Notifications:** sticky or timed, with their time shown, fed by the realtime plans (decisions 12).
