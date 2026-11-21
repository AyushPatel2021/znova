# Design direction

The owner's vision for the client (2026-11-20). Not a spec: each flow is designed when its turn comes,
starting from inspiration the owner brings, and prototyped in Open Design before it is built. Our own
components, layout and motion; built for speed first (see `decisions.md` section 4).

## Desktop: the home screen

- A **live wallpaper** under **liquid-glass** surfaces (translucent, blurred, layered panes).
- The wallpaper carries ambient widgets first: a **greeting**, a **clock**, and similar glanceable
  information.
- A **dock** at the bottom with the apps, in the spirit of a desktop operating system's app bar:
  glass, icons that **magnify smoothly on hover** (the neighbours grow too, with a fluid curve), running
  indicators, and a separator before utility items.
- The dock is **configurable per user**: pin and unpin apps, drag to reorder. Unpinned apps stay
  reachable from the app drawer.
- Glanceable **widgets** on the wallpaper (glass cards, user-arrangeable): for example weather, an analog
  clock, a month calendar with today marked, and a ring chart of a few personal goals or figures.
- Reference for the overall feel (owner, 2026-11-21): a web-based desktop with widgets and a magnifying
  dock, as in the open-source "thanas-os" project. Feel only; our own design and code.

## Navigation: apps, menus and submenus

- An **app drawer button** (a "show apps" grid icon, at the end of the dock) opens the launcher as a
  **full-screen panel**, in the spirit of desktop Linux launchers. The search field is focused at once,
  so the user just types.
- Without a query: **thumbnails of the open tabs** across the top (like a desktop's overview of open
  windows), then the **app grid**, paged, with folders for grouped apps.
- With a query: the matching **apps in one row** at the top, and below them **one result section per
  app**: each section shows the app's icon and name, a "N more" count, and its best matches (its menus,
  records and actions), like a desktop's search providers. Arrow keys move through apps and results;
  Enter opens.
- Open question for the navigation flow: how an app's menu and submenus appear once inside it. To be
  decided with the owner when that flow is designed.

## Tabs

- **Browser-like tabs** (a browser's tab strip): any record, list or model view can stay open in its own
  tab; a new tab can go to any app or record. Opening something "in a new tab" works everywhere
  (middle-click, Ctrl/Cmd+click, or a menu entry), so several pieces of work stay open side by side.
- An **overview of open tabs**, like a desktop's view of all open windows, shows every tab as a live
  thumbnail to jump between them (also at the top of the app drawer).

## Workspace: movable panes

- Inside a record, the parts of the screen are **panes the user can rearrange**, like a coding
  environment where problem, editor and assistant panels are dragged, resized and docked anywhere.
- This applies to form sections, the **record timeline** (messages and activity), the AI assistant and
  related lists, so forms stop being one fixed layout and each user can shape their own.
- **Edge docking:** dragging a pane close to a side of the screen turns it into a collapsed **side
  slide** on that edge. It takes no space until opened, then slides over the content.
- Layouts are saved per user (and can be shared as defaults), so the arrangement persists.

## Implications for the framework (backend work already planned for)

- Views stay renderer-agnostic data with stable named nodes, so a user layout can reference sections and
  panes by name and survive module upgrades.
- Per-user layout and tab state needs storage (a user-preferences model in `base`).
- The record timeline, AI assistant and related lists are independent panes fed by their own APIs, not
  parts of one form response.
- Launcher search needs a **search-provider API**: one query fans out to every app that opts in (the
  `commands` registry plus the `search` capability), each returning its best menus, records and actions
  with a total count, within a time budget, permission-checked like every other read.
- Pinned dock apps, widget layout and wallpaper are user preferences stored in `base`.
