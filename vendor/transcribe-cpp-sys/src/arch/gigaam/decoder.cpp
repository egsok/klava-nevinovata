// arch/gigaam/decoder.cpp - GigaAM RNN-T / CTC greedy decode on host.
//
// The decoder is tiny (1 LSTM layer of 320, single joint linear) so per-step
// compute fits in CPU cache; running on host avoids backend dispatch overhead
// for the inner symbol-loop. PyTorch nn.LSTM stores gate weights concatenated
// [4*hidden, hidden] in (i, f, g, o) order; the converter emits Wx/Wh in that
// layout and collapses bias_ih + bias_hh into one [4*hidden] bias, which the
// host LSTM step reads directly.

#include "decoder.h"

#include "ggml-backend.h"
#include "ggml.h"
#include "gigaam.h"
#include "transcribe-debug.h"
#include "transcribe-log.h"
#include "weights.h"

#if defined(_MSC_VER) && defined(_M_X64) && !defined(__clang__) && !defined(_M_ARM64EC)
#    include <emmintrin.h>
#    define GIGAAM_MSVC_SSE2 1
#else
#    define GIGAAM_MSVC_SSE2 0
#endif

#if TRANSCRIBE_HAS_BLAS
#    ifdef __APPLE__
#        include <Accelerate/Accelerate.h>
#    else
#        include <cblas.h>
#    endif
#endif

#if defined(TRANSCRIBE_GIGAAM_REQUIRE_SCREEN) && \
    !(defined(TRANSCRIBE_GIGAAM_SCREEN) && GIGAAM_MSVC_SSE2 && !TRANSCRIBE_HAS_BLAS && \
      (defined(_M_FP_PRECISE) || defined(_M_FP_STRICT)))
#    error "GigaAM class screening is required but this build would silently leave it out"
#endif

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <memory>
#include <vector>

namespace transcribe::gigaam {

namespace {

// Copy a ggml tensor's data into a host f32 vector, dequantizing if needed.
// F32 takes the fast path; F16/BF16/Q*/IQ* stage raw bytes off the backend and
// walk ggml's to_float trait. Runs once at load time, so the per-step hot path
// pays nothing.
void readback_f32(const ggml_tensor * t, std::vector<float> & out) {
    if (t == nullptr) {
        out.clear();
        return;
    }
    const size_t n = static_cast<size_t>(ggml_nelements(t));
    out.assign(n, 0.0f);
    if (n == 0) {
        return;
    }

    if (t->type == GGML_TYPE_F32) {
        ggml_backend_tensor_get(t, out.data(), 0, n * sizeof(float));
        return;
    }

    const auto * tt = ggml_get_type_traits(t->type);
    if (tt == nullptr || tt->to_float == nullptr) {
        log_msg(TRANSCRIBE_LOG_LEVEL_ERROR, "gigaam decoder: tensor \"%s\" type %s has no to_float", t->name,
                ggml_type_name(t->type));
        out.clear();
        return;
    }
    const size_t         nbytes = ggml_nbytes(t);
    std::vector<uint8_t> raw(nbytes);
    ggml_backend_tensor_get(t, raw.data(), 0, nbytes);
    tt->to_float(raw.data(), out.data(), static_cast<int64_t>(n));
}

inline float sigmoidf(float x) {
    return 1.0f / (1.0f + std::exp(-x));
}

#if !TRANSCRIBE_HAS_BLAS
// Dot product for the no-BLAS build. Eight independent partial sums let the
// compiler vectorize without reassociating floats (a single running sum is a
// serial dependency it may not reorder). With GigaAM Multilingual-v2's
// 4027-class joint, the single-sum loop made decode as slow as encode on x86.
inline float dot_f32(const float * a, const float * b, int n) {
    float acc[8] = { 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f };
    int   j      = 0;
    for (; j + 8 <= n; j += 8) {
        for (int k = 0; k < 8; ++k) {
            acc[k] += a[j + k] * b[j + k];
        }
    }
    float sum = ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7]));
    for (; j < n; ++j) {
        sum += a[j] * b[j];
    }
    return sum;
}

