#pragma once
#include <stdint.h>
#include <stdbool.h>

#if defined(__VXE__) || defined(__VXE2__)
#include <vecintrin.h>
#endif

#ifdef _MSC_VER
#define NOINLINE __declspec(noinline)
#else
#define NOINLINE __attribute__((__noinline__))
#endif

#ifdef __cplusplus
extern "C" {
#endif

struct ggml_tensor;
bool llamafile_sgemm_f32_slices(const struct ggml_compute_params * params, struct ggml_tensor * dst);

// single_packed = true lets the threads share current_chunk as a tile queue.
// The caller must have set it to nth and passed a barrier since, and must make
// only one such call per graph node. Otherwise tiles are silently skipped.
bool llamafile_sgemm(const struct ggml_compute_params * params, int64_t, int64_t, int64_t,
                     const void *, int64_t, const void *, int64_t, void *, int64_t,
                     int, int, int, bool single_packed);

#ifdef __cplusplus
}
#endif
