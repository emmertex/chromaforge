## Develop

- **The hidden My Photos panel in Develop is gone.** Its sources, folders and collections are in Develop's left column; By Date and Favorites are in Library.
  - Develop no longer has the hidden My Photos panel, a second, older left column. The catalog's sources, Recently Deleted, Folders and Collections are in Develop's left column as before; By Date and Favorites are in Library.
  - Cmd+Shift+L (alternative keys) and the sidebar button in the title bar now do what F7 does: they show and hide the left panels.
  - Scripts: `view.leftPanel`, `view.sidebarSection`, `view.sidebarMoveSection` and `view.sidebarReset` are removed, and `ui.set` no longer takes `sidebar`. Use `panel.left`, `panel.show` and `panel.order`. `ui.set` now refuses a panel name it does not know, `sources` among them.
  - Merge into… for keywords was only offered in that panel's keyword tree, and is gone with it; scripts can use `keyword.merge`.
  - A custom shortcut you gave `view.leftPanel` is dropped: give it to `panel.left` again in your keyboard shortcuts.
