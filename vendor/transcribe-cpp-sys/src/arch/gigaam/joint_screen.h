// Conservative integer screening for the width-320 grouped RNN-T output.
#pragma once
#include "joint_kernel.h"
#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <intrin.h>
#include <limits>
#include <vector>

namespace transcribe::gigaam::screen {

inline Isa detect() {
    int r[4];
    __cpuid(r, 0);
    if (r[0] < 7) return Isa::none;
    __cpuidex(r, 1, 0);
    constexpr int mask = (1 << 27) | (1 << 28);
    if ((r[2] & mask) != mask || (_xgetbv(0) & 6) != 6) return Isa::none;
    __cpuidex(r, 7, 0);
    if (!(r[1] & (1 << 5))) return Isa::none;
    if (r[0] >= 1) {
        __cpuidex(r, 7, 1);
        if (r[0] & (1 << 4)) return Isa::vnni;
    }
    return Isa::avx2;
}

// Round to nearest, exceptions masked, gradual underflow on input and output.
inline bool ieee() { return (_mm_getcsr() & 0xffc0u) == 0x1f80u; }
inline bool in_range(float x) { return std::abs(x) <= 0x1p50f; }
inline bool scale_ok(float s) { return s >= 0x1p-60f && s <= 0x1p50f; }
// The relative error of 320 squares accumulated in double (including the
// subtraction and sqrt) is below 2^-40. One float step covers the rounding.
inline float upper_norm(double sum) {
    return sum == 0 ? 0.0f : std::nextafter(static_cast<float>(std::sqrt(sum)), INFINITY);
}

struct Weights {
    Isa isa = Isa::none;
    Status ready = Status::unsupported;
    int classes = 0;
    int stride = 0;
    std::vector<int8_t> values;
    std::vector<float> scale, norm, error, bias;

    void pack(const std::vector<float> & w, const std::vector<float> & b, bool q8, Isa cpu) {
        ready = Status::unsupported;
        if (!q8 || cpu == Isa::none || b.empty() || b.size() > 65536 || w.size() != b.size()*width) return;
        if (!ieee()) { ready = Status::environment; return; }
        isa = cpu;
        classes = static_cast<int>(b.size());
        stride = (classes+7) & ~7;
        values.assign(static_cast<size_t>(stride)*width, 0);
        scale.assign(stride, 1.0f);
        norm.assign(stride, 0);
        error.assign(stride, 0);
        bias.assign(stride, -0x1p125f);
        ready = Status::weights;
        for (int i=0; i<classes; ++i) {
            if (!in_range(b[i])) return;
            bias[i] = b[i];
            const float * row = w.data()+i*width;
            float peak = 0;
            for (int j=0; j<width; ++j) {
                if (!in_range(row[j])) return;
                peak = std::max(peak, std::abs(row[j]));
            }
            if (peak == 0) continue;
            float t = peak/127.0f;
            if (!scale_ok(t)) { ready = Status::scale; return; }
            scale[i] = t;
            double sq=0, err=0;
            for (int j=0; j<width; ++j) {
                int q = std::clamp(_mm_cvtss_si32(_mm_set_ss(row[j]/t)), -128, 127);
                values[(i/8)*8*width+(j/4)*32+(i%8)*4+j%4] = static_cast<int8_t>(q);
                double v = row[j], r = v - static_cast<double>(t)*q;
                sq += v*v;
                err += r*r;
            }
            norm[i] = upper_norm(sq);
            error[i] = upper_norm(err);
        }
        ready = Status::ok;
    }
};

inline Status Frame::pack(const float * x, int top) {
        float peak=0;
        for (int j=0; j<width; ++j) {
            if (!(x[j]>=0 && x[j]<=0x1p50f)) return Status::input;
            peak = std::max(peak,x[j]);
        }
        s = peak/static_cast<float>(top);
        if (!scale_ok(s)) return Status::scale;
        double n=0, e=0, zn=0;
        for (int j=0; j<width; ++j) {
            int a = std::clamp(_mm_cvtss_si32(_mm_set_ss(x[j]/s)),0,top);
            reinterpret_cast<unsigned char *>(words)[j]=static_cast<unsigned char>(a);
            double y=x[j], z=static_cast<double>(s)*a, diff=y-z;
            n += y*y;
            zn += z*z;
            e += diff*diff;
        }
        xnorm=upper_norm(n);
        znorm=upper_norm(zn);
        err=upper_norm(e);
        return Status::ok;
}

struct Scratch {
    Frame frames[32];
    float lower_max[32];
    std::vector<float> upper;
    std::vector<int> candidates;
    int ends[32];
};

bool bounds(const KernelWeights & w, KernelScratch tmp, int count);

inline Status select(const Weights & w, const float * join, int count, Scratch & tmp) {
    if (w.ready != Status::ok) return w.ready;
    if (count<1 || count>32) return Status::unsupported;
    if (!ieee()) return Status::environment;
    for (int t=0; t<count; ++t) {
        Status st=tmp.frames[t].pack(join+t*width,w.isa==Isa::vnni ? 255 : 127);
        if (st!=Status::ok) return st;
    }
    tmp.upper.resize(w.stride*count);
    KernelWeights rows{w.isa,w.stride,w.values.data(),w.norm.data(),w.error.data(),w.scale.data(),w.bias.data()};
    KernelScratch work{tmp.frames,tmp.lower_max,tmp.upper.data()};
    if (!bounds(rows,work,count)) return Status::bounds;
    tmp.candidates.clear();
    for (int t=0; t<count; ++t) {
        const int start=static_cast<int>(tmp.candidates.size());
        const float * hi=tmp.upper.data()+t*w.stride;
        const __m128 best=_mm_set1_ps(tmp.lower_max[t]);
        for (int i=0; i<w.stride; i+=4) {
            unsigned mask=_mm_movemask_ps(_mm_cmpge_ps(_mm_loadu_ps(hi+i),best));
            while (mask) {
                unsigned long lane;
                _BitScanForward(&lane,mask);
                if (i+static_cast<int>(lane)<w.classes) tmp.candidates.push_back(i+lane);
                mask &= mask-1;
            }
        }
        int end=static_cast<int>(tmp.candidates.size());
        tmp.ends[t]=end;
        if (start==end) return Status::empty;
        if (end-start>std::max(8,w.classes/8)) return Status::dense;
    }
    return Status::ok;
}

template<typename Dot>
inline int exact(const Weights & w, const float * weights, const float * join, const Scratch & tmp,
                 int count, int * output, Dot dot) {
    int pos=0;
    for (int t=0; t<count; ++t) {
        int best=-1;
        float value=0;
        for (; pos<tmp.ends[t]; ++pos) {
            int i=tmp.candidates[pos];
            float v=dot(weights+i*width,join+t*width,width)+w.bias[i];
            if (best<0 || v>value) { best=i; value=v; }
        }
        output[t]=best;
        if (best!=w.classes-1) break;
    }
    return pos;
}
} // namespace transcribe::gigaam::screen
