// Only plain views cross into the /arch:AVX2 translation unit. In particular
// it must not emit externally shared STL functions compiled for AVX2.
#pragma once
#include <stdint.h>

namespace transcribe::gigaam::screen {
constexpr int width = 320;
enum class Isa { none, avx2, vnni };
enum class Status { ok, unsupported, environment, weights, input, scale, bounds, empty, dense };

struct Frame {
    int words[width/4];
    float s, xnorm, err, znorm;
    Status pack(const float * x, int top);
};

struct KernelWeights {
    Isa isa;
    int stride;
    const int8_t * values;
    const float * norm, * error, * scale, * bias;
};
struct KernelScratch {
    const Frame * frames;
    float * lower_max, * upper;
};

// Row and frame counts must be multiples of four. Width is unrestricted.
void rows_avx(const float * w, const float * x, const float * bias, int rows, int n, float * dst);
void frames_avx(const float * w, const float * x, int frames, int n, int rows, float * dst);
} // namespace transcribe::gigaam::screen
