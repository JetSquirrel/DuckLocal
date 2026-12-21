# X11 input on Linux

DuckLocal's default Linux build uses GPUI Kit through `gpui_platform_linux`.
The copy of [zed-xim 0.3.0](https://crates.io/crates/zed-xim/0.3.0) here
retains its MIT license. The changes adapt [ShellRS's fix for fcitx 4](https://github.com/since2006/shell-rs/commit/c16177b97f442d03376b0a558ff4ad8bc8414cc0).

* `Cargo.toml` selects `xim-ctext` 0.5.1 to handle GB2312 runs interleaved
  with ASCII, including the ESC ( B designation.
* `src/client.rs` handles decoding errors without aborting the process.
  It drops an unreadable commit but still acknowledges synchronous requests.
  Preedit and reset handlers receive empty text on failure.

Remove the Cargo patch when the default GPUI Linux backend supports mixed
COMPOUND_TEXT and handles decoding failures without panicking.

To run the decoder regression tests outside the application workspace:

```sh
tmp=$(mktemp -d)
cp -R vendor/zed-xim "$tmp/"
cargo test --manifest-path "$tmp/zed-xim/Cargo.toml" --lib --features x11rb-client fcitx_tests
```