// out[f] = dot(w, x + f * n) for four frames at once, so each load of w
// feeds four products. Same per-frame summation order as dot_f32.
#if GIGAAM_MSVC_SSE2
// Keep the scalar eight-way reduction tree and do not fuse multiply/add.
inline void dot4_f32(const float * w, const float * x, int n, float * out) {
    __m128 lo[4] = {}, hi[4] = {};
    int j = 0;
    for (; j + 8 <= n; j += 8) {
        const __m128 wl = _mm_loadu_ps(w + j);
        const __m128 wh = _mm_loadu_ps(w + j + 4);
        for (int f = 0; f < 4; ++f) {
            const float * p = x + static_cast<size_t>(f) * n + j;
            lo[f] = _mm_add_ps(lo[f], _mm_mul_ps(wl, _mm_loadu_ps(p)));
            hi[f] = _mm_add_ps(hi[f], _mm_mul_ps(wh, _mm_loadu_ps(p + 4)));
        }
    }
    for (int f = 0; f < 4; ++f) {
        float a[4];
        _mm_storeu_ps(a, _mm_add_ps(lo[f], hi[f]));
        float sum = (a[0] + a[1]) + (a[2] + a[3]);
        for (int r = j; r < n; ++r) {
            sum += w[r] * x[static_cast<size_t>(f) * n + r];
        }
        out[f] = sum;
    }
}
#else
inline void dot4_f32(const float * w, const float * x, int n, float * out) {
    const float * x0    = x;
    const float * x1    = x + n;
    const float * x2    = x + 2 * static_cast<size_t>(n);
    const float * x3    = x + 3 * static_cast<size_t>(n);
    float         a0[8] = { 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f };
    float         a1[8] = { 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f };
    float         a2[8] = { 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f };
    float         a3[8] = { 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f, 0.0f };
    int           j     = 0;
    for (; j + 8 <= n; j += 8) {
        for (int k = 0; k < 8; ++k) {
            const float wk = w[j + k];
            a0[k] += wk * x0[j + k];
            a1[k] += wk * x1[j + k];
            a2[k] += wk * x2[j + k];
            a3[k] += wk * x3[j + k];
        }
    }
    float *       acc[4] = { a0, a1, a2, a3 };
    const float * xs[4]  = { x0, x1, x2, x3 };
    for (int f = 0; f < 4; ++f) {
        const float * a   = acc[f];
        float         sum = ((a[0] + a[4]) + (a[1] + a[5])) + ((a[2] + a[6]) + (a[3] + a[7]));
        for (int r = j; r < n; ++r) {
            sum += w[r] * xs[f][r];
        }
        out[f] = sum;
    }
}
#endif
#endif

// y = W @ x + b, where W is [out, in] row-major (numpy shape), x is
// [in], b is [out]. b may be nullptr to skip the add.
void matvec_add(const float * W, const float * b, const float * x, int out, int in_dim, float * y) {
#if TRANSCRIBE_HAS_BLAS
    if (b != nullptr) {
        std::memcpy(y, b, static_cast<size_t>(out) * sizeof(float));
    } else {
        std::fill(y, y + out, 0.0f);
    }
    cblas_sgemv(CblasRowMajor, CblasNoTrans, out, in_dim, 1.0f, W, in_dim, x, 1, 1.0f, y, 1);
#else
    int i = 0;
#if GIGAAM_MSVC_SSE2
    for (; i + 4 <= out; i += 4) {
        dot4_f32(x, W + static_cast<size_t>(i) * in_dim, in_dim, y + i);
        if (b) {
            for (int k = 0; k < 4; ++k) {
                y[i + k] = b[i + k] + y[i + k];
            }
        }
    }
#endif
    for (; i < out; ++i) {
        const float * row = W + static_cast<size_t>(i) * in_dim;
        y[i]              = ((b != nullptr) ? b[i] : 0.0f) + dot_f32(row, x, in_dim);
    }
#endif
}

#if !TRANSCRIBE_HAS_BLAS
void project_frames(const float * weights, const float * encoded, int frames, int width, int rows, float * dst) {
    int t = 0;
#if GIGAAM_MSVC_SSE2
    for (; t + 4 <= frames; t += 4) {
        const float * block = encoded + static_cast<size_t>(t) * width;
        for (int j = 0; j < rows; ++j) {
            float values[4];
            dot4_f32(weights + static_cast<size_t>(j) * width, block, width, values);
            for (int k = 0; k < 4; ++k) {
                dst[static_cast<size_t>(t + k) * rows + j] = values[k];
            }
        }
    }
#endif
    for (; t < frames; ++t) {
        matvec_add(weights, nullptr, encoded + static_cast<size_t>(t) * width, rows, width,
                   dst + static_cast<size_t>(t) * rows);
    }
}
#endif

}  // namespace

