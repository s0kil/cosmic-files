# COSMIC Files accessibility patches

These patches enable the accessibility tree and control interactions in the COSMIC Files roadmap build.

- `iced-accesskit-tree-bridge.patch` publishes the widget tree and updates through the Winit AccessKit adapter.
- `iced-sensor-a11y.patch` forwards accessibility nodes through Iced's Sensor wrapper so its child controls remain exposed.
- `libcosmic-accesskit-button-target.patch` sends button actions to the addressed widget.
- `libcosmic-tabs-and-dropdown-a11y.patch` exposes tab names and selection, plus dropdown values, expansion state, and actions.
- `libcosmic-search-input-a11y.patch` exposes the name and text of non-secure search fields and supports accessibility focus.

## Reproduce the patched build

From a disposable checkout of this branch, clone libcosmic beside COSMIC Files and initialize its pinned Iced submodule.

```sh
git clone https://github.com/pop-os/libcosmic.git ../libcosmic
git -C ../libcosmic checkout --detach be7937d5c2495d002311709d0e68c3f8f845265a
git -C ../libcosmic submodule update --init --recursive
git -C ../libcosmic apply "$PWD/patches/accessibility/libcosmic-accesskit-button-target.patch"
git -C ../libcosmic apply "$PWD/patches/accessibility/libcosmic-tabs-and-dropdown-a11y.patch"
git -C ../libcosmic apply "$PWD/patches/accessibility/libcosmic-search-input-a11y.patch"
git -C ../libcosmic/iced apply "$PWD/patches/accessibility/iced-accesskit-tree-bridge.patch"
git -C ../libcosmic/iced apply "$PWD/patches/accessibility/iced-sensor-a11y.patch"
```

Append the local dependency override to the disposable COSMIC Files checkout's `Cargo.toml`.

```toml
[patch."https://github.com/pop-os/libcosmic.git"]
libcosmic = { path = "../libcosmic" }
iced_accessibility = { path = "../libcosmic/iced/accessibility" }
```

Build with accessibility enabled and run the isolated smoke test. The prerequisites are in [TESTING.md](../../TESTING.md#accessibility).

```sh
cargo build --features a11y --bin cosmic-files
scripts/check-accessibility.sh target/debug/cosmic-files
```
