#include "vg_giant_page.hpp"

#include <limits>

extern "C" int cvr_vgg_unpack(const uint8_t* packed, uint64_t bytes, uint32_t* page) {
    if (!packed || !page || bytes > std::numeric_limits<size_t>::max()) return 0;
    try {
        return vg_page::unpack(packed, size_t(bytes), page) ? 1 : 0;
    } catch (...) {
        return 0;
    }
}