// Build host buffers for the predictor + joint weights. Reads back from
// the backend exactly once at load time; the decode loop then iterates
// the host floats.
transcribe_status build_host_decoder_weights(const GigaamWeights & w,
                                             const GigaamHParams & hp,
                                             HostDecoderWeights &  out) {
    if (hp.head_kind == HeadKind::CTC) {
        readback_f32(w.ctc_head.weight, out.ctc_w);
        readback_f32(w.ctc_head.bias, out.ctc_b);
        return TRANSCRIBE_OK;
    }
    // RNN-T.
    readback_f32(w.predictor.embed_w, out.pred_embed);
    out.lstm_Wx.resize(hp.pred_n_layers);
    out.lstm_Wh.resize(hp.pred_n_layers);
    out.lstm_b.resize(hp.pred_n_layers);
    for (int i = 0; i < hp.pred_n_layers; ++i) {
        readback_f32(w.predictor.lstm[i].Wx, out.lstm_Wx[i]);
        readback_f32(w.predictor.lstm[i].Wh, out.lstm_Wh[i]);
        readback_f32(w.predictor.lstm[i].b, out.lstm_b[i]);
    }
    readback_f32(w.joint.enc_w, out.joint_enc_w);
    readback_f32(w.joint.enc_b, out.joint_enc_b);
    readback_f32(w.joint.pred_w, out.joint_pred_w);
    readback_f32(w.joint.pred_b, out.joint_pred_b);
    readback_f32(w.joint.out_w, out.joint_out_w);
    readback_f32(w.joint.out_b, out.joint_out_b);
#if defined(TRANSCRIBE_GIGAAM_SCREEN) && GIGAAM_MSVC_SSE2 && !TRANSCRIBE_HAS_BLAS
    const auto isa = screen::detect();
#if defined(_M_FP_PRECISE) || defined(_M_FP_STRICT)
    out.joint_screen.pack(out.joint_out_w, out.joint_out_b,
                          hp.joint_hidden == screen::width && w.joint.out_w != nullptr && w.joint.out_w->type == GGML_TYPE_Q8_0,
                          isa);
#else
    out.joint_screen.ready = screen::Status::environment;
#endif
    log_msg(TRANSCRIBE_LOG_LEVEL_INFO, "gigaam screen: isa=%d ready=%d classes=%d",
            int(isa), int(out.joint_screen.ready), int(hp.joint_n_classes));
#endif
    return TRANSCRIBE_OK;
}

