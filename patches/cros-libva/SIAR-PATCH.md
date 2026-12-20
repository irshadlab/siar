# cros-libva 0.0.13 — SIAR patch

Vendored from crates.io `cros-libva 0.0.13` (BSD-3-Clause, ChromiumOS Authors). `0.0.13` is the
latest release and its `src/` is byte-identical to `0.0.12`, so bumping the version alone does
not fix the build.

## Problem

`src/buffer/vp9.rs`, `EncPictureParameterBufferVP9::new` builds the bindgen struct
`VAEncPictureParameterBufferVP9` by naming every field. `build.rs` generates the struct from the
*system* libva headers, and newer libva added `seg_id_block_size: u8` and `va_reserved8: [u8; 3]`
(taken out of `va_reserved`; struct size unchanged), so against such headers:

    error[E0063]: missing fields `seg_id_block_size` and `va_reserved8` in initializer of
    `_VAEncPictureParameterBufferVP9`

## Fix

Replace `va_reserved: Default::default(),` with `..Default::default()`. bindgen runs with
`derive_default(true)`, so this zero-fills whichever trailing fields the installed libva has and
compiles against old and new headers alike. Zero is correct: libva documents
`seg_id_block_size == 0` as the default (16x16) and the reserved fields must be zero.

## Removing this patch

Drop the `cros-libva` line from `[patch.crates-io]` in the workspace `Cargo.toml` once an
upstream release (> 0.0.13) initialises that struct with `..Default::default()` (or sets the new
fields behind a libva version cfg).
