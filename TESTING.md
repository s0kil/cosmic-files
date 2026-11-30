# Testing

This document provides a regression testing checklist for COSMIC Files. The checklist provides a starting point for Quality Assurance reviews.

## Checklist

### Basic navigation

- [ ] Middle-click opens directory in a new tab (not focused).
- [ ] Open two scrollable tabs. Scroll one tab, then switch to the other tab; it should not have scrolled.
- [ ] Hover over the top item in the folder, then scroll down until it's out of view (while still hovered).
      On scrolling back up (with the mouse in a different position), the item should not have the hover highlight.
- [ ] Right-click an item in the sidebar. No visual change should occur with the rest of the items.
- [ ] Remove an item from the sidebar, then re-pin it.

### File operations

- [ ] Right-click -> Create a new folder, then enter it.
- [ ] Right-click in the empty folder -> Create a new file.
- [ ] Navigate to the parent folder, create another new file, then drag it into the created folder.
- [ ] Files can be renamed.
- [ ] Files can be opened with non-default apps & browsing store for new apps works.
- [ ] Normal right-click shows `Move to trash` option.
- [ ] Shift right-click, and right-click followed by Shift, both show `Permanently delete` option.

### Advanced navigation & view settings

- [ ] Image and video thumbnails generate & display in local folders.
- [ ] Gallery preview shows with Spacebar.
- [ ] Details pane shows with Ctrl+Spacebar.
- [ ] Zoom in/out and reset to default zoom work.
- [ ] Ctrl+1 and Ctrl+2 switch between list and icon view.
- [ ] Ctrl+H shows/hides hidden files.
- [ ] Directories can be sorted at top or inline.
- [ ] Settings -> Theme works.
- [ ] Settings -> Type to Search affects behavior as designed.
- [ ] Single-click to open setting takes effect.
- [ ] Sorting options work.
- [ ] Cutting, copying, and pasting files works.
- [ ] F5 reloads current directory.
- [ ] Left sidebar can be collapsed and expanded.
- [ ] Close several folder tabs. Reopen the latest with Ctrl+Shift+T and the next from File → Reopen closed tab. Check that each tab uses its previous view and sort, with fresh navigation history and no file selection.
- [ ] Close a search tab and reopen it. Check that search reruns in the same scope with the same query. Close the last tab and check that the window closes.
- [ ] Close a folder tab and remove the folder or disconnect its network location. Reopen the tab. Check that the error identifies the location and that Try again works after it returns. Close the unavailable tab from the error screen and confirm the action removes it from the reopen history.

### Saved searches and workspace restoration

- [ ] Save a filename search with a scope, sort, and filters. Exit, remove a matching file, add a new match, and open the saved search in a new process. Check the new matches and options. Edit it, run it again, and remove it. Confirm removal leaves the files and open query intact.
- [ ] Open two windows. Add or remove a search in one and verify the other receives the update. Edit the same saved search in both, save one edit, then attempt to save the older edit. A stale edit must preserve the newer definition.
- [ ] Pin a selected file location and its containing folder separately. Check that opening them reaches the expected targets, a rename in Files updates the file pin, and removing either pin preserves the target.
- [ ] Enable Restore saved tabs when launching Files, open several local tabs and a saved search, and close the window. Relaunch without a target. Verify the order, active tab, and view and sort. Results for a saved search should rerun when its tab first activates.
- [ ] Launch Files with an explicit folder, file, missing path, and invalid file URI. The explicit invocation should take precedence over automatic restore. An existing file should open its containing folder with that file selected.
- [ ] Remove or replace a saved workspace folder before restarting. Check that another tab loads and the unavailable tab offers retry or close. Verify the app does not restore files from a replacement root.
- [ ] Turn off automatic restore and try File → Restore saved tabs. Then clear the snapshot from the File menu and quit immediately. Check that a subsequent manual restore finds no saved tabs.

Only a normally launched window or one that manually restores saved tabs owns the workspace snapshot. If two eligible windows close, the most recently committed snapshot becomes the next saved workspace. The snapshot stores local tab locations and named searches. Each named search loads its current definition when activated.

Saved search and workspace folder locators use the canonical path and its filesystem device and inode. Linux checks mount tables and block-device information before looking up a persisted path. A changed symlink component, automounter, remote filesystem, or removable drive makes the persisted location unavailable.

### Split view