// One LSTM step (single batch). Returns the new hidden vector (= LSTM
// output) into `h_out`, and the new cell state into `c_out`. Inputs:
//   x:      [pred_hidden] embedding (or zero on the first step)
//   h_prev: [pred_hidden]
//   c_prev: [pred_hidden]
//   Wx:     [4*pred_hidden, pred_hidden] flat row-major
//   Wh:     [4*pred_hidden, pred_hidden]
//   b:      [4*pred_hidden] (already collapsed bias_ih + bias_hh)
// Gate order is PyTorch (i, f, g, o), each block size `pred_hidden`.
static void lstm_step(const float * x,
                      const float * h_prev,
                      const float * c_prev,
                      const float * Wx,
                      const float * Wh,
                      const float * b,
                      int           H,
                      float *       h_out,
                      float *       c_out,
                      float *       scratch_gates,
                      const float * projected_x = nullptr) {
    // scratch_gates: [4*H]. Compute Wx @ x + Wh @ h_prev + b in place.
#if TRANSCRIBE_HAS_BLAS
    std::memcpy(scratch_gates, b, static_cast<size_t>(4 * H) * sizeof(float));
    cblas_sgemv(CblasRowMajor, CblasNoTrans, 4 * H, H, 1.0f, Wx, H, x, 1, 1.0f, scratch_gates, 1);
    cblas_sgemv(CblasRowMajor, CblasNoTrans, 4 * H, H, 1.0f, Wh, H, h_prev, 1, 1.0f, scratch_gates, 1);
#else
#if GIGAAM_MSVC_SSE2
#if defined(TRANSCRIBE_GIGAAM_SCREEN)
    if (projected_x) {
        screen::rows_avx(Wh, h_prev, projected_x, 4 * H, H, scratch_gates);
    } else
#endif
    for (int i = 0; i < 4 * H; i += 4) {
        float a[4], h[4];
        dot4_f32(x, Wx + static_cast<size_t>(i) * H, H, a);
        dot4_f32(h_prev, Wh + static_cast<size_t>(i) * H, H, h);
        for (int k = 0; k < 4; ++k) {
            scratch_gates[i + k] = (b[i + k] + a[k]) + h[k];
        }
    }
#else
    for (int i = 0; i < 4 * H; ++i) {
        const float * wx_row = Wx + static_cast<size_t>(i) * H;
        const float * wh_row = Wh + static_cast<size_t>(i) * H;
        scratch_gates[i]     = b[i] + dot_f32(wx_row, x, H) + dot_f32(wh_row, h_prev, H);
    }
#endif
#endif

    const float * gi = scratch_gates;
    const float * gf = scratch_gates + H;
    const float * gg = scratch_gates + 2 * H;
    const float * go = scratch_gates + 3 * H;

    for (int j = 0; j < H; ++j) {
        const float i_t   = sigmoidf(gi[j]);
        const float f_t   = sigmoidf(gf[j]);
        const float g_t   = std::tanh(gg[j]);
        const float o_t   = sigmoidf(go[j]);
        const float c_new = f_t * c_prev[j] + i_t * g_t;
        c_out[j]          = c_new;
        h_out[j]          = o_t * std::tanh(c_new);
    }
}

// One joint forward pass for batch=1, using a precomputed encoder
// projection (enc_proj = enc_w @ f_t + enc_b, hoisted out of the time
// loop in `decode_rnnt_greedy`):
//   pred_proj = pred_w @ g_t + pred_b          [joint_hidden]
//   logits    = out_w @ relu(enc_proj + pred_proj) + out_b   [n_classes]
//
// Returns the argmax token id.
static int joint_argmax(const HostDecoderWeights & h,
                        const float *              enc_proj,  // [joint_h]
                        const float *              g_t,       // [pred_hidden]
                        int                        pred_d,
                        int                        joint_h,
                        int                        n_classes,
                        std::vector<float> &       scratch_join,  // size joint_h
                        std::vector<float> &       scratch_logits) {
    scratch_join.assign(joint_h, 0.0f);
    scratch_logits.assign(n_classes, 0.0f);

    // pred_proj into scratch_join, then fuse `+ enc_proj` and ReLU.
    matvec_add(h.joint_pred_w.data(), h.joint_pred_b.data(), g_t, joint_h, pred_d, scratch_join.data());
    for (int i = 0; i < joint_h; ++i) {
        float v         = scratch_join[i] + enc_proj[i];
        scratch_join[i] = v > 0.0f ? v : 0.0f;
    }
    // logits = out_w @ relu + out_b. The reference applies log_softmax
    // but argmax is invariant under it, so we skip.
    matvec_add(h.joint_out_w.data(), h.joint_out_b.data(), scratch_join.data(), n_classes, joint_h,
               scratch_logits.data());

    int   best_idx = 0;
    float best_val = scratch_logits[0];
    for (int i = 1; i < n_classes; ++i) {
        if (scratch_logits[i] > best_val) {
            best_val = scratch_logits[i];
            best_idx = i;
        }
    }
    return best_idx;
}

struct SpanState {
    std::vector<float> projection;
#if defined(TRANSCRIBE_GIGAAM_SCREEN) && GIGAAM_MSVC_SSE2 && !TRANSCRIBE_HAS_BLAS
    screen::Scratch scratch;
#endif
};

