#include <avif/avif.h>

// Keep the versioned decoder layout private to libavif's own headers.
// The caller owns a fresh decoder and retains ownership after this call.
void imglean_avif_set_limits(avifDecoder *decoder, uint32_t dimension, uint32_t pixels) {
    decoder->imageDimensionLimit = dimension;
    decoder->imageSizeLimit = pixels;
}