- [ ] Toggle split view from the tab bar and using F3. Navigate one pane, select files in each, scroll them separately, and switch with F6. Swap their positions with Shift+F6 and verify focus stays with the same tab. Check that sidebar, keyboard, clipboard, and preview actions follow the active pane.
- [ ] Click an inactive pane's rows and breadcrumbs. Check that it becomes active before the action. With both panes visible, allow an inactive search or directory load to finish and verify it does not steal focus.
- [ ] Select a third tab from the shared tab bar. Check that only the active pane changes and that closing one displayed tab returns to a single pane. Shrink the window and use the left and right buttons to switch while one pane is visible.
- [ ] Attempt a direct drag into the inactive pane. Use Copy to other pane or Move to other pane and verify the destination shown in the confirmation. Try an inaccessible destination, a changed directory, and an existing filename conflict.
- [ ] Close a normally launched window showing two supported folder panes. Restore saved tabs. Check their positions and active pane, then activate the other pane to load its folder.

### Search

- [ ] Search for an exact basename with hundreds of newer partial matches. Check the exact hit and the displayed and matched counts.
- [ ] Search with spaces for a hyphenated filename. Test changing the sort or requesting more matches after the first result window.
- [ ] Search for the same basename in two child folders. Reveal the intended item in its parent and return to the previous search.
- [ ] Compare regular browsing and search with Show Hidden off and on. Include both dotfiles and a folder's `.hidden` list.
- [ ] Type one query, a second query, and the first again. Check that obsolete results never appear. Repeat while changing folders, while closing the tab, and in the file chooser.
- [ ] Stop a broad search and a no-match search. Check that keyboard input remains usable and that a stopped or unavailable search has a distinct state from a completed zero-hit search.
- [ ] Focus a file, open search, then press Escape and confirm focus returns to that file. Repeat in the file chooser and confirm a later Escape dismisses the chooser. With an input method active, cancel the preedit with Escape before leaving search.

The local scanner tests create a synthetic, fixed-mtime tree and compare raw relative paths. The 222-match fixture checks the complete scanner candidate set. Displayed ordering and limits are tested at the result layer.

```sh
cargo test --locked --lib scan::search::tests
COSMIC_FILES_BENCH_COMMIT="$(git rev-parse HEAD)" \
  cargo test --locked --release --lib scanner_workload_metrics -- --ignored --nocapture --test-threads=1
```

Run the benchmark from the source revision being measured and record any uncommitted diff. The Linux scanner benchmark emits a JSON line with 30 warmed repetitions, time to the first and exact candidates, scan completion, and time from a requested callback stop to scanner return. It includes process CPU and peak RSS, fixture and revision metadata, selected feature flags, and the fixture filesystem type. Keep these worker measurements separate from GUI traces. In GUI tests, record app dispatch and acknowledgement, first visible candidate, first visible exact hit, completion, Stop acknowledgement, and worker release as independent events. Record software paint separately where available. Use synthetic paths and queries in traces.

The Linux GUI runner requires Xvfb, XClip, `dbus-run-session`, `findmnt`, Python with Xlib and Pillow, and Tesseract with English language data. It launches the supplied binary in a private X11 and D-Bus session with private XDG directories and a generated fixture. Run it from the repository root.

```sh
cargo build --locked --release --bin cosmic-files
python3 scripts/measure-search-gui.py --binary target/release/cosmic-files \
  --commit "$(git rev-parse HEAD)" --features default --output search-gui.json
```

Pass `--dirty` for a build with uncommitted changes. The runner reports result counts and 30 samples per query. It times the app's processed input, search acknowledgement, first result, first relevant result, and completion. It samples the X11 framebuffer separately and uses OCR to confirm the first observed result and expected filename. The configured frame polling interval limits paint timing precision. With `--trace-only`, the runner skips OCR and reports software frame changes without identifying painted filenames. The optional `--evidence` directory contains synthetic result crops. The JSON includes CPU, app peak and idle RSS, mount type, and whether Escape during debounce prevented the obsolete worker from starting.

For an index comparison, build with `--features experimental-search-index` and run the same binary twice with `--features default experimental-search-index --noise 50000`. Use a different output file and add `--index` for the opt-in run. The opt-in run records snapshot coverage and rebuild time, verifies a cache hit, then renames and creates a match to check freshness. Both cases include a matching basename outside the selected fixture and verify that the result count excludes it.

### Large directories

```sh
cargo test --locked --lib item_layout::tests
cargo test --locked --lib listing_
```

Use synthetic directories of 1,000, 10,000, and 100,000 files. Start each candidate in the same view, at the same resolution and scale, and record both time to an actionable row and steady-state scroll timing. `RUST_LOG=cosmic_files::tab=trace` reports sort, geometry, and widget creation phases with row counts. Use the source revision and build profile when comparing results.

