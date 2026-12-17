# GemDive

Your computer, in conversation.

![GemDive visual identity](brand-board.png)

## GitHub description

GemDive is a voice-controlled desktop assistant built in Rust and powered by Gemini. Talk through a task, watch it use your mouse and keyboard, and interrupt or redirect it at any time.

## Using the kit

- For the repository social preview use `png/github-preview.png` at 1280 × 640.
- On a light surface use `svg/gemdive-ink.svg`. On a dark surface use `svg/gemdive-white.svg`. Both signatures use custom vector lettering. The wordmark files contain just the text. If the available width is below 120 px, use the mark alone.
- For a one-color imprint, use `svg/mark-ink.svg` or `svg/mark-white.svg`.
- For macOS use `icons/GemDive.icns`. The standalone app icon with transparent corners is also supplied as an SVG and a 1024 px PNG.
- For a cursor at 32 logical pixels use the outlined 32 px and 64 px PNGs at 1× and 2×. Place the hotspot at (2, 2) logical pixels from the top left. Preview against light and dark backgrounds before shipping. The cursor is a visual asset and does not implement input handling.
- Use the SVG masters as standalone image files. If combining several SVGs inline, namespace their internal gradient and clip IDs.

## Palette

| Name | Hex | Use |
| --- | --- | --- |
| Midnight | `#0A1230` | Text, dark surfaces |
| Cobalt | `#164BFF` | Active elements, white type |
| Glacier | `#43F0F7` | Highlights, dark type |
| Frost | `#F1F7FF` | Light backgrounds |

The brand board pairs custom GemDive lettering with Helvetica Neue and Menlo for supporting copy. System sans-serif and monospace fonts are suitable substitutes.
