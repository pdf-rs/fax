CCITT TIFF strips and single-strip TIFF fixtures stored as ASCII hex.

- strip19x6-*.raw.hex: 19x6 synthetic MIT bitmap encoded with libtiff 4.7.0,
  Pillow 12.3.0, and ImageMagick.
- libtiff-g3-2d-176x8.raw.hex: 176x8 Group 3 2D strip generated with
  `tiffcp -c g3:2d` from `test-files/errors/786.tif`.
- libtiff-g3-2d-*.tif.hex & libtiff-wide-2700-*.tif.hex: synthetic MIT
  bitmaps encoded with libtiff 4.7.0 (`tiffcp`) and verified against
  `tifftopnm`.
