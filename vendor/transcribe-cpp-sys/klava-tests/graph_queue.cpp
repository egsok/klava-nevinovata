// The Q8_0 and F32 matrix products share one work counter per thread pool.
// A node that starts with the counter its neighbour left behind would skip or
// repeat tiles without any error. So run several products as one graph and
// require the same bits as each product computed alone.

#include "ggml-alloc.h"
#include "ggml-backend.h"
#include "ggml-cpu.h"
#include "ggml.h"

#include <cmath>
#include <cstdio>
#include <cstring>
#include <random>
#include <vector>

namespace {

struct Shape {
    const char * name;
    ggml_type    a, b;
    int          k, m, n, slices;
};

// Order matters: every kind of queue has a neighbour of another kind.
const Shape shapes[] = {
    { "q8 queue",         GGML_TYPE_Q8_0, GGML_TYPE_F32,  64, 256, 16, 1  },
    { "q8 queue again",   GGML_TYPE_Q8_0, GGML_TYPE_F32,  96, 260, 24, 1  },
    { "f32 slices",       GGML_TYPE_F32,  GGML_TYPE_F32,  35, 64,  32, 16 },
    { "q8 packed source", GGML_TYPE_Q8_0, GGML_TYPE_Q8_0, 64, 256, 16, 1  },
    { "vec_dot",          GGML_TYPE_Q8_0, GGML_TYPE_F32,  64, 256, 1,  1  },
    { "q8 with tails",    GGML_TYPE_Q8_0, GGML_TYPE_F32,  64, 257, 17, 1  },
};
constexpr int n_shapes = sizeof(shapes) / sizeof(shapes[0]);

bool fill(ggml_tensor * t, std::mt19937 & rng) {
    std::vector<float> v(ggml_nelements(t));
    for (auto & x : v) {
        x = (static_cast<int>(rng() % 65535) - 32767) * 0.0000317f;
    }
    if (t->type == GGML_TYPE_F32) {
        ggml_backend_tensor_set(t, v.data(), 0, v.size() * sizeof(float));
        return true;
    }
    std::vector<unsigned char> bytes(ggml_nbytes(t));
    if (ggml_quantize_chunk(t->type, v.data(), bytes.data(), 0, ggml_nrows(t), t->ne[0], nullptr) != bytes.size()) {
        return false;
    }
    ggml_backend_tensor_set(t, bytes.data(), 0, bytes.size());
    return true;
}

// NaN first: a skipped tile must not pass because of an old correct value.
void poison(ggml_tensor * t) {
    std::vector<float> v(ggml_nelements(t), NAN);
    ggml_backend_tensor_set(t, v.data(), 0, v.size() * sizeof(float));
}

std::vector<float> get(ggml_tensor * t) {
    std::vector<float> v(ggml_nelements(t));
    ggml_backend_tensor_get(t, v.data(), 0, v.size() * sizeof(float));
    return v;
}

int fail(const char * what, const char * name, int threads) {
    std::fprintf(stderr, "FAIL %s: %s, %d threads\n", what, name, threads);
    return 1;
}

}  // namespace

int main() {
    ggml_backend_t backend = ggml_backend_cpu_init();
    if (!backend) {
        return fail("backend", "init", 0);
    }

    ggml_context * ctx = ggml_init({ 4u << 20, nullptr, true });
    ggml_tensor *  out[2 * n_shapes];
    ggml_tensor *  in[2 * n_shapes][2];
    for (int i = 0; i < 2 * n_shapes; ++i) {
        const Shape & s = shapes[i % n_shapes];
        in[i][0]        = ggml_new_tensor_3d(ctx, s.a, s.k, s.m, s.slices);
        in[i][1]        = ggml_new_tensor_3d(ctx, s.b, s.k, s.n, s.slices);
        out[i]          = ggml_mul_mat(ctx, in[i][0], in[i][1]);
        ggml_set_output(out[i]);
    }
    ggml_cgraph * all = ggml_new_graph(ctx);
    ggml_cgraph * one[2 * n_shapes];
    for (int i = 0; i < 2 * n_shapes; ++i) {
        ggml_build_forward_expand(all, out[i]);
        one[i] = ggml_new_graph_custom(ctx, 16, false);
        ggml_build_forward_expand(one[i], out[i]);
    }
    ggml_backend_buffer_t buffer = ggml_backend_alloc_ctx_tensors(ctx, backend);
    if (!buffer) {
        return fail("buffer", "allocation", 0);
    }

    std::mt19937 rng(20261227);
    for (auto & pair : in) {
        if (!fill(pair[0], rng) || !fill(pair[1], rng)) {
            return fail("input", "quantize", 0);
        }
    }

    for (int threads : { 1, 2, 6, 8, 16, 24 }) {
        ggml_backend_cpu_set_n_threads(backend, threads);
        std::vector<std::vector<float>> expected(2 * n_shapes);
        for (int i = 0; i < 2 * n_shapes; ++i) {
            poison(out[i]);
            if (ggml_backend_graph_compute(backend, one[i]) != GGML_STATUS_SUCCESS) {
                return fail("single graph", shapes[i % n_shapes].name, threads);
            }
            expected[i] = get(out[i]);
            for (float x : expected[i]) {
                if (!std::isfinite(x)) {
                    return fail("single graph left a gap", shapes[i % n_shapes].name, threads);
                }
            }
        }
        for (int round = 0; round < 20; ++round) {
            for (auto * t : out) {
                poison(t);
            }
            if (ggml_backend_graph_compute(backend, all) != GGML_STATUS_SUCCESS) {
                return fail("graph", "compute", threads);
            }
            for (int i = 0; i < 2 * n_shapes; ++i) {
                const auto got = get(out[i]);
                if (std::memcmp(got.data(), expected[i].data(), got.size() * sizeof(float)) != 0) {
                    return fail("graph changed the bits", shapes[i % n_shapes].name, threads);
                }
            }
        }
        std::printf("ok %d threads, %d products x 20\n", threads, 2 * n_shapes);
    }

    ggml_backend_buffer_free(buffer);
    ggml_free(ctx);
    ggml_backend_free(backend);
    return 0;
}
