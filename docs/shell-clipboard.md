# Shell clipboard history

Port of `src/shell/clipboard/` at Cutefish compositor `e6f5c43e3d4bf772a574af28801e6d5046f64766`.
This is the shell's optional history, not the underlying clipboard or an alternate Wayland protocol.

| Source | Rust implementation | Verified behavior |
|---|---|---|
| `clipboard_store` | `src/shell/clipboard/clipboard_store.rs` | MIME preference and password hints, 16 MiB limit, UTF-16 index clipping, ordered binary payload/metadata persistence, 0700 directory and 0600 files, deduplication, eviction, cleanup on reload, asynchronous clear/re-copy and canceled body reads. Preexisting short body keys remain readable. |
| `clipboard_monitor` | `src/shell/clipboard/clipboard_monitor.rs` | Actual Seat selection and event-loop pipes, incremental reads, 2 s read deadline, known-own selection, immutable shared text aliases and transfer completion after source replacement. |
| `clipboard_history` | `src/shell/clipboard/clipboard_history.rs` | Filter/list model, asynchronous icon lookup, localized labels and local copy time, serial-ordered restoration, exact D-Bus `org.cutefish.ClipboardHistory`, path `/ClipboardHistory`, method `toggle`. |
| `shell/common/mime_icons` | `src/shell/common/mime_icons.rs` | Source's ordered globs/icons (not a full MIME engine) and bounded 512-byte sniff fallback. |
| `clipboard_picker` and nonvisual `clipboard_picker_view` | `src/shell/clipboard/clipboard_picker{,_images}.rs` | Existing native shell surface/Picker role; center in resting work area, blur material, borrowed keyboard, filter/clear and navigation, paste/copy, native Toolkit PNG/bitmap fit and worker lifecycle for thumbnails/previews. |
| `WindowManager::sendPaste` | `src/wm/window_manager/paste.rs` | Actual Seat delivery, layout lookup, terminal shift, 20 ms retry / 2 s deadline, no paste to lock screen, nonapplication or borrowed focus. |

**Scope.** The default picker provides the original shell surface/state and decoded images. With `gpui-content`, `ClipboardPickerContent` binds actual Toolkit `TextFieldView`, recycled `ListView`, `Label`, `ImageView`, and confirmation buttons to the same source picker. It does not create another native window, seat, clipboard service, or history. The root retains a weak picker reference, routes navigation/clear/copy/paste through the existing controller, and checks the entry key across pointer press and release. Source notifications coalesce on the GPUI foreground dispatcher. The production host must mount this content into the existing picker `ShellWindowSurface` and initialize the Toolkit App first. Stock GPUI/Toolkit lacks source WrapAnywhere text wrapping; native word wrapping and clipping are used instead. The pinned Toolkit TextField also has a stock intrinsic width and 35 px height: the source 696 × 40 px search-field hit geometry needs the separately verified, default-preserving Toolkit preferred-size API. The ordinary pinned build does not claim that geometry. An isolated native host proof with that local companion has exercised actual search input, far-right caret placement and source paste/focus restoration; the production platform-services owner is still a separate integration boundary. This content-only milestone does not certify an actual compositor-rendered desktop or send clipboard contents to a system session during testing. The default history directory keeps Cutefish's original path. Linux paths that are not valid UTF-8 display lossily in Rust string metadata; payloads themselves are bytes.

**Build/test.** The pinned Lawn Toolkit's `native-locale` feature supplies the ICU4C-backed source-compatible short clock format. Install the platform ICU4C development package (`libicu-dev` on Debian), in addition to existing project requirements. No alternate formatter/clipboard backend is selected.

```sh
cargo test --locked --test shell_clipboard --test shell_clipboard_picker --test data_control_protocol
cargo test --locked --lib shell::common::mime_icons
```

These tests use temporary history directories, synthetic bytes, anonymous pipes, an in-process D-Bus peer and a native anonymous Wayland client/compositor pair. Buffer-mapping tests use a fixture-supplied bitmap to exercise the real role and focus, not to simulate a rendered picker UI. The PNG preview test decodes actual PNG bytes and checks dimensions and colors.

Optional real GPUI view fixture (same source picker/Seat, isolated TestApp):
```sh
cargo test --locked --features gpui-content-test --test shell_clipboard_picker actual_gpui_picker_edit_navigation_overlay_and_row_click_use_source_owner -- --exact
```