- [ ] Scroll to a folder's middle and final screen in grid and list view. Check that the visible rows correspond to the scroll position and that no blank hole appears between ranges.
- [ ] Navigate with Home, End, arrows, Page Up and Page Down, and Shift selection across view boundaries. Resize after selecting an item.
- [ ] Select a file, create a file that sorts above it, then wait for the watcher refresh. Check that selection, focus, and context actions still target the original file.
- [ ] Compare list and grid with Show Hidden and the current-folder filter. Clear the filter and check the restored scroll position.

### Preview workload

```sh
cargo test --locked --lib preview_
cargo test --locked --lib directory_child_count
```

- [ ] Open an image-heavy folder with a cleared test cache, scroll through several screens, and open the gallery. Repeat with a warm cache. Record time to actionable names, thumbnail completion, and peak process memory separately.
- [ ] Preview a valid multilingual text file, a very long line, embedded NUL bytes, and malformed media. Reopen a preview after rewriting its file without changing its length.
- [ ] Leave a folder during thumbnail work and open another location. Repeat with a stalled mount and check unrelated navigation.
- [ ] Check that a known empty child folder shows zero items while unavailable or capped counts show an unknown value. Verify that background previews and counts are skipped for remote entries and work is limited to displayed panes.

### Accessibility

Run the isolated smoke check with Weston 14 or later and `dbus-run-session`. The AT-SPI check also needs `gdbus`, the AT-SPI registry, and system Python with PyGObject and the Atspi 2.0 typelib. Set `WESTON`, `ATSPI_REGISTRY`, or `PYTHON` if those executables use different paths.

```sh
cargo build --locked --bin cosmic-files
scripts/check-accessibility.sh --startup-only target/debug/cosmic-files
cargo build --locked --features a11y --bin cosmic-files
scripts/check-accessibility.sh target/debug/cosmic-files
```

Each run opens a synthetic folder with private XDG directories, a Wayland compositor, and a D-Bus session. The first check requires a configured Wayland window. The second also enables the screen-reader property on the isolated bus and checks that the candidate processes AT-SPI requests for its window and a file in the fixture.

