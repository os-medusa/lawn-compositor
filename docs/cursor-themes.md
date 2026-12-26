# Scalable cursor themes

Lawn supports the KDE Plasma SVG cursor theme layout alongside XCursor:

```text
~/.local/share/icons/MyTheme/
  index.theme
  cursors/                         # legacy XCursor fallback
  cursors_scalable/
    default/
      metadata.json
      default.svg
    wait/
      metadata.json
      wait-01.svg
      wait-02.svg
```

Use the existing Appearance/CursorTheme and CursorSize settings. For each
shape, the compositor tries its vector version and then the legacy
XCursor file, following existing aliases and theme inheritance. For
example, a 32x32 SVG canvas representing a nominal 24-unit cursor has:

```json
[
  {"filename":"default.svg","hotspot_x":4,"hotspot_y":4,"nominal_size":24}
]
```

Animated shapes use multiple entries, with a positive `delay` in
milliseconds for each frame. SVG files remain data: no external resources,
embedded raster image decoding, script execution or native SVG animation.
The parser bounds file sizes, frame count, canvas and raster dimensions;
invalid/missing vector shapes fall back to XCursor.

Software composition uses the existing cached premultiplied cursor frames.
The hardware path rasterizes the vector at the real output scale and
scales cursor hotspot coordinates by the same factor. A hardware cursor
plane still receives actual pixels, not SVG instructions. Oversized or
unsupported cursor images use the existing software fallback. Clients
using Wayland cursor-shape receive these compositor-side cursors; clients
that supply their own cursor buffers still need their own cursor support.
Lawn uploads a rasterized static root cursor to XWayland, while X11 clients
that load their own cursors still need XCursor files.
This feature does not introduce a new cursor protocol or an animated
desktop pet. The format follows the KDE [SVG cursor theme description](https://invent.kde.org/plasma/breeze/-/blob/master/cursors/svg-cursor-format.md).
