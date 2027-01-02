---
title: Settings
description: Every page of the Settings window, what its groups do, and where each is explained in full.
sidebar:
  order: 0
---

- **Edit ▸ Settings…** (`Cmd/Ctrl+,`). Changes apply at once; there is no OK or Cancel.
- **Esc** with the cursor in a text box (the search field or a setting's box) leaves the box, and in most of them also takes back what you typed since you entered it; Settings stays open. Esc again closes Settings. With a list open, Esc closes the list first. In the Modern layout, Back does the same.
- The **?** beside a group or a setting opens this manual at the part about it.
- In the **Compact** layout each page is a set of cards, one group of settings to a card, in two columns when the window is wide and one when it is narrow. The Presets Manager and the Profile Manager show their groups on the left and the items of the chosen group on the right.
- **App settings** (layout, theme, GPU, shortcuts…) are this computer's. **Catalog settings** (import defaults, XMP
  sidecars, thumbnail cache) travel with the catalog. Slideshow settings are in the
  [Slideshow module](../../output/slideshow/).
- **Search settings** (the field above the list of pages) finds a page by any text on it, in the app's language: a
  heading, a setting's name or choices, or a note under it. Several words must all be on the page, in any order, whatever
  their case. It also takes the whole id of a setting (`settings.gpu`); part of an id with no dot in it finds nothing. The list keeps only the pages that match; the
  open page stays open, with the matches marked. Clear the field to list every page again.
- Where the settings are kept, and what goes online: [Settings and privacy](../../platforms/settings-and-privacy/).

## General

### Layout and settings categories
- **Layout** (the first row of **Interface**): **Classic** (the Lightroom Classic layout), **Compact** (the same, drawn denser) or **Modern** (Library
  and Develop on screen, the rest in the ☰ menu). See [Layouts](../../start/layouts/).
