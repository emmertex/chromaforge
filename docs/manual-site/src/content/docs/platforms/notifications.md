---
title: Notifications
description: "How the app tells you what happened: the overlay, the messages, and what each one means."
sidebar:
  order: 8
---

The app tells you what happened in two places. Both are set under **Edit ▸ Settings… ▸ Notifications**
([Settings](../../reference/settings/#notifications)).

## The overlay
- A short message for each change you make: what changed, and how many photos it touched ("Create Virtual Copy",
  "Remove from Catalog"). It is the same whether you use a menu, a shortcut, a panel button or a script.
- Panel buttons that run such a command do not add a second message under it.
- The overlay and the messages share the window: at the same position they stack, the one that came later nearer the
  edge and the earlier one moved inward (messages show up to three at a time). An overlay that updates as you drag a
  slider keeps its place, and stays there when a message leaves.
- **Show changes** turns it off or limits it to a control surface. **In Develop** and **Elsewhere** choose which
  changes get one.

## The messages
Messages sit at the bottom of the window and fade by themselves. Their look tells them apart:
- **Information**: something finished or was declined, such as a count of what was imported, or a tool that needs a
  photo selected first.
- **Confirmation**: a message with a button, such as **Undo**. It stays longer.
- **Warnings and errors**: something went wrong, such as an export or a scan that stopped. Red, and they stay longer than Information.
- **Persistent**: about something that is still true, such as changes that could not be saved. It stays until you close
  it with ✕ or the problem is gone.
- **Shown for**, **Size**, **Opacity**, **Position** and **Background** are set for messages on their own.
- Each kind has a **Test** button in Settings, so you can see it as it is set.
- Messages cannot be switched off; the overlay can.

## From a script
- A control script can raise a message of any kind with `ui.toast`, and take a persistent one down again.
