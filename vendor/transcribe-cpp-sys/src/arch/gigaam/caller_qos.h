// arch/gigaam/caller_qos.h - keep a recognition thread out of Windows EcoQoS.
//
// Windows may throttle a background process and move its threads to the slow
// cores. While a CallerQos object lives, its thread asks not to be throttled.
// A scheduling hint only: every failure leaves the thread as it was.

#pragma once

#if defined(_WIN32)
#    ifndef WIN32_LEAN_AND_MEAN
#        define WIN32_LEAN_AND_MEAN
#    endif
#    ifndef NOMINMAX
#        define NOMINMAX
#    endif
#    include <windows.h>
#endif

#include "transcribe-log.h"

#if defined(_WIN32) && _WIN32_WINNT >= 0x0602 && defined(THREAD_POWER_THROTTLING_EXECUTION_SPEED) && \
    defined(THREAD_POWER_THROTTLING_CURRENT_VERSION)
#    define TRANSCRIBE_GIGAAM_CALLER_QOS 1
#    include <atomic>
#endif

namespace transcribe::gigaam {

#if defined(TRANSCRIBE_GIGAAM_CALLER_QOS)

class CallerQos {
    THREAD_POWER_THROTTLING_STATE saved_{ THREAD_POWER_THROTTLING_CURRENT_VERSION, 0, 0 };
    bool                          restore_ = false;

    static void report_once(const char * call) noexcept {
        static std::atomic<bool> reported{ false };
        if (!reported.exchange(true)) {
            log_msg(TRANSCRIBE_LOG_LEVEL_DEBUG, "gigaam: thread QoS: %s failed (error %lu)", call,
                    static_cast<unsigned long>(GetLastError()));
        }
    }

  public:
    explicit CallerQos(bool enable) noexcept {
        if (!enable) {
            return;
        }
        if (!GetThreadInformation(GetCurrentThread(), ThreadPowerThrottling, &saved_, sizeof(saved_))) {
            report_once("GetThreadInformation");
            return;
        }
        constexpr ULONG speed = THREAD_POWER_THROTTLING_EXECUTION_SPEED;
        // An explicit choice of the owner stays, whether it is Eco or High.
        if (saved_.ControlMask & speed) {
            return;
        }

        auto high = saved_;
        high.ControlMask |= speed;
        high.StateMask &= ~speed;
        restore_ = SetThreadInformation(GetCurrentThread(), ThreadPowerThrottling, &high, sizeof(high)) != FALSE;
        if (!restore_) {
            report_once("SetThreadInformation");
        }
    }

    ~CallerQos() noexcept {
        if (restore_ && !SetThreadInformation(GetCurrentThread(), ThreadPowerThrottling, &saved_, sizeof(saved_))) {
            report_once("restoring the old state");
        }
    }

    CallerQos(const CallerQos &)             = delete;
    CallerQos & operator=(const CallerQos &) = delete;
};

#else

class CallerQos {
  public:
    explicit CallerQos(bool) noexcept {}

    ~CallerQos() noexcept {}

    CallerQos(const CallerQos &)             = delete;
    CallerQos & operator=(const CallerQos &) = delete;
};

#endif

}  // namespace transcribe::gigaam
