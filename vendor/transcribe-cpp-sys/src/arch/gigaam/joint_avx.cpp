#include "joint_kernel.h"
#include <math.h>
#include <immintrin.h>

namespace transcribe::gigaam::screen {
// The eight lanes are the original low and high SSE sums in one register.
// Keep both the accumulation and the reduction tree unchanged.
static inline void dot4_avx(const float * w, const float * x, int n, float * out) {
    __m256 sum[4] = {};
    int j = 0;
    for (; j + 8 <= n; j += 8) {
        const __m256 a = _mm256_loadu_ps(w + j);
        for (int f = 0; f < 4; ++f) {
            const __m256 b = _mm256_loadu_ps(x + static_cast<size_t>(f) * n + j);
            sum[f] = _mm256_add_ps(sum[f], _mm256_mul_ps(a, b));
        }
    }
    for (int f = 0; f < 4; ++f) {
        float a[4];
        _mm_storeu_ps(a, _mm_add_ps(_mm256_castps256_ps128(sum[f]), _mm256_extractf128_ps(sum[f], 1)));
        float s = (a[0] + a[1]) + (a[2] + a[3]);
        for (int r = j; r < n; ++r) s += w[r] * x[static_cast<size_t>(f) * n + r];
        out[f] = s;
    }
}

void rows_avx(const float * w, const float * x, const float * bias, int rows, int n, float * dst) {
    for (int i = 0; i < rows; i += 4) {
        float a[4];
        dot4_avx(x, w + static_cast<size_t>(i) * n, n, a);
        for (int k = 0; k < 4; ++k) dst[i+k] = bias[i+k] + a[k];
    }
}

void frames_avx(const float * w, const float * x, int frames, int n, int rows, float * dst) {
    for (int t = 0; t < frames; t += 4) {
        for (int j = 0; j < rows; ++j) {
            float a[4];
            dot4_avx(w + static_cast<size_t>(j) * n, x + static_cast<size_t>(t) * n, n, a);
            for (int k = 0; k < 4; ++k) dst[static_cast<size_t>(t+k) * rows+j] = a[k];
        }
    }
}

// Each row tile covers eight classes. The 4-byte groups stay in the same
// lane, so no horizontal reduction or saturation of a signed int16 pair.
template<int K, bool Vnni>
__declspec(noinline) static bool tile(const KernelWeights & w, KernelScratch tmp, int frame) {
    const __m256 c=_mm256_set1_ps(0x1p-18f);
    __m256 max_lo[K];
    for (int k=0; k<K; ++k) max_lo[k]=_mm256_set1_ps(-INFINITY);
    __m256 valid=_mm256_castsi256_ps(_mm256_set1_epi32(-1));
    for (int i=0; i<w.stride; i+=8) {
        __m256i sum[K]={};
        const auto * weights=reinterpret_cast<const __m256i *>(w.values+i*width);
        for (int j=0; j<width/4; ++j) {
            __m256i q=_mm256_loadu_si256(weights+j);
            for (int k=0; k<K; ++k) {
                __m256i a=_mm256_set1_epi32(tmp.frames[frame+k].words[j]);
                if constexpr (Vnni) {
                    sum[k]=_mm256_dpbusd_avx_epi32(sum[k],a,q);
                } else {
                    __m256i pair=_mm256_maddubs_epi16(a,q);
                    sum[k]=_mm256_add_epi32(sum[k],_mm256_madd_epi16(pair,_mm256_set1_epi16(1)));
                }
            }
        }
        __m256 W=_mm256_loadu_ps(w.norm+i), R=_mm256_loadu_ps(w.error+i);
        __m256 t=_mm256_loadu_ps(w.scale+i), b=_mm256_loadu_ps(w.bias+i);
        for (int k=0; k<K; ++k) {
            const Frame & f=tmp.frames[frame+k];
            const int off=(frame+k)*w.stride+i;
            __m256 a=_mm256_mul_ps(_mm256_mul_ps(t,_mm256_set1_ps(f.s)),_mm256_cvtepi32_ps(sum[k]));
            // Before bias, |w*x - (t*q)*(s*a)| <= W*||x-s*a|| + R*||s*a||.
            // c=2^-18 covers the 45-step float dot tree plus the center's
            // rounding; (1+c) covers rounding in the radius itself, and
            // 2^-120 covers gradual underflow. Add b to both endpoints using
            // the original monotone float addition, including ties.
            __m256 g=_mm256_add_ps(_mm256_mul_ps(W,_mm256_set1_ps(f.err)),_mm256_mul_ps(R,_mm256_set1_ps(f.znorm)));
            __m256 u=_mm256_mul_ps(c,_mm256_mul_ps(W,_mm256_set1_ps(f.xnorm)));
            __m256 e=_mm256_mul_ps(_mm256_add_ps(_mm256_add_ps(g,u),_mm256_set1_ps(0x1p-120f)),_mm256_set1_ps(1.0f+0x1p-18f));
            __m256 lo=_mm256_add_ps(_mm256_sub_ps(a,e),b), hi=_mm256_add_ps(_mm256_add_ps(a,e),b);
            valid=_mm256_and_ps(valid,_mm256_and_ps(_mm256_cmp_ps(lo,_mm256_set1_ps(-INFINITY),_CMP_GT_OQ),
                                                    _mm256_cmp_ps(hi,_mm256_set1_ps(INFINITY),_CMP_LT_OQ)));
            max_lo[k]=_mm256_max_ps(max_lo[k],lo);
            _mm256_storeu_ps(tmp.upper+off,hi);
        }
    }
    for (int k=0; k<K; ++k) {
        float lanes[8];
        _mm256_storeu_ps(lanes,max_lo[k]);
        float best=lanes[0];
        for (int i=1; i<8; ++i) if (lanes[i]>best) best=lanes[i];
        tmp.lower_max[frame+k]=best;
    }
    return _mm256_movemask_ps(valid)==255;
}

template<bool Vnni>
static bool run(const KernelWeights & w,KernelScratch tmp,int n) {
    int t=0;
    for (; t+8<=n; t+=8) if (!tile<8,Vnni>(w,tmp,t)) return false;
    for (; t+4<=n; t+=4) if (!tile<4,Vnni>(w,tmp,t)) return false;
    if (n-t==3) return tile<3,Vnni>(w,tmp,t);
    if (n-t==2) return tile<2,Vnni>(w,tmp,t);
    if (n-t==1) return tile<1,Vnni>(w,tmp,t);
    return true;
}

bool bounds(const KernelWeights & w,KernelScratch tmp,int count) {
    return w.isa==Isa::vnni ? run<true>(w,tmp,count) : run<false>(w,tmp,count);
}
} // namespace transcribe::gigaam::screen
