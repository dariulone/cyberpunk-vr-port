#include "vg_giant_page.hpp"

extern "C" int cvr_vgg_unpack(const uint8_t* packed, uint64_t bytes, uint32_t* page) { return vg_page::unpack(packed, size_t(bytes), page) ? 1 : 0; }