At the pinned Iced revision, the strict run reaches the application and its window but fails to find the file node. The Winit activation handler publishes an initial window node. Its event loop records the accessibility activation flag without passing the widget tree from `UserInterface::a11y_nodes` to the AccessKit adapter. The strict run checks the end-to-end bridge even when individual widgets can produce accessible nodes. [Activation handler](https://github.com/pop-os/iced/blob/115018bfb53b32dd0088a4b948231f636b8f5f99/winit/src/a11y.rs#L17-L35) [Event loop flag](https://github.com/pop-os/iced/blob/115018bfb53b32dd0088a4b948231f636b8f5f99/winit/src/lib.rs#L1660-L1672)

To check the bridge without COSMIC Files widgets, build libcosmic's `examples/application` at the pinned libcosmic revision `be7937d5c2495d002311709d0e68c3f8f845265a` with its submodules populated. Run the same harness with `ATSPI_EXPECTED_NAME=asdf` and the path to the resulting `application` binary. The example includes a button with that text.

- [ ] With keyboard only, open folders, select multiple files, create and reopen a tab, then search, sort, reveal, and cancel. Check where focus returns after each action.
- [ ] With Orca on an accessibility-enabled build, check control and file names, roles, values, selection, and sort state. Listen for search and operation completion and check that individual incoming matches do not flood speech.
- [ ] Repeat focus and clipping checks at 150% and 200% scale, in high contrast, and with reduced motion enabled where supported.

### Storage and navigation

```sh
cargo test --locked --lib storage::tests
cargo test --locked --lib tab::tests
```

The storage tests exercise mount identity, request replacement, stale delivery, and a blocked worker in one mount while another request completes. The Tab tests drive navigation through its background task and check directory symlinks, typed file selection, and history.

- [ ] Use an isolated slow filesystem fixture with independent delays for file attributes and directory enumeration. Open a local tab and navigate to the fixture from another tab. While it waits, switch tabs, type a path, and open another folder. Confirm neither the filesystem stall nor watcher setup blocks unrelated navigation.
- [ ] Navigate away from the slow target before it finishes, then return to the same location. Check that only the latest listing is shown. Repeat by closing the tab and in a file chooser.
- [ ] Remove the fixture or disconnect a test network mount. Check open-folder failure, retry after recovery, and browsing a separate mount.
- [ ] Check sidebar file and folder favorites, Trash icon transitions, mount changes, and renamed files while a listing is active.

Use `RUST_LOG=cosmic_files::storage=trace` to record queue and worker durations. Keep these timings separate from UI input, acknowledgements, and the first actionable row. Use synthetic paths and queries in runtime traces.

### Transfer and Trash safeguards

```sh
cargo test --locked --lib operation::
```

- [ ] Copy and move between two panes. The confirmation identifies the selected source and destination. Cancel and confirm separately, including when the other pane changes after the confirmation opens.
- [ ] Move two selected files with the same basename from different folders. Check the conflict prompt and test Skip, Keep Both, and explicit Replace.
- [ ] In disposable directories, interrupt a cross-device move, test an unwritable or full destination, and replace an existing target while the copy is in progress. Verify that uncommitted source data and the previous destination survive a failed replacement.
- [ ] Try moving a folder into its own descendant through a symlink alias. Check that the operation fails before modifying either location.
- [ ] On a test mount with unavailable Trash, verify that Move to Trash reports the error and preserves the source. Run permanent deletion only through its separate confirmation.
- [ ] Replace a file on disk after selecting its search result, then attempt to trash or permanently delete that result. Check that the replacement remains intact.

### External filesystems

- [ ] Add a network drive (e.g. SFTP) and navigate into it.
- [ ] Plug in a USB drive; able to mount, browse, and eject.

### Integrations

- [ ] Desktop icons display as expected
- [ ] Drag-and-drop into Firefox works


## Command routing and context menus

Run the action unit tests to check the header and folder context menu routes,
their arguments, and their tab targets. The sidebar and breadcrumb tests
verify that their commands carry the selected entity or ancestor. Adding a
general application action requires a routing test.

```sh
cargo test --locked --all-features app::action_tests
cargo test --locked --all-features breadcrumb_commands_use_the_clicked_ancestor
```

The menu replay opens menus repeatedly, dismisses them with Escape or an
outside click, checks that the covered list rows repaint, and opens the
selected folder in a new tab. It also exercises the sidebar, breadcrumbs,
the File menu, and dismissal from an active search.

Build the binary against the patched toolkit. From a disposable COSMIC Files
checkout, create a sibling checkout of the pinned libcosmic revision:

```sh
git clone https://github.com/pop-os/libcosmic.git ../libcosmic
git -C ../libcosmic checkout --detach be7937d5c2495d002311709d0e68c3f8f845265a
git -C ../libcosmic submodule update --init --recursive
git -C ../libcosmic apply "$PWD/patches/libcosmic-menu-dismissal.patch"
```

Append the override to the disposable COSMIC Files checkout's `Cargo.toml`:

```toml
[patch."https://github.com/pop-os/libcosmic.git"]
libcosmic = { path = "../libcosmic" }
iced_accessibility = { path = "../libcosmic/iced/accessibility" }
```

The replay requires Xvfb, Python with Xlib and Pillow, xclip, and Tesseract.
Supply Weston with its X11 backend to test Files as a native Wayland client
inside a private compositor.

```sh
cargo build --release --bin cosmic-files
python3 scripts/check-context-menus.py --binary target/release/cosmic-files
python3 scripts/check-context-menus.py --binary target/release/cosmic-files --weston weston
```

Pass `--evidence` with a new directory to retain the screenshots and logs.

## Experimental local filename index

The Linux-only index is disabled in the default build and accepts up to three
explicit absolute roots through `COSMIC_FILES_SEARCH_INDEX_ROOTS`. Launch the
experimental build with a colon-separated list of local paths.

```sh
cargo build --release --features experimental-search-index
COSMIC_FILES_SEARCH_INDEX_ROOTS=/absolute/test-root target/release/cosmic-files /absolute/test-root
```

Search that root with **Folder and subfolders** and **Show hidden files** off.
The initial direct scan builds an in-memory snapshot. Repeat the same search
to exercise indexed lookup. The search panel reports which path ran, the
indexed name count, and the age of the snapshot. **Search directly** reruns
the same query with the direct scanner. Unset the environment variable to
exercise the direct-only build path. Network scopes and other search modes
continue to use direct scanning.

Each lookup checks directory identity, permissions, timestamps, hidden-manifest
metadata and nested mounts. Changed coverage triggers a new direct scan.
Each indexed hit reads current file metadata before ranking and applying
filters. The prototype caps each root at 100,000 names and an estimated 32 MiB.
Directories that cannot be checked leave the root on the direct scanner.
There is no durable cache or idle worker. Exit the app to discard its cache
and remove a root from the environment variable before the next launch.
For actual reconciliation and retained-result measurements, use the same
fixture with the index disabled and enabled, comparing direct, rebuild and
verified indexed trace phases. Include matches, ranks, directory changes,
permission changes, and mount changes in both runs.
