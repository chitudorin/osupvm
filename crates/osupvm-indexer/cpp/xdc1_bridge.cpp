#define XDC1_NO_MAIN
#include "xdc1.cpp"

#include <cstddef>
#include <sstream>
#include <string>

extern "C" int osupvm_xdc1_analyse(
    const char* osu_text,
    size_t len,
    double rate,
    double* out_rating,
    double* out_rating_rice
) {
    if (!osu_text || len == 0 || !(rate > 0.0) || !out_rating || !out_rating_rice) {
        return -1;
    }
    try {
        std::string text(osu_text, len);
        std::istringstream ss(text);
        const auto raw = chart::parse_osu(ss);
        if (raw.size() < 2) {
            return -2;
        }
        const auto notes = chart::notes_at(raw, rate);
        if (notes.size() < 2) {
            return -3;
        }
        const auto res = xdc1::analyse(notes);
        *out_rating = res.rating;
        *out_rating_rice = res.rating_rice;
        return 0;
    } catch (...) {
        return -4;
    }
}
