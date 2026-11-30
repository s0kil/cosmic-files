# COSMIC Files accessibility patches

These patches enable the accessibility tree and control interactions in the COSMIC Files roadmap build.

- `iced-accesskit-tree-bridge.patch` publishes the widget tree and updates through the Winit AccessKit adapter.
- `iced-sensor-a11y.patch` forwards accessibility nodes through Iced's Sensor wrapper so its child controls remain exposed.
- `libcosmic-accesskit-button-target.patch` sends button actions to the addressed widget.
- `libcosmic-modal-a11y.patch` exposes the active modal with its rendered layout so screen readers can reach it.
- `../libcosmic-menu-dismissal.patch` keeps the responsive menu in the window, resets pointer state and redraws after dismissal, and consumes Escape so the underlying search stays open.
- `libcosmic-tabs-and-dropdown-a11y.patch` exposes tab names and selection, plus dropdown values, expansion state, and actions.
- `libcosmic-search-input-a11y.patch` exposes the name and text of non-secure search fields and supports accessibility focus.
- `accesskit-atspi-expanded-state.patch` exposes expandable, collapsed, and expanded states on Linux.

## Reproduce the patched build

From a disposable checkout of this branch, clone libcosmic beside COSMIC Files and initialize its pinned Iced submodule.

```sh
git clone https://github.com/pop-os/libcosmic.git ../libcosmic
git -C ../libcosmic checkout --detach be7937d5c2495d002311709d0e68c3f8f845265a
git -C ../libcosmic submodule update --init --recursive
git -C ../libcosmic apply "$PWD/patches/accessibility/libcosmic-accesskit-button-target.patch"
git -C ../libcosmic apply "$PWD/patches/accessibility/libcosmic-modal-a11y.patch"
git -C ../libcosmic apply "$PWD/patches/libcosmic-menu-dismissal.patch"
git -C ../libcosmic apply "$PWD/patches/accessibility/libcosmic-tabs-and-dropdown-a11y.patch"
git -C ../libcosmic apply "$PWD/patches/accessibility/libcosmic-search-input-a11y.patch"
git -C ../libcosmic/iced apply "$PWD/patches/accessibility/iced-accesskit-tree-bridge.patch"
git -C ../libcosmic/iced apply "$PWD/patches/accessibility/iced-sensor-a11y.patch"
git clone https://github.com/wash2/accesskit.git ../accesskit
git -C ../accesskit checkout --detach 6c20249d3b9fd45e7002efad9f6b6171a9257912
git -C ../accesskit apply "$PWD/patches/accessibility/accesskit-atspi-expanded-state.patch"
```

Append the local dependency override to the disposable COSMIC Files checkout's `Cargo.toml`.

```toml
[patch."https://github.com/pop-os/libcosmic.git"]
libcosmic = { path = "../libcosmic" }
iced_accessibility = { path = "../libcosmic/iced/accessibility" }

[patch."https://github.com/wash2/accesskit"]
accesskit = { path = "../accesskit/common" }
accesskit_atspi_common = { path = "../accesskit/platforms/atspi-common" }
accesskit_consumer = { path = "../accesskit/consumer" }
accesskit_macos = { path = "../accesskit/platforms/macos" }
accesskit_unix = { path = "../accesskit/platforms/unix" }
accesskit_windows = { path = "../accesskit/platforms/windows" }
accesskit_winit = { path = "../accesskit/platforms/winit" }
```

Build with accessibility enabled and run the isolated smoke test. The prerequisites are in [TESTING.md](../../TESTING.md#accessibility).

```sh
cargo build --release --features a11y --bin cosmic-files
scripts/check-accessibility.sh target/release/cosmic-files
```
