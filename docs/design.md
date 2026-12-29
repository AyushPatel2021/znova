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
  count of linked records and, on click, a peek of the first few with "Search more". Previous and next walk the list the record was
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
- **Link counters:** a capped count per linked model in the record's read, and the first few linked records on
  click with "Search more" to the full paged list (never a hard cap), through the one access path. No read on hover.
- **Record pager:** previous and next in the order of the list the record came from, as keyset reads, never by
  loading the whole list.
- **Key bindings:** module defaults per action, a user's own bindings stored in their preferences, conflicts
  refused.
- **Tenant settings over user preferences:** an admin can lock a preference for everyone (the wallpaper first);
  a locked preference is not offered to members at all.
- **Notifications:** sticky or timed, with their time shown, fed by the realtime plans (decisions 12).
- **Pager (owner chose option A, 2026-12-24):** a capsule "1-80 / 10,000+ < >" at the right of a list's tools
  row, also on lines, related lists and the record picker dialog; it matches decisions 4.1 part 7 (keyset pages,
  capped count, exact on demand, `page` 80 for lists and 40 for lines). New: a click on the range types a new
  range or page size. A typed start without a kept cursor needs a **skip read** along the sort order's index
  (keys only, from the nearest kept cursor), which part 7 does not allow today ("no page-number jumps"); also a
  backward read for previous, and for last the backward read plus the exact count. A typed page size lasts until
  the screen reloads and is never saved (owner, 2026-12-24); it is at most `ZN_PAGE_MAX` / `ZN_RELATED_PAGE_MAX`, and the
  client keeps a typed value within that.
- **Select all over the filter:** "select all 10,000+" turns the selection into the filter, so a bulk action
  runs over the filter on the server (an action of any size in two transactions, rule 17), never over ids sent
  by the client.
- **Clean URLs (owner, 2026-12-24):** the client's addresses are plain paths, for example `/sales/orders` and
  `/sales/orders/1064` (a record is always named by its id, never by its name or reference), never a `#` route and
  never a query string. Filters, group by, sort, the page and
  open parts live in the client's state and the user's layout preferences, not in the address; a saved view
  may be named by a path segment holding its id. The server answers every client path with the app shell (cached as decisions
  8 "Client delivery" says); an address naming an unreadable record answers exactly like a missing one (rule 9).
  Designed in decisions 4.3 (2026-12-25): which requests get the entry page, path segments declared by apps and
  screens, the kind a screen path opens, the screen a reference opens under, and the id segment.
- **More view kinds to come:** today the prototype has lists, forms, the Apps page and record parts; calendar,
  board (`<board-view>`; our word, never the older name), chart and pivot, timeline and map views come later. The
  owner decided them on 2026-12-24 (decisions 4.2): a model offers exactly the kinds its code defines and the switcher
  shows only those; grouping is chosen once in the search bar for every kind (board columns, timeline rows, chart
  groups, pivot headers), never per kind; a board column shows a fixed number of cards and pages on its own with the
  list's keyset pager; a pivot expands row and column headers and shows several measures at once; a map uses free,
  preferably self-hosted tiles and geocoding (outside calls only through `zn-egress`), not before the first customer;
  a list's column widths are kept per view and card rows or the table is picked per device. Each kind keeps its own
  setup in the user's layout (a chart's type and measures, a calendar's mode, a timeline's zoom, a pivot's measures;
  the date shown always opens on today) and a screen opens in the view last picked on it (decisions 4.2 part 10,
  2026-12-25). Each kind's read, one statement with every group paged: decisions 4.2.
- **Live computes while editing:** a form's totals and the values a picked reference fills come from the unsaved
  draft. With lines paged (40 a page) the client cannot sum lines it has not read, so the server needs a dry run of
  the draft: one request, nothing written, answering the stored computes with totals over every line. The rolled-back
  savepoint that `confirm` and AI dry runs use (decisions 2, "AI dry runs") is where its design starts.
- **Totals in reads:** a list's footer total over the whole filter, and a sum beside a link counter, are measures
  composed into the list read and the record read (per currency and exact, decisions 7.20 part 6; how their cost
  stays bounded on a large filter, by a timeout or on demand, is for their design).
- **Bulk actions and moves:** delete, update and actions over a selection of ids, or over the filter through the
  same filter action as select all; one trash batch where the model has a trash (decisions 7.13), and undo only there.
  Moving a row in a manually ordered list (a drag handle on an ordering field) is one write (a value between its
  neighbours, or a renumber in one statement), also across a page edge.
- **Shared layouts:** named layouts per screen, shared with the company and a company default, beside the one
  layout per screen per user that decisions 4.1 part 2 stores today.
- **Relative dates in saved filters:** "in the last 7 days" already stays relative in a saved view: a filter's
  `$date` counts from today in the user's time zone (`today-7d`). "This month", "this quarter" or "this year" also
  need the start of the period (a `$date` anchored to the start of the month, quarter or year), which it lacks.
- **Record ahead:** the phone prototype builds the next record while a swipe settles; the record pager may read
  the neighbour record ahead (one read, inside the screen's budget), never more than one in each direction.
- **Debug view (last, not needed now):** an operator or developer switch that shows each field's technical name,
  model and view id in the UI, read-only, for those with the right; it waits until the client exists.
