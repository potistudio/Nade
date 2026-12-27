# Testing without a window

Nade runs without a window or a display, both in tests and to take pictures of
the interface. The driver is `crates/nade/src/app/headless.rs`; it stands in for
the iced runtime and feeds the real `App`.

## Tests

`cargo test -p nade headless` runs the whole app from input to project, preview
and files. Tests are in `crates/nade/src/app/headless/tests.rs`:

```rust
let (mut headless, _turn) = start();
headless.click_text("Badge");
headless.key(Named::Delete, Modifiers::empty());
headless.command("z");
assert!(headless.find_text("Badge").is_some());
```

- Every step returns once its tasks and rendered frames are done; no sleeping.
- Time stands still. `advance` lets it pass, so playback is exact.
- File dialogs never open. `app.host.dialogs.answer(…)` prepares the next
  answer; without one the dialog counts as cancelled.
- `click_text` finds widgets. What a canvas draws (timeline, curves, viewer) is
  clicked by position with `click`.
- The interface is drawn by tiny-skia and the preview on the CPU, so no GPU is
  needed. Playback is silent.

Not covered: `App::subscription` (the driver does its work by hand, except
watching footage folders), sound, and the native menu bar on macOS.

## Pictures

```bash
NADE_SCREENSHOT=out.png NADE_SCREENSHOT_SCENE='select=Title;time=0.5' cargo run
```

Debug builds only. The picture is 2560×1440 (1280×720 at 2×) and includes the
viewer's picture, on the GPU if there is one. The steps a scene can have are
listed in `crates/nade/src/devtools.rs`. With `NADE_SCREENSHOT_SCENE` alone the
scene is staged in a window.
