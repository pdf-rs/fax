# CCITT Group 3 and 4 image encodings.

Supports Group 4 encoding and Group 3 and 4 decoding.

The [unified decoder](src/unified/mod.rs) handles Group 3 1D, mixed Group 3, and
Group 4, covering PDF `CCITTFaxDecode` parameters (ISO 32000-1 §7.4.6) and
height-delimited TIFF strips. Its streaming and callback APIs yield canonical
color-change positions and optional 1-bit packed rows for each scanline.

You can ask questions on [Zulip](https://type.zulipchat.com/#narrow/stream/209232-pdf/topic/fax.20.2F.20master)

## License

MIT
