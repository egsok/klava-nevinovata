// CallerQos must lift only the "let Windows decide" state, never an explicit
// choice of the thread's owner, and must put the old state back.

#include "arch/gigaam/caller_qos.h"

#include <cstdio>
#include <stdexcept>
#include <thread>

// The library's logger lives in transcribe.cpp, which this test does not link.
namespace transcribe {
void log_msg(transcribe_log_level, const char * fmt, ...) {
    std::fprintf(stderr, "log: %s\n", fmt);
}
}  // namespace transcribe

using transcribe::gigaam::CallerQos;

#if defined(TRANSCRIBE_GIGAAM_CALLER_QOS)

namespace {

constexpr ULONG speed    = THREAD_POWER_THROTTLING_EXECUTION_SPEED;
int             failures = 0;

void set(ULONG control, ULONG state) {
    THREAD_POWER_THROTTLING_STATE s{ THREAD_POWER_THROTTLING_CURRENT_VERSION, control, state };
    if (!SetThreadInformation(GetCurrentThread(), ThreadPowerThrottling, &s, sizeof(s))) {
        std::fprintf(stderr, "FAIL cannot set thread state, error %lu\n", GetLastError());
        ++failures;
    }
}

void expect(const char * what, ULONG control, ULONG state) {
    THREAD_POWER_THROTTLING_STATE s{ THREAD_POWER_THROTTLING_CURRENT_VERSION, 0, 0 };
    const bool read = GetThreadInformation(GetCurrentThread(), ThreadPowerThrottling, &s, sizeof(s)) != FALSE;
    if (!read || s.ControlMask != control || s.StateMask != state) {
        std::fprintf(stderr, "FAIL %s: read %d, control %lu state %lu, expected %lu %lu\n", what, read, s.ControlMask,
                     s.StateMask, control, state);
        ++failures;
    }
}

}  // namespace

int main() {
    expect("fresh thread", 0, 0);
    {
        const CallerQos off(false);
        expect("disabled", 0, 0);
    }
    {
        const CallerQos outer(true);
        expect("active", speed, 0);
        {
            const CallerQos inner(true);
            expect("nested", speed, 0);
        }
        expect("after nested", speed, 0);
        std::thread([] {
            expect("another thread is untouched", 0, 0);
            const CallerQos own(true);
            expect("another thread asks for itself", speed, 0);
        }).join();
        expect("after another thread", speed, 0);
    }
    expect("restored", 0, 0);

    try {
        const CallerQos qos(true);
        throw std::runtime_error("unwind");
    } catch (const std::runtime_error &) {
    }
    expect("restored after an exception", 0, 0);

    set(speed, speed);
    {
        const CallerQos qos(true);
        expect("explicit Eco stays", speed, speed);
    }
    expect("explicit Eco after", speed, speed);

    set(speed, 0);
    {
        const CallerQos qos(true);
        expect("explicit High stays", speed, 0);
    }
    expect("explicit High after", speed, 0);

    if (failures == 0) {
        std::puts("ok");
    }
    return failures;
}

#else

int main() {
    const CallerQos qos(true);
#    if defined(_WIN32)
    std::fputs("FAIL the Windows SDK has no thread QoS, the protection is compiled out\n", stderr);
    return 1;
#    else
    std::puts("ok, nothing to do on this platform");
    return 0;
#    endif
}

#endif