// Score consecutive encoder frames while the predictor state is fixed.
// A blank does not update that state, so the scores stay valid through the
// first non-blank token. One matrix-vector operation projects the predictor,
// and one matrix operation projects all joint rows.
static void joint_argmax_span(const HostDecoderWeights & h,
                              const float *              enc_proj,
                              const float *              g_t,
                              int                        n_frames,
                              int                        pred_d,
                              int                        joint_h,
                              int                        n_classes,
                              SpanState &                state,
                              std::vector<float> &       join,
                              std::vector<float> &       logits,
                              std::vector<int> &         out_tokens) {
    auto & pred_proj = state.projection;
    if (pred_proj.empty()) {
        pred_proj.resize(joint_h);
#if defined(TRANSCRIBE_GIGAAM_SCREEN) && GIGAAM_MSVC_SSE2 && !TRANSCRIBE_HAS_BLAS
        if (h.joint_screen.ready == screen::Status::ok && joint_h % 4 == 0) {
            screen::rows_avx(h.joint_pred_w.data(), g_t, h.joint_pred_b.data(), joint_h, pred_d, pred_proj.data());
        } else
#endif
        matvec_add(h.joint_pred_w.data(), h.joint_pred_b.data(), g_t, joint_h, pred_d, pred_proj.data());
    }
    join.resize(static_cast<size_t>(n_frames) * joint_h);
    out_tokens.resize(n_frames);

    for (int t = 0; t < n_frames; ++t) {
        const float * enc_row  = enc_proj + static_cast<size_t>(t) * joint_h;
        float *       join_row = join.data() + static_cast<size_t>(t) * joint_h;
        for (int j = 0; j < joint_h; ++j) {
            const float value = enc_row[j] + pred_proj[j];
            join_row[j]       = value > 0.0f ? value : 0.0f;
        }
    }

#if defined(TRANSCRIBE_GIGAAM_SCREEN) && GIGAAM_MSVC_SSE2 && !TRANSCRIBE_HAS_BLAS && (defined(_M_FP_PRECISE) || defined(_M_FP_STRICT))
    if (joint_h == screen::width && h.joint_screen.classes == n_classes &&
        screen::select(h.joint_screen, join.data(), n_frames, state.scratch) == screen::Status::ok) {
        // Only leading blanks and the first non-blank are consumed.
        screen::exact(h.joint_screen, h.joint_out_w.data(), join.data(), state.scratch, n_frames, out_tokens.data(), dot_f32);
        return;
    }
#endif
    logits.resize(static_cast<size_t>(n_frames) * n_classes);
#if TRANSCRIBE_HAS_BLAS
    cblas_sgemm(CblasRowMajor, CblasNoTrans, CblasTrans, n_frames, n_classes, joint_h, 1.0f, join.data(), joint_h,
                h.joint_out_w.data(), joint_h, 0.0f, logits.data(), n_classes);
#else
    // Class-major: each output row is read once per span and dotted with
    // every frame's joint vector while it is in cache, instead of streaming
    // the whole [n_classes, joint_h] matrix once per frame.
    for (int i = 0; i < n_classes; ++i) {
        const float * w = h.joint_out_w.data() + static_cast<size_t>(i) * joint_h;
        int           t = 0;
        for (; t + 4 <= n_frames; t += 4) {
            float out[4];
            dot4_f32(w, join.data() + static_cast<size_t>(t) * joint_h, joint_h, out);
            for (int f = 0; f < 4; ++f) {
                logits[static_cast<size_t>(t + f) * n_classes + i] = out[f];
            }
        }
        for (; t < n_frames; ++t) {
            logits[static_cast<size_t>(t) * n_classes + i] =
                dot_f32(w, join.data() + static_cast<size_t>(t) * joint_h, joint_h);
        }
    }
#endif

    // Add the output bias during argmax instead of writing it to every row.
    for (int t = 0; t < n_frames; ++t) {
        float * row      = logits.data() + static_cast<size_t>(t) * n_classes;
        int     best_idx = 0;
        float   best_val = row[0] + h.joint_out_b[0];
        for (int i = 1; i < n_classes; ++i) {
            const float value = row[i] + h.joint_out_b[i];
            if (value > best_val) {
                best_val = value;
                best_idx = i;
            }
        }
        out_tokens[t] = best_idx;
    }
}

