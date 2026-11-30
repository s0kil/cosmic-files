# COSMIC Files accessibility patches

The Iced patch publishes the widget tree through the Winit AccessKit adapter. The libcosmic patch sends button actions to the addressed widget. Together they enabled AT-SPI file-row selection, file-list updates after creating a file, and search status in the COSMIC Files roadmap build.

## Reproduce the patched build

From a disposable checkout of this branch, clone libcosmic beside COSMIC Files and initialize its pinned Iced submodule.

```sh
git clone https://github.com/pop-os/libcosmic.git ../libcosmic
git -C ../libcosmic checkout --detach be7937d5c2495d002311709d0e68c3f8f845265a
git -C ../libcosmic submodule update --init --recursive
git -C ../libcosmic apply "$PWD/patches/accessibility/libcosmic-accesskit-button-target.patch"
git -C ../libcosmic/iced apply "$PWD/patches/accessibility/iced-accesskit-tree-bridge.patch"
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
