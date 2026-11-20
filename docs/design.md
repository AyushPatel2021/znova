# Design direction

The owner's vision for the client (2026-11-20). Not a spec: each flow is designed when its turn comes,
starting from inspiration the owner brings, and prototyped in Open Design before it is built. Our own
components, layout and motion; built for speed first (see `decisions.md` section 4).

## Desktop: the home screen

- A **live wallpaper** under **liquid-glass** surfaces (translucent, blurred, layered panes).
- The wallpaper carries ambient widgets first: a **greeting**, a **clock**, and similar glanceable
  information.
- A **dock** at the bottom with the apps, in the spirit of a desktop operating system's app bar.

## Navigation: apps, menus and submenus

- An **app launcher** opens as a **full-screen panel**, in the spirit of desktop Linux launchers, listing
  the apps and their sections.
- Open question for the navigation flow: how an app's menu and submenus appear once inside it. To be
  decided with the owner when that flow is designed.

## Tabs

- **Browser-like tabs:** any record or app view can stay open in its own tab; a new tab can go to any app
  or record, so several pieces of work stay open side by side.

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