- **Settings Categories** (Classic and Compact): the Settings window lists its pages down its **Left** side (Classic's
  default) or in a row along the **Top** (Compact's default). Each layout keeps its own choice; Modern always lists them
  on the left.
- **Grading Mode**: Witchcraft or Eboda; see [Two grading modes](../../develop/colour/#two-grading-modes).
- **Language**: the app's language. **System default** follows your system's preferred languages (see [Languages](../../platforms/languages/)); below it, English first, then by each language's own name.

### Catalog
- **Location** of the open catalog, **Open Catalog…** and **New Catalog…**.
- **At launch**: open the last catalog, or **Ask me** (lists recent catalogs with when each was last opened, and a click on one opens it; the **X** on a row, shown on the
  highlighted row and the one under the pointer, or on every row on a touch screen, removes it from the list and leaves the catalog where it is;
  holding Alt/Option as the window appears asks once).
- **New catalogs ▸ Back up catalog**: the backup schedule a catalog starts with (never, every time the app exits, once a day, once a week, once a month; once a week unless you change it). It applies to catalogs made from now on, including the new one a Lightroom or Capture One import can make; a catalog that already exists keeps its own schedule. Change one catalog's schedule in **Edit ▸ Catalog Settings…**.
- **When importing a Lightroom or Capture One catalog**: ask where it goes, or always merge into the open catalog.

### Startup and updates
- **Open in**: the last view, Photo Grid, Square Grid or Detail View.
- **Check for updates when the app starts** (desktop only; off by default).

### Culling and dialogs
- **Auto Advance**: move to the next photo after rating or flagging.
- Confirm before moving photos to **Recently Deleted**, and before moving them to another folder on disk.
- **Close a dialog by clicking outside it**.
- **Closing the window quits the app** (macOS only; off by default). Off: **⌘W** and the window's close button open Open Catalog and leave the app running. On: they quit the app, after the usual questions about unsaved changes and running tasks, as closing the window does on Windows and Linux. **⌘Q** quits either way.

### External editing
Its own page (General keeps none of it): every editor Photo ▸ Edit In offers, in one list.

- **Edit In**: ask which file to edit, or always edit a copy with adjustments, a copy, or the original.
- **Default editor**: the operating system's application for the file type; the file it gets (PSD or TIFF, bit depth,
  colour space) is what **Edit in Default Editor** renders. See [Edit In and actions](../../automate/actions/).
- **PhotoCraft** and **Other editor**: where each is, and the copy's file type, bit depth and colour space.
- **The saved editors**: **Add Editor** makes a row; clicking it opens the form (name, application with the photo
  editors found on this machine or Browse…, launch options, and the file it hands over: format, bit level, colour
  space, or the original with an XMP sidecar). Click **Save** to apply changes to the open row. **Cancel** or opening
  another row discards unsaved changes. Photo ▸ Edit In lists them all; the Edit In Presets dialog edits the same list.
  See [Stacks](../../library/stacks/).

## Import

### Raw defaults
- What new raw photos start from: the app default, a preset, or **per camera** (each camera seen in the catalog gets
  its own choice). Photos already in the catalog are not touched.
- **AI Denoise from** an ISO: new raws at or above it start with AI Denoise on (needs a denoise model).
- **Remove dust on import** (runs in the background, with the camera's dust map) and **Constrain crop by default**.

### Camera profile
- The camera profile new photos start from, for all cameras or per camera: **Built-in colour**, a camera's imported
  profile, or another installed profile. The Profiles page sets one per camera body.

### Raw decoder
- Which decoder reads each camera's raw files, per camera seen in the catalog: **Auto** (the default), **Built-in
  (lcc-raw)**, **LibRaw** or **dnglab**. Whichever reads the file, the app demosaics and develops the picture itself.
- **Auto** reads with the built-in decoder, and hands a file the built-in decoder can't read (which otherwise opens as
  its embedded preview) to LibRaw, then to dnglab. **Built-in** never uses another decoder. **LibRaw** and **dnglab**
  read with that decoder and fall back to the built-in decoder when it can't read a file.
- dnglab is the decoder of the open-source [dnglab](https://github.com/dnglab/dnglab) project (its rawler library).
  Choosing it for a camera is a way to compare decoders, or to open a camera whose files the built-in decoder reads
  wrongly.
- LibRaw and dnglab come with the desktop app for macOS, Windows and Linux. The web and Android versions don't have
  them: there those choices are greyed out, and a camera set to one of them on another computer is read by the
  built-in decoder.
- Changing a camera's decoder redraws its photos straight away. The choice is saved with the library. Exporting a
  photo as a DNG reads the raw with the same decoder, so the DNG holds the picture you see; so do AI Denoise, Enhance
  and the frames of Photo Merge (HDR, Panorama, Focus Stack and Pixel Shift). A camera's choice changes only that
  camera's AI Denoise pictures, which are made again in the background.

### Metadata
- Metadata added to imported photos that don't already have it, and a **metadata preset** applied on import.

### XMP sidecars
- **Automatically write changes into XMP sidecars**, and **read sidecars other apps changed** (for photos unchanged
  here).
- **Write quality and culling scores into XMP sidecars** (off by default): the Image Quality Scanner's and Assisted
  Culling's scores go into each photo's sidecar in the app's own namespace (not as keywords), so another catalog that
  imports the photos reads them back. Exports never carry them. With it on, a scan rewrites the sidecars of the photos
  it scores.
- **Sidecar names**: how sidecars are named beside the raw.

### Metadata in image files
- **Write pending metadata into image files when quitting** (off by default; also **Metadata ▸ Image File Metadata ▸ Write
  Pending Metadata When Quitting**): the app keeps track of metadata changes to JPEG originals that were never checked, too.
  When some wait to be written as you quit, it asks: **Write and Quit**, **Quit Without Writing** or **Cancel**.
  Not on Android, which can end an app without asking: there such changes are always kept track of, for **Write Pending
  Metadata Now**.
- **Compared, read and written**: rating, label, flag, title, caption, keywords, people, creator, copyright and GPS, each on
  or off (flag and GPS are off by default). See [Metadata and sidecars](../../library/metadata/).

### Folder polling and drag and drop
- **Check folders for new photos** every so often, and as soon as the system reports a change in one of the library's
  folders (a few seconds later; network shares that send no notices are still checked every few minutes); new photos are offered ("N new") or added at once. New folders
  count too: in a tree of dated folders, a new day or year folder is found, as long as it is inside the folder your
  library's photos branch out of and that folder holds mostly your photo folders (your home folder and a whole disk or share never are).
  Only photos in the new folder count, not new files in the folders beside it; they are counted on the folder that holds it.
- **Import dropped photos without review**: off, a drop opens the import review first.
- **Show the import review when a camera or card is connected**.

### Auto Import
- A **watched folder** (tethering, a scanner, a sync app): photos are added as soon as they are complete, copied into
  the catalog or used where they are, with a collection, file naming, develop preset, metadata preset and keywords.
  See [Tethering](../../library/tethering/).

### Lens profiles
- The lens database used for raws whose files carry no correction of their own, and where it is kept. The desktop
  app downloads lensfun's database once on its first run; Remove deletes it and it is not fetched again by itself. See
  [Lens corrections](../../develop/lens/#where-profiles-come-from).

## Folders
- Every folder the app uses (the catalog, exports, models, caches…) on one page, with where each is now. Changes apply
  at once; each folder is also on the page its feature lives on.

## Performance

### Rendering
- **Use the GPU for rendering**, the GPU backend and card, the device for AI models, **HDR display**, the HDR zoom cache,
  **Preview size** (Automatic renders at the size shown), **High quality adjustment previews** and **Memory for
  caches**. Numbers and budgets: [Performance](../../platforms/performance/#rendering).

### Exports
- **Photos at once** (Automatic follows a test of this computer), **Use the GPU for exports**, which cards exports
  use, and **Test my machine**.

### Thumbnail cache and local folders
- **Size limit** of the thumbnail cache (Automatic, a size, or Custom in GB), what is **in use**, and **Clear Cache**. A preview kept under two names is stored and counted once, where the drive can share files (hard links).
- **Forget unchanged photos**: photos seen in Local but never added or changed leave the catalog after a while.
  Files stay on disk.

### Background preparation
- While you step through photos, the next ones are made ready, and when the computer is idle the previews of every
  photo in view are built. Separate settings for **Culling** (a folder before import) and **Library**: previews,
  **Photos ahead**, **Eye focus ahead** and **Which photos**. **Editing** sets how many photos ahead Develop prepares.
- **Use different settings for this catalog**: a timelapse catalog can prepare nothing while a wedding catalog prepares
  everything.

### Smart previews
- The folder smart previews are kept in (the catalog's folder by default; about 1 MB a photo), and moving existing
  previews there.

## Display
- **Monitor profile**: the screen's own profile, an ICC file you choose, or sRGB. Photos are shown through it, so
  colours are right on wide-gamut and calibrated displays; histogram, caches and exports are not affected.
  The screen's own profile is that of the monitor showing most of the window: move the window to another monitor
  and the photos follow once the window rests there (Wayland doesn't say where a window is, so there it is the first
  display's). The Secondary
  Display uses the main window's profile. A profile you choose stays on every monitor (but see Windows below).
  On Windows, while that monitor is in HDR or has **Automatically manage color for apps** on, Windows converts the
  colours itself, so no monitor profile is applied: not the screen's own and not one you chose, which would correct
  the colours a second time. **Profile** says **Managed by Windows (HDR)**, or for automatic colour management that the
  display is treated as sRGB, and there is nothing to choose. A profile chosen earlier stays saved and is used again
  as soon as the window is on a monitor in standard SDR. Windows' compatibility option **Use legacy display ICC color
  management** is not supported: leave it off for ChromaForge.
  HDR screens: [Display and HDR](../../platforms/desktop/#display-and-hdr).

## Interface

### Appearance
- **Appearance Mode** (Sync with System, Dark, Light), a theme for each, and how sliders are drawn (Classic only; Compact
  always draws one row, Modern always pills). Shift while dragging gives fine control.
- **Loupe background** and **Filmstrip background**: Theme Default, Black, Dark Gray, Medium Gray (50 %), Light Gray
  or White behind the photo and behind the filmstrip, whatever the theme (also **Window ▸ Appearance**).
- **Expanded sliders** (off by default) let sliders that support it go past Lightroom's range; not XMP compliant.
- **Click through** (macOS only): what a click in a background window does. **Only bring to front** (the default for new
  installs) makes the first click, a context-click (right-click) included, just bring the window to the front, as
  Lightroom Classic does on the Mac. **Bring to front and click** also acts on what is under the pointer, and a
  context-click then opens its menu at once. A choice you made earlier is kept. Applies at once; agents use
  `app.backgroundClicks`. The Secondary Display takes every click whatever you choose here. Windows and Linux always pass the click on, so the setting isn't shown there.

### Filmstrip, grid, keywords and presets
- Filmstrip file names and badges; when the grid shows ratings and flags; **Double-click opens the photo in Develop**;
  Square Grid file names; **Wheel scroll speed**; **Reduce motion**; **Wheel resizes brush instead of zooming**; **Invert brush resize direction**.
- **Keywords of the selection**: whole names, or grouped by parent.
- **List User Presets first**, and whether this catalog keeps its own presets, profiles and habits.

### Dragging a crop
- **When dragging a crop, move**: **Photo** (the default) or **Crop box**. What a drag inside the crop box moves; see
  [Crop and straighten](../../develop/crop/).

### Detail view and eye focus strip
- **Show the Navigator while zoomed in**, **Hide filter text in Develop mode** and the **Info overlay** (Off, Info 1,
  Info 2; View ▸ View Options chooses the lines).
- **Eye focus strip**: each person's sharper eye at 100 % across the top of the loupe, judged sharp, soft or blurry.
  Shown in the Library, and separately **while browsing a folder** before import. Pointing at the strip shows an
  **eye** (zooms the loupe to 100 % on that eye) and a **✕** (hides the strip; its switch in the
  [footer](#footer-switches) blinks twice so you know where to turn it back on).

### Footer switches
- The toolbar at the bottom of the window holds the view switches, and which ones show depends on the module and the
  view. In the loupe (Library and Develop): the **info overlay** (Off, Info 1, Info 2), the
  [on-screen overlay](#image-and-library-edits), the **eye focus strip**, **clipping**, the **focus point**, **face boxes**,
  the **filmstrip**, **before and after** and the **zoom** control. Compare and Survey, and each grid, show the ones that
  apply there (auto advance, the film size, the thumbnail size). The on-screen overlay switch shows in every module.
- When the window is too narrow for all of them, the ones that do not fit go into a **More** menu at the left end of the
  switches. Each switch runs the same command as its menu item.
- A message in the status line goes away after a while, or when you click it; pointing at the module bar no longer
  dismisses it.

## Notifications
How the app tells you what just happened. Two parts: a short message for each change you make (the overlay), and the
messages at the bottom of the window. Each kind has a **Test** button that shows it as it is set.

### Image and library edits
- **Show changes**: Off, Control surface only, or Always. Flashes a message for each change: what changed, and how many
  photos were affected. *Control surface only* is for a hardware controller (such as the Logitech MX Creative Console);
  set one up under **Settings ▸ Controls**. The **Test** buttons show a sample in this mode too. With it Off, everything below it is greyed out.
- **In Develop** and **Elsewhere** choose which changes get a message: a change to a develop setting, or one to image
  metadata or the library. Turn either off, but never both: the last one on stays on. They apply to a control
  surface's own readout too.
- **Size**, **Opacity**, **Shown for**, **Position** and **Background** set how it looks.

### Messages
- **Information** (updates, such as a finished background process), **Confirmation** (a message with a button, such as
  a background action you can Undo), **Warnings** (warnings and errors) and **Persistent**. None of them can be
  switched off.
- The same **Size**, **Opacity**, **Shown for**, **Position** and **Background** for the messages at the bottom of the
  window. **Shown for** is how long an *Information* message stays; the others follow it: a message with a button stays
  7 times as long, a warning 4 times (at least 6 s), and none longer than 30 s. A long text stays a little longer so it
  can be read. A warning keeps its red whatever the background.
- **Persistent** messages are about something that is still true: changes that could not be written to disk, XMP
  sidecars waiting for an offline folder, and a control surface asking to pair. They stay until you close them with
  their ✕ or the problem is gone. Once you close one, it stays away until the problem has ended and come back.

## Faces
- **Recognise faces (experimental)**, off until you switch it on; the face detector download; recognition models;
  **Matching** and **Processor** (**Face models device** and **GPU precision**). See [Faces and people](../../ai/faces/).

### Face scan
- Where the scan is (not started, indexing, paused, complete, photos done) and how many faces it has learned.
- **Pause** / **Resume** (a pause is kept across restarts), **Clear…** (deletes what the scan learned and leaves it
  paused; named faces stay) and **Restart…** (deletes it and scans every photo again). Both ask first.
- While it runs, its row in the activity stack has a pause button and a gear that opens this page.

## Profiles
- **Profile Manager…**: every look, LUT profile and camera profile; hide, rename, group, import and delete your own.
- **Camera bodies**: each body's own camera profile, used when its raws are imported; **Apply to Photos** gives it to
  the body's photos already in the catalog.

## Develop

### Tool profiles
- A **tool profile** picks which groups and sliders the Develop panel shows. The low row at the top of the Edit panel
  names the profile in use: its menu switches profile, and the gear beside it opens this page.
- **Default** (every group and slider but the Base curve row), **Witchcraft** (Primaries and HSL Curves in either
  grading mode, Eboda's Color Grading and the Base curve row hidden) and **Alchemy** (for editing from a base curve:
  the Base curve row shown, the Tone Equalizer off, everything else on, Primaries and HSL Curves following the grading
  mode) are built in and can't be changed. A photo that has a base curve set always shows its Base curve row. **New**
  makes a profile showing everything (the Base curve row too); **Duplicate** copies the one in use. Your own can be
  renamed and deleted.
- **Custom**: one group of the sliders you pick, in the order you set, shown first in the panel; a slider in it is
  not drawn again in its own group.
- **Groups**: switch any group off, or open it to hide single sliders and options (the Auto · B&W | HDR row, the
  white balance selector, Contrast Mode, AI Denoise, Remove Hot Pixels, the vignette style…).
- Profiles are saved with the app's settings. Scripts and agents: `view.toolProfile {id}` picks one (without an id it
  lists them); `view.toolProfileEdit {op, …}` changes your own. The Modern layout's cards show their sections whole.

### Tool Row and Masking
- **Tool Row**: show or hide each button under the histogram (Crop, Remove, Red Eye, Masking, Browse Profiles and
  Reset). Edit can't be hidden. Right-click any button of the row to do the same (`panel.show`). Hiding the tool in use goes back to the Edit panels, and starting a hidden tool (from its key or menu) shows its button again. Drag a button
  along the row to move it, in the Classic and Compact layouts alike; a line shows where it lands (`panel.order`).
  The order and the hidden buttons are saved with the catalog.
- **Detach the mask list** (off by default): the masks show in a window of their own over the photo, which you can
  move and resize. Feather, Refine Edges and the mask's sliders stay in the panel. Right-click the window, or a mask,
  to dock it again (`view.masksDetached {on}`).

## AI Denoise
- The denoiser in use (the built-in one needs nothing installed), where it runs (**Automatic**, graphics card or
  processor), **Make the denoised picture of the photos I am looking at**, **Denoise all photos with an Amount**, and
  the cache limit. See [AI Denoise](../../ai/denoise/).

## AI Models
- Download, test, choose and remove the AI models (masks, faces, denoise, super resolution, search), each with its
  licence. See [AI models](../../ai/models/); the large SAM 3 model can be kept in a folder of your own
  ([Installing SAM 3](../../ai/models/#installing-sam-3)).

### Semantic search
- **Semantic search: search photos by description** (on by default; off by default on Android). Off: nothing is indexed and the AI search button leaves the
  search box.
- Indexing status with **Pause** / **Resume**, **Clear…** (deletes the index and leaves indexing paused) and
  **Restart…** (deletes it and indexes every photo again). Both ask first. The activity stack's "Indexing photos" row
  has the same pause button and a gear that opens this page.
- **AI embedding device**: Automatic, CPU or a GPU. See [Search by description](../../ai/search/).

### Orientation classifier
- Shows whether the AI orientation classifier is **Not fitted**, **Fitting…**, **Fitted** (photo count, held-out accuracy, date, and saved file), or **Built-in**.
- **Fit from Open Library** / **Re-fit from Open Library** fits the classifier in the background on the open library's upright photos (with a progress row in the activity stack and a **Cancel** button); **Clear…** removes the saved classifier file after confirming. See [AI auto orientation](../../ai/orientation/).

### AI aesthetic score
- Shows whether the score comes **From captions** or is **Fitted to your ratings** (with how well the fit agreed with held-out ratings, next to the captions alone), how many photos are scored, and how many more ratings a fit needs.
- **Fit to My Ratings** / **Re-fit to My Ratings** fits it in the background to the open library's star ratings and rejects (at least 20 indexed; a **Cancel** button while it runs); **Reset to Captions** removes the fitted file. See [AI aesthetic score](../../ai/aesthetic/).

## Generative Fill
- **This computer (FLUX.2 klein)** first: **Enable** turns local generation on after download (off by default), and **Open AI Models** to download it (about
  6.7 GB). It needs no key or consent.
- One card per online image service: your own **API key** (kept on this computer, never in the catalog, sidecars, exports or
  logs), **Get an API key**, the service's **Data policy**, and **Withdraw Consent**. See
  [Generative Remove](../../ai/generative-remove/).

## Shortcuts
- **Keymap**: Classic or Alternative; **Import…** and **Export…** a keymap file; the shortcut editor lists every
  command, with conflicts shown. See [Keyboard shortcuts](../../automate/shortcuts/).

## Controls
- **Use control surfaces**, the profile, and per device: **Keys and Dials**, **Pages and Tools**, **Dial Feel**,
  **Readout and Look**, **Profiles and Setup**. Touching a control on the device selects it here. See
  [Control surfaces and MIDI](../../automate/control-surfaces/).

## Connections
- Immich servers (add with the server URL and an API key, **Test**, **Connect**) and where keys are kept (**System
  Keychain** or **Encrypted File**). See [Immich](../../sync/immich/#connect).
- **External Control**: **Allow other apps to take control** (off by default) opens the [control channel](../../automate/control-channel/)
  on the **Port** below it (19481 unless you change it; a free port is used when it is taken) every time the app starts, with
  no command-line option. The line under it says which port is open. Turning it off, or changing the port, closes the
  channel and the connections already using it. A port given with `--control` wins, and the setting is greyed out.
  Any other program running as your user can control the app while this is on: the token in the settings folder is the
  only gate, and the port listens on this computer only.

## Sync
- This device's name, finding and pairing devices on your network, syncing the open catalog (the whole catalog or
  collections only), invitations, and what each collection allows or takes. See [Device sync](../../sync/devices/#setup).