// Run RNN-T greedy decode against the encoder output. `encoded` is a
// host-side buffer laid out [T_enc * d_model] in T-major order (each
// contiguous d_model-sized chunk is one time step's encoder vector) —
// matches the rnnt.encoded reference dump.
//
// Returns the emitted token sequence (excluding blanks) and the
// per-token encoder frame indices.
transcribe_status decode_rnnt_greedy(const HostDecoderWeights & host,
                                     const GigaamHParams &      hp,
                                     const float *              encoded,
                                     int                        T_enc,
                                     int                        max_symbols_per_step,
                                     std::vector<int> &         out_tokens,
                                     std::vector<int> &         out_frames) {
    out_tokens.clear();
    out_frames.clear();

    const int H        = hp.pred_hidden;
    const int enc_d    = hp.enc_d_model;
    const int joint_h  = hp.joint_hidden;
    const int n_class  = hp.joint_n_classes;
    const int blank_id = n_class - 1;

    // Precompute encoder projection for every frame in one BLAS sgemm
    // (or a fallback loop). The joint's enc_w @ f_t + enc_b is independent
    // of decode state, so hoisting it out of the inner loop eliminates
    // O(iters) redundant matvecs and gives BLAS a single large matrix.
    std::vector<float> enc_proj_all(static_cast<size_t>(T_enc) * static_cast<size_t>(joint_h));
#if TRANSCRIBE_HAS_BLAS
    cblas_sgemm(CblasRowMajor, CblasNoTrans, CblasTrans, T_enc, joint_h, enc_d, 1.0f, encoded, enc_d,
                host.joint_enc_w.data(), enc_d, 0.0f, enc_proj_all.data(), joint_h);
#else
    int projected = 0;
#if defined(TRANSCRIBE_GIGAAM_SCREEN) && GIGAAM_MSVC_SSE2
    const bool wide = host.joint_screen.ready == screen::Status::ok;
    if (wide) {
        projected = T_enc / 4 * 4;
        screen::frames_avx(host.joint_enc_w.data(), encoded, projected, enc_d, joint_h, enc_proj_all.data());
    }
    // A token determines only the input term. The recurrent term changes on
    // every emission and must still be added after rounding b + Wx * embed.
    std::vector<std::unique_ptr<float[]>> cache(wide && H == screen::width ? n_class : 0);
#endif
    if (projected < T_enc) {
        project_frames(host.joint_enc_w.data(), encoded + static_cast<size_t>(projected) * enc_d,
                       T_enc - projected, enc_d, joint_h, enc_proj_all.data() + static_cast<size_t>(projected) * joint_h);
    }
#endif
    for (int t = 0; t < T_enc; ++t) {
        float * proj = enc_proj_all.data() + static_cast<size_t>(t) * joint_h;
        for (int j = 0; j < joint_h; ++j) {
            proj[j] += host.joint_enc_b[j];
        }
    }

    std::vector<float> h_cur(H, 0.0f);
    std::vector<float> c_cur(H, 0.0f);
    std::vector<float> h_next(H, 0.0f);
    std::vector<float> c_next(H, 0.0f);
    std::vector<float> gates(4 * H, 0.0f);
    std::vector<float> pred_in(H, 0.0f);  // embed lookup output
    std::vector<float> jh(joint_h, 0.0f);
    std::vector<float> logits(n_class, 0.0f);
    SpanState          span_state;
    std::vector<float> span_join;
    std::vector<float> span_logits;
    std::vector<int>   span_tokens;

    bool fresh = true;  // first step uses zero input + zero state (reference predict(None, None))

    // Predictor-dirty cache: on a blank emission `(prev_token, h_cur, c_cur)`
    // are unchanged, so the next LSTM step would deterministically produce
    // the same `h_next`. Skip the unroll and reuse `h_next`; recompute on
    // emit (where state and last_token change). Bit-exact with the
    // unconditional path.
    bool predictor_dirty = true;

    // Only the leading blanks and first emitted token of a group are valid.
    // On MSVC x64 without BLAS, scalar and grouped scores have the same
    // reduction tree. Include the repeat on the current frame in the group.
#if GIGAAM_MSVC_SSE2 && !TRANSCRIBE_HAS_BLAS
    constexpr bool grouped = true;
#else
    constexpr bool grouped = false;
#endif
    int symbols = 0;
    bool after_blank_span = false;
    constexpr int lookahead_min = grouped ? 4 : 8;
    constexpr int lookahead_max = 32;
    int           lookahead     = lookahead_min;
    int           t             = 0;
    while (t < T_enc) {
        // A fully blank span leaves h_next and its projection unchanged.
        if (!grouped || predictor_dirty) {
            span_state.projection.clear();
        }
        if (predictor_dirty) {
            if (fresh) {
                std::fill(pred_in.begin(), pred_in.end(), 0.0f);
            } else {
                const int prev = out_tokens.back();
                std::memcpy(pred_in.data(), host.pred_embed.data() + static_cast<size_t>(prev) * H, H * sizeof(float));
            }
            const float * projected_x = nullptr;
#if defined(TRANSCRIBE_GIGAAM_SCREEN) && GIGAAM_MSVC_SSE2 && !TRANSCRIBE_HAS_BLAS
            if (wide) {
                auto * entry = fresh || cache.empty() ? nullptr : &cache[out_tokens.back()];
                if (entry && *entry) {
                    projected_x = entry->get();
                } else {
                    if (entry) entry->reset(new float[4 * H]);
                    float * dst = entry ? entry->get() : gates.data();
                    screen::rows_avx(host.lstm_Wx[0].data(), pred_in.data(), host.lstm_b[0].data(), 4 * H, H, dst);
                    projected_x = dst;
                }
            }
#endif
            lstm_step(pred_in.data(), h_cur.data(), c_cur.data(), host.lstm_Wx[0].data(), host.lstm_Wh[0].data(),
                      host.lstm_b[0].data(), H, h_next.data(), c_next.data(), gates.data(), projected_x);
            predictor_dirty = false;
        }

        const int span = std::min(lookahead, T_enc - t);
        joint_argmax_span(host, enc_proj_all.data() + static_cast<size_t>(t) * joint_h, h_next.data(), span, H, joint_h,
                          n_class, span_state, span_join, span_logits, span_tokens);

        int offset = 0;
        while (offset < span && span_tokens[offset] == blank_id) {
            ++offset;
        }
        if (offset > 0) {
            symbols = 0;
        }
        if (offset == span) {
            t += span;
            if (!grouped || after_blank_span) {
                lookahead = std::min(2 * lookahead, lookahead_max);
            }
            after_blank_span = true;
            continue;
        }
        lookahead = lookahead_min;
        after_blank_span = false;

        // Commit the first token and candidate predictor state at its frame.
        t += offset;
        int tok = span_tokens[offset];
        out_tokens.push_back(tok);
        out_frames.push_back(t);
        h_cur           = h_next;
        c_cur           = c_next;
        fresh           = false;
        predictor_dirty = true;

        if (grouped) {
            // Only the first non-blank is valid. Evaluate this frame again
            // with the new predictor unless its symbol budget is exhausted.
            ++symbols;
            if (max_symbols_per_step > 0 && symbols >= max_symbols_per_step) {
                ++t;
                symbols = 0;
            }
            continue;
        }

        // A frame may emit more than one token. Continue with scalar scoring
        // on this frame until blank or max_symbols_per_step advances time.
        int sym_count = 1;
        while (max_symbols_per_step <= 0 || sym_count < max_symbols_per_step) {
            const int prev = out_tokens.back();
            std::memcpy(pred_in.data(), host.pred_embed.data() + static_cast<size_t>(prev) * H, H * sizeof(float));
            lstm_step(pred_in.data(), h_cur.data(), c_cur.data(), host.lstm_Wx[0].data(), host.lstm_Wh[0].data(),
                      host.lstm_b[0].data(), H, h_next.data(), c_next.data(), gates.data());
            predictor_dirty     = false;
            const float * enc_p = enc_proj_all.data() + static_cast<size_t>(t) * joint_h;
            tok                 = joint_argmax(host, enc_p, h_next.data(), H, joint_h, n_class, jh, logits);
            if (tok == blank_id) {
                // A blank advances time without committing the candidate
                // predictor state. The next frame can reuse h_next.
                break;
            }
            // A token commits the candidate state and invalidates the cache.
            out_tokens.push_back(tok);
            out_frames.push_back(t);
            h_cur           = h_next;
            c_cur           = c_next;
            predictor_dirty = true;
            ++sym_count;
        }
        ++t;
    }

    return TRANSCRIBE_OK;
}

