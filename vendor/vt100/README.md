# Vendored vt100

This is `vt100` 0.15.2 (MIT, see `LICENSE`), patched locally for grapheme-aware
PTY screen cells:

- `src/cell.rs` stores cell contents in a `String` instead of a fixed six-char
  array, so ZWJ emoji sequences and other multi-codepoint graphemes are not
  truncated.
- `src/screen.rs` appends combining/ZWJ/emoji-modifier codepoints to the
  previous cell's grapheme cluster and uses `UnicodeWidthStr` to update cell
  width, matching how Neovim positions the terminal cursor for a grapheme
  cluster.
- `src/screen.rs` replaces the deprecated `u8::max_value()` call with
  `u8::MAX`.

Re-evaluate this patch when upgrading `vt100`; remove it if upstream supports
grapheme-cluster cells.