// CTC greedy decode. The 1×1 Conv1d head is a per-frame linear:
//   logits[t, :] = ctc_w @ encoded[t, :] + ctc_b
// Layout of host.ctc_w after readback: ggml ne=[1, d_model, n_classes]
// is byte-equivalent to a row-major [n_classes, d_model] matrix (the
// k=1 axis collapses), which is what matvec_add expects.
transcribe_status decode_ctc_greedy(const HostDecoderWeights & host,
                                    const GigaamHParams &      hp,
                                    const float *              encoded,
                                    int                        T_enc,
                                    std::vector<int> &         out_tokens,
                                    std::vector<int> &         out_frames) {
    out_tokens.clear();
    out_frames.clear();

    const int d_model   = hp.enc_d_model;
    const int n_classes = hp.head_n_classes;
    const int blank_id  = n_classes - 1;

    if (encoded == nullptr || T_enc <= 0 || d_model <= 0 || n_classes <= 0) {
        return TRANSCRIBE_ERR_INVALID_ARG;
    }
    if (static_cast<int>(host.ctc_w.size()) != n_classes * d_model ||
        static_cast<int>(host.ctc_b.size()) != n_classes) {
        log_msg(TRANSCRIBE_LOG_LEVEL_ERROR,
                "gigaam decoder (ctc): host head shape mismatch "
                "(ctc_w=%zu expected=%d, ctc_b=%zu expected=%d)",
                host.ctc_w.size(), n_classes * d_model, host.ctc_b.size(), n_classes);
        return TRANSCRIBE_ERR_INVALID_ARG;
    }

    // logits[T_enc, n_classes] row-major.
    std::vector<float> logits(static_cast<size_t>(T_enc) * static_cast<size_t>(n_classes), 0.0f);
    for (int t = 0; t < T_enc; ++t) {
        const float * frame = encoded + static_cast<size_t>(t) * d_model;
        float *       row   = logits.data() + static_cast<size_t>(t) * n_classes;
        matvec_add(host.ctc_w.data(), host.ctc_b.data(), frame, n_classes, d_model, row);
    }

    // Raw logits before log_softmax, [T_enc, n_classes] row-major.
    if (transcribe::debug::enabled()) {
        const long long shape[2] = { T_enc, n_classes };
        transcribe::debug::dump_host_f32("ctc.logits.raw", logits.data(), static_cast<long long>(logits.size()), shape,
                                         2, "decoder.ctc.logits_raw");
    }

    // Per-frame log_softmax in place.
    for (int t = 0; t < T_enc; ++t) {
        float * row   = logits.data() + static_cast<size_t>(t) * n_classes;
        float   max_v = row[0];
        for (int c = 1; c < n_classes; ++c) {
            if (row[c] > max_v) {
                max_v = row[c];
            }
        }
        double sum = 0.0;
        for (int c = 0; c < n_classes; ++c) {
            sum += std::exp(static_cast<double>(row[c] - max_v));
        }
        const float log_sum = static_cast<float>(std::log(sum)) + max_v;
        for (int c = 0; c < n_classes; ++c) {
            row[c] -= log_sum;
        }
    }

    if (transcribe::debug::enabled()) {
        const long long shape[2] = { T_enc, n_classes };
        transcribe::debug::dump_host_f32("ctc.log_probs", logits.data(), static_cast<long long>(logits.size()), shape,
                                         2, "decoder.ctc.log_probs");
    }

    // Greedy collapse: drop runs of the same label, then drop blanks.
    int prev_label = -1;
    for (int t = 0; t < T_enc; ++t) {
        const float * row    = logits.data() + static_cast<size_t>(t) * n_classes;
        int           best   = 0;
        float         best_v = row[0];
        for (int c = 1; c < n_classes; ++c) {
            if (row[c] > best_v) {
                best_v = row[c];
                best   = c;
            }
        }
        if (best == prev_label) {
            continue;  // run-length collapse
        }
        prev_label = best;
        if (best == blank_id) {
            continue;
        }
        out_tokens.push_back(best);
        out_frames.push_back(t);
    }

    return TRANSCRIBE_OK;
}

}  // namespace transcribe::gigaam
